//! Background supervisor process (`tinbox __supervise <id>`) executing WHPX or OpenVMM containers.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::mesh::{
    build_mesh_dns_table, build_mesh_tcp_routes, OpenVmmMeshRelay, DEFAULT_MESH_VSOCK_PORT,
};
use crate::oci::base64::encode_url_nopad;
use crate::virtio::fs::FsCacheMode;
use crate::virtio::vsock::PortForwardRule;
use crate::vmm::openvmm_backend::{run_openvmm, OpenVmmConfig};
use crate::vmm::runner::{run_microvm, FsMountConfig, VmConfig};
use crate::vmm::VmmBackend;
use crate::volume::BlockVolumeMount;

use super::lifecycle::DEFAULT_EXEC_GUEST_PORT;
use super::store::{now_unix_ms, ContainerStore, ShutdownTelemetry, StoredVolumeMount};

fn encode_hex_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn build_cmd_override_tokens_for_supervisor(cmd: &[String]) -> Vec<String> {
    if cmd.is_empty() {
        return Vec::new();
    }
    if cmd.len() == 3 && (cmd[0] == "/bin/sh" || cmd[0] == "sh") && cmd[1] == "-c" {
        return vec![format!("whpx.sh={}", encode_url_nopad(cmd[2].as_bytes()))];
    }
    cmd.iter()
        .map(|arg| format!("whpx.arg={}", encode_hex_bytes(arg.as_bytes())))
        .collect()
}

