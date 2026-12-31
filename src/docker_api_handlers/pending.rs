//! Pending shared-VM container persistence and routing helpers for Docker Engine API handlers.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tinbox_proto::{BindMountSpec, ContainerSpec, GuestContainerInfo, PortSpec, VolumeMountSpec};

use crate::container::ContainerStore;
use crate::docker_api::HttpResponse as Resp;
use crate::oci::store::LocalImageRecord;
use crate::settings::load_settings;
use crate::shared_vm::client::SharedVmClient;
use crate::shared_vm::{rel_path_from_cache, windows_path_to_guest_bind};

use super::events::record_container_event;
use super::{e400, e409, e500, now_ms, str_vec, ApiRes, Mounts};

static PENDING_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct PendingSharedContainer {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) image: String,
    pub(super) created_at_unix_ms: u64,
    pub(super) spec: ContainerSpec,
    pub(super) restart_policy: String,
    pub(super) auto_remove: bool,
    pub(super) cpus: u32,
    pub(super) memory_mib: u64,
}

fn pending_dir(root: &Path) -> PathBuf {
    root.join(".cache").join("docker_pending")
}

fn pending_path(root: &Path, id: &str) -> PathBuf {
    pending_dir(root).join(format!("{id}.json"))
}

pub(super) fn list_pending(root: &Path) -> Vec<PendingSharedContainer> {
    let dir = pending_dir(root);
    let Ok(rd) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Ok(text) = fs::read_to_string(&path) {
            if let Ok(rec) = serde_json::from_str::<PendingSharedContainer>(&text) {
                out.push(rec);
            }
        }
    }
    out
}

pub(super) fn find_pending(root: &Path, query: &str) -> Option<PendingSharedContainer> {
    list_pending(root)
        .into_iter()
        .find(|p| p.id == query || p.id.starts_with(query) || p.name == query)
}

fn save_pending(root: &Path, rec: &PendingSharedContainer) -> Result<(), String> {
    let dir = pending_dir(root);
    fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed creating pending dir '{}': {e}", dir.display()))?;
    let body = serde_json::to_string_pretty(rec)
        .map_err(|e| format!("Failed serializing pending container: {e}"))?;
    fs::write(pending_path(root, &rec.id), body)
        .map_err(|e| format!("Failed writing pending container '{}': {e}", rec.id))
}

pub(super) fn delete_pending(root: &Path, id: &str) -> Result<(), String> {
    let path = pending_path(root, id);
    if path.exists() {
        fs::remove_file(&path)
            .map_err(|e| format!("Failed removing pending container '{id}': {e}"))?;
    }
    Ok(())
}

pub(super) fn shared_image_label(c: &GuestContainerInfo) -> String {
    serde_json::to_value(c)
        .ok()
        .and_then(|v| v["image"].as_str().map(str::to_owned))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "-".to_owned())
}

pub(super) fn should_use_shared_vm(root: &Path, body: &Value) -> bool {
    let labels = &body["Labels"];
    if let Some(b) = labels["tinbox.backend"].as_str() {
        if b.eq_ignore_ascii_case("shared") {
            return true;
        }
        if b.eq_ignore_ascii_case("whpx") || b.eq_ignore_ascii_case("openvmm") {
            return false;
        }
    }
    if labels["tinbox.isolate"]
        .as_str()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    {
        return false;
    }
    if body["HostConfig"]["NetworkMode"]
        .as_str()
        .is_some_and(|m| m.eq_ignore_ascii_case("isolated"))
    {
        return false;
    }
    load_settings(root).shared_vm.enabled
}

pub(super) struct SharedCreateInput<'a> {
    pub(super) root: &'a Path,
    pub(super) img: &'a LocalImageRecord,
    pub(super) body: &'a Value,
    pub(super) name_opt: Option<String>,
    pub(super) image: String,
    pub(super) cpus: u32,
    pub(super) memory_mib: u64,
    pub(super) restart_policy: String,
    pub(super) mounts: Mounts,
}

