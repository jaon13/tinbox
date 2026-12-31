//! Host runner for `tinbox run --gpu` containers inside the persistent HCS UtilityVM.

mod port_fwd;
mod stream;

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tinbox_proto::{ContainerSpec, GuestRequest, GuestResponse, PortSpec, ScsiMountSpec};

use self::port_fwd::GpuPortForwardGuard;
use self::stream::{
    follow_gpu_container, resolve_gpu_mounts, wait_for_guest_ping, PendingScsiMount,
};
use super::broker::{call_default_broker, GpuBrokerRequest, GpuBrokerResponse};
use super::detect_gpu_env;
use super::hvsock::rpc_hvsock_call;
use super::initrd::ensure_gpu_vm_initrd;
use crate::oci::store::LocalImageRecord;
use crate::shared_vm::{fixed_host_drives, rel_path_from_cache};
use crate::tty::query_console_size;
use crate::virtio::vsock::PortForwardRule;

const GUEST_BOOT_TIMEOUT: Duration = Duration::from_secs(20);
const RPC_TIMEOUT: Duration = Duration::from_secs(30);

/// Options for executing a container inside the HCS UtilityVM (optionally with GPU-PV).
#[derive(Debug, Clone)]
pub struct GpuRunOptions {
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
    pub cap_add: Vec<String>,
    pub cap_drop: Vec<String>,
    pub cpus_vm: u32,
    pub memory_vm_mib: u64,
    pub detach: bool,
    pub auto_remove: bool,
    pub tty: bool,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
    pub json_mode: bool,
    pub enable_gpu: bool,
}

fn generate_container_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("gpu-{:08x}{:04x}", nanos as u32, std::process::id() as u16)
}

