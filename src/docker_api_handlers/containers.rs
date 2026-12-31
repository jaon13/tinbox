//! Container list, create, inspect, lifecycle, and log handlers for the Docker Engine API.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::container::{
    create_container, remove_container, start_existing_container, stop_container, ContainerStore,
    DetachedLaunchSpec,
};
use crate::docker_api::{HttpRequest, HttpResponse as Resp};
use crate::kernel::resolve_kernel_path;
use crate::oci::store::ImageStore;
use crate::restart::RestartPolicy;
use crate::shared_vm::client::SharedVmClient;
use crate::virtio::{fs::FsCacheMode, vsock::PortForwardRule as Pfr};
use crate::vmm::{openvmm_backend::resolve_openvmm_bin, runner::FsMountConfig as Fsm, VmmBackend};
use crate::volume::{BlockVolumeMount as Bvm, VolumeStore};

use super::events::record_container_event;
use super::exec::encode_multiplexed_stream;
use super::pending::{
    create_pending_shared, delete_pending, find_pending, list_pending, shared_image_label,
    should_use_shared_vm, SharedCreateInput,
};
use super::{e400, e404, e409, e500, is_up, ok_json, qbool, str_vec, ApiRes, Mounts};

pub(super) fn handle_containers_list(root: &Path, req: &HttpRequest) -> ApiRes {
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
            "Status": st, "Ports": ports, "Labels": { "tinbox.backend": c.backend }
        }));
    }
    if all {
        for p in list_pending(root) {
            let ports: Vec<Value> = p.spec.ports.iter().map(|pf| json!({
                "IP": "127.0.0.1", "PrivatePort": pf.container_port, "PublicPort": pf.host_port, "Type": pf.protocol
            })).collect();
            let cmd = p.spec.cmd.clone().unwrap_or_default().join(" ");
            out.push(json!({
                "Id": p.id, "Names": [format!("/{}", p.name)], "Image": p.image,
                "Command": cmd, "Created": (p.created_at_unix_ms / 1000) as i64,
                "State": "created", "Status": "Created", "Ports": ports,
                "Labels": { "tinbox.backend": "shared" }
            }));
        }
    }
    if SharedVmClient::is_running() {
        for c in SharedVmClient::list_containers().unwrap_or_default() {
            if !all && c.status != "running" {
                continue;
            }
            let (state, st) = if c.status == "running" {
                ("running", "Up".into())
            } else {
                ("exited", format!("Exited ({})", c.exit_code.unwrap_or(0)))
            };
            let ports: Vec<Value> = c.ports.iter().map(|p| json!({
                "IP": "127.0.0.1", "PrivatePort": p.container_port, "PublicPort": p.host_port, "Type": p.protocol
            })).collect();
            out.push(json!({
                "Id": c.id, "Names": [format!("/{}", c.name)], "Image": shared_image_label(&c),
                "Command": "-", "Created": (c.started_at_ms / 1000) as i64, "State": state,
                "Status": st, "Ports": ports, "Labels": { "tinbox.backend": "shared", "tinbox.ip": c.ip }
            }));
        }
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
        fs_m.push(Fsm {
            host_dir: PathBuf::from(host),
            guest_dir,
            tag: "hostshare".to_owned(),
            cache_mode: FsCacheMode::Auto,
        });
    }
    Ok((ports, fs_m, blk))
}

pub(super) fn handle_container_create(root: &Path, req: &HttpRequest) -> ApiRes {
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
    let mounts = parse_mounts(root, hc).map_err(e400)?;
    let name_opt = req.query.get("name").filter(|s| !s.is_empty()).cloned();
    if should_use_shared_vm(root, &v) {
        return create_pending_shared(SharedCreateInput {
            root,
            img: &img,
            body: &v,
            name_opt,
            image,
            cpus,
            memory_mib,
            restart_policy,
            mounts,
        });
    }
    let (port_forwards, fs_mounts, block_volumes) = mounts;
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
        name: name_opt,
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
            record_container_event("create", &m.id, &m.name, &m.image, None);
            Ok(Resp::json(
                201,
                "Created",
                &json!({ "Id": m.id, "Warnings": [] }),
            ))
        }
        Err(e) if e.contains("already in use") => Err(e409(e)),
        Err(e) => Err(e400(e)),
    }
}

