//! Docker Engine API v1.45 `/containers/{id}/exec` and `/exec/{id}/*` handlers.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use serde_json::{json, Value};
use tinbox_proto::ExecSpec;

use crate::container::ContainerStore;
use crate::docker_api::{HttpRequest, HttpResponse as Resp};
use crate::exec::{exec_in_container, ExecOptions};
use crate::gpu::cli_ops::{active_gpu_runtime_id, list_gpu_containers};
use crate::gpu::hvsock::exec_hvsock;
use crate::shared_vm::client::SharedVmClient;

use super::pending::find_pending;
use super::{e400, e404, e409, e500, is_up, now_ms, ok_json, str_vec, ApiRes};

const MAX_EXEC_RECORDS: usize = 1024;
const STREAM_CHUNK_LEN: usize = 8192;

static EXEC_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub(super) enum ExecTarget {
    Standalone {
        container_id: String,
        exec_host_port: u16,
        exec_token: String,
    },
    SharedVm {
        container_id: String,
    },
    GpuVm {
        runtime_id: String,
        container_id: String,
    },
}

impl ExecTarget {
    fn container_id(&self) -> &str {
        match self {
            Self::Standalone { container_id, .. }
            | Self::SharedVm { container_id }
            | Self::GpuVm { container_id, .. } => container_id,
        }
    }
}

#[derive(Debug, Clone)]
struct ExecRecord {
    id: String,
    target: ExecTarget,
    cmd: Vec<String>,
    env: Vec<String>,
    workdir: Option<String>,
    user: Option<String>,
    tty: bool,
    attach_stdin: bool,
    attach_stdout: bool,
    attach_stderr: bool,
    running: bool,
    exit_code: Option<i32>,
    can_remove: bool,
    created_seq: u64,
}

static EXEC_REGISTRY: OnceLock<Mutex<HashMap<String, ExecRecord>>> = OnceLock::new();

fn registry() -> &'static Mutex<HashMap<String, ExecRecord>> {
    EXEC_REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Encodes payload chunks using the standard 8-byte Docker multiplexed stream frame
/// `[stream_type, 0, 0, 0, len_be32]` (`1` = stdout, `2` = stderr).
#[must_use]
pub(super) fn encode_multiplexed_stream(stream_type: u8, payload: &[u8]) -> Vec<u8> {
    let mut framed = Vec::with_capacity(payload.len() + 64);
    for chunk in payload.chunks(STREAM_CHUNK_LEN) {
        let len = (chunk.len() as u32).to_be_bytes();
        framed.extend_from_slice(&[stream_type, 0, 0, 0, len[0], len[1], len[2], len[3]]);
        framed.extend_from_slice(chunk);
    }
    framed
}

/// Resolves a running exec target without ever waking idle Shared or GPU VMs.
pub(super) fn resolve_exec_target(root: &Path, id: &str) -> Result<ExecTarget, Resp> {
    let store = ContainerStore::from_engine_root(root);
    if let Ok(m) = store.resolve(id) {
        if !is_up(&m) {
            return Err(e409(format!("Container {} is not running", m.id)));
        }
        let (Some(port), Some(token)) = (m.exec_host_port, m.exec_token) else {
            return Err(e409(format!(
                "Container {} does not expose an exec endpoint",
                m.id
            )));
        };
        return Ok(ExecTarget::Standalone {
            container_id: m.id,
            exec_host_port: port,
            exec_token: token,
        });
    }
    if let Some(p) = find_pending(root, id) {
        return Err(e409(format!("Container {} is not running", p.id)));
    }
    if SharedVmClient::is_running() {
        if let Ok(c) = SharedVmClient::inspect_container(id) {
            if !c.status.eq_ignore_ascii_case("running") {
                return Err(e409(format!("Container {} is not running", c.id)));
            }
            return Ok(ExecTarget::SharedVm { container_id: c.id });
        }
    }
    if let Some(runtime_id) = active_gpu_runtime_id() {
        if let Some(c) = list_gpu_containers(true)
            .into_iter()
            .find(|c| c.id == id || c.name == id || c.id.starts_with(id))
        {
            if !c.status.eq_ignore_ascii_case("running") {
                return Err(e409(format!("Container {} is not running", c.id)));
            }
            return Ok(ExecTarget::GpuVm {
                runtime_id,
                container_id: c.id,
            });
        }
    }
    Err(e404(format!("No such container: {id}")))
}