/// Runs inside the detached `tinbox __supervise <id>` process: streams console output to
/// `console.log`, watches `stop.flag`, executes the VM backend, and updates `meta.json` on exit.
pub fn run_supervisor(store: &ContainerStore, id: &str) -> Result<(), String> {
    let mut meta = store.load_meta(id)?;
    meta.pid = Some(std::process::id());
    meta.status = "running".to_owned();
    meta.started_at_unix_ms = Some(now_unix_ms());
    store.save_meta(&meta)?;

    let stop_flag = Arc::new(AtomicBool::new(false));
    let watcher_done = Arc::new(AtomicBool::new(false));
    let child_pid_slot = Arc::new(AtomicU32::new(0));

    let stop_flag_path = store.stop_flag_path(id);
    let stop_flag_w = Arc::clone(&stop_flag);
    let watcher_done_w = Arc::clone(&watcher_done);
    let child_pid_w = Arc::clone(&child_pid_slot);
    let store_w = store.clone();
    let id_w = id.to_owned();

    let watcher = thread::spawn(move || {
        let mut recorded_child_pid = 0u32;
        while !watcher_done_w.load(Ordering::Relaxed) {
            let cur_child = child_pid_w.load(Ordering::SeqCst);
            if cur_child != 0 && cur_child != recorded_child_pid {
                recorded_child_pid = cur_child;
                if let Ok(mut m) = store_w.load_meta(&id_w) {
                    m.child_pid = Some(cur_child);
                    if let Err(err) = store_w.save_meta(&m) {
                        eprintln!("Supervisor failed recording child_pid: {err}");
                    }
                }
            }
            if stop_flag_path.exists() {
                stop_flag_w.store(true, Ordering::SeqCst);
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
    });

    let backend = VmmBackend::parse(&meta.backend).unwrap_or(VmmBackend::Whpx);
    let mut port_forwards: Vec<PortForwardRule> = meta
        .port_forwards
        .iter()
        .chain(meta.mesh_port_forwards.iter())
        .map(|p| PortForwardRule {
            host_port: p.host_port,
            guest_port: p.guest_port,
        })
        .collect();
    let stored_mounts: Vec<&StoredVolumeMount> = if !meta.volumes.is_empty() {
        meta.volumes.iter().collect()
    } else {
        meta.volume.iter().collect()
    };
    let fs_mounts: Vec<FsMountConfig> = stored_mounts
        .into_iter()
        .map(|v| FsMountConfig {
            host_dir: PathBuf::from(&v.host_dir),
            guest_dir: v.guest_dir.clone(),
            tag: v.tag.clone(),
            cache_mode: FsCacheMode::parse(&v.cache_mode).unwrap_or(FsCacheMode::Auto),
        })
        .collect();
    let block_volumes: Vec<BlockVolumeMount> = meta
        .block_volumes
        .iter()
        .map(|b| BlockVolumeMount {
            volume_name: b.volume_name.clone(),
            image_path: PathBuf::from(&b.image_path),
            guest_dir: b.guest_dir.clone(),
        })
        .collect();
    let mut extra_tokens = Vec::new();
    for kv in &meta.env {
        extra_tokens.push(format!("whpx.env={}", encode_url_nopad(kv.as_bytes())));
    }
    if let Some(wd) = &meta.workdir {
        extra_tokens.push(format!("whpx.workdir={}", encode_url_nopad(wd.as_bytes())));
    }
    if let Some(u) = &meta.user {
        extra_tokens.push(format!("whpx.user={u}"));
    }
    for host in &meta.mesh_hosts {
        if !host.names.is_empty() {
            extra_tokens.push(format!("whpx.host={}:{}", host.ip, host.names.join(",")));
        }
    }
    if let (Some(ehp), Some(token)) = (meta.exec_host_port, meta.exec_token.as_ref()) {
        let egp = meta.exec_guest_port.unwrap_or(DEFAULT_EXEC_GUEST_PORT);
        port_forwards.push(PortForwardRule {
            host_port: ehp,
            guest_port: egp,
        });
        extra_tokens.push(format!("whpx.exec_port={egp}"));
        extra_tokens.push(format!("whpx.exec_token={token}"));
    }
    extra_tokens.extend(build_cmd_override_tokens_for_supervisor(&meta.cmd));
    let log_path = store.log_path(id);

    let (exit_code, stop_reason, run_err, vmm_force_killed) = match backend {
        VmmBackend::Whpx => {
            let mut cfg = VmConfig::new(
                PathBuf::from(&meta.kernel_path),
                PathBuf::from(&meta.erofs_path),
            );
            cfg.stream_console = false;
            cfg.console_log_path = Some(log_path);
            cfg.stop_flag = Some(Arc::clone(&stop_flag));
            cfg.timeout_ms = meta.timeout_ms;
            let net_tuning = crate::settings::load_settings(store.engine_root())
                .net_tuning
                .with_env_overrides();
            cfg.extra_cmdline_tokens = extra_tokens;
            cfg.port_forwards = port_forwards;
            cfg.fs_mounts = fs_mounts;
            cfg.block_volumes = block_volumes;
            cfg.enable_net = meta.enable_net || !meta.mesh_tcp_routes.is_empty();
            cfg.mesh_dns = build_mesh_dns_table(&meta.mesh_hosts);
            cfg.mesh_tcp_routes = build_mesh_tcp_routes(&meta.mesh_tcp_routes);
            cfg.net_tuning = net_tuning;
            match run_microvm(&cfg, Vec::new()) {
                Ok(rep) => (rep.guest_exit_code, rep.stop_reason, rep.error, false),
                Err(err) => (None, "Error".to_owned(), Some(err), false),
            }
        }
        VmmBackend::OpenVmm => {
            let openvmm_bin = meta
                .openvmm_bin
                .as_deref()
                .map(PathBuf::from)
                .ok_or_else(|| "Missing openvmm_bin in container meta.json".to_owned())?;
            let net_tuning = crate::settings::load_settings(store.engine_root())
                .net_tuning
                .with_env_overrides();
            let mesh_route_map = build_mesh_tcp_routes(&meta.mesh_tcp_routes);
            let relay_buf_size = crate::mesh::DEFAULT_MESH_RELAY_BUF;
            let need_vsock_base = !mesh_route_map.is_empty()
                || (net_tuning.openvmm_vsock_fwd && !port_forwards.is_empty());
            let mut mesh_relay: Option<OpenVmmMeshRelay> = None;
            let vsock_base_path = if need_vsock_base {
                let base = std::env::temp_dir().join(format!("whpx_m_{}", meta.id));
                if !mesh_route_map.is_empty() {
                    let relay = OpenVmmMeshRelay::start_with_buf(
                        &base,
                        DEFAULT_MESH_VSOCK_PORT,
                        mesh_route_map,
                        relay_buf_size,
                    )?;
                    mesh_relay = Some(relay);
                    extra_tokens.push(format!("whpx.mesh_vsock_port={DEFAULT_MESH_VSOCK_PORT}"));
                    for route in &meta.mesh_tcp_routes {
                        extra_tokens.push(format!(
                            "whpx.mesh_out={}:{}",
                            route.virtual_ip, route.service_port
                        ));
                    }
                }
                Some(base)
            } else {
                None
            };
            let cfg = OpenVmmConfig {
                openvmm_bin,
                kernel_path: PathBuf::from(&meta.kernel_path),
                rootfs_erofs_path: PathBuf::from(&meta.erofs_path),
                cpus: meta.cpus,
                memory_mib: meta.memory_mib,
                init_path: "/sbin/whpx-ctr-init".to_owned(),
                extra_cmdline_tokens: extra_tokens,
                fs_mounts,
                block_volumes,
                export_tar_mount: None,
                port_forwards,
                enable_net: meta.enable_net || !meta.mesh_port_forwards.is_empty(),
                net_mode: net_tuning.openvmm_net_mode,
                use_vsock_port_forwards: net_tuning.openvmm_vsock_fwd,
                vsock_base_path,
                stream_console: false,
                interactive: false,
                tty: false,
                cols: 80,
                rows: 24,
                console_log_path: Some(log_path),
                stop_flag: Some(Arc::clone(&stop_flag)),
                child_pid_slot: Some(Arc::clone(&child_pid_slot)),
                timeout_ms: meta.timeout_ms,
                restore_snapshot: None,
            };
            let result = match run_openvmm(&cfg) {
                Ok(rep) => (
                    rep.guest_exit_code,
                    rep.stop_reason,
                    rep.error,
                    rep.used_force_kill,
                ),
                Err(err) => (None, "Error".to_owned(), Some(err), false),
            };
            if let Some(mut relay) = mesh_relay {
                relay.stop();
            }
            result
        }
    };

    watcher_done.store(true, Ordering::SeqCst);
    if watcher.join().is_err() {
        eprintln!("Supervisor stop-flag watcher thread panicked");
    }

    let was_stopped = stop_flag.load(Ordering::SeqCst) || stop_reason.starts_with("Stopped");
    let mut final_meta = store.load_meta(id).unwrap_or(meta);
    final_meta.status = if was_stopped {
        "stopped".to_owned()
    } else {
        "exited".to_owned()
    };
    final_meta.exit_code = if was_stopped && exit_code.is_none() {
        Some(0)
    } else {
        exit_code
    };
    final_meta.finished_at_unix_ms = Some(now_unix_ms());
    final_meta.error = run_err;
    if vmm_force_killed {
        final_meta.last_stop = Some(ShutdownTelemetry {
            graceful: false,
            used_force_kill: true,
            method: "vmm_force_kill".to_owned(),
            stop_ms: 0.0,
            ports_released: false,
            remaining_bound_ports: Vec::new(),
        });
    }
    let cpid = child_pid_slot.load(Ordering::SeqCst);
    if cpid != 0 {
        final_meta.child_pid = Some(cpid);
    }
    store.save_meta(&final_meta)?;
    if final_meta.auto_remove {
        let dir = store.container_dir(id);
        if dir.exists() {
            if let Err(err) = fs::remove_dir_all(&dir) {
                eprintln!(
                    "Warning: --rm auto-remove failed for '{}': {err}",
                    dir.display()
                );
            }
        }
    }
    Ok(())
}
