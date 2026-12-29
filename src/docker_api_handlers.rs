//! Docker Engine API v1.45 route handlers backed by `tinbox` stores.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::container::{
    create_container, is_pid_alive, remove_container, start_existing_container, stop_container,
    ContainerMeta, ContainerStore, DetachedLaunchSpec,
};
use crate::docker_api::{strip_api_version_prefix, HttpRequest, HttpResponse as Resp};
use crate::kernel::resolve_kernel_path;
use crate::oci::{
    erofs_writer::{encode_cmd_txt, ErofsBuilder},
    pull::pull_oci_image,
    store::{ImageStore, LocalImageRecord},
};
use crate::restart::RestartPolicy;
use crate::virtio::{fs::FsCacheMode, vsock::PortForwardRule as Pfr};
use crate::vmm::{openvmm_backend::resolve_openvmm_bin, runner::FsMountConfig as Fsm, VmmBackend};
use crate::volume::{BlockVolumeMount as Bvm, VolumeStore};

type ApiRes = Result<Resp, Resp>;
type Mounts = (Vec<Pfr>, Vec<Fsm>, Vec<Bvm>);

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
            "Arch": "amd64", "Platform": { "Name": "Tinbox MicroVM Engine" },
            "Components": [{ "Name": "Engine", "Version": "0.3.0" }]
        }))),
        ("GET", ["info"]) => {
            let cs = ContainerStore::from_engine_root(root);
            let is = ImageStore::new(root.join(".cache"));
            let ctrs = cs.list_reconciled().unwrap_or_default();
            let imgs = is.list_images().unwrap_or_default();
            let run = ctrs.iter().filter(|c| c.status == "running").count();
            Ok(ok_json(&json!({
                "ID": "tinbox", "Name": "tinbox", "OperatingSystem": "Tinbox (WHPX/OpenVMM)",
                "OSType": "linux", "Architecture": "x86_64", "Containers": ctrs.len(),
                "ContainersRunning": run, "ContainersStopped": ctrs.len().saturating_sub(run),
                "ContainersPaused": 0, "Images": imgs.len(), "ServerVersion": "0.3.0"
            })))
        }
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

fn ok_json<T: serde::Serialize>(v: &T) -> Resp {
    Resp::json(200, "OK", v)
}
fn e404(e: impl Into<String>) -> Resp {
    Resp::docker_error(404, "Not Found", e)
}
fn e500(e: String) -> Resp {
    Resp::docker_error(500, "Internal Server Error", e)
}
fn e400(e: String) -> Resp {
    Resp::docker_error(400, "Bad Request", e)
}
fn is_up(m: &ContainerMeta) -> bool {
    m.status == "running" && m.pid.is_some_and(is_pid_alive)
}
fn qbool(q: &HashMap<String, String>, k: &str) -> bool {
    q.get(k)
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}
fn resolve_ctr(root: &Path, id: &str) -> Result<(ContainerStore, ContainerMeta), Resp> {
    let s = ContainerStore::from_engine_root(root);
    let m = s.resolve(id).map_err(e404)?;
    Ok((s, m))
}
fn str_vec(val: &Value) -> Vec<String> {
    let Some(arr) = val.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect()
}

fn handle_containers_list(root: &Path, req: &HttpRequest) -> ApiRes {
    let all = qbool(&req.query, "all");
    let mut out = Vec::new();
    let cs = ContainerStore::from_engine_root(root);
    for c in cs.list_reconciled().map_err(e500)? {
        if !all && c.status != "running" {
            continue;
        }
        let (state, st) = match c.status.as_str() {
            "running" => ("running", "Up".into()),
            "created" => ("created", "Created".into()),
            _ => ("exited", format!("Exited ({})", c.exit_code.unwrap_or(0))),
        };
        let ports: Vec<Value> = c.port_forwards.iter().map(|p| json!({
            "IP": "127.0.0.1", "PrivatePort": p.guest_port, "PublicPort": p.host_port, "Type": "tcp"
        })).collect();
        out.push(json!({
            "Id": c.id, "Names": [format!("/{}", c.name)], "Image": c.image,
            "Command": if c.cmd.is_empty() { "/sbin/whpx-ctr-init".into() } else { c.cmd.join(" ") },
            "Created": (c.created_at_unix_ms / 1000) as i64, "State": state,
            "Status": st, "Ports": ports, "Labels": {}
        }));
    }
    Ok(ok_json(&out))
}