pub(super) fn handle_container_inspect(root: &Path, id: &str) -> ApiRes {
    let store = ContainerStore::from_engine_root(root);
    if let Ok(m) = store.resolve(id) {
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
        return Ok(ok_json(&json!({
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
        })));
    }
    if let Some(p) = find_pending(root, id) {
        let cmd = p.spec.cmd.unwrap_or_default();
        return Ok(ok_json(&json!({
            "Id": p.id, "Name": format!("/{}", p.name), "Created": p.created_at_unix_ms,
            "Path": cmd.first().map_or("", String::as_str), "Args": cmd.get(1..).unwrap_or(&[]),
            "Image": p.image,
            "State": { "Status": "created", "Running": false, "Paused": false,
                "Restarting": false, "ExitCode": 0, "Pid": 0, "Error": "" },
            "Config": { "Image": p.image, "Env": p.spec.env, "Cmd": cmd,
                "WorkingDir": p.spec.workdir.unwrap_or_default(), "User": p.spec.user.unwrap_or_default() },
            "HostConfig": { "RestartPolicy": { "Name": p.restart_policy, "MaximumRetryCount": 0 },
                "AutoRemove": p.auto_remove, "Memory": p.memory_mib.saturating_mul(1024 * 1024),
                "NanoCpus": u64::from(p.cpus).saturating_mul(1_000_000_000) }
        })));
    }
    if SharedVmClient::is_running() {
        if let Ok(c) = SharedVmClient::inspect_container(id) {
            let st = if c.status == "running" {
                "running"
            } else {
                "exited"
            };
            let img = shared_image_label(&c);
            return Ok(ok_json(&json!({
                "Id": c.id, "Name": format!("/{}", c.name), "Created": c.started_at_ms,
                "Path": "-", "Args": [], "Image": img,
                "State": { "Status": st, "Running": c.status == "running", "Paused": false,
                    "Restarting": false, "ExitCode": c.exit_code.unwrap_or(0), "Pid": c.pid.unwrap_or(0),
                    "Error": "" },
                "Config": { "Image": img, "Env": [], "Cmd": [], "WorkingDir": "", "User": "" },
                "HostConfig": { "RestartPolicy": { "Name": "no", "MaximumRetryCount": 0 },
                    "AutoRemove": false, "Memory": 0, "NanoCpus": 0 },
                "NetworkSettings": { "IPAddress": c.ip }
            })));
        }
    }
    Err(e404(format!("No such container: {id}")))
}

