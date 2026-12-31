//! GPU-PV (`backend: "gpu"`) compose orchestration helpers using the broker and `AF_HYPERV`.

use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::Duration;

use tinbox_proto::{GuestContainerInfo, GuestRequest, GuestResponse};

use super::{write_static_service_logs, write_stopped_vm_logs};
use crate::compose::{sanitize_project_name, ComposeService, StackServiceState};
use crate::container::StoredPortForward;
use crate::gpu::broker::{call_default_broker, GpuBrokerRequest, GpuBrokerResponse};
use crate::gpu::hvsock::rpc_hvsock_call;
use crate::gpu::DEFAULT_GPU_BROKER_PIPE;
use crate::volume::VolumeStore;
use crate::win_pipe::pipe_exists;

/// Persisted `backend` label stored in `.cache/stacks/<project>.json` for GPU-PV services.
pub const GPU_BACKEND_NAME: &str = "gpu";

/// Returns the running GPU VM `runtime_id` without cold-starting the broker or VM.
#[must_use]
pub fn active_gpu_runtime_id() -> Option<String> {
    if !pipe_exists(DEFAULT_GPU_BROKER_PIPE) {
        return None;
    }
    match call_default_broker(&GpuBrokerRequest::VmStatus) {
        Ok(GpuBrokerResponse::VmInfo {
            running: true,
            runtime_id,
            ..
        }) => runtime_id,
        _ => None,
    }
}

/// Lists containers inside the active GPU VM without waking it when idle.
#[must_use]
pub fn list_gpu_containers() -> Option<Vec<GuestContainerInfo>> {
    let rid = active_gpu_runtime_id()?;
    match rpc_hvsock_call(&rid, &GuestRequest::ListContainers, Duration::from_secs(5)) {
        Ok(GuestResponse::Containers(list)) => Some(list),
        _ => None,
    }
}

/// Launches a compose service via `tinbox run -d --gpu --json` and returns its stack state.
pub fn launch_gpu_service(
    engine_root: &Path,
    base_dir: &Path,
    project: &str,
    svc: &ComposeService,
) -> Result<StackServiceState, String> {
    let exe =
        std::env::current_exe().map_err(|e| format!("Failed resolving tinbox binary path: {e}"))?;
    let name = sanitize_project_name(&format!("{project}-{}", svc.name));
    let mut cmd = Command::new(exe);
    cmd.current_dir(engine_root)
        .args(["run", "-d", "--gpu", "--json", "--name", &name]);
    if let Some(cpus) = svc.cpus {
        cmd.args(["--cpus", &cpus.to_string()]);
    }
    if let Some(mem) = svc.memory_mib {
        cmd.args(["--memory", &mem.to_string()]);
    }
    if let Some(wd) = &svc.working_dir {
        cmd.args(["-w", wd]);
    }
    for env in &svc.environment {
        cmd.args(["-e", env]);
    }
    for p in &svc.ports {
        cmd.args(["-p", &format!("{}:{}", p.host_port, p.guest_port)]);
    }
    for (host, guest) in &svc.volumes {
        let hs = host.to_string_lossy();
        let resolved = if VolumeStore::is_named_volume_token(&hs) || host.is_absolute() {
            host.clone()
        } else {
            let joined = base_dir.join(host);
            if joined.is_absolute() {
                joined
            } else {
                std::env::current_dir()
                    .map_err(|e| format!("Failed resolving cwd for GPU bind mount: {e}"))?
                    .join(joined)
            }
        };
        cmd.args(["-v", &format!("{}:{guest}", resolved.display())]);
    }
    cmd.arg(&svc.image);
    if !svc.command.is_empty() {
        cmd.arg("--").args(&svc.command);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("Failed spawning GPU container for '{}': {e}", svc.name))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let so = String::from_utf8_lossy(&out.stdout);
        return Err(format!(
            "Failed starting compose GPU service '{}': {}{}",
            svc.name,
            err.trim(),
            so.trim()
        ));
    }
    let info: GuestContainerInfo = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("Failed decoding GPU container JSON for '{}': {e}", svc.name))?;
    let ports: Vec<StoredPortForward> = info
        .ports
        .iter()
        .map(|p| StoredPortForward {
            host_port: p.host_port,
            guest_port: p.container_port,
        })
        .collect();
    Ok(StackServiceState {
        service: svc.name.clone(),
        container_id: info.id,
        container_name: info.name,
        image: svc.image.clone(),
        backend: GPU_BACKEND_NAME.to_owned(),
        ports: ports.clone(),
        expose: svc.expose.clone(),
        depends_on: svc.depends_on.clone(),
        virtual_ip: Some(info.ip),
        mesh_ports: ports,
    })
}

/// Stops and removes a GPU VM stack service without waking an idle GPU VM.
pub fn stop_and_remove_gpu_service(svc: &StackServiceState) {
    let Some(rid) = active_gpu_runtime_id() else {
        return;
    };
    let id = svc.container_id.clone();
    if !matches!(
        rpc_hvsock_call(
            &rid,
            &GuestRequest::InspectContainer { id: id.clone() },
            Duration::from_secs(5),
        ),
        Ok(GuestResponse::Container(_))
    ) {
        return;
    }
    for (op, req) in [
        (
            "stop",
            GuestRequest::StopContainer {
                id: id.clone(),
                timeout_secs: 5,
            },
        ),
        ("rm", GuestRequest::RemoveContainer { id, force: true }),
    ] {
        if let Err(err) = rpc_hvsock_call(&rid, &req, Duration::from_secs(15)) {
            eprintln!(
                "Warning: compose down {op} failed for GPU service {}: {err}",
                svc.container_name
            );
        }
    }
}

/// Writes logs for a GPU VM stack service to `out` without waking an idle GPU VM.
pub fn write_gpu_service_logs<W: Write>(
    svc: &StackServiceState,
    tail: Option<usize>,
    follow: bool,
    out: &mut W,
) -> Result<(), String> {
    let Some(rid) = active_gpu_runtime_id() else {
        return write_stopped_vm_logs(svc, "GPU", follow, out);
    };
    let id = &svc.container_id;
    if follow {
        let mut offset = 0u64;
        loop {
            let req = GuestRequest::GetLogs {
                id: id.clone(),
                tail: 0,
                offset: Some(offset),
            };
            if let Ok(GuestResponse::Logs {
                data, next_offset, ..
            }) = rpc_hvsock_call(&rid, &req, Duration::from_secs(5))
            {
                if !data.is_empty() {
                    write!(out, "{data}")
                        .and_then(|()| out.flush())
                        .map_err(|e| format!("Compose log write error: {e}"))?;
                }
                offset = offset.max(next_offset);
            }
            match rpc_hvsock_call(
                &rid,
                &GuestRequest::InspectContainer { id: id.clone() },
                Duration::from_secs(5),
            ) {
                Ok(GuestResponse::Container(i)) if i.status != "running" => return Ok(()),
                Ok(GuestResponse::Container(_)) => thread::sleep(Duration::from_millis(120)),
                _ => return Ok(()),
            }
        }
    }
    let req = GuestRequest::GetLogs {
        id: id.clone(),
        tail: tail.unwrap_or(0),
        offset: None,
    };
    let res = match rpc_hvsock_call(&rid, &req, Duration::from_secs(5)) {
        Ok(GuestResponse::Logs { data, .. }) => Ok(data),
        Ok(GuestResponse::Error(e)) => Err(e),
        Ok(other) => Err(format!("unexpected response: {other:?}")),
        Err(e) => Err(e),
    };
    write_static_service_logs(svc, res, out)
}