/// Executes a command against a resolved target and returns `(stdout_bytes, exit_code)`.
pub(super) fn run_exec_on_target(
    target: &ExecTarget,
    cmd: Vec<String>,
    env: Vec<String>,
    workdir: Option<String>,
    user: Option<String>,
    tty: bool,
) -> Result<(Vec<u8>, i32), String> {
    match target {
        ExecTarget::Standalone {
            exec_host_port,
            exec_token,
            ..
        } => {
            let outcome = exec_in_container(&ExecOptions {
                host_port: *exec_host_port,
                token: exec_token.clone(),
                cmd,
                env,
                workdir,
                interactive: false,
                tty,
                cols: 80,
                rows: 24,
                connect_timeout_ms: 5_000,
                stream_stdout: false,
            })?;
            Ok((outcome.output.into_bytes(), outcome.exit_code))
        }
        ExecTarget::SharedVm { container_id } => {
            let spec = ExecSpec {
                container_id: container_id.clone(),
                cmd,
                env,
                workdir,
                user,
                tty,
                interactive: false,
                cols: 80,
                rows: 24,
            };
            let outcome = SharedVmClient::exec_container(&spec, false, false)?;
            Ok((outcome.stdout.into_bytes(), outcome.exit_code))
        }
        ExecTarget::GpuVm {
            runtime_id,
            container_id,
        } => {
            let spec = ExecSpec {
                container_id: container_id.clone(),
                cmd,
                env,
                workdir,
                user,
                tty,
                interactive: false,
                cols: 80,
                rows: 24,
            };
            let (stdout, code) =
                exec_hvsock(runtime_id, &spec, false, false, Duration::from_secs(5))?;
            Ok((stdout.into_bytes(), code))
        }
    }
}

fn evict_if_full(map: &mut HashMap<String, ExecRecord>) {
    if map.len() < MAX_EXEC_RECORDS {
        return;
    }
    let victim = map
        .iter()
        .filter(|(_, r)| !r.running)
        .min_by_key(|(_, r)| r.created_seq)
        .map(|(k, _)| k.clone());
    if let Some(key) = victim {
        map.remove(&key);
    }
}

fn next_exec_id() -> (String, u64) {
    let seq = EXEC_SEQ.fetch_add(1, Ordering::Relaxed);
    let id = format!(
        "exec-{:08x}{:04x}",
        (now_ms() as u32).wrapping_add(seq as u32),
        std::process::id() as u16
    );
    (id, seq)
}

