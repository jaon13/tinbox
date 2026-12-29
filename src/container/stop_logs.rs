//! Graceful stop escalation ladder, container removal, and live console log streaming.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::TcpListener;
use std::thread;
use std::time::{Duration, Instant};

use crate::exec::send_shutdown_command;

use super::store::{now_unix_ms, ContainerMeta, ContainerStore, ShutdownTelemetry};
use super::win_proc::{is_pid_alive, terminate_pid};

fn wait_for_container_exit(
    store: &ContainerStore,
    meta: &mut ContainerMeta,
    deadline: Instant,
) -> bool {
    loop {
        if let Ok(updated) = store.load_meta(&meta.id) {
            *meta = updated;
        }
        let sup_alive = meta.pid.is_some_and(is_pid_alive);
        let child_alive = meta.child_pid.is_some_and(is_pid_alive);
        if !sup_alive && !child_alive {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn collect_bound_host_ports(meta: &ContainerMeta) -> Vec<u16> {
    let mut ports = Vec::new();
    for p in meta
        .port_forwards
        .iter()
        .chain(meta.mesh_port_forwards.iter())
    {
        if p.host_port > 0 && !ports.contains(&p.host_port) {
            ports.push(p.host_port);
        }
    }
    if let Some(ep) = meta.exec_host_port {
        if ep > 0 && !ports.contains(&ep) {
            ports.push(ep);
        }
    }
    ports
}

fn verify_ports_released(ports: &[u16], max_wait: Duration) -> (bool, Vec<u16>) {
    if ports.is_empty() {
        return (true, Vec::new());
    }
    let deadline = Instant::now() + max_wait;
    loop {
        let mut still_bound = Vec::new();
        for &port in ports {
            match TcpListener::bind(("127.0.0.1", port)) {
                Ok(listener) => drop(listener),
                Err(_) => still_bound.push(port),
            }
        }
        if still_bound.is_empty() || Instant::now() >= deadline {
            return (still_bound.is_empty(), still_bound);
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// Gracefully stops a container using a 3-step escalation ladder:
/// 1. Authenticated `SHUTDOWN <token>\n` via loopback exec agent (clean `SIGTERM` -> `reboot()`).
/// 2. `stop.flag` sentinel (triggers OpenVMM stdin-EOF clean partition teardown or WHPX cancel).
/// 3. Last-resort Win32 `TerminateProcess` only if still alive after full `timeout_secs`.
pub fn stop_container(
    store: &ContainerStore,
    query: &str,
    timeout_secs: u64,
) -> Result<ContainerMeta, String> {
    let t0 = Instant::now();
    let mut meta = store.resolve(query)?;
    let total_timeout = Duration::from_secs(timeout_secs.max(1));
    let half_timeout = Duration::from_millis((total_timeout.as_millis() as u64 / 2).max(1_000));
    let full_deadline = t0 + total_timeout;

    let mut method = "already_stopped".to_owned();
    let mut used_force_kill = false;

    let initially_alive =
        meta.pid.is_some_and(is_pid_alive) || meta.child_pid.is_some_and(is_pid_alive);
    if initially_alive {
        // Persist manual stop intent early so a concurrent restart watchdog will not respawn it.
        meta.manually_stopped = true;
        if let Err(err) = store.save_meta(&meta) {
            eprintln!("Warning: failed persisting manually_stopped flag: {err}");
        }
        // Step 1: Authenticated in-guest SHUTDOWN command over loopback exec port.
        let mut exited = false;
        if let (Some(ehp), Some(token)) = (meta.exec_host_port, meta.exec_token.as_deref()) {
            if send_shutdown_command(ehp, token, Duration::from_millis(1_000)).is_ok() {
                let step1_deadline = (t0 + half_timeout).min(full_deadline);
                if wait_for_container_exit(store, &mut meta, step1_deadline) {
                    method = "exec_shutdown".to_owned();
                    exited = true;
                }
            }
        }

        // Step 2: stop.flag -> triggers OpenVMM stdin-EOF clean teardown (or WHPX vCPU cancel).
        if !exited {
            let flag_path = store.stop_flag_path(&meta.id);
            fs::write(&flag_path, b"stop\n")
                .map_err(|e| format!("Failed to write '{}': {e}", flag_path.display()))?;
            let step2_deadline = full_deadline.max(Instant::now() + Duration::from_millis(500));
            if wait_for_container_exit(store, &mut meta, step2_deadline) {
                method = "stop_flag_graceful".to_owned();
                exited = true;
            }
        }

        // Step 3: Absolute last-resort TerminateProcess if still alive after full timeout.
        if !exited {
            if let Some(cpid) = meta.child_pid {
                if is_pid_alive(cpid) {
                    terminate_pid(cpid)?;
                    used_force_kill = true;
                }
            }
            if let Some(pid) = meta.pid {
                if is_pid_alive(pid) {
                    terminate_pid(pid)?;
                    used_force_kill = true;
                }
            }
            method = if used_force_kill {
                "force_kill".to_owned()
            } else {
                "stop_flag_graceful".to_owned()
            };
        }
    }

    if let Ok(updated) = store.load_meta(&meta.id) {
        meta = updated;
    }
    if meta.last_stop.as_ref().is_some_and(|s| s.used_force_kill) {
        used_force_kill = true;
        if method != "force_kill" {
            method = "vmm_force_kill".to_owned();
        }
    }

    let host_ports = collect_bound_host_ports(&meta);
    let (ports_released, remaining_bound_ports) =
        verify_ports_released(&host_ports, Duration::from_millis(500));
    let stop_ms = t0.elapsed().as_secs_f64() * 1000.0;

    meta.status = "stopped".to_owned();
    meta.manually_stopped = true;
    if meta.finished_at_unix_ms.is_none() {
        meta.finished_at_unix_ms = Some(now_unix_ms());
    }
    meta.last_stop = Some(ShutdownTelemetry {
        graceful: !used_force_kill,
        used_force_kill,
        method,
        stop_ms,
        ports_released,
        remaining_bound_ports,
    });

    if !meta.auto_remove && store.container_dir(&meta.id).exists() {
        store.save_meta(&meta)?;
    } else if meta.auto_remove && store.container_dir(&meta.id).exists() {
        if let Err(err) = fs::remove_dir_all(store.container_dir(&meta.id)) {
            eprintln!("Warning: auto-remove cleanup on stop failed: {err}");
        }
    }
    Ok(meta)
}

/// Removes a stopped container (or force-stops and removes when `force == true`).
pub fn remove_container(
    store: &ContainerStore,
    query: &str,
    force: bool,
) -> Result<ContainerMeta, String> {
    let meta = store.resolve(query)?;
    let alive = meta.status == "running" && meta.pid.is_some_and(is_pid_alive);
    if alive {
        if !force {
            return Err(format!(
                "Container '{}' ({}) is running; run `tinbox stop {}` first or pass `-f`",
                meta.name, meta.id, meta.name
            ));
        }
        let _ = stop_container(store, &meta.id, 3)?;
    }

    let dir = store.container_dir(&meta.id);
    if dir.exists() {
        fs::remove_dir_all(&dir)
            .map_err(|e| format!("Failed to remove '{}': {e}", dir.display()))?;
    }
    Ok(meta)
}

/// Streams container logs to `out` with optional `--tail <N>` and `-f` (`--follow`).
pub fn stream_container_logs<W: Write>(
    store: &ContainerStore,
    query: &str,
    tail: Option<usize>,
    follow: bool,
    out: &mut W,
) -> Result<(), String> {
    let meta = store.resolve(query)?;
    let log_path = store.log_path(&meta.id);
    if !log_path.exists() {
        return Err(format!(
            "Console log '{}' not found for container '{}'",
            log_path.display(),
            meta.id
        ));
    }

    let initial =
        fs::read(&log_path).map_err(|e| format!("Failed to read '{}': {e}", log_path.display()))?;
    let mut offset = initial.len() as u64;

    if let Some(n) = tail {
        let text = String::from_utf8_lossy(&initial);
        let lines: Vec<&str> = text.lines().collect();
        let start = lines.len().saturating_sub(n);
        for line in &lines[start..] {
            writeln!(out, "{line}").map_err(|e| format!("Log write error: {e}"))?;
        }
    } else if !initial.is_empty() {
        out.write_all(&initial)
            .map_err(|e| format!("Log write error: {e}"))?;
    }
    out.flush().map_err(|e| format!("Log flush error: {e}"))?;

    if !follow {
        return Ok(());
    }

    let mut file = File::open(&log_path)
        .map_err(|e| format!("Failed to open '{}': {e}", log_path.display()))?;
    let _ = file
        .seek(SeekFrom::Start(offset))
        .map_err(|e| format!("Failed to seek '{}': {e}", log_path.display()))?;
    let mut buf = [0u8; 4096];
    let mut idle_after_exit = 0u32;

    loop {
        match file.read(&mut buf) {
            Ok(0) => {
                let alive = store
                    .load_meta(&meta.id)
                    .ok()
                    .is_some_and(|m| m.status == "running" && m.pid.is_some_and(is_pid_alive));
                if !alive {
                    idle_after_exit += 1;
                    if idle_after_exit >= 3 {
                        break;
                    }
                }
                thread::sleep(Duration::from_millis(50));
            }
            Ok(n) => {
                idle_after_exit = 0;
                offset += n as u64;
                let _ = offset;
                out.write_all(&buf[..n])
                    .and_then(|()| out.flush())
                    .map_err(|e| format!("Log write error: {e}"))?;
            }
            Err(err) => return Err(format!("Log read error: {err}")),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::container::query_process_metrics;

    #[test]
    fn validates_container_names_and_resolves_prefixes() {
        assert!(ContainerStore::validate_name("web-1").is_ok());
        assert!(ContainerStore::validate_name("ctr_01.test").is_ok());
        assert!(ContainerStore::validate_name("").is_err());
        assert!(ContainerStore::validate_name("-bad").is_err());
        assert!(ContainerStore::validate_name("bad name").is_err());

        let root = std::env::temp_dir().join(format!(
            "tinbox_store_test_{}_{}",
            std::process::id(),
            now_unix_ms()
        ));
        let store = ContainerStore::new(root.clone());

        let m1 = ContainerMeta {
            id: "aabbcc112233".to_owned(),
            name: "alpha".to_owned(),
            image: "alpine:latest".to_owned(),
            backend: "whpx".to_owned(),
            cpus: 1,
            memory_mib: 256,
            status: "stopped".to_owned(),
            pid: None,
            child_pid: None,
            created_at_unix_ms: 1000,
            started_at_unix_ms: Some(1001),
            finished_at_unix_ms: Some(1050),
            exit_code: Some(0),
            restart_policy: "no".to_owned(),
            restart_count: 0,
            manually_stopped: false,
            port_forwards: Vec::new(),
            mesh_port_forwards: Vec::new(),
            mesh_hosts: Vec::new(),
            mesh_tcp_routes: Vec::new(),
            volume: None,
            volumes: Vec::new(),
            block_volumes: Vec::new(),
            env: Vec::new(),
            workdir: None,
            user: None,
            auto_remove: false,
            exec_host_port: None,
            exec_guest_port: None,
            exec_token: None,
            enable_net: false,
            cmd: Vec::new(),
            kernel_path: "k".to_owned(),
            erofs_path: "e".to_owned(),
            openvmm_bin: None,
            timeout_ms: 0,
            last_stop: None,
            error: None,
        };
        store.save_meta(&m1).unwrap();
        fs::write(store.log_path(&m1.id), "line1\nline2\nline3\n").unwrap();

        assert_eq!(store.resolve("alpha").unwrap().id, "aabbcc112233");
        assert_eq!(store.resolve("aabb").unwrap().name, "alpha");
        assert!(store.resolve("missing").is_err());

        let mut buf = Vec::new();
        stream_container_logs(&store, "alpha", Some(2), false, &mut buf).unwrap();
        assert_eq!(String::from_utf8(buf).unwrap(), "line2\nline3\n");

        assert!(is_pid_alive(std::process::id()));
        assert!(!is_pid_alive(0));
        let metrics = query_process_metrics(std::process::id()).unwrap();
        assert!(metrics.working_set_bytes > 0);

        remove_container(&store, "alpha", false).unwrap();
        assert!(store.list_reconciled().unwrap().is_empty());
        fs::remove_dir_all(&root).unwrap();
    }
}
