//! Container creation and detached supervisor startup helpers.

use std::fs::{self, File};
use std::net::TcpListener;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::virtio::vsock::PortForwardRule;

use super::store::{
    next_id_seq, now_unix_ms, resolve_supervisor_exe, ContainerMeta, ContainerStore,
    DetachedLaunchSpec, StoredBlockVolumeMount, StoredPortForward, StoredVolumeMount,
};
use super::win_proc::{is_pid_alive, spawn_detached_supervisor_no_inherit};

/// Default guest TCP port for the in-guest `whpx-ctr-init` exec agent.
pub const DEFAULT_EXEC_GUEST_PORT: u16 = 19001;

fn allocate_ephemeral_exec_port(avoid_host_ports: &[u16]) -> Result<u16, String> {
    for _ in 0..32 {
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("Failed to allocate ephemeral exec loopback port: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("Failed to inspect ephemeral exec port: {e}"))?
            .port();
        drop(listener);
        if !avoid_host_ports.contains(&port) {
            return Ok(port);
        }
    }
    Err("Failed to allocate non-conflicting ephemeral loopback port for exec agent".to_owned())
}

fn choose_exec_guest_port(user_forwards: &[PortForwardRule]) -> u16 {
    for port in DEFAULT_EXEC_GUEST_PORT..=19_099 {
        if !user_forwards.iter().any(|r| r.guest_port == port) {
            return port;
        }
    }
    DEFAULT_EXEC_GUEST_PORT
}

fn generate_exec_token(container_id: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0u128, |d| d.as_nanos());
    let seq = next_id_seq();
    let pid = std::process::id();
    let mut hasher = Sha256::new();
    hasher.update(b"whpx-exec-token-v1:");
    hasher.update(container_id.as_bytes());
    hasher.update(nanos.to_le_bytes());
    hasher.update(seq.to_le_bytes());
    hasher.update(pid.to_le_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(32);
    for &b in &digest[..16] {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Creates container metadata (`status: "created"`) and an empty console log without starting the VM.
pub fn create_container(
    store: &ContainerStore,
    spec: DetachedLaunchSpec,
) -> Result<ContainerMeta, String> {
    let existing = store.list_reconciled()?;
    let id = store.generate_id();
    let name = match spec.name {
        Some(n) => {
            ContainerStore::validate_name(&n)?;
            if existing.iter().any(|m| m.name == n || m.id == n) {
                return Err(format!(
                    "Container name '{n}' is already in use. Remove the existing container or choose another --name."
                ));
            }
            n
        }
        None => format!("ctr-{}", &id[..8]),
    };

    let restart_policy = crate::restart::RestartPolicy::parse(&spec.restart_policy)?.as_str();

    let mut avoid_ports: Vec<u16> = spec.port_forwards.iter().map(|r| r.host_port).collect();
    avoid_ports.extend(spec.mesh_port_forwards.iter().map(|r| r.host_port));
    let mut all_guest_fwds = spec.port_forwards.clone();
    all_guest_fwds.extend(spec.mesh_port_forwards.iter().copied());
    let exec_host_port = allocate_ephemeral_exec_port(&avoid_ports)?;
    let exec_guest_port = choose_exec_guest_port(&all_guest_fwds);
    let exec_token = generate_exec_token(&id);

    let stored_volumes: Vec<StoredVolumeMount> = spec
        .fs_mounts
        .iter()
        .map(|m| StoredVolumeMount {
            host_dir: m.host_dir.to_string_lossy().into_owned(),
            guest_dir: m.guest_dir.clone(),
            tag: m.tag.clone(),
            cache_mode: format!("{:?}", m.cache_mode).to_ascii_lowercase(),
        })
        .collect();

    let stored_block_volumes: Vec<StoredBlockVolumeMount> = spec
        .block_volumes
        .iter()
        .map(|b| StoredBlockVolumeMount {
            volume_name: b.volume_name.clone(),
            image_path: b.image_path.to_string_lossy().into_owned(),
            guest_dir: b.guest_dir.clone(),
        })
        .collect();

    let meta = ContainerMeta {
        id: id.clone(),
        name,
        image: spec.image,
        backend: spec.backend.as_str().to_owned(),
        cpus: spec.cpus,
        memory_mib: spec.memory_mib,
        status: "created".to_owned(),
        pid: None,
        child_pid: None,
        created_at_unix_ms: now_unix_ms(),
        started_at_unix_ms: None,
        finished_at_unix_ms: None,
        exit_code: None,
        restart_policy,
        restart_count: 0,
        manually_stopped: false,
        port_forwards: spec
            .port_forwards
            .iter()
            .map(|r| StoredPortForward {
                host_port: r.host_port,
                guest_port: r.guest_port,
            })
            .collect(),
        mesh_port_forwards: spec
            .mesh_port_forwards
            .iter()
            .map(|r| StoredPortForward {
                host_port: r.host_port,
                guest_port: r.guest_port,
            })
            .collect(),
        mesh_hosts: spec.mesh_hosts,
        mesh_tcp_routes: spec.mesh_tcp_routes,
        volume: stored_volumes.first().cloned(),
        volumes: stored_volumes,
        block_volumes: stored_block_volumes,
        env: spec.env,
        workdir: spec.workdir,
        user: spec.user,
        auto_remove: spec.auto_remove,
        exec_host_port: Some(exec_host_port),
        exec_guest_port: Some(exec_guest_port),
        exec_token: Some(exec_token),
        enable_net: spec.enable_net,
        cmd: spec.cmd,
        kernel_path: spec.kernel_path.to_string_lossy().into_owned(),
        erofs_path: spec.erofs_path.to_string_lossy().into_owned(),
        openvmm_bin: spec.openvmm_bin.map(|p| p.to_string_lossy().into_owned()),
        timeout_ms: spec.timeout_ms,
        last_stop: None,
        error: None,
    };

    store.save_meta(&meta)?;
    let log_path = store.log_path(&id);
    File::create(&log_path)
        .map_err(|e| format!("Failed to create console log '{}': {e}", log_path.display()))?;
    Ok(meta)
}

/// Starts (or restarts) an existing container via a detached `tinbox.exe __supervise <id>` process.
pub fn start_existing_container(
    store: &ContainerStore,
    query: &str,
    is_auto_restart: bool,
) -> Result<ContainerMeta, String> {
    let mut meta = store.resolve(query)?;
    if meta.status == "running" && meta.pid.is_some_and(is_pid_alive) {
        return Ok(meta);
    }

    let flag_path = store.stop_flag_path(&meta.id);
    if flag_path.exists() {
        fs::remove_file(&flag_path).map_err(|e| {
            format!(
                "Failed to clear stale stop.flag '{}': {e}",
                flag_path.display()
            )
        })?;
    }

    meta.manually_stopped = false;
    meta.finished_at_unix_ms = None;
    meta.exit_code = None;
    meta.error = None;
    meta.pid = None;
    meta.child_pid = None;
    meta.status = "created".to_owned();
    if is_auto_restart {
        meta.restart_count = meta.restart_count.saturating_add(1);
    }
    store.save_meta(&meta)?;

    let log_path = store.log_path(&meta.id);
    if !log_path.exists() {
        File::create(&log_path)
            .map_err(|e| format!("Failed to create console log '{}': {e}", log_path.display()))?;
    }

    let supervisor_exe = resolve_supervisor_exe()?;
    let id = meta.id.clone();
    let sup_pid = spawn_detached_supervisor_no_inherit(&supervisor_exe, &id)?;

    // Wait briefly for supervisor to claim `running` state so `tinbox ps` immediately sees it.
    let wait_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Ok(cur) = store.load_meta(&id) {
            if cur.pid.is_some() && cur.status != "created" {
                return Ok(cur);
            }
        }
        if !is_pid_alive(sup_pid) || Instant::now() >= wait_deadline {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }

    let mut fallback = store.load_meta(&id).unwrap_or(meta);
    if fallback.pid.is_none() {
        fallback.pid = Some(sup_pid);
        fallback.status = if is_pid_alive(sup_pid) {
            "running".to_owned()
        } else {
            "exited".to_owned()
        };
        if let Err(err) = store.save_meta(&fallback) {
            eprintln!("Warning: failed saving detached fallback meta: {err}");
        }
    }
    Ok(fallback)
}

/// Creates container metadata and spawns a detached background supervisor (`tinbox __supervise <id>`).
pub fn start_detached_container(
    store: &ContainerStore,
    spec: DetachedLaunchSpec,
) -> Result<ContainerMeta, String> {
    let meta = create_container(store, spec)?;
    start_existing_container(store, &meta.id, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::container::stop_container;
    use crate::vmm::VmmBackend;
    use std::path::PathBuf;

    #[test]
    fn create_container_and_stop_persist_restart_metadata() {
        let root = std::env::temp_dir().join(format!(
            "tinbox_create_stop_test_{}_{}",
            std::process::id(),
            now_unix_ms()
        ));
        let store = ContainerStore::new(root.clone());

        let spec = DetachedLaunchSpec {
            name: Some("svc-restart".to_owned()),
            image: "alpine:latest".to_owned(),
            backend: VmmBackend::Whpx,
            cpus: 1,
            memory_mib: 256,
            port_forwards: Vec::new(),
            mesh_port_forwards: Vec::new(),
            mesh_hosts: Vec::new(),
            mesh_tcp_routes: Vec::new(),
            fs_mounts: Vec::new(),
            block_volumes: Vec::new(),
            env: Vec::new(),
            workdir: None,
            user: None,
            auto_remove: false,
            enable_net: false,
            cmd: Vec::new(),
            kernel_path: PathBuf::from("k"),
            erofs_path: PathBuf::from("e"),
            openvmm_bin: None,
            timeout_ms: 0,
            restart_policy: "unless-stopped".to_owned(),
        };

        let created = create_container(&store, spec.clone()).unwrap();
        assert_eq!(created.status, "created");
        assert_eq!(created.restart_policy, "unless-stopped");
        assert_eq!(created.restart_count, 0);
        assert!(!created.manually_stopped);
        assert!(store.log_path(&created.id).is_file());

        // Duplicate name rejected.
        assert!(create_container(&store, spec).is_err());

        // stop_container records manually_stopped = true.
        let stopped = stop_container(&store, &created.id, 1).unwrap();
        assert_eq!(stopped.status, "stopped");
        assert!(stopped.manually_stopped);
        let reloaded = store.load_meta(&created.id).unwrap();
        assert!(reloaded.manually_stopped);
        assert_eq!(reloaded.restart_policy, "unless-stopped");

        // Legacy JSON without restart fields deserializes with defaults.
        let legacy_json = serde_json::json!({
            "id": "deadbeef0001",
            "name": "legacy",
            "image": "alpine:latest",
            "backend": "whpx",
            "cpus": 1,
            "memory_mib": 256,
            "status": "stopped",
            "created_at_unix_ms": 1,
            "port_forwards": [],
            "enable_net": false,
            "cmd": [],
            "kernel_path": "k",
            "erofs_path": "e",
            "timeout_ms": 0
        });
        let legacy: ContainerMeta = serde_json::from_value(legacy_json).unwrap();
        assert_eq!(legacy.restart_policy, "no");
        assert_eq!(legacy.restart_count, 0);
        assert!(!legacy.manually_stopped);

        fs::remove_dir_all(&root).unwrap();
    }
}