/// Handles `POST /containers/{id}/exec`.
pub(super) fn handle_exec_create(root: &Path, id: &str, req: &HttpRequest) -> ApiRes {
    let target = resolve_exec_target(root, id)?;
    let body: Value =
        serde_json::from_slice(&req.body).map_err(|e| e400(format!("Bad JSON: {e}")))?;
    let cmd = str_vec(&body["Cmd"]);
    if cmd.is_empty() {
        return Err(e400("No exec command specified".into()));
    }
    let opt = |k: &str| {
        body[k]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let (exec_id, created_seq) = next_exec_id();
    let rec = ExecRecord {
        id: exec_id.clone(),
        target,
        cmd,
        env: str_vec(&body["Env"]),
        workdir: opt("WorkingDir"),
        user: opt("User"),
        tty: body["Tty"].as_bool().unwrap_or(false),
        attach_stdin: body["AttachStdin"].as_bool().unwrap_or(false),
        attach_stdout: body["AttachStdout"].as_bool().unwrap_or(true),
        attach_stderr: body["AttachStderr"].as_bool().unwrap_or(true),
        running: false,
        exit_code: None,
        can_remove: false,
        created_seq,
    };
    let mut guard = registry().lock().unwrap_or_else(PoisonError::into_inner);
    evict_if_full(&mut guard);
    guard.insert(exec_id.clone(), rec);
    Ok(Resp::json(201, "Created", &json!({ "Id": exec_id })))
}

/// Handles `POST /exec/{id}/start`.
pub(super) fn handle_exec_start(id: &str, req: &HttpRequest) -> ApiRes {
    let body: Value = if req.body.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&req.body).map_err(|e| e400(format!("Bad JSON: {e}")))?
    };
    let detach = body["Detach"].as_bool().unwrap_or(false);
    let rec = {
        let mut guard = registry().lock().unwrap_or_else(PoisonError::into_inner);
        let Some(entry) = guard.get_mut(id) else {
            return Err(e404(format!("No such exec instance: {id}")));
        };
        if let Some(tty_override) = body["Tty"].as_bool() {
            entry.tty = tty_override;
        }
        entry.running = true;
        entry.can_remove = false;
        entry.clone()
    };

    let result = run_exec_on_target(
        &rec.target,
        rec.cmd.clone(),
        rec.env.clone(),
        rec.workdir.clone(),
        rec.user.clone(),
        rec.tty,
    );

    let (output, _exit_code) = match result {
        Ok((out, code)) => {
            let mut guard = registry().lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = guard.get_mut(id) {
                entry.running = false;
                entry.exit_code = Some(code);
                entry.can_remove = true;
            }
            (out, code)
        }
        Err(err) => {
            let mut guard = registry().lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = guard.get_mut(id) {
                entry.running = false;
                entry.exit_code = Some(1);
                entry.can_remove = true;
            }
            return Err(e500(err));
        }
    };

    if detach {
        return Ok(Resp::text(200, "OK", "application/json", ""));
    }
    if rec.tty {
        return Ok(Resp::text(
            200,
            "OK",
            "application/vnd.docker.raw-stream",
            output,
        ));
    }
    let stream_type = if !rec.attach_stdout && rec.attach_stderr {
        2
    } else {
        1
    };
    let framed = encode_multiplexed_stream(stream_type, &output);
    Ok(Resp::text(
        200,
        "OK",
        "application/vnd.docker.multiplexed-stream",
        framed,
    ))
}

/// Handles `GET /exec/{id}/json`.
pub(super) fn handle_exec_inspect(id: &str) -> ApiRes {
    let rec = {
        let guard = registry().lock().unwrap_or_else(PoisonError::into_inner);
        guard.get(id).cloned()
    };
    let Some(rec) = rec else {
        return Err(e404(format!("No such exec instance: {id}")));
    };
    let entrypoint = rec.cmd.first().map_or("", String::as_str);
    let args = rec.cmd.get(1..).unwrap_or(&[]);
    Ok(ok_json(&json!({
        "ID": rec.id,
        "Running": rec.running,
        "ExitCode": rec.exit_code,
        "CanRemove": rec.can_remove,
        "DetachKeys": "",
        "OpenStdin": rec.attach_stdin,
        "OpenStderr": rec.attach_stderr,
        "OpenStdout": rec.attach_stdout,
        "ProcessConfig": {
            "tty": rec.tty,
            "entrypoint": entrypoint,
            "arguments": args,
            "privileged": false,
            "user": rec.user.as_deref().unwrap_or(""),
        },
        "ContainerID": rec.target.container_id(),
    })))
}

#[cfg(test)]
pub(super) fn register_test_exec(exec_id: String, target: ExecTarget, cmd: Vec<String>, tty: bool) {
    let mut guard = registry().lock().unwrap_or_else(PoisonError::into_inner);
    guard.insert(
        exec_id.clone(),
        ExecRecord {
            id: exec_id,
            target,
            cmd,
            env: Vec::new(),
            workdir: None,
            user: None,
            tty,
            attach_stdin: false,
            attach_stdout: true,
            attach_stderr: true,
            running: false,
            exit_code: None,
            can_remove: false,
            created_seq: EXEC_SEQ.fetch_add(1, Ordering::Relaxed),
        },
    );
}
