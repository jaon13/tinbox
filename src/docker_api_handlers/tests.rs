//! Unit and live Named Pipe integration tests for Docker Engine API v1.45 handlers.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Cursor, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tar::{Archive, Builder, Header};

use crate::compose::{StackServiceState, StackState, StackStore};
use crate::docker_api::{DockerApiServer, HttpRequest};
use crate::oci::store::{ImageStore, LocalImageRecord};
use crate::shared_vm::windows_path_to_guest_bind;
use crate::win_pipe::connect_client;

use super::exec::{register_test_exec, ExecTarget};
use super::pending::{list_pending, should_use_shared_vm};
use super::{handle_request, now_ms};

fn temp_root(tag: &str) -> PathBuf {
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    std::env::temp_dir().join(format!("tinbox_api_{tag}_{}_{ns}", std::process::id()))
}

fn make_req(method: &str, raw_path: &str, body: Vec<u8>) -> HttpRequest {
    let (path, qs) = raw_path.split_once('?').unwrap_or((raw_path, ""));
    let mut query = HashMap::new();
    for pair in qs.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        query.insert(k.to_owned(), v.replace("%2F", "/").replace("%2f", "/"));
    }
    HttpRequest {
        method: method.to_owned(),
        raw_path: raw_path.to_owned(),
        path: path.to_owned(),
        query,
        headers: HashMap::new(),
        body,
    }
}

fn seed_alpine_image(root: &Path) {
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
}

fn pipe_http(pipe: &str, method: &str, path: &str, body: &[u8]) -> (String, Vec<u8>) {
    let mut c = connect_client(pipe, 2_000).unwrap();
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    c.write_all(head.as_bytes()).unwrap();
    if !body.is_empty() {
        c.write_all(body).unwrap();
    }
    let mut raw = Vec::new();
    c.read_to_end(&mut raw).unwrap();
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP header separator");
    let header_txt = String::from_utf8(raw[..split].to_vec()).unwrap();
    let payload = raw[split + 4..].to_vec();
    (header_txt, payload)
}

fn build_single_file_tar(name: &str, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut builder = Builder::new(&mut out);
        let mut header = Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, name, content).unwrap();
        builder.finish().unwrap();
    }
    out
}

