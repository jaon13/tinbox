//! Read-only probe and lifecycle CLI/MCP adapters for containers in the HCS GPU-PV UtilityVM.

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};
use tinbox_proto::{ExecSpec, GuestContainerInfo, GuestRequest, GuestResponse};

use super::broker::{call_default_broker, GpuBrokerRequest, GpuBrokerResponse};
use super::hvsock::{exec_hvsock, rpc_hvsock_call};
use super::{detect_gpu_env, DEFAULT_GPU_BROKER_PIPE};
use crate::shared_vm::cli_ops::SharedExecArgs;
use crate::tty::query_console_size;
use crate::win_pipe::pipe_exists;

const GPU_RPC_TIMEOUT: Duration = Duration::from_secs(10);
const GPU_EXEC_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Returns the active GPU UtilityVM runtime GUID ONLY if the broker pipe is live and VM is running.
///
/// Strictly read-only: never spawns the broker or cold-starts the GPU VM.
#[must_use]
pub fn active_gpu_runtime_id() -> Option<String> {
    if !pipe_exists(DEFAULT_GPU_BROKER_PIPE) {
        return None;
    }
    match call_default_broker(&GpuBrokerRequest::VmStatus) {
        Ok(GpuBrokerResponse::VmInfo {
            running: true,
            runtime_id: Some(id),
            ..
        }) if !id.is_empty() => Some(id),
        _ => None,
    }
}

/// Lists containers inside the running GPU UtilityVM without ever waking an idle VM.
#[must_use]
pub fn list_gpu_containers(show_all: bool) -> Vec<GuestContainerInfo> {
    let Some(runtime_id) = active_gpu_runtime_id() else {
        return Vec::new();
    };
    match rpc_hvsock_call(&runtime_id, &GuestRequest::ListContainers, GPU_RPC_TIMEOUT) {
        Ok(GuestResponse::Containers(list)) => list
            .into_iter()
            .filter(|c| show_all || c.status.eq_ignore_ascii_case("running"))
            .collect(),
        _ => Vec::new(),
    }
}

fn inspect_gpu_container(runtime_id: &str, query: &str) -> Option<GuestContainerInfo> {
    match rpc_hvsock_call(
        runtime_id,
        &GuestRequest::InspectContainer {
            id: query.to_owned(),
        },
        GPU_RPC_TIMEOUT,
    ) {
        Ok(GuestResponse::Container(info)) => Some(info),
        _ => None,
    }
}

/// Returns GPU host environment readiness plus non-waking broker/VM running state as JSON.
pub fn gpu_status_json(engine_root: &Path) -> Result<Value, String> {
    let env = detect_gpu_env(engine_root);
    let (broker_running, vm_running, vm_id, runtime_id) = if env.broker_pipe_live {
        match call_default_broker(&GpuBrokerRequest::VmStatus) {
            Ok(GpuBrokerResponse::VmInfo {
                running,
                vm_id,
                runtime_id,
            }) => (true, running, vm_id, runtime_id),
            _ => (false, false, None, None),
        }
    } else {
        (false, false, None, None)
    };
    let mut payload =
        serde_json::to_value(env).map_err(|e| format!("Failed serializing GPU status: {e}"))?;
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("broker_running".to_owned(), json!(broker_running));
        obj.insert("vm_running".to_owned(), json!(vm_running));
        obj.insert("vm_id".to_owned(), json!(vm_id));
        obj.insert("runtime_id".to_owned(), json!(runtime_id));
    }
    Ok(payload)
}