pub(super) fn create_pending_shared(inp: SharedCreateInput<'_>) -> ApiRes {
    let SharedCreateInput {
        root,
        img,
        body: v,
        name_opt,
        image,
        cpus,
        memory_mib,
        restart_policy,
        mounts: (port_forwards, fs_mounts, block_volumes),
    } = inp;
    let id = format!(
        "{:08x}{:04x}",
        (now_ms() as u32).wrapping_add(PENDING_SEQ.fetch_add(1, Ordering::Relaxed) as u32),
        std::process::id() as u16
    );
    let name = name_opt.unwrap_or_else(|| format!("tinbox-{id}"));
    if find_pending(root, &name).is_some()
        || ContainerStore::from_engine_root(root)
            .resolve(&name)
            .is_ok()
        || (SharedVmClient::is_running() && SharedVmClient::inspect_container(&name).is_ok())
    {
        return Err(e409(format!(
            "Conflict. The container name \"/{name}\" is already in use"
        )));
    }
    let erofs_rel = rel_path_from_cache(root, Path::new(&img.erofs_path)).map_err(e500)?;
    let mut bind_mounts = Vec::with_capacity(fs_mounts.len());
    for m in fs_mounts {
        let host_guest_path = windows_path_to_guest_bind(&m.host_dir).map_err(e400)?;
        bind_mounts.push(BindMountSpec {
            host_guest_path,
            container_path: m.guest_dir,
            readonly: false,
        });
    }
    let mut volume_mounts = Vec::with_capacity(block_volumes.len());
    for b in block_volumes {
        let img_rel_path = rel_path_from_cache(root, &b.image_path).map_err(e500)?;
        volume_mounts.push(VolumeMountSpec {
            img_rel_path,
            container_path: b.guest_dir,
            readonly: false,
        });
    }
    let ports: Vec<PortSpec> = port_forwards
        .iter()
        .map(|p| PortSpec {
            host_port: p.host_port,
            container_port: p.guest_port,
            protocol: "tcp".to_owned(),
        })
        .collect();
    let opt = |val: &Value| val.as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    let mut env = img.default_env.clone();
    env.extend(str_vec(&v["Env"]));
    let ep_in = str_vec(&v["Entrypoint"]);
    let entrypoint = if !ep_in.is_empty() {
        Some(ep_in)
    } else if !img.default_entrypoint.is_empty() {
        Some(img.default_entrypoint.clone())
    } else {
        None
    };
    let cmd_in = str_vec(&v["Cmd"]);
    let cmd = if !cmd_in.is_empty() {
        Some(cmd_in)
    } else if !img.default_cmd.is_empty() {
        Some(img.default_cmd.clone())
    } else {
        None
    };
    let workdir = opt(&v["WorkingDir"])
        .or_else(|| (!img.working_dir.is_empty()).then(|| img.working_dir.clone()));
    let hc = &v["HostConfig"];
    let spec: ContainerSpec = serde_json::from_value(json!({
        "id": id, "name": name, "image": image, "erofs_rel_path": erofs_rel,
        "entrypoint": entrypoint, "cmd": cmd, "env": env, "workdir": workdir,
        "user": opt(&v["User"]), "hostname": opt(&v["Hostname"]).unwrap_or_else(|| name.clone()),
        "bind_mounts": bind_mounts, "volume_mounts": volume_mounts, "ports": ports,
        "cpus": f64::from(cpus), "memory_mib": memory_mib, "pids_limit": Value::Null,
        "cap_add": str_vec(&hc["CapAdd"]), "cap_drop": str_vec(&hc["CapDrop"]),
        "rlimits": Vec::<Value>::new(), "dns_aliases": vec![name.clone()],
        "tty": v["Tty"].as_bool().unwrap_or(false), "cols": 80u16, "rows": 24u16, "detached": true,
    }))
    .map_err(|e| e500(format!("Failed building ContainerSpec: {e}")))?;

    let rec = PendingSharedContainer {
        id: id.clone(),
        name,
        image,
        created_at_unix_ms: now_ms(),
        spec,
        restart_policy,
        auto_remove: hc["AutoRemove"].as_bool().unwrap_or(false),
        cpus,
        memory_mib,
    };
    let created_name = rec.name.clone();
    let created_image = rec.image.clone();
    save_pending(root, &rec).map_err(e500)?;
    record_container_event("create", &id, &created_name, &created_image, None);
    Ok(Resp::json(
        201,
        "Created",
        &json!({ "Id": id, "Warnings": [] }),
    ))
}