/// Ensures the HCS GPU-PV UtilityVM is running and executes `opts` inside it.
pub fn run_gpu_container(
    engine_root: &Path,
    rec: &LocalImageRecord,
    opts: GpuRunOptions,
) -> ExitCode {
    let st = detect_gpu_env(engine_root);
    let gpu_prereqs_ok =
        !opts.enable_gpu || (st.lxss_lib_exists && st.missing_nvidia_libs.is_empty());
    if !st.computecore_available || !gpu_prereqs_ok {
        if opts.enable_gpu {
            eprintln!(
                "GPU-PV (--gpu) prerequisites are missing on this host. Run `tinbox gpu status` for details."
            );
        } else {
            eprintln!(
                "HCS UtilityVM prerequisites (computecore.dll) are missing on this host. Run `tinbox gpu status` for details."
            );
        }
        return ExitCode::FAILURE;
    }
    if !st.broker_pipe_live {
        if opts.enable_gpu {
            eprintln!(
                "GPU-PV (--gpu) requires TinboxGpuBroker running: run `tinbox gpu install-service` once (1 UAC prompt)."
            );
        } else {
            eprintln!(
                "HCS UtilityVM backend requires TinboxGpuBroker running: run `tinbox gpu install-service` once (1 UAC prompt)."
            );
        }
        return ExitCode::FAILURE;
    }
    let Some(kernel_path) = st.kernel_path else {
        eprintln!("No dxgkrnl-capable Linux kernel found on this host.");
        return ExitCode::FAILURE;
    };
    let initrd_path = match ensure_gpu_vm_initrd(engine_root) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("GPU-PV initrd error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let cache_dir = engine_root.join(".cache");
    let erofs_rel = match rel_path_from_cache(engine_root, Path::new(&rec.erofs_path)) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("GPU-PV image path error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let (bind_mounts, pending_scsi) = match resolve_gpu_mounts(engine_root, &opts.volumes) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("GPU-PV mount error: {e}");
            return ExitCode::FAILURE;
        }
    };

    let requested_mem_mib = opts.memory_vm_mib.max(4096);
    let runtime_id = match call_default_broker(&GpuBrokerRequest::EnsureVm {
        kernel_path,
        initrd_path: initrd_path.to_string_lossy().into_owned(),
        lxss_lib_dir: st.lxss_lib_dir,
        cache_dir: cache_dir.to_string_lossy().into_owned(),
        host_drives: fixed_host_drives(),
        cpus: opts.cpus_vm.clamp(1, 64),
        memory_mib: requested_mem_mib,
    }) {
        Ok(GpuBrokerResponse::VmReady {
            runtime_id,
            current_memory_mib,
            ..
        }) => {
            if current_memory_mib > 0 && current_memory_mib < requested_mem_mib {
                eprintln!(
                    "[gpu] active GPU VM has {current_memory_mib} MiB (< requested {requested_mem_mib} MiB); stop active GPU containers or run `tinbox gpu stop-vm` to resize"
                );
            }
            runtime_id
        }
        Ok(GpuBrokerResponse::Error { message }) => {
            eprintln!("GPU-PV VM startup failed: {message}");
            return ExitCode::FAILURE;
        }
        Ok(other) => {
            eprintln!("Unexpected broker response starting GPU VM: {other:?}");
            return ExitCode::FAILURE;
        }
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };

    let mut scsi_mounts = Vec::with_capacity(pending_scsi.len());
    for pm in pending_scsi {
        let PendingScsiMount {
            vol_name,
            vhdx_path,
            container_path,
        } = pm;
        match call_default_broker(&GpuBrokerRequest::AttachScsiVhdx {
            vhdx_path: vhdx_path.to_string_lossy().into_owned(),
            read_only: false,
        }) {
            Ok(GpuBrokerResponse::ScsiAttached { lun, .. }) => {
                scsi_mounts.push(ScsiMountSpec {
                    lun,
                    container_path,
                    readonly: false,
                    label: vol_name,
                });
            }
            Ok(GpuBrokerResponse::Error { message }) => {
                eprintln!("GPU-PV SCSI volume '{vol_name}' attach failed: {message}");
                return ExitCode::FAILURE;
            }
            Ok(other) => {
                eprintln!(
                    "Unexpected broker response attaching SCSI volume '{vol_name}': {other:?}"
                );
                return ExitCode::FAILURE;
            }
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::FAILURE;
            }
        }
    }

    let console_log_path = cache_dir.join("gpu_vm_console.log");
    if let Err(e) = wait_for_guest_ping(&runtime_id, GUEST_BOOT_TIMEOUT, &console_log_path) {
        eprintln!("{e}");
        return ExitCode::FAILURE;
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
    let has_ep_override = opts.entrypoint.is_some();
    let entrypoint = opts
        .entrypoint
        .or_else(|| (!rec.default_entrypoint.is_empty()).then(|| rec.default_entrypoint.clone()));
    let cmd = if !opts.guest_cmd.is_empty() {
        Some(opts.guest_cmd)
    } else if !has_ep_override && !rec.default_cmd.is_empty() {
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
        volume_mounts: Vec::new(),
        scsi_mounts,
        ports,
        cpus: None,
        memory_mib: None,
        pids_limit: None,
        cap_add: opts.cap_add,
        cap_drop: opts.cap_drop,
        rlimits: Vec::new(),
        dns_aliases: vec![name],
        tty: opts.tty,
        cols: opts.cols.unwrap_or(auto_cols),
        rows: opts.rows.unwrap_or(auto_rows),
        detached: opts.detach,
        gpu: opts.enable_gpu,
    };

    let info = match rpc_hvsock_call(&runtime_id, &GuestRequest::RunContainer(spec), RPC_TIMEOUT) {
        Ok(GuestResponse::Container(i)) => i,
        Ok(GuestResponse::Error(e)) => {
            eprintln!("GPU container run failed: {e}");
            return ExitCode::FAILURE;
        }
        Ok(other) => {
            eprintln!("Unexpected guest response running GPU container: {other:?}");
            return ExitCode::FAILURE;
        }
        Err(e) => {
            eprintln!("AF_HYPERV RunContainer error: {e}");
            return ExitCode::FAILURE;
        }
    };

    if opts.detach {
        if opts.json_mode {
            if let Ok(s) = serde_json::to_string_pretty(&info) {
                println!("{s}");
            }
        } else {
            println!("{}", info.id);
        }
        return ExitCode::SUCCESS;
    }

    let _port_guard = if opts.port_forwards.is_empty() {
        None
    } else {
        let ctr_ip = info.ip.parse::<Ipv4Addr>().unwrap_or(Ipv4Addr::LOCALHOST);
        match GpuPortForwardGuard::start(&runtime_id, ctr_ip, &opts.port_forwards) {
            Ok(g) => Some(g),
            Err(e) => {
                eprintln!("Warning: GPU port forwarding disabled: {e}");
                None
            }
        }
    };

    let exit_code = follow_gpu_container(&runtime_id, &info.id, !opts.json_mode);
    if opts.json_mode {
        if let Ok(GuestResponse::Container(final_info)) = rpc_hvsock_call(
            &runtime_id,
            &GuestRequest::InspectContainer {
                id: info.id.clone(),
            },
            Duration::from_secs(5),
        ) {
            if let Ok(s) = serde_json::to_string_pretty(&final_info) {
                println!("{s}");
            }
        }
    }
    if opts.auto_remove {
        if let Err(e) = rpc_hvsock_call(
            &runtime_id,
            &GuestRequest::RemoveContainer {
                id: info.id.clone(),
                force: false,
            },
            Duration::from_secs(10),
        ) {
            eprintln!(
                "Warning: --rm failed removing GPU container '{}': {e}",
                info.id
            );
        }
    }
    if exit_code == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(exit_code.clamp(1, 255) as u8)
    }
}