fn parse_mounts(root: &Path, hc: &Value) -> Result<Mounts, String> {
    let (mut ports, mut fs_m, mut blk) = (Vec::new(), Vec::new(), Vec::new());
    for (spec, hosts) in hc["PortBindings"].as_object().into_iter().flatten() {
        let gp_s = spec.split('/').next().unwrap_or("");
        let guest_port: u16 = gp_s.parse().map_err(|_| format!("Bad port '{spec}'"))?;
        for h in hosts.as_array().into_iter().flatten() {
            let s = h["HostPort"].as_str().unwrap_or("");
            if !s.is_empty() {
                let host_port: u16 = s.parse().map_err(|_| format!("Bad host port '{s}'"))?;
                if host_port > 0 && guest_port > 0 {
                    ports.push(Pfr {
                        host_port,
                        guest_port,
                    });
                }
            }
        }
    }
    let vs = VolumeStore::from_engine_root(root);
    for raw in str_vec(&hc["Binds"]) {
        let trim = raw.trim_end_matches(":ro").trim_end_matches(":rw");
        let Some((host, g)) = trim.rsplit_once(':') else {
            return Err(format!("Bad bind '{raw}'"));
        };
        let guest_dir = g.to_owned();
        if VolumeStore::is_named_volume_token(host) {
            if let Some(r) = vs.find(host)? {
                let image_path = PathBuf::from(r.path);
                blk.push(Bvm {
                    volume_name: r.name,
                    image_path,
                    guest_dir,
                });
                continue;
            }
        }
        let (host_dir, tag) = (PathBuf::from(host), "hostshare".to_owned());
        let cache_mode = FsCacheMode::Auto;
        fs_m.push(Fsm {
            host_dir,
            guest_dir,
            tag,
            cache_mode,
        });
    }
    Ok((ports, fs_m, blk))
}

fn handle_container_create(root: &Path, req: &HttpRequest) -> ApiRes {
    let v: Value = serde_json::from_slice(&req.body).map_err(|e| e400(format!("Bad JSON: {e}")))?;
    let image = v["Image"].as_str().unwrap_or("").trim().to_owned();
    if image.is_empty() {
        return Err(e400("Image is required".into()));
    }
    let is = ImageStore::new(root.join(".cache"));
    let Some(img) = is.find_image(&image).map_err(e500)? else {
        return Err(e404(format!("No such image: {image}")));
    };
    let hc = &v["HostConfig"];
    let memory_mib = match hc["Memory"].as_u64() {
        Some(m) if m > 0 => (m >> 20).clamp(64, 65_536),
        _ => 256,
    };
    let cpus = match hc["NanoCpus"].as_u64() {
        Some(c) if c > 0 => ((c / 1_000_000_000) as u32).clamp(1, 64),
        _ => 1,
    };
    let rp = &hc["RestartPolicy"];
    let rp_n = rp["Name"].as_str().unwrap_or("no");
    let rp_raw = match (
        rp_n.eq_ignore_ascii_case("on-failure"),
        rp["MaximumRetryCount"].as_u64(),
    ) {
        (true, Some(m)) if m > 0 => format!("on-failure:{m}"),
        _ => rp_n.to_owned(),
    };
    let restart_policy = RestartPolicy::parse(&rp_raw).map_err(e400)?.as_str();
    let (port_forwards, fs_mounts, block_volumes) = parse_mounts(root, hc).map_err(e400)?;
    let ov_bin = resolve_openvmm_bin(root, None).ok();
    let use_ov = cpus > 1 || memory_mib != 256 || ov_bin.is_some();
    let backend = if use_ov {
        VmmBackend::OpenVmm
    } else {
        VmmBackend::Whpx
    };
    let kernel_path = resolve_kernel_path(root, backend, None).map_err(e500)?.path;
    let mut cmd = str_vec(&v["Entrypoint"]);
    cmd.extend(str_vec(&v["Cmd"]));
    let opt = |val: &Value| val.as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    let spec = DetachedLaunchSpec {
        name: req.query.get("name").filter(|s| !s.is_empty()).cloned(),
        image,
        backend,
        cpus,
        memory_mib,
        port_forwards,
        mesh_port_forwards: Vec::new(),
        mesh_hosts: Vec::new(),
        mesh_tcp_routes: Vec::new(),
        fs_mounts,
        block_volumes,
        env: str_vec(&v["Env"]),
        workdir: opt(&v["WorkingDir"]),
        user: opt(&v["User"]),
        auto_remove: hc["AutoRemove"].as_bool().unwrap_or(false),
        restart_policy,
        enable_net: true,
        cmd,
        kernel_path,
        erofs_path: PathBuf::from(&img.erofs_path),
        openvmm_bin: if use_ov { ov_bin } else { None },
        timeout_ms: 0,
    };
    match create_container(&ContainerStore::from_engine_root(root), spec) {
        Ok(m) => {
            let b = json!({ "Id": m.id, "Warnings": [] });
            Ok(Resp::json(201, "Created", &b))
        }
        Err(e) if e.contains("already in use") => Err(Resp::docker_error(409, "Conflict", e)),
        Err(e) => Err(e400(e)),
    }
}

