//! CLI handlers bridging `tinbox` commands onto the persistent Shared OpenVMM VM.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tinbox_proto::{BindMountSpec, ContainerSpec, PortSpec, VolumeMountSpec};

use crate::oci::store::{ImageStore, LocalImageRecord};
use crate::shared_vm::client::SharedVmClient;
use crate::shared_vm::daemon::run_vm_daemon;
use crate::shared_vm::{rel_path_from_cache, windows_path_to_guest_bind, SharedVmStatus};
use crate::tty::query_console_size;
use crate::virtio::vsock::PortForwardRule;
use crate::volume::VolumeStore;

pub use crate::shared_vm::cli_ops::{
    print_merged_ps, try_shared_vm_exec, try_shared_vm_logs, try_shared_vm_rm, try_shared_vm_stop,
    SharedExecArgs,
};

/// Input options for running a container inside the shared OpenVMM VM.
#[derive(Debug, Clone)]
pub struct SharedRunOptions {
    pub image_ref: String,
    pub name: Option<String>,
    pub hostname: Option<String>,
    pub entrypoint: Option<Vec<String>>,
    pub guest_cmd: Vec<String>,
    pub env: Vec<String>,
    pub workdir: Option<String>,
    pub user: Option<String>,
    pub volumes: Vec<(PathBuf, String)>,
    pub port_forwards: Vec<PortForwardRule>,
    pub cpus: Option<f64>,
    pub memory_mib: Option<u64>,
    pub cap_add: Vec<String>,
    pub cap_drop: Vec<String>,
    pub detach: bool,
    pub auto_remove: bool,
    pub interactive: bool,
    pub tty: bool,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
    pub json_mode: bool,
}