/// Attempts `logs` against the active GPU UtilityVM using incremental byte offsets when following.
pub fn try_gpu_vm_logs(query: &str, tail: Option<usize>, follow: bool) -> Option<ExitCode> {
    let runtime_id = active_gpu_runtime_id()?;
    let info = inspect_gpu_container(&runtime_id, query)?;
    if !follow {
        return match rpc_hvsock_call(
            &runtime_id,
            &GuestRequest::GetLogs {
                id: info.id,
                tail: tail.unwrap_or(0),
                offset: None,
            },
            GPU_RPC_TIMEOUT,
        ) {
            Ok(GuestResponse::Logs { data, .. }) => {
                print!("{data}");
                Some(ExitCode::SUCCESS)
            }
            Ok(GuestResponse::Error(err)) => {
                eprintln!("GPU VM logs failed: {err}");
                Some(ExitCode::FAILURE)
            }
            Ok(other) => {
                eprintln!("Unexpected GPU VM logs response: {other:?}");
                Some(ExitCode::FAILURE)
            }
            Err(err) => {
                eprintln!("GPU VM logs failed: {err}");
                Some(ExitCode::FAILURE)
            }
        };
    }

    let mut offset = 0u64;
    let mut first = true;
    loop {
        let initial_tail = if first { tail.unwrap_or(0) } else { 0 };
        let req_offset = if first && initial_tail > 0 {
            None
        } else {
            Some(offset)
        };
        first = false;
        match rpc_hvsock_call(
            &runtime_id,
            &GuestRequest::GetLogs {
                id: info.id.clone(),
                tail: initial_tail,
                offset: req_offset,
            },
            GPU_RPC_TIMEOUT,
        ) {
            Ok(GuestResponse::Logs {
                data, next_offset, ..
            }) => {
                if !data.is_empty() {
                    print!("{data}");
                    if let Err(err) = std::io::stdout().flush() {
                        eprintln!("stdout flush error: {err}");
                    }
                }
                if next_offset > offset {
                    offset = next_offset;
                } else if data.is_empty() {
                    match inspect_gpu_container(&runtime_id, &info.id) {
                        Some(st) if st.status.eq_ignore_ascii_case("running") => {
                            thread::sleep(Duration::from_millis(120));
                        }
                        _ => return Some(ExitCode::SUCCESS),
                    }
                }
            }
            Ok(GuestResponse::Error(err)) => {
                eprintln!("GPU VM logs failed: {err}");
                return Some(ExitCode::FAILURE);
            }
            Ok(other) => {
                eprintln!("Unexpected GPU VM logs response: {other:?}");
                return Some(ExitCode::FAILURE);
            }
            Err(err) => {
                eprintln!("GPU VM logs failed: {err}");
                return Some(ExitCode::FAILURE);
            }
        }
    }
}

/// Attempts `inspect` against the active GPU UtilityVM.
pub fn try_gpu_vm_inspect(query: &str) -> Option<ExitCode> {
    let runtime_id = active_gpu_runtime_id()?;
    let info = inspect_gpu_container(&runtime_id, query)?;
    let report = json!({
        "kind": "container",
        "backend": "gpu",
        "running": info.status.eq_ignore_ascii_case("running"),
        "id": info.id,
        "name": info.name,
        "image": info.image,
        "ip": info.ip,
        "status": info.status,
        "exit_code": info.exit_code,
        "pid": info.pid,
        "ports": info.ports,
        "dns_aliases": info.dns_aliases,
        "started_at_ms": info.started_at_ms,
        "finished_at_ms": info.finished_at_ms,
        "runtime_id": runtime_id,
    });
    match serde_json::to_string_pretty(&report) {
        Ok(s) => {
            println!("{s}");
            Some(ExitCode::SUCCESS)
        }
        Err(err) => {
            eprintln!("JSON error: {err}");
            Some(ExitCode::FAILURE)
        }
    }
}

/// Attempts `stop` against the active GPU UtilityVM.
pub fn try_gpu_vm_stop(query: &str, timeout_secs: u64, json_mode: bool) -> Option<ExitCode> {
    let runtime_id = active_gpu_runtime_id()?;
    let info = inspect_gpu_container(&runtime_id, query)?;
    match rpc_hvsock_call(
        &runtime_id,
        &GuestRequest::StopContainer {
            id: info.id,
            timeout_secs: timeout_secs.min(u32::MAX as u64) as u32,
        },
        GPU_RPC_TIMEOUT.saturating_add(Duration::from_secs(timeout_secs.min(60))),
    ) {
        Ok(GuestResponse::Container(updated)) => {
            if json_mode {
                if let Ok(s) = serde_json::to_string_pretty(&updated) {
                    println!("{s}");
                }
            } else {
                println!("{}", updated.id);
            }
            Some(ExitCode::SUCCESS)
        }
        Ok(GuestResponse::Error(err)) => {
            eprintln!("GPU VM stop failed: {err}");
            Some(ExitCode::FAILURE)
        }
        Ok(other) => {
            eprintln!("Unexpected GPU VM stop response: {other:?}");
            Some(ExitCode::FAILURE)
        }
        Err(err) => {
            eprintln!("GPU VM stop failed: {err}");
            Some(ExitCode::FAILURE)
        }
    }
}