fn handle_container_inspect(root: &Path, id: &str) -> ApiRes {
    let (_, m) = resolve_ctr(root, id)?;
    let (rp_name, rp_max) = match RestartPolicy::parse(&m.restart_policy) {
        Ok(RestartPolicy::OnFailure(Some(n))) => ("on-failure".into(), n),
        Ok(other) => (other.as_str(), 0),
        Err(_) => ("no".into(), 0),
    };
    let path = m.cmd.first().map_or("/sbin/whpx-ctr-init", String::as_str);
    let st = if matches!(m.status.as_str(), "running" | "created") {
        m.status.as_str()
    } else {
        "exited"
    };
    Ok(ok_json(&json!({
        "Id": m.id, "Name": format!("/{}", m.name), "Created": m.created_at_unix_ms,
        "Path": path, "Args": m.cmd.get(1..).unwrap_or(&[]), "Image": m.image,
        "State": { "Status": st, "Running": is_up(&m), "Paused": false,
            "Restarting": false, "ExitCode": m.exit_code.unwrap_or(0), "Pid": m.pid.unwrap_or(0),
            "Error": m.error.unwrap_or_default() },
        "Config": { "Image": m.image, "Env": m.env, "Cmd": m.cmd,
            "WorkingDir": m.workdir.unwrap_or_default(), "User": m.user.unwrap_or_default() },
        "HostConfig": { "RestartPolicy": { "Name": rp_name, "MaximumRetryCount": rp_max },
            "AutoRemove": m.auto_remove, "Memory": m.memory_mib.saturating_mul(1024 * 1024),
            "NanoCpus": u64::from(m.cpus).saturating_mul(1_000_000_000) }
    })))
}

fn handle_lifecycle(root: &Path, id: &str, op: &str, req: &HttpRequest) -> ApiRes {
    let (store, m) = resolve_ctr(root, id)?;
    let t = req.query.get("t").and_then(|v| v.parse().ok()).unwrap_or(5);
    let res = match (op, is_up(&m)) {
        ("start", true) | ("stop", false) => return Ok(Resp::not_modified()),
        ("start", false) => start_existing_container(&store, &m.id, false).map(|_| ()),
        ("stop", true) => stop_container(&store, &m.id, t).map(|_| ()),
        ("restart", up) => {
            if up {
                stop_container(&store, &m.id, t).map_err(e500)?;
            }
            start_existing_container(&store, &m.id, false).map(|_| ())
        }
        ("delete", _) => remove_container(&store, &m.id, qbool(&req.query, "force")).map(|_| ()),
        _ => return Err(e404("page not found")),
    };
    match res {
        Ok(()) => Ok(Resp::no_content()),
        Err(e) if op == "delete" && e.contains("is running") => {
            Err(Resp::docker_error(409, "Conflict", e))
        }
        Err(e) => Err(e500(e)),
    }
}

