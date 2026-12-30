//! Docker Engine API v1.45 route handlers backed by Shared VM and standalone `tinbox` stores.

mod containers;
mod pending;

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

use containers::{
    handle_container_create, handle_container_inspect, handle_container_logs,
    handle_containers_list, handle_lifecycle,
};
use pending::list_pending;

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
            "Version": "0.3.0", "ApiVersion": "1.45", "MinAPIVersion": "1.41", "Os": "linux",
            "Arch": crate::oci::pull::default_oci_arch(), "Platform": { "Name": "Tinbox MicroVM Engine" },
            "Components": [{ "Name": "Engine", "Version": "0.3.0" }]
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
        "ContainersPaused": 0, "Images": imgs.len(), "ServerVersion": "0.3.0"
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
mod tests {
    use super::pending::should_use_shared_vm;
    use super::*;
    use crate::oci::store::LocalImageRecord;
    use crate::{docker_api::DockerApiServer, win_pipe::connect_client};
    use std::fs;
    use std::io::{Read, Write};
    use std::path::PathBuf;

    fn temp_root(tag: &str) -> PathBuf {
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        std::env::temp_dir().join(format!("tinbox_api_{tag}_{}_{ns}", std::process::id()))
    }

    #[test]
    fn live_docker_api_server_serves_core_routes() {
        let root = temp_root("core");
        let pipe = format!(
            r"\\.\pipe\tinbox_api_test_{}_{}",
            std::process::id(),
            now_ms()
        );
        fs::create_dir_all(&root).unwrap();
        let mut srv = DockerApiServer::start(root.clone(), pipe.clone()).unwrap();
        assert!(srv.is_running());
        for (p, exp) in [
            ("/_ping", "\r\n\r\nOK"),
            ("/v1.45/version", "\"ApiVersion\":\"1.45\""),
            ("/info", "\"ServerVersion\":\"0.3.0\""),
            ("/images/json", "\r\n\r\n[]"),
            ("/containers/json?all=1", "\r\n\r\n[]"),
            ("/containers/missing/json", "HTTP/1.1 404 Not Found"),
            ("/v1.45/not-a-route", "page not found"),
        ] {
            let (mut c, mut buf) = (connect_client(&pipe, 2_000).unwrap(), Vec::new());
            c.write_all(format!("GET {p} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes())
                .unwrap();
            c.read_to_end(&mut buf).unwrap();
            assert!(String::from_utf8(buf).unwrap().contains(exp), "{p}");
        }
        srv.stop();
        assert!(!srv.is_running());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn create_inspect_list_logs_delete_pending_shared_container() {
        let root = temp_root("pending_shared");
        let cache = root.join(".cache");
        let img_path = cache.join("images").join("alpine.erofs");
        fs::create_dir_all(img_path.parent().unwrap()).unwrap();
        fs::write(&img_path, b"stub").unwrap();
        let istore = ImageStore::new(cache);
        istore
            .save_image(LocalImageRecord {
                reference: "alpine:latest".into(),
                resolved_registry: "registry-1.docker.io".into(),
                resolved_repository: "library/alpine".into(),
                tag_or_digest: "latest".into(),
                manifest_digest: "sha256:aa".into(),
                config_digest: "sha256:bb".into(),
                layer_digests: Vec::new(),
                erofs_path: img_path.to_string_lossy().into_owned(),
                erofs_size_bytes: 4,
                erofs_sha256: "00".into(),
                inode_count: 1,
                block_count: 1,
                init_injected: false,
                init_sha256: None,
                default_entrypoint: Vec::new(),
                default_cmd: vec!["/bin/sh".into()],
                default_env: vec!["PATH=/bin".into()],
                working_dir: "/".into(),
            })
            .unwrap();

        let mut q = HashMap::new();
        q.insert("name".into(), "demo-shared".into());
        let create_req = HttpRequest {
            method: "POST".into(),
            raw_path: "/containers/create?name=demo-shared".into(),
            path: "/containers/create".into(),
            query: q,
            headers: HashMap::new(),
            body: serde_json::to_vec(&json!({
                "Image": "alpine:latest",
                "Cmd": ["sleep", "10"],
                "HostConfig": { "PortBindings": { "80/tcp": [{ "HostPort": "18240" }] } }
            }))
            .unwrap(),
        };
        let create_resp = handle_request(&root, &create_req);
        assert_eq!(create_resp.status, 201);
        let created: Value = serde_json::from_slice(&create_resp.body).unwrap();
        let id = created["Id"].as_str().unwrap().to_owned();

        let list_req = HttpRequest {
            method: "GET".into(),
            raw_path: "/containers/json?all=1".into(),
            path: "/containers/json".into(),
            query: HashMap::from([("all".into(), "1".into())]),
            headers: HashMap::new(),
            body: Vec::new(),
        };
        let list_resp = handle_request(&root, &list_req);
        assert_eq!(list_resp.status, 200);
        let listed: Value = serde_json::from_slice(&list_resp.body).unwrap();
        assert_eq!(listed.as_array().unwrap().len(), 1);
        assert_eq!(listed[0]["Labels"]["tinbox.backend"], "shared");
        assert_eq!(listed[0]["State"], "created");

        let inspect_req = HttpRequest {
            method: "GET".into(),
            raw_path: format!("/containers/{id}/json"),
            path: format!("/containers/{id}/json"),
            query: HashMap::new(),
            headers: HashMap::new(),
            body: Vec::new(),
        };
        let inspect_resp = handle_request(&root, &inspect_req);
        assert_eq!(inspect_resp.status, 200);

        let logs_req = HttpRequest {
            method: "GET".into(),
            raw_path: format!("/containers/{id}/logs"),
            path: format!("/containers/{id}/logs"),
            query: HashMap::new(),
            headers: HashMap::new(),
            body: Vec::new(),
        };
        assert_eq!(handle_request(&root, &logs_req).status, 200);

        let del_req = HttpRequest {
            method: "DELETE".into(),
            raw_path: format!("/containers/{id}"),
            path: format!("/containers/{id}"),
            query: HashMap::new(),
            headers: HashMap::new(),
            body: Vec::new(),
        };
        assert_eq!(handle_request(&root, &del_req).status, 204);
        assert!(list_pending(&root).is_empty());

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn shared_vm_routing_respects_explicit_labels() {
        let root = temp_root("routing");
        assert!(should_use_shared_vm(&root, &json!({ "Image": "alpine" })));
        assert!(!should_use_shared_vm(
            &root,
            &json!({ "Labels": { "tinbox.isolate": "true" } })
        ));
        assert!(!should_use_shared_vm(
            &root,
            &json!({ "Labels": { "tinbox.backend": "whpx" } })
        ));
        assert!(!should_use_shared_vm(
            &root,
            &json!({ "HostConfig": { "NetworkMode": "isolated" } })
        ));
        assert!(should_use_shared_vm(
            &root,
            &json!({ "Labels": { "tinbox.backend": "shared" } })
        ));
    }
}