/// Attempts `rm` against the active GPU UtilityVM.
pub fn try_gpu_vm_rm(query: &str, force: bool, json_mode: bool) -> Option<ExitCode> {
    let runtime_id = active_gpu_runtime_id()?;
    let info = inspect_gpu_container(&runtime_id, query)?;
    match rpc_hvsock_call(
        &runtime_id,
        &GuestRequest::RemoveContainer {
            id: info.id.clone(),
            force,
        },
        GPU_RPC_TIMEOUT,
    ) {
        Ok(GuestResponse::Ok) => {
            if json_mode {
                println!("{}", json!({"id": info.id, "removed": true}));
            } else {
                println!("{}", info.id);
            }
            Some(ExitCode::SUCCESS)
        }
        Ok(GuestResponse::Error(err)) => {
            eprintln!("GPU VM rm failed: {err}");
            Some(ExitCode::FAILURE)
        }
        Ok(other) => {
            eprintln!("Unexpected GPU VM rm response: {other:?}");
            Some(ExitCode::FAILURE)
        }
        Err(err) => {
            eprintln!("GPU VM rm failed: {err}");
            Some(ExitCode::FAILURE)
        }
    }
}

/// Attempts `exec` against the active GPU UtilityVM over `AF_HYPERV`.
pub fn try_gpu_vm_exec(args: SharedExecArgs) -> Option<ExitCode> {
    let runtime_id = active_gpu_runtime_id()?;
    let info = inspect_gpu_container(&runtime_id, &args.query)?;
    let (auto_cols, auto_rows) = query_console_size().unwrap_or((80, 24));
    let spec = ExecSpec {
        container_id: info.id,
        cmd: args.cmd,
        env: args.env,
        workdir: args.workdir,
        user: None,
        tty: args.tty,
        interactive: args.interactive,
        cols: args.cols.unwrap_or(auto_cols),
        rows: args.rows.unwrap_or(auto_rows),
    };
    let (stdout, exit_code) = match exec_hvsock(
        &runtime_id,
        &spec,
        args.interactive,
        !args.json_mode,
        GPU_EXEC_CONNECT_TIMEOUT,
    ) {
        Ok(out) => out,
        Err(err) => {
            eprintln!("GPU VM exec failed: {err}");
            return Some(ExitCode::FAILURE);
        }
    };
    if args.json_mode {
        println!("{}", json!({"stdout": stdout, "exit_code": exit_code}));
    }
    Some(if exit_code == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(exit_code.clamp(1, 255) as u8)
    })
}

/// MCP helper: fetches logs from the active GPU VM if `query` matches a GPU container.
#[must_use]
pub fn try_gpu_mcp_logs(query: &str, tail: usize) -> Option<Result<Value, String>> {
    let runtime_id = active_gpu_runtime_id()?;
    let found = list_gpu_containers(true)
        .into_iter()
        .find(|c| c.id == query || c.name == query || c.id.starts_with(query))?;
    let res = match rpc_hvsock_call(
        &runtime_id,
        &GuestRequest::GetLogs {
            id: found.id.clone(),
            tail,
            offset: None,
        },
        GPU_RPC_TIMEOUT,
    ) {
        Ok(GuestResponse::Logs { data, .. }) => Ok(json!({
            "container": found.name,
            "id": found.id,
            "backend": "gpu",
            "stdout": data,
            "stderr": ""
        })),
        Ok(GuestResponse::Error(e)) => Err(e),
        Ok(other) => Err(format!("Unexpected GPU VM GetLogs response: {other:?}")),
        Err(e) => Err(e),
    };
    Some(res)
}

/// MCP helper: stops or removes a container inside the active GPU VM if `query` matches.
#[must_use]
pub fn try_gpu_mcp_control(
    query: &str,
    action: &str,
    force: bool,
) -> Option<Result<Value, String>> {
    let runtime_id = active_gpu_runtime_id()?;
    let found = list_gpu_containers(true)
        .into_iter()
        .find(|c| c.id == query || c.name == query || c.id.starts_with(query))?;
    let res = match action {
        "stop" => match rpc_hvsock_call(
            &runtime_id,
            &GuestRequest::StopContainer {
                id: found.id,
                timeout_secs: 10,
            },
            Duration::from_secs(20),
        ) {
            Ok(GuestResponse::Container(info)) => {
                serde_json::to_value(info).map_err(|e| format!("Serialize error: {e}"))
            }
            Ok(GuestResponse::Error(e)) => Err(e),
            Ok(other) => Err(format!(
                "Unexpected GPU VM StopContainer response: {other:?}"
            )),
            Err(e) => Err(e),
        },
        "remove" => match rpc_hvsock_call(
            &runtime_id,
            &GuestRequest::RemoveContainer {
                id: found.id.clone(),
                force,
            },
            GPU_RPC_TIMEOUT,
        ) {
            Ok(GuestResponse::Ok) => Ok(json!({ "removed": found.id, "backend": "gpu" })),
            Ok(GuestResponse::Error(e)) => Err(e),
            Ok(other) => Err(format!(
                "Unexpected GPU VM RemoveContainer response: {other:?}"
            )),
            Err(e) => Err(e),
        },
        other => Err(format!("Unsupported container action '{other}'")),
    };
    Some(res)
}
