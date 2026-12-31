//! Docker Engine API v1.45 route handlers backed by Shared VM and standalone `tinbox` stores.

mod archive;
mod containers;
mod events;
mod exec;
mod networks;
mod pending;
mod volumes;

use std::collections::HashMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::container::{is_pid_alive, ContainerMeta, ContainerStore};
use crate::docker_api::{strip_api_version_prefix, HttpRequest, HttpResponse as Resp};
use crate::oci::{ensure::ensure_image_erofs, store::ImageStore};
use crate::shared_vm::client::SharedVmClient;
use crate::virtio::vsock::PortForwardRule as Pfr;
use crate::vmm::runner::FsMountConfig as Fsm;
use crate::volume::BlockVolumeMount as Bvm;

use archive::{handle_archive_get, handle_archive_put};
use containers::{
    handle_container_create, handle_container_inspect, handle_container_logs,
    handle_containers_list, handle_lifecycle,
};
use events::handle_events;
use exec::{handle_exec_create, handle_exec_inspect, handle_exec_start};
use networks::{
    handle_network_create, handle_network_delete, handle_network_inspect, handle_networks_list,
};
use pending::list_pending;
use volumes::{
    handle_volume_create, handle_volume_delete, handle_volume_inspect, handle_volumes_list,
};

pub(super) type ApiRes = Result<Resp, Resp>;
pub(super) type Mounts = (Vec<Pfr>, Vec<Fsm>, Vec<Bvm>);

/// Dispatches an HTTP/1.1 request to the matching Docker Engine API v1.45 endpoint.
#[must_use]
pub fn handle_request(engine_root: &Path, req: &HttpRequest) -> Resp {
    dispatch(engine_root, req).unwrap_or_else(|r| r)
}

fn dispatch(root: &Path, req: &HttpRequest) -> ApiRes {
    let p = strip_api_version_prefix(&req.path).trim_matches('/');
    let s: Vec<&str> = p.split('/').filter(|x| !x.is_empty()).collect();
    match (req.method.as_str(), s.as_slice()) {
        ("GET" | "HEAD", ["_ping"]) => Ok(Resp::text(200, "OK", "text/plain; charset=utf-8", "OK")),
        ("GET", ["version"]) => Ok(ok_json(&json!({
            "Version": env!("CARGO_PKG_VERSION"), "ApiVersion": "1.45", "MinAPIVersion": "1.41", "Os": "linux",
            "Arch": crate::oci::pull::default_oci_arch(), "Platform": { "Name": "Tinbox MicroVM Engine" },
            "Components": [{ "Name": "Engine", "Version": env!("CARGO_PKG_VERSION") }]
        }))),
        ("GET", ["info"]) => handle_info(root),
        ("GET", ["containers", "json"]) => handle_containers_list(root, req),
        ("POST", ["containers", "create"]) => handle_container_create(root, req),
        ("GET", ["containers", id, "json"]) => handle_container_inspect(root, id),
        ("POST", ["containers", id, op @ ("start" | "stop" | "restart")]) => {
            handle_lifecycle(root, id, op, req)
        }
        ("DELETE", ["containers", id]) => handle_lifecycle(root, id, "delete", req),
        ("GET", ["containers", id, "logs"]) => handle_container_logs(root, id, req),
        ("POST", ["containers", id, "exec"]) => handle_exec_create(root, id, req),
        ("POST", ["exec", id, "start"]) => handle_exec_start(id, req),
        ("GET", ["exec", id, "json"]) => handle_exec_inspect(id),
        ("GET", ["containers", id, "archive"]) => handle_archive_get(root, id, req),
        ("PUT", ["containers", id, "archive"]) => handle_archive_put(root, id, req),
        ("GET", ["volumes"]) => handle_volumes_list(root),
        ("POST", ["volumes", "create"]) => handle_volume_create(root, req),
        ("GET", ["volumes", name]) => handle_volume_inspect(root, name),
        ("DELETE", ["volumes", name]) => handle_volume_delete(root, name),
        ("GET", ["networks"]) => handle_networks_list(root),
        ("POST", ["networks", "create"]) => handle_network_create(root, req),
        ("GET", ["networks", id]) => handle_network_inspect(root, id),
        ("DELETE", ["networks", id]) => handle_network_delete(root, id),
        ("GET", ["events"]) => handle_events(req),
        ("GET", ["images", "json"]) => {
            let is = ImageStore::new(root.join(".cache"));
            let items: Vec<Value> = is.list_images().map_err(e500)?.into_iter().map(|i| {
                let id = if i.config_digest.is_empty() { i.manifest_digest } else { i.config_digest };
                json!({ "Id": id, "RepoTags": [i.reference], "Created": 0, "Size": i.erofs_size_bytes as i64, "Labels": {} })
            }).collect();
            Ok(ok_json(&items))
        }
        ("POST", ["images", "create"]) => {
            let Some(from) = req.query.get("fromImage").filter(|s| !s.is_empty()) else {
                return Err(e400("Missing 'fromImage'".into()));
            };
            let tag = req.query.get("tag").filter(|s| !s.is_empty());
            let img_ref = match tag {
                Some(t) if !from.contains([':', '@']) => format!("{from}:{t}"),
                _ => from.clone(),
            };
            let body = pull_and_save(root, &img_ref).map_err(e500)?;
            Ok(Resp::text(200, "OK", "application/json", body))
        }
        _ => Err(e404("page not found")),
    }
}