fn handle_container_logs(root: &Path, id: &str, req: &HttpRequest) -> ApiRes {
    let (store, m) = resolve_ctr(root, id)?;
    let mut payload = fs::read(store.log_path(&m.id)).unwrap_or_default();
    if let Some(n) = req.query.get("tail").and_then(|v| v.parse::<usize>().ok()) {
        let txt = String::from_utf8_lossy(&payload);
        let lines: Vec<&str> = txt.lines().collect();
        payload = lines[lines.len().saturating_sub(n)..]
            .join("\n")
            .into_bytes();
        if !payload.is_empty() {
            payload.push(b'\n');
        }
    }
    let mut framed = Vec::with_capacity(payload.len() + 64);
    for c in payload.chunks(8192) {
        let b = (c.len() as u32).to_be_bytes();
        framed.extend_from_slice(&[1, 0, 0, 0, b[0], b[1], b[2], b[3]]);
        framed.extend_from_slice(c);
    }
    let ct = "application/vnd.docker.raw-stream";
    Ok(Resp::text(200, "OK", ct, framed))
}

fn pull_and_save(root: &Path, image_ref: &str) -> Result<String, String> {
    let istore = ImageStore::new(root.join(".cache"));
    let p = pull_oci_image(image_ref, &istore)?;
    let init = fs::read(root.join("artifacts").join("whpx-ctr-init")).ok();
    let init_sha256 = init.as_ref().map(|b| format!("{:x}", Sha256::digest(b)));
    let mut b = ErofsBuilder::new();
    b.apply_tar_gz_files_parallel(&p.layer_paths)?;
    b.ensure_standard_dirs();
    if let Some(bytes) = init {
        b.inject_file("/sbin/whpx-ctr-init", 0o755, bytes)?;
    }
    let rc = &p.runtime_config;
    let ep = rc.entrypoint.clone().unwrap_or_default();
    let cmd = rc.cmd.clone().unwrap_or_default();
    let env = rc.env.clone().unwrap_or_default();
    let raw_wd = rc.working_dir.as_deref().unwrap_or("");
    let wd = if raw_wd.is_empty() { "/" } else { raw_wd };
    b.inject_file("/etc/whpx-ctr/config.json", 0o644, p.config_raw_json)?;
    b.inject_file("/etc/whpx-ctr/cmd.txt", 0o644, encode_cmd_txt(&ep, &cmd))?;
    let erofs = istore.erofs_path_for_ref(&p.image_ref.original);
    let (sum, erofs_sha256) = b.write_erofs_file_with_sha256(&erofs)?;
    let ndjson = format!(
        "{}\n{}\n{}\n",
        json!({"status": format!("Pulling from {}", p.image_ref.repository)}),
        json!({"status": format!("Digest: {}", p.manifest_digest)}),
        json!({"status": format!("Status: Downloaded newer image for {}", p.image_ref.original)}),
    );
    istore.save_image(LocalImageRecord {
        reference: p.image_ref.original,
        resolved_registry: p.image_ref.registry,
        resolved_repository: p.image_ref.repository,
        tag_or_digest: p.image_ref.reference,
        manifest_digest: p.manifest_digest,
        config_digest: p.config_digest,
        layer_digests: p.layer_digests,
        erofs_path: erofs.to_string_lossy().into_owned(),
        erofs_size_bytes: sum.image_size_bytes,
        erofs_sha256,
        inode_count: sum.inode_count,
        block_count: sum.total_blocks,
        init_injected: init_sha256.is_some(),
        init_sha256,
        default_entrypoint: ep,
        default_cmd: cmd,
        default_env: env,
        working_dir: wd.into(),
    })?;
    Ok(ndjson)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{docker_api::DockerApiServer, win_pipe::connect_client};
    use std::io::{Read, Write};
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn live_docker_api_server_serves_core_routes() {
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let tag = format!("{}_{ns}", std::process::id());
        let root = std::env::temp_dir().join(format!("tinbox_api_root_{tag}"));
        let pipe = format!(r"\\.\pipe\tinbox_api_test_{tag}");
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
}