pub(super) fn handle_lifecycle(root: &Path, id: &str, op: &str, req: &HttpRequest) -> ApiRes {
    let store = ContainerStore::from_engine_root(root);
    let t = req.query.get("t").and_then(|v| v.parse().ok()).unwrap_or(5);
    let force = qbool(&req.query, "force");
    if let Ok(m) = store.resolve(id) {
        let res = match (op, is_up(&m)) {
            ("start", true) | ("stop", false) => return Ok(Resp::not_modified()),
            ("start", false) => start_existing_container(&store, &m.id, false).map(|_| {
                record_container_event("start", &m.id, &m.name, &m.image, None);
            }),
            ("stop", true) => stop_container(&store, &m.id, t).map(|_| {
                record_container_event("stop", &m.id, &m.name, &m.image, None);
                record_container_event("die", &m.id, &m.name, &m.image, m.exit_code.or(Some(0)));
            }),
            ("restart", up) => {
                if up {
                    stop_container(&store, &m.id, t).map_err(e500)?;
                    record_container_event("stop", &m.id, &m.name, &m.image, None);
                    record_container_event("die", &m.id, &m.name, &m.image, Some(0));
                }
                start_existing_container(&store, &m.id, false).map(|_| {
                    record_container_event("start", &m.id, &m.name, &m.image, None);
                })
            }
            ("delete", _) => remove_container(&store, &m.id, force).map(|_| {
                record_container_event("destroy", &m.id, &m.name, &m.image, None);
            }),
            _ => return Err(e404("page not found")),
        };
        return match res {
            Ok(()) => Ok(Resp::no_content()),
            Err(e) if op == "delete" && e.contains("is running") => Err(e409(e)),
            Err(e) => Err(e500(e)),
        };
    }
    if let Some(p) = find_pending(root, id) {
        return match op {
            "start" | "restart" => {
                SharedVmClient::ensure_running(root).map_err(e500)?;
                SharedVmClient::run_container(p.spec).map_err(e500)?;
                delete_pending(root, &p.id).map_err(e500)?;
                record_container_event("start", &p.id, &p.name, &p.image, None);
                Ok(Resp::no_content())
            }
            "stop" => Ok(Resp::not_modified()),
            "delete" => {
                delete_pending(root, &p.id).map_err(e500)?;
                record_container_event("destroy", &p.id, &p.name, &p.image, None);
                Ok(Resp::no_content())
            }
            _ => Err(e404("page not found")),
        };
    }
    if SharedVmClient::is_running() {
        if let Ok(c) = SharedVmClient::inspect_container(id) {
            let img = shared_image_label(&c);
            return match (op, c.status == "running") {
                ("start", true) | ("stop", false) => Ok(Resp::not_modified()),
                ("start" | "restart", _) => Err(e400(
                    "Restarting a stopped shared VM container is not supported; recreate it".into(),
                )),
                ("stop", true) => {
                    SharedVmClient::stop_container(&c.id, t.min(u64::from(u32::MAX)) as u32)
                        .map(|updated| {
                            record_container_event("stop", &c.id, &c.name, &img, None);
                            record_container_event(
                                "die",
                                &c.id,
                                &c.name,
                                &img,
                                updated.exit_code.or(Some(0)),
                            );
                            Resp::no_content()
                        })
                        .map_err(e500)
                }
                ("delete", _) => match SharedVmClient::remove_container(&c.id, force) {
                    Ok(()) => {
                        record_container_event("destroy", &c.id, &c.name, &img, None);
                        Ok(Resp::no_content())
                    }
                    Err(e) if e.contains("running") => Err(e409(e)),
                    Err(e) => Err(e500(e)),
                },
                _ => Err(e404("page not found")),
            };
        }
    }
    Err(e404(format!("No such container: {id}")))
}

fn frame_docker_logs(mut payload: Vec<u8>, tail: Option<usize>) -> Resp {
    if let Some(n) = tail {
        let txt = String::from_utf8_lossy(&payload);
        let lines: Vec<&str> = txt.lines().collect();
        payload = lines[lines.len().saturating_sub(n)..]
            .join("\n")
            .into_bytes();
        if !payload.is_empty() {
            payload.push(b'\n');
        }
    }
    let framed = encode_multiplexed_stream(1, &payload);
    Resp::text(200, "OK", "application/vnd.docker.raw-stream", framed)
}

pub(super) fn handle_container_logs(root: &Path, id: &str, req: &HttpRequest) -> ApiRes {
    let tail = req.query.get("tail").and_then(|v| v.parse::<usize>().ok());
    let store = ContainerStore::from_engine_root(root);
    if let Ok(m) = store.resolve(id) {
        let payload = fs::read(store.log_path(&m.id)).unwrap_or_default();
        return Ok(frame_docker_logs(payload, tail));
    }
    if find_pending(root, id).is_some() {
        return Ok(frame_docker_logs(Vec::new(), tail));
    }
    if SharedVmClient::is_running() {
        if let Ok(c) = SharedVmClient::inspect_container(id) {
            let (_, data) = SharedVmClient::get_logs(&c.id, tail.unwrap_or(0)).map_err(e500)?;
            return Ok(frame_docker_logs(data.into_bytes(), None));
        }
    }
    Err(e404(format!("No such container: {id}")))
}
