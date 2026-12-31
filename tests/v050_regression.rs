//! End-to-end integration and regression suite for `tinbox v0.5.0`.

use std::fs;
use std::io::{Cursor, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use tinbox::build::{parse_dockerfile, DockerfileInstruction};
use tinbox::compose::{parse_compose_yaml, DependsOnCondition, HealthcheckTest};
use tinbox::docker_api::DockerApiServer;
use tinbox::mcp::serve_stdio;
use tinbox::oci::auth::{lookup_credential, save_login};
use tinbox::oci::store::{disk_usage_summary, ImageStore, LocalImageRecord};
use tinbox::proxy::{
    merge_hosts_content, ProxyServer, RouteEntry, RouteTable, DEFAULT_HOSTS_SUFFIX,
};
use tinbox::win_pipe::connect_client;

static AUTH_ENV_LOCK: Mutex<()> = Mutex::new(());

fn temp_dir(tag: &str) -> PathBuf {
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("tinbox_v050_{tag}_{}_{ns}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn pipe_http(pipe: &str, method: &str, path: &str, body: Option<&str>) -> String {
    let mut client = connect_client(pipe, 3_000).unwrap();
    let payload = body.unwrap_or("");
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
    client.write_all(req.as_bytes()).unwrap();
    let mut buf = Vec::new();
    client.read_to_end(&mut buf).unwrap();
    String::from_utf8(buf).unwrap()
}

fn make_image_record(erofs_path: &Path) -> LocalImageRecord {
    LocalImageRecord {
        reference: "alpine:latest".into(),
        resolved_registry: "registry-1.docker.io".into(),
        resolved_repository: "library/alpine".into(),
        tag_or_digest: "latest".into(),
        manifest_digest: "sha256:0000000000000000000000000000000000000000000000000000000000000001"
            .into(),
        config_digest: "sha256:0000000000000000000000000000000000000000000000000000000000000002"
            .into(),
        layer_digests: Vec::new(),
        erofs_path: erofs_path.to_string_lossy().into_owned(),
        erofs_size_bytes: 16,
        erofs_sha256: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into(),
        inode_count: 1,
        block_count: 1,
        init_injected: false,
        init_sha256: None,
        default_entrypoint: Vec::new(),
        default_cmd: vec!["/bin/sh".into()],
        default_env: vec!["PATH=/bin".into()],
        working_dir: "/".into(),
    }
}

#[test]
fn version_parity_and_docker_api_v145_named_pipe_routes() {
    assert_eq!(env!("CARGO_PKG_VERSION"), "0.5.0");

    let root = temp_dir("api");
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let pipe = format!(r"\\.\pipe\tinbox_v050_api_{}_{ns}", std::process::id());
    let mut srv = DockerApiServer::start(root.clone(), pipe.clone()).unwrap();
    assert!(srv.is_running());

    let ping = pipe_http(&pipe, "GET", "/_ping", None);
    assert!(ping.contains("HTTP/1.1 200 OK"), "{ping}");
    assert!(ping.contains("Server: Tinbox/0.5.0"), "{ping}");

    let ver = pipe_http(&pipe, "GET", "/v1.45/version", None);
    assert!(ver.contains("\"Version\":\"0.5.0\""), "{ver}");
    assert!(ver.contains("\"ApiVersion\":\"1.45\""), "{ver}");

    let info = pipe_http(&pipe, "GET", "/info", None);
    assert!(info.contains("\"ServerVersion\":\"0.5.0\""), "{info}");

    // Volumes CRUD
    let vol_create = pipe_http(
        &pipe,
        "POST",
        "/volumes/create",
        Some(r#"{"Name":"v050-vol","DriverOpts":{"size_mib":"16"}}"#),
    );
    assert!(vol_create.contains("HTTP/1.1 201 Created"), "{vol_create}");
    let vol_list = pipe_http(&pipe, "GET", "/volumes", None);
    assert!(vol_list.contains("v050-vol"), "{vol_list}");
    let vol_get = pipe_http(&pipe, "GET", "/volumes/v050-vol", None);
    assert!(vol_get.contains("HTTP/1.1 200 OK"), "{vol_get}");
    let vol_del = pipe_http(&pipe, "DELETE", "/volumes/v050-vol", None);
    assert!(vol_del.contains("204 No Content"), "{vol_del}");

    // Networks CRUD
    let net_list0 = pipe_http(&pipe, "GET", "/networks", None);
    assert!(net_list0.contains("\"Name\":\"bridge\""), "{net_list0}");
    let net_create = pipe_http(
        &pipe,
        "POST",
        "/networks/create",
        Some(r#"{"Name":"v050-net","Driver":"bridge"}"#),
    );
    assert!(net_create.contains("HTTP/1.1 201 Created"), "{net_create}");
    let net_get = pipe_http(&pipe, "GET", "/networks/v050-net", None);
    assert!(net_get.contains("\"Name\":\"v050-net\""), "{net_get}");
    let net_del = pipe_http(&pipe, "DELETE", "/networks/v050-net", None);
    assert!(net_del.contains("204 No Content"), "{net_del}");

    // Events snapshot
    let events = pipe_http(&pipe, "GET", "/events", None);
    assert!(events.contains("HTTP/1.1 200 OK"), "{events}");

    // Exec & archive validation/404 paths
    let exec_missing = pipe_http(
        &pipe,
        "POST",
        "/containers/missing-id/exec",
        Some(r#"{"Cmd":["echo","hi"]}"#),
    );
    assert!(
        exec_missing.contains("HTTP/1.1 404 Not Found"),
        "{exec_missing}"
    );
    let arch_bad = pipe_http(&pipe, "GET", "/containers/missing-id/archive", None);
    assert!(
        arch_bad.contains("400 Bad Request") || arch_bad.contains("404 Not Found"),
        "{arch_bad}"
    );

    srv.stop();
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn mcp_stdio_v050_contract_has_17_tools_and_5_resources() {
    let root = temp_dir("mcp");
    let requests = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
        json!({"jsonrpc":"2.0","id":3,"method":"resources/list","params":{}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"tinbox_gpu_status","arguments":{}}}),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"tinbox_sandbox_list","arguments":{}}}),
        json!({"jsonrpc":"2.0","id":6,"method":"resources/read","params":{"uri":"tinbox://gpu"}}),
    ];
    let mut input = String::new();
    for req in &requests {
        input.push_str(&serde_json::to_string(req).unwrap());
        input.push('\n');
    }
    let mut output = Vec::new();
    serve_stdio(Cursor::new(input.as_bytes()), &mut output, &root).unwrap();
    let lines: Vec<Value> = String::from_utf8(output)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 6);
    assert_eq!(lines[0]["result"]["serverInfo"]["version"], "0.5.0");

    let tools = lines[1]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 17);
    let tool_names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    for expected in [
        "tinbox_gpu_status",
        "tinbox_sandbox_list",
        "tinbox_sandbox_run",
    ] {
        assert!(
            tool_names.contains(&expected),
            "missing tool {expected}: {tool_names:?}"
        );
    }

    let resources = lines[2]["result"]["resources"].as_array().unwrap();
    assert_eq!(resources.len(), 5);
    assert!(resources.iter().any(|r| r["uri"] == "tinbox://gpu"));
    assert!(lines[3]["error"].is_null(), "gpu status: {}", lines[3]);
    assert!(lines[4]["error"].is_null(), "sandbox list: {}", lines[4]);
    assert!(lines[5]["error"].is_null(), "tinbox://gpu: {}", lines[5]);

    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn local_proxy_routes_by_host_and_syncs_hosts_block() {
    let upstream = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let upstream_port = upstream.local_addr().unwrap().port();
    let server_thread = thread::spawn(move || {
        if let Ok((mut stream, _)) = upstream.accept() {
            let mut buf = [0u8; 1024];
            let _n = stream.read(&mut buf).unwrap_or(0);
            let body = "hello-v050-proxy";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(resp.as_bytes()).unwrap();
        }
    });

    let table = RouteTable {
        suffix: DEFAULT_HOSTS_SUFFIX.into(),
        routes: vec![RouteEntry {
            host: "demo.tinbox.local".into(),
            upstream_host: "127.0.0.1".into(),
            upstream_port,
            guest_port: 80,
            source: "shared".into(),
            container_id: "c1".into(),
            container_name: "demo".into(),
            project: None,
            service: None,
        }],
    };
    let resolver = Arc::new(move || table.clone());
    let mut proxy = ProxyServer::start_with_resolver(0, resolver).unwrap();
    let proxy_addr = proxy.local_addr();

    let mut hit = TcpStream::connect(proxy_addr).unwrap();
    hit.write_all(b"GET / HTTP/1.1\r\nHost: demo.tinbox.local\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut hit_resp = String::new();
    hit.read_to_string(&mut hit_resp).unwrap();
    assert!(hit_resp.contains("200 OK"), "{hit_resp}");
    assert!(hit_resp.contains("hello-v050-proxy"), "{hit_resp}");

    let mut miss = TcpStream::connect(proxy_addr).unwrap();
    miss.write_all(
        b"GET / HTTP/1.1\r\nHost: unknown.tinbox.local\r\nAccept: application/json\r\nConnection: close\r\n\r\n",
    )
    .unwrap();
    let mut miss_resp = String::new();
    miss.read_to_string(&mut miss_resp).unwrap();
    assert!(miss_resp.contains("404 Not Found"), "{miss_resp}");
    assert!(miss_resp.contains("demo.tinbox.local"), "{miss_resp}");

    proxy.stop();
    server_thread.join().unwrap();

    let existing = "127.0.0.1 localhost\r\n192.168.1.10 nas.home\r\n";
    let merged = merge_hosts_content(
        existing,
        &["demo.tinbox.local".into()],
        DEFAULT_HOSTS_SUFFIX,
    );
    assert!(merged.contains("192.168.1.10 nas.home"));
    assert!(merged.contains("# BEGIN tinbox.local"));
    assert!(merged.contains("127.0.0.1 demo.tinbox.local"));
    assert!(merged.contains("# END tinbox.local"));
}

#[test]
fn storage_tar_dpapi_dockerfile_and_compose_regressions() {
    let root = temp_dir("storage_sec");
    let store = ImageStore::new(root.join(".cache"));
    store.ensure_dirs().unwrap();
    let erofs = store.images_dir().join("alpine_latest.erofs");
    let content = b"tinbox-v050-erofs";
    fs::write(&erofs, content).unwrap();
    let mut rec = make_image_record(&erofs);
    rec.erofs_size_bytes = content.len() as u64;
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(content);
    rec.erofs_sha256 = h
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    store.save_image(rec).unwrap();

    let tagged = store.tag_image("alpine:latest", "local/app:v050").unwrap();
    assert_eq!(tagged.reference, "local/app:v050");

    let tar_path = root.join("app.tar");
    store.save_image_tar("local/app:v050", &tar_path).unwrap();
    let restore_root = temp_dir("restore");
    let restore_store = ImageStore::new(restore_root.join(".cache"));
    let loaded = restore_store.load_image_tar(&tar_path).unwrap();
    assert_eq!(loaded.reference, "local/app:v050");

    let df = disk_usage_summary(&root);
    assert_eq!(df.images.count, 1);
    assert!(df.total_bytes >= content.len() as u64);

    // Windows DPAPI round-trip via TINBOX_AUTH_FILE
    {
        let _guard = AUTH_ENV_LOCK.lock().unwrap();
        let auth_file = root.join("auth.json");
        let prev = std::env::var_os("TINBOX_AUTH_FILE");
        std::env::set_var("TINBOX_AUTH_FILE", &auth_file);
        save_login("ghcr.io", "octocat", "s3cr3t-token").unwrap();
        let raw = fs::read_to_string(&auth_file).unwrap();
        #[cfg(windows)]
        assert!(raw.contains("dpapi:"), "expected dpapi prefix in {raw}");
        let cred = lookup_credential("ghcr.io").unwrap();
        assert_eq!(cred.username, "octocat");
        assert_eq!(cred.secret, "s3cr3t-token");
        match prev {
            Some(v) => std::env::set_var("TINBOX_AUTH_FILE", v),
            None => std::env::remove_var("TINBOX_AUTH_FILE"),
        }
    }

    // Dockerfile SHELL & HEALTHCHECK parsing
    let parsed_df = parse_dockerfile(
        "FROM alpine:latest\nSHELL [\"/bin/sh\", \"-c\"]\nHEALTHCHECK --interval=5s CMD true\n",
    )
    .unwrap();
    assert!(matches!(parsed_df[0], DockerfileInstruction::From { .. }));

    // Compose GPU + build + env_file + profiles + volumes + healthcheck + depends_on condition
    let compose_yaml = r#"
volumes:
  model_cache:
services:
  db:
    image: postgres:16-alpine
    healthcheck:
      test: ["CMD-SHELL", "pg_isready"]
      interval: 2s
      retries: 3
  api:
    build: ./api
    gpu: true
    env_file: [.env]
    profiles: [dev]
    depends_on:
      db:
        condition: service_healthy
"#;
    let cf = parse_compose_yaml(compose_yaml, &root).unwrap();
    assert!(cf.volumes.contains(&"model_cache".to_owned()));
    let db = &cf.services["db"];
    assert!(matches!(
        db.healthcheck.as_ref().unwrap().test,
        HealthcheckTest::CmdShell(_)
    ));
    let api = &cf.services["api"];
    assert!(api.gpu);
    assert!(api.build.is_some());
    assert_eq!(api.env_files, vec![root.join(".env")]);
    assert_eq!(api.profiles, vec!["dev"]);
    assert_eq!(
        api.depends_on_condition("db"),
        DependsOnCondition::ServiceHealthy
    );

    fs::remove_dir_all(&root).unwrap();
    fs::remove_dir_all(&restore_root).unwrap();
}