/// Hidden internal command: `tinbox __vm-daemon`.
pub fn cmd_vm_daemon(engine_root: &Path) -> ExitCode {
    if let Err(err) = run_vm_daemon(engine_root) {
        eprintln!("shared VM daemon error: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// Handles `tinbox vm <status|start|stop|restart> [--json]`.
pub fn cmd_vm(engine_root: &Path, args: &[String]) -> ExitCode {
    let json_mode = args.iter().any(|a| a == "--json");
    let sub = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(String::as_str);
    match sub {
        Some("status") | None => {
            let status = match SharedVmClient::status() {
                Ok(s) => s,
                Err(_) => {
                    if json_mode {
                        println!(r#"{{"running":false}}"#);
                    } else {
                        println!("Shared VM: stopped");
                    }
                    return ExitCode::SUCCESS;
                }
            };
            if json_mode {
                match serde_json::to_string_pretty(&status) {
                    Ok(s) => println!("{s}"),
                    Err(e) => {
                        eprintln!("JSON error: {e}");
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                println!(
                    "Shared VM: running (pid={:?}, openvmm_pid={:?}, kernel={}, cpus={}, mem={}/{} MiB, containers={}/{} running, idle={}/{}s, uptime={}s)",
                    status.pid,
                    status.openvmm_pid,
                    status.kernel_release,
                    status.cpus,
                    status.memory_used_mb,
                    status.memory_mib,
                    status.running_count,
                    status.container_count,
                    status.idle_secs,
                    status.idle_shutdown_secs,
                    status.uptime_secs
                );
            }
            ExitCode::SUCCESS
        }
        Some("start") => {
            print_vm_status_result(SharedVmClient::start(engine_root), "start", json_mode)
        }
        Some("stop") => match SharedVmClient::stop() {
            Ok(()) => {
                if json_mode {
                    println!(r#"{{"stopped":true}}"#);
                } else {
                    println!("Shared VM stopped");
                }
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("Failed stopping shared VM: {err}");
                ExitCode::FAILURE
            }
        },
        Some("restart") => {
            print_vm_status_result(SharedVmClient::restart(engine_root), "restart", json_mode)
        }
        Some(other) => {
            eprintln!("Unknown vm subcommand '{other}'. Usage: tinbox vm <status|start|stop|restart> [--json]");
            ExitCode::FAILURE
        }
    }
}

fn print_vm_status_result(
    res: Result<SharedVmStatus, String>,
    action: &str,
    json_mode: bool,
) -> ExitCode {
    match res {
        Ok(s) => {
            if json_mode {
                match serde_json::to_string_pretty(&s) {
                    Ok(j) => println!("{j}"),
                    Err(e) => {
                        eprintln!("JSON error: {e}");
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                println!(
                    "Shared VM {action}ed (openvmm_pid={:?}, kernel={}, cpus={}, mem={} MiB)",
                    s.openvmm_pid, s.kernel_release, s.cpus, s.memory_mib
                );
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("Failed {action}ing shared VM: {err}");
            ExitCode::FAILURE
        }
    }
}

fn generate_container_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let pid = std::process::id();
    format!("{:08x}{:04x}", (nanos as u32), (pid as u16))
}

/// Runs a container inside the shared OpenVMM VM (auto-starting it if needed).
pub fn run_via_shared_vm(
    engine_root: &Path,
    rec: &LocalImageRecord,
    opts: SharedRunOptions,
) -> ExitCode {
    if let Err(err) = SharedVmClient::ensure_running(engine_root) {
        eprintln!("tinbox run (shared VM) failed to start daemon: {err}");
        return ExitCode::FAILURE;
    }

    let erofs_rel = match rel_path_from_cache(engine_root, Path::new(&rec.erofs_path)) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("tinbox run (shared VM) failed: {err}");
            return ExitCode::FAILURE;
        }
    };

    let vol_store = VolumeStore::from_engine_root(engine_root);
    let mut bind_mounts = Vec::new();
    let mut volume_mounts = Vec::new();
    for (host_part, guest_dir) in &opts.volumes {
        let host_str = host_part.to_string_lossy();
        if VolumeStore::is_named_volume_token(&host_str) {
            if let Ok(Some(vrec)) = vol_store.find(&host_str) {
                match rel_path_from_cache(engine_root, Path::new(&vrec.path)) {
                    Ok(img_rel) => {
                        volume_mounts.push(VolumeMountSpec {
                            img_rel_path: img_rel,
                            container_path: guest_dir.clone(),
                            readonly: false,
                        });
                        continue;
                    }
                    Err(err) => {
                        eprintln!("tinbox run (shared VM) volume error: {err}");
                        return ExitCode::FAILURE;
                    }
                }
            }
        }
        match windows_path_to_guest_bind(host_part) {
            Ok(host_guest_path) => bind_mounts.push(BindMountSpec {
                host_guest_path,
                container_path: guest_dir.clone(),
                readonly: false,
            }),
            Err(err) => {
                eprintln!("tinbox run (shared VM) bind mount error: {err}");
                return ExitCode::FAILURE;
            }
        }
    }

    let id = generate_container_id();
    let name = opts.name.clone().unwrap_or_else(|| format!("tinbox-{id}"));
    let (auto_cols, auto_rows) = query_console_size().unwrap_or((80, 24));
    let ports: Vec<PortSpec> = opts
        .port_forwards
        .iter()
        .map(|p| PortSpec {
            host_port: p.host_port,
            container_port: p.guest_port,
            protocol: "tcp".to_owned(),
        })
        .collect();

    let mut env = rec.default_env.clone();
    env.extend(opts.env);

    let has_entrypoint_override = opts.entrypoint.is_some();
    let entrypoint = opts
        .entrypoint
        .or_else(|| (!rec.default_entrypoint.is_empty()).then(|| rec.default_entrypoint.clone()));
    let cmd = if !opts.guest_cmd.is_empty() {
        Some(opts.guest_cmd)
    } else if !has_entrypoint_override && !rec.default_cmd.is_empty() {
        Some(rec.default_cmd.clone())
    } else {
        None
    };
    let workdir = opts
        .workdir
        .or_else(|| (!rec.working_dir.is_empty()).then(|| rec.working_dir.clone()));

    let spec = ContainerSpec {
        id: id.clone(),
        name: name.clone(),
        image: opts.image_ref,
        erofs_rel_path: erofs_rel,
        entrypoint,
        cmd,
        env,
        workdir,
        user: opts.user,
        hostname: opts.hostname,
        bind_mounts,
        volume_mounts,
        scsi_mounts: Vec::new(),
        ports,
        cpus: opts.cpus,
        memory_mib: opts.memory_mib,
        pids_limit: None,
        cap_add: opts.cap_add,
        cap_drop: opts.cap_drop,
        rlimits: Vec::new(),
        dns_aliases: vec![name],
        tty: opts.tty,
        cols: opts.cols.unwrap_or(auto_cols),
        rows: opts.rows.unwrap_or(auto_rows),
        detached: opts.detach,
        gpu: false,
    };

    let info = match SharedVmClient::run_container(spec) {
        Ok(i) => i,
        Err(err) => {
            eprintln!("tinbox run (shared VM) failed: {err}");
            return ExitCode::FAILURE;
        }
    };

    if opts.detach {
        if opts.json_mode {
            match serde_json::to_string_pretty(&info) {
                Ok(s) => println!("{s}"),
                Err(e) => {
                    eprintln!("JSON error: {e}");
                    return ExitCode::FAILURE;
                }
            }
        } else {
            println!("{}", info.id);
        }
        return ExitCode::SUCCESS;
    }

    let exit_code = follow_foreground_container(&info.id, !opts.json_mode);
    if opts.json_mode {
        if let Ok(final_info) = SharedVmClient::inspect_container(&info.id) {
            if let Ok(s) = serde_json::to_string_pretty(&final_info) {
                println!("{s}");
            }
        }
    }
    if opts.auto_remove {
        if let Err(err) = SharedVmClient::remove_container(&info.id, false) {
            eprintln!("Warning: --rm failed removing '{}': {err}", info.id);
        }
    }
    if exit_code == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(exit_code.clamp(1, 255) as u8)
    }
}

fn follow_foreground_container(id: &str, stream_logs: bool) -> i32 {
    let mut printed_len = 0usize;
    loop {
        if stream_logs {
            if let Ok((_, data)) = SharedVmClient::get_logs(id, 0) {
                if data.len() > printed_len {
                    let chunk = &data[printed_len..];
                    let mut out = std::io::stdout().lock();
                    if let Err(err) = out.write_all(chunk.as_bytes()).and_then(|()| out.flush()) {
                        eprintln!("stdout write error: {err}");
                    }
                    printed_len = data.len();
                }
            }
        }
        match SharedVmClient::inspect_container(id) {
            Ok(info) if info.status != "running" => {
                if stream_logs {
                    if let Ok((_, data)) = SharedVmClient::get_logs(id, 0) {
                        if data.len() > printed_len {
                            let mut out = std::io::stdout().lock();
                            if let Err(err) = out
                                .write_all(&data.as_bytes()[printed_len..])
                                .and_then(|()| out.flush())
                            {
                                eprintln!("stdout write error: {err}");
                            }
                        }
                    }
                }
                return info.exit_code.unwrap_or(0);
            }
            Ok(_) => {}
            Err(_) => return 1,
        }
        thread::sleep(Duration::from_millis(80));
    }
}

/// Helper to load `ImageStore` quickly when needed by callers.
#[must_use]
pub fn default_engine_root() -> PathBuf {
    ImageStore::default_engine_root()
}