pub(super) fn ok_json<T: serde::Serialize>(v: &T) -> Resp {
    Resp::json(200, "OK", v)
}
pub(super) fn e404(e: impl Into<String>) -> Resp {
    Resp::docker_error(404, "Not Found", e)
}
pub(super) fn e409(e: impl Into<String>) -> Resp {
    Resp::docker_error(409, "Conflict", e)
}
pub(super) fn e500(e: String) -> Resp {
    Resp::docker_error(500, "Internal Server Error", e)
}
pub(super) fn e400(e: String) -> Resp {
    Resp::docker_error(400, "Bad Request", e)
}
pub(super) fn is_up(m: &ContainerMeta) -> bool {
    m.status == "running" && m.pid.is_some_and(is_pid_alive)
}
pub(super) fn qbool(q: &HashMap<String, String>, k: &str) -> bool {
    q.get(k)
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}
pub(super) fn str_vec(val: &Value) -> Vec<String> {
    val.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}
pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn handle_info(root: &Path) -> ApiRes {
    let cs = ContainerStore::from_engine_root(root);
    let is = ImageStore::new(root.join(".cache"));
    let ctrs = cs.list_reconciled().unwrap_or_default();
    let pending = list_pending(root);
    let shared = if SharedVmClient::is_running() {
        SharedVmClient::list_containers().unwrap_or_default()
    } else {
        Vec::new()
    };
    let imgs = is.list_images().unwrap_or_default();
    let total = ctrs.len() + pending.len() + shared.len();
    let run = ctrs.iter().filter(|c| c.status == "running").count()
        + shared.iter().filter(|c| c.status == "running").count();
    let host_arch = if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        "x86_64"
    };
    Ok(ok_json(&json!({
        "ID": "tinbox", "Name": "tinbox", "OperatingSystem": "Tinbox (Shared OpenVMM/WHPX)",
        "OSType": "linux", "Architecture": host_arch, "Containers": total,
        "ContainersRunning": run, "ContainersStopped": total.saturating_sub(run),
        "ContainersPaused": 0, "Images": imgs.len(), "ServerVersion": env!("CARGO_PKG_VERSION")
    })))
}

fn pull_and_save(root: &Path, image_ref: &str) -> Result<String, String> {
    let outcome = ensure_image_erofs(root, image_ref, false)?;
    let rec = outcome.record;
    let status_line = if outcome.reused_cached_erofs {
        format!("Status: Image is up to date for {}", rec.reference)
    } else {
        format!("Status: Downloaded newer image for {}", rec.reference)
    };
    let ndjson = format!(
        "{}\n{}\n{}\n",
        json!({"status": format!("Pulling from {}", rec.resolved_repository)}),
        json!({"status": format!("Digest: {}", rec.manifest_digest)}),
        json!({"status": status_line}),
    );
    Ok(ndjson)
}

#[cfg(test)]
mod tests;