#[test]
fn live_docker_api_server_serves_core_and_phase2_routes() {
    let root = temp_root("live_p2");
    let pipe = format!(
        r"\\.\pipe\tinbox_api_test_{}_{}",
        std::process::id(),
        now_ms()
    );
    fs::create_dir_all(&root).unwrap();
    let mut srv = DockerApiServer::start(root.clone(), pipe.clone()).unwrap();
    assert!(srv.is_running());

    let expected_info = format!("\"ServerVersion\":\"{}\"", env!("CARGO_PKG_VERSION"));
    let expected_srv = format!("Server: Tinbox/{}", env!("CARGO_PKG_VERSION"));
    for (p, exp) in [
        ("/_ping", "\r\n\r\nOK"),
        ("/v1.45/version", "\"ApiVersion\":\"1.45\""),
        ("/info", expected_info.as_str()),
        ("/images/json", "\r\n\r\n[]"),
        ("/containers/json?all=1", "\r\n\r\n[]"),
        ("/containers/missing/json", "HTTP/1.1 404 Not Found"),
        ("/v1.45/not-a-route", "page not found"),
        ("/v1.45/volumes", "\"Warnings\":[]"),
        ("/v1.45/networks", "\"Name\":\"bridge\""),
        ("/v1.45/events", "HTTP/1.1 200 OK"),
        ("/v1.45/exec/missing/json", "HTTP/1.1 404 Not Found"),
    ] {
        let (hdr, body) = pipe_http(&pipe, "GET", p, &[]);
        assert!(hdr.contains(&expected_srv), "{p}: {hdr}");
        let full = format!("{hdr}\r\n\r\n{}", String::from_utf8_lossy(&body));
        assert!(full.contains(exp), "{p}: {full}");
    }

    // Live POST -> GET -> DELETE volume over Named Pipe.
    let vbody = serde_json::to_vec(&json!({
        "Name": "live-vol",
        "DriverOpts": { "size_mib": 4 }
    }))
    .unwrap();
    let (hdr, body) = pipe_http(&pipe, "POST", "/v1.45/volumes/create", &vbody);
    assert!(hdr.starts_with("HTTP/1.1 201"), "{hdr}");
    let vjson: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(vjson["Name"], "live-vol");
    let (hdr, _) = pipe_http(&pipe, "DELETE", "/v1.45/volumes/live-vol", &[]);
    assert!(hdr.starts_with("HTTP/1.1 204"), "{hdr}");

    // Live POST -> GET -> DELETE network over Named Pipe.
    let nbody = serde_json::to_vec(&json!({ "Name": "live-net", "Driver": "bridge" })).unwrap();
    let (hdr, body) = pipe_http(&pipe, "POST", "/v1.45/networks/create", &nbody);
    assert!(hdr.starts_with("HTTP/1.1 201"), "{hdr}");
    let njson: Value = serde_json::from_slice(&body).unwrap();
    let nid = njson["Id"].as_str().unwrap();
    let (hdr, _) = pipe_http(&pipe, "DELETE", &format!("/v1.45/networks/{nid}"), &[]);
    assert!(hdr.starts_with("HTTP/1.1 204"), "{hdr}");

    srv.stop();
    assert!(!srv.is_running());
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn create_inspect_list_logs_delete_pending_shared_container_and_events() {
    let root = temp_root("pending_shared");
    seed_alpine_image(&root);
    let before_sec = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;

    let body = serde_json::to_vec(&json!({
        "Image": "alpine:latest",
        "Cmd": ["sleep", "10"],
        "HostConfig": { "PortBindings": { "80/tcp": [{ "HostPort": "18240" }] } }
    }))
    .unwrap();
    let create_resp = handle_request(
        &root,
        &make_req("POST", "/containers/create?name=demo-shared", body),
    );
    assert_eq!(create_resp.status, 201);
    let created: Value = serde_json::from_slice(&create_resp.body).unwrap();
    let id = created["Id"].as_str().unwrap().to_owned();

    let list_resp = handle_request(
        &root,
        &make_req("GET", "/containers/json?all=1", Vec::new()),
    );
    assert_eq!(list_resp.status, 200);
    let listed: Value = serde_json::from_slice(&list_resp.body).unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["Labels"]["tinbox.backend"], "shared");
    assert_eq!(listed[0]["State"], "created");

    assert_eq!(
        handle_request(
            &root,
            &make_req("GET", &format!("/containers/{id}/json"), Vec::new())
        )
        .status,
        200
    );
    assert_eq!(
        handle_request(
            &root,
            &make_req("GET", &format!("/containers/{id}/logs"), Vec::new())
        )
        .status,
        200
    );
    // Exec against non-running pending container returns 409.
    let exec_req = serde_json::to_vec(&json!({ "Cmd": ["echo", "hi"] })).unwrap();
    assert_eq!(
        handle_request(
            &root,
            &make_req("POST", &format!("/containers/{id}/exec"), exec_req)
        )
        .status,
        409
    );

    assert_eq!(
        handle_request(
            &root,
            &make_req("DELETE", &format!("/containers/{id}"), Vec::new())
        )
        .status,
        204
    );
    assert!(list_pending(&root).is_empty());

    let ev_resp = handle_request(
        &root,
        &make_req("GET", &format!("/events?since={before_sec}"), Vec::new()),
    );
    assert_eq!(ev_resp.status, 200);
    let ev_text = String::from_utf8(ev_resp.body).unwrap();
    let actions: Vec<String> = ev_text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|v| v["Actor"]["ID"].as_str() == Some(id.as_str()))
        .filter_map(|v| v["Action"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(actions, vec!["create", "destroy"]);

    let future = before_sec + 3600;
    let empty_ev = handle_request(
        &root,
        &make_req("GET", &format!("/events?since={future}"), Vec::new()),
    );
    assert!(empty_ev.body.is_empty());
    assert_eq!(
        handle_request(&root, &make_req("GET", "/events?since=bad", Vec::new())).status,
        400
    );

    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn exec_start_frames_multiplexed_and_tty_and_updates_inspect() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let token = "0123456789abcdef0123456789abcdef".to_owned();
    let tok_srv = token.clone();
    let srv = thread::spawn(move || {
        for expected_out in [b"hello-mux\n".as_slice(), b"hello-tty\n".as_slice()] {
            let (mut sock, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(sock.try_clone().unwrap());
            let mut got_tok = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let t = line.trim();
                if let Some(rest) = t.strip_prefix("TOKEN ") {
                    got_tok = rest.to_owned();
                }
                if t == "END" {
                    break;
                }
            }
            assert_eq!(got_tok, tok_srv);
            sock.write_all(b"OK\n").unwrap();
            let mut out_frame = vec![0x01u8];
            out_frame.extend_from_slice(&(expected_out.len() as u32).to_be_bytes());
            out_frame.extend_from_slice(expected_out);
            sock.write_all(&out_frame).unwrap();
            let mut exit_frame = vec![0x04u8];
            exit_frame.extend_from_slice(&7i32.to_be_bytes());
            sock.write_all(&exit_frame).unwrap();
        }
    });

    let mux_id = format!("exec-test-mux-{}", now_ms());
    register_test_exec(
        mux_id.clone(),
        ExecTarget::Standalone {
            container_id: "ctr-1".into(),
            exec_host_port: port,
            exec_token: token.clone(),
        },
        vec!["echo".into(), "hello-mux".into()],
        false,
    );
    let root = temp_root("exec");
    let pre: Value = serde_json::from_slice(
        &handle_request(
            &root,
            &make_req("GET", &format!("/exec/{mux_id}/json"), Vec::new()),
        )
        .body,
    )
    .unwrap();
    assert_eq!(pre["Running"], false);
    assert!(pre["ExitCode"].is_null());

    let start_mux = handle_request(
        &root,
        &make_req("POST", &format!("/exec/{mux_id}/start"), Vec::new()),
    );
    assert_eq!(start_mux.status, 200);
    assert_eq!(start_mux.body[..4], [1, 0, 0, 0]);
    let frame_len = u32::from_be_bytes([
        start_mux.body[4],
        start_mux.body[5],
        start_mux.body[6],
        start_mux.body[7],
    ]);
    assert_eq!(frame_len, 10);
    assert_eq!(&start_mux.body[8..], b"hello-mux\n");

    let post: Value = serde_json::from_slice(
        &handle_request(
            &root,
            &make_req("GET", &format!("/exec/{mux_id}/json"), Vec::new()),
        )
        .body,
    )
    .unwrap();
    assert_eq!(post["Running"], false);
    assert_eq!(post["ExitCode"], 7);
    assert_eq!(post["CanRemove"], true);

    let tty_id = format!("exec-test-tty-{}", now_ms());
    register_test_exec(
        tty_id.clone(),
        ExecTarget::Standalone {
            container_id: "ctr-1".into(),
            exec_host_port: port,
            exec_token: token,
        },
        vec!["echo".into(), "hello-tty".into()],
        true,
    );
    let start_tty = handle_request(
        &root,
        &make_req("POST", &format!("/exec/{tty_id}/start"), Vec::new()),
    );
    assert_eq!(start_tty.status, 200);
    assert_eq!(start_tty.body, b"hello-tty\n");

    srv.join().unwrap();
}

#[test]
fn volumes_crud_and_validation() {
    let root = temp_root("volumes");
    let body = serde_json::to_vec(&json!({
        "Name": "data-vol",
        "DriverOpts": { "size_mib": "4m" }
    }))
    .unwrap();
    let cr = handle_request(&root, &make_req("POST", "/volumes/create", body.clone()));
    assert_eq!(cr.status, 201);
    let vol: Value = serde_json::from_slice(&cr.body).unwrap();
    assert_eq!(vol["Name"], "data-vol");
    assert_eq!(vol["Driver"], "local");
    assert_eq!(vol["Labels"]["tinbox.size_mib"], "4");

    assert_eq!(
        handle_request(&root, &make_req("POST", "/volumes/create", body)).status,
        409
    );
    let bad = serde_json::to_vec(&json!({ "Name": "../bad" })).unwrap();
    assert_eq!(
        handle_request(&root, &make_req("POST", "/volumes/create", bad)).status,
        400
    );

    let list: Value = serde_json::from_slice(
        &handle_request(&root, &make_req("GET", "/volumes", Vec::new())).body,
    )
    .unwrap();
    assert_eq!(list["Volumes"].as_array().unwrap().len(), 1);
    assert_eq!(list["Warnings"], json!([]));

    assert_eq!(
        handle_request(&root, &make_req("GET", "/volumes/data-vol", Vec::new())).status,
        200
    );
    assert_eq!(
        handle_request(&root, &make_req("DELETE", "/volumes/data-vol", Vec::new())).status,
        204
    );
    assert_eq!(
        handle_request(&root, &make_req("GET", "/volumes/data-vol", Vec::new())).status,
        404
    );
    assert_eq!(
        handle_request(&root, &make_req("DELETE", "/volumes/data-vol", Vec::new())).status,
        404
    );

    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn networks_builtin_compose_and_custom_crud() {
    let root = temp_root("networks");
    let stacks = StackStore::from_engine_root(&root);
    stacks
        .save(&StackState {
            project: "myapp".into(),
            compose_file: "compose.yaml".into(),
            created_at_unix_ms: now_ms(),
            services: vec![StackServiceState {
                service: "web".into(),
                container_id: "c123".into(),
                container_name: "myapp-web".into(),
                image: "nginx:alpine".into(),
                backend: "shared".into(),
                ports: Vec::new(),
                expose: Vec::new(),
                depends_on: Vec::new(),
                virtual_ip: Some("10.89.0.10".into()),
                mesh_ports: Vec::new(),
            }],
        })
        .unwrap();

    let list: Value = serde_json::from_slice(
        &handle_request(&root, &make_req("GET", "/networks", Vec::new())).body,
    )
    .unwrap();
    let names: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["Name"].as_str())
        .collect();
    assert!(names.contains(&"bridge"));
    assert!(names.contains(&"tinbox"));
    assert!(names.contains(&"myapp_default"));

    // Built-in and Compose stack networks cannot be deleted.
    assert_eq!(
        handle_request(&root, &make_req("DELETE", "/networks/bridge", Vec::new())).status,
        403
    );
    assert_eq!(
        handle_request(
            &root,
            &make_req("DELETE", "/networks/myapp_default", Vec::new())
        )
        .status,
        403
    );

    let net_body = serde_json::to_vec(&json!({
        "Name": "custom-net",
        "Driver": "bridge",
        "IPAM": { "Config": [{ "Subnet": "10.91.0.0/24", "Gateway": "10.91.0.1" }] }
    }))
    .unwrap();
    let cr = handle_request(&root, &make_req("POST", "/networks/create", net_body));
    assert_eq!(cr.status, 201);
    let created: Value = serde_json::from_slice(&cr.body).unwrap();
    let nid = created["Id"].as_str().unwrap();

    let dup = serde_json::to_vec(&json!({ "Name": "custom-net" })).unwrap();
    assert_eq!(
        handle_request(&root, &make_req("POST", "/networks/create", dup)).status,
        409
    );

    let insp: Value = serde_json::from_slice(
        &handle_request(
            &root,
            &make_req("GET", &format!("/networks/{nid}"), Vec::new()),
        )
        .body,
    )
    .unwrap();
    assert_eq!(insp["Name"], "custom-net");
    assert_eq!(insp["IPAM"]["Config"][0]["Subnet"], "10.91.0.0/24");

    assert_eq!(
        handle_request(
            &root,
            &make_req("DELETE", &format!("/networks/{nid}"), Vec::new())
        )
        .status,
        204
    );
    assert_eq!(
        handle_request(
            &root,
            &make_req("DELETE", &format!("/networks/{nid}"), Vec::new())
        )
        .status,
        404
    );

    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn archive_put_and_get_roundtrip_on_bind_mount_and_rejects_traversal() {
    let root = temp_root("archive");
    seed_alpine_image(&root);
    let bind_dir = root.join("bind");
    fs::create_dir_all(&bind_dir).unwrap();
    // Ensure `windows_path_to_guest_bind` round-trips cleanly.
    let _ = windows_path_to_guest_bind(&bind_dir).unwrap();

    let body = serde_json::to_vec(&json!({
        "Image": "alpine:latest",
        "HostConfig": { "Binds": [format!("{}:/data", bind_dir.display())] }
    }))
    .unwrap();
    let cr = handle_request(
        &root,
        &make_req("POST", "/containers/create?name=arch-demo", body),
    );
    assert_eq!(cr.status, 201);
    let id = serde_json::from_slice::<Value>(&cr.body).unwrap()["Id"]
        .as_str()
        .unwrap()
        .to_owned();

    // PUT valid tar archive into /data.
    let tar_in = build_single_file_tar("hello.txt", b"archive-payload\n");
    let put_resp = handle_request(
        &root,
        &make_req(
            "PUT",
            &format!("/containers/{id}/archive?path=/data"),
            tar_in,
        ),
    );
    assert_eq!(put_resp.status, 200);
    assert_eq!(
        fs::read(bind_dir.join("hello.txt")).unwrap(),
        b"archive-payload\n"
    );

    // GET tar archive back from /data/hello.txt.
    let get_resp = handle_request(
        &root,
        &make_req(
            "GET",
            &format!("/containers/{id}/archive?path=/data/hello.txt"),
            Vec::new(),
        ),
    );
    assert_eq!(get_resp.status, 200);
    assert!(get_resp
        .headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("X-Docker-Container-Path-Stat")));
    let mut ar = Archive::new(Cursor::new(get_resp.body));
    let mut entry = ar.entries().unwrap().next().unwrap().unwrap();
    let mut content = String::new();
    entry.read_to_string(&mut content).unwrap();
    assert_eq!(content, "archive-payload\n");

    // Reject crafted zip-slip tar entry (raw header bypasses tar::Builder's own check).
    let mut bad_tar = vec![0u8; 512 * 4];
    let bad_name = b"../escape.txt";
    bad_tar[..bad_name.len()].copy_from_slice(bad_name);
    bad_tar[100..107].copy_from_slice(b"0000644");
    bad_tar[124..135].copy_from_slice(b"00000000001");
    bad_tar[136..147].copy_from_slice(b"00000000000");
    bad_tar[148..156].copy_from_slice(b"        ");
    bad_tar[156] = b'0';
    let cksum: u32 = bad_tar[..512].iter().map(|&b| u32::from(b)).sum();
    let cksum_str = format!("{cksum:06o}\0 ");
    bad_tar[148..156].copy_from_slice(cksum_str.as_bytes());
    bad_tar[512] = b'x';
    assert_eq!(
        handle_request(
            &root,
            &make_req(
                "PUT",
                &format!("/containers/{id}/archive?path=/data"),
                bad_tar
            )
        )
        .status,
        400
    );

    // Reject relative, traversal, missing path, and missing container.
    assert_eq!(
        handle_request(
            &root,
            &make_req(
                "GET",
                &format!("/containers/{id}/archive?path=rel"),
                Vec::new()
            )
        )
        .status,
        400
    );
    assert_eq!(
        handle_request(
            &root,
            &make_req(
                "GET",
                &format!("/containers/{id}/archive?path=/data/../secret"),
                Vec::new()
            )
        )
        .status,
        400
    );
    assert_eq!(
        handle_request(
            &root,
            &make_req(
                "GET",
                &format!("/containers/{id}/archive?path=/data/nope.txt"),
                Vec::new()
            )
        )
        .status,
        404
    );
    assert_eq!(
        handle_request(
            &root,
            &make_req("GET", "/containers/missing/archive?path=/data", Vec::new())
        )
        .status,
        404
    );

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
