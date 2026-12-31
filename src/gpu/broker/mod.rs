//! SDDL-secured JSON-line Named Pipe broker server and idle VM reaper for `TinboxGpuBroker`.

mod devices;
pub mod protocol;
mod reaper;
pub mod vm;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tinbox_proto::{GuestRequest, GuestResponse};

pub use self::protocol::{
    call_default_broker, send_broker_request, GpuBrokerRequest, GpuBrokerResponse, GpuProbeReport,
};
pub use self::reaper::resolve_gpu_idle_timeout_secs;
pub use self::vm::{execute_gpu_probe, stage_arm64_boot_dir};

use self::reaper::spawn_idle_reaper;
use self::vm::{generate_vm_guid, start_persistent_gpu_vm, ActiveGpuVm, HCS_OP_TIMEOUT_MS};
use super::detect_gpu_env;
use super::hcs_schema::{build_scsi_vhdx_add_document, GpuVmSpec};
use super::hvsock::rpc_hvsock_call;
use crate::win_pipe::{broker_sddl_for_user, NamedPipeServer};

fn handle_request(
    engine_root: &Path,
    allowed_user_sid: &str,
    active_vm: &Arc<Mutex<Option<ActiveGpuVm>>>,
    req: GpuBrokerRequest,
    stop_flag: &Arc<AtomicBool>,
) -> GpuBrokerResponse {
    match req {
        GpuBrokerRequest::Ping => GpuBrokerResponse::Pong {
            elevated: super::is_process_elevated(),
            pid: std::process::id(),
        },
        GpuBrokerRequest::Status => GpuBrokerResponse::Env(detect_gpu_env(engine_root)),
        GpuBrokerRequest::ProbeGpu {
            kernel_path,
            lxss_lib_dir,
            cpus,
            memory_mib,
        } => {
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let spec = GpuVmSpec::for_probe(
                format!("tinbox-gpu-probe-{ts}"),
                PathBuf::from(kernel_path),
                PathBuf::from(lxss_lib_dir),
                Some(engine_root.join(".cache")),
                cpus,
                memory_mib,
            );
            match execute_gpu_probe(&spec) {
                Ok(report) => GpuBrokerResponse::Probe(report),
                Err(message) => GpuBrokerResponse::Error { message },
            }
        }
        GpuBrokerRequest::EnsureVm {
            kernel_path,
            initrd_path,
            lxss_lib_dir,
            cache_dir,
            host_drives,
            cpus,
            memory_mib,
        } => handle_ensure_vm(
            allowed_user_sid,
            active_vm,
            kernel_path,
            initrd_path,
            lxss_lib_dir,
            cache_dir,
            host_drives,
            cpus,
            memory_mib,
        ),
        GpuBrokerRequest::AttachScsiVhdx {
            vhdx_path,
            read_only,
        } => handle_attach_scsi(active_vm, &vhdx_path, read_only),
        GpuBrokerRequest::StopVm => {
            if let Ok(mut guard) = active_vm.lock() {
                if let Some(vm) = guard.take() {
                    drop(guard);
                    vm.terminate_quietly();
                }
            }
            GpuBrokerResponse::Ack
        }
        GpuBrokerRequest::VmStatus => {
            let Ok(mut guard) = active_vm.lock() else {
                return GpuBrokerResponse::Error {
                    message: "Broker VM lock poisoned".to_owned(),
                };
            };
            match guard.as_mut() {
                Some(vm) if vm.is_running() => {
                    vm.last_active_at = Instant::now();
                    GpuBrokerResponse::VmInfo {
                        running: true,
                        vm_id: Some(vm.vm_id.clone()),
                        runtime_id: Some(vm.runtime_id.clone()),
                    }
                }
                _ => GpuBrokerResponse::VmInfo {
                    running: false,
                    vm_id: None,
                    runtime_id: None,
                },
            }
        }
        GpuBrokerRequest::Shutdown => {
            if let Ok(mut guard) = active_vm.lock() {
                if let Some(vm) = guard.take() {
                    drop(guard);
                    vm.terminate_quietly();
                }
            }
            stop_flag.store(true, Ordering::SeqCst);
            GpuBrokerResponse::Ack
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_ensure_vm(
    allowed_user_sid: &str,
    active_vm: &Arc<Mutex<Option<ActiveGpuVm>>>,
    kernel_path: String,
    initrd_path: String,
    lxss_lib_dir: String,
    cache_dir: String,
    host_drives: Vec<char>,
    cpus: u32,
    memory_mib: u64,
) -> GpuBrokerResponse {
    let requested_mem = memory_mib.clamp(512, 262_144);
    let mut guard = match active_vm.lock() {
        Ok(g) => g,
        Err(_) => {
            return GpuBrokerResponse::Error {
                message: "Broker VM lock poisoned".to_owned(),
            };
        }
    };
    if let Some(existing) = guard.as_mut() {
        if existing.is_running() {
            existing.last_active_at = Instant::now();
            if requested_mem > existing.memory_mib {
                let can_recycle = matches!(
                    rpc_hvsock_call(
                        &existing.runtime_id,
                        &GuestRequest::ListContainers,
                        Duration::from_secs(1),
                    ),
                    Ok(GuestResponse::Containers(list))
                        if !list.iter().any(|c| c.status == "running")
                );
                if !can_recycle {
                    return GpuBrokerResponse::VmReady {
                        vm_id: existing.vm_id.clone(),
                        runtime_id: existing.runtime_id.clone(),
                        reused: true,
                        current_memory_mib: existing.memory_mib,
                    };
                }
                eprintln!(
                    "[gpu-broker] resizing idle GPU VM from {} MiB to {requested_mem} MiB",
                    existing.memory_mib
                );
            } else {
                return GpuBrokerResponse::VmReady {
                    vm_id: existing.vm_id.clone(),
                    runtime_id: existing.runtime_id.clone(),
                    reused: true,
                    current_memory_mib: existing.memory_mib,
                };
            }
        }
    }
    if let Some(stale) = guard.take() {
        stale.terminate_quietly();
    }
    let vm_id = generate_vm_guid();
    let hvsock_sddl = format!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;{allowed_user_sid})");
    let mut spec = GpuVmSpec::for_runtime(
        vm_id,
        PathBuf::from(kernel_path),
        PathBuf::from(initrd_path),
        PathBuf::from(lxss_lib_dir),
        Some(PathBuf::from(cache_dir)),
        host_drives,
        cpus,
        requested_mem,
        Some(hvsock_sddl),
    );
    match start_persistent_gpu_vm(&mut spec) {
        Ok(vm) => {
            let resp = GpuBrokerResponse::VmReady {
                vm_id: vm.vm_id.clone(),
                runtime_id: vm.runtime_id.clone(),
                reused: false,
                current_memory_mib: vm.memory_mib,
            };
            *guard = Some(vm);
            resp
        }
        Err(message) => GpuBrokerResponse::Error { message },
    }
}

fn handle_attach_scsi(
    active_vm: &Arc<Mutex<Option<ActiveGpuVm>>>,
    vhdx_path: &str,
    read_only: bool,
) -> GpuBrokerResponse {
    let mut guard = match active_vm.lock() {
        Ok(g) => g,
        Err(_) => {
            return GpuBrokerResponse::Error {
                message: "Broker VM lock poisoned".to_owned(),
            };
        }
    };
    let Some(vm) = guard.as_mut() else {
        return GpuBrokerResponse::Error {
            message: "GPU UtilityVM is not running".to_owned(),
        };
    };
    if !vm.is_running() {
        return GpuBrokerResponse::Error {
            message: "GPU UtilityVM is not running".to_owned(),
        };
    }
    vm.last_active_at = Instant::now();
    let path = Path::new(vhdx_path);
    if !path.is_file() {
        return GpuBrokerResponse::Error {
            message: format!("VHDX file does not exist: '{vhdx_path}'"),
        };
    }
    let key = std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .to_ascii_lowercase();
    if let Some(&lun) = vm.attached_scsi.get(&key) {
        return GpuBrokerResponse::ScsiAttached {
            lun,
            already_attached: true,
        };
    }
    if vm.next_scsi_lun >= 64 {
        return GpuBrokerResponse::Error {
            message: "GPU UtilityVM SCSI controller 0 reached maximum 64 LUNs".to_owned(),
        };
    }
    let lun = vm.next_scsi_lun;
    if let Err(e) = vm.api.grant_vm_access(&vm.vm_id, vhdx_path) {
        eprintln!("[gpu-broker] grant_vm_access(vhdx) warning: {e}");
    }
    let doc_json = match serde_json::to_string(&build_scsi_vhdx_add_document(lun, path, read_only))
    {
        Ok(s) => s,
        Err(e) => {
            return GpuBrokerResponse::Error {
                message: format!("Failed serializing SCSI VHDX modify JSON: {e}"),
            };
        }
    };
    if let Err(e) = vm.system.modify(&doc_json, HCS_OP_TIMEOUT_MS) {
        return GpuBrokerResponse::Error {
            message: format!("SCSI VHDX attach failed (lun={lun}): {e}"),
        };
    }
    vm.attached_scsi.insert(key, lun);
    vm.next_scsi_lun = lun + 1;
    GpuBrokerResponse::ScsiAttached {
        lun,
        already_attached: false,
    }
}

/// Runs the SDDL-secured broker pipe server until `stop_flag` becomes `true`.
pub fn run_broker_server(
    pipe_path: &str,
    engine_root: &Path,
    allowed_user_sid: &str,
    stop_flag: Arc<AtomicBool>,
) -> Result<(), String> {
    run_broker_server_with_ready(pipe_path, engine_root, allowed_user_sid, stop_flag, None)
}

/// Runs the broker pipe server and signals `ready_tx` once the first pipe instance is listening.
pub fn run_broker_server_with_ready(
    pipe_path: &str,
    engine_root: &Path,
    allowed_user_sid: &str,
    stop_flag: Arc<AtomicBool>,
    ready_tx: Option<Sender<()>>,
) -> Result<(), String> {
    let sddl = broker_sddl_for_user(allowed_user_sid)?;
    let active_vm: Arc<Mutex<Option<ActiveGpuVm>>> = Arc::new(Mutex::new(None));
    let wake = Arc::new((Mutex::new(false), Condvar::new()));
    let reaper = spawn_idle_reaper(
        engine_root.to_path_buf(),
        Arc::clone(&active_vm),
        Arc::clone(&stop_flag),
        Arc::clone(&wake),
    );

    // Keep one listening pipe instance alive at all times so back-to-back clients never hit ERROR_FILE_NOT_FOUND (2).
    let mut next_srv = NamedPipeServer::create_instance(pipe_path, &sddl)?;
    if let Some(tx) = ready_tx {
        let _sent = tx.send(());
    }
    let loop_res = (|| -> Result<(), String> {
        while !stop_flag.load(Ordering::SeqCst) {
            let stream = match next_srv.accept_one() {
                Ok(s) => s,
                Err(e) => {
                    if stop_flag.load(Ordering::SeqCst) {
                        break;
                    }
                    eprintln!("[gpu-broker] accept warning: {e}");
                    next_srv = NamedPipeServer::create_instance(pipe_path, &sddl)?;
                    continue;
                }
            };
            let next_instance = NamedPipeServer::create_instance(pipe_path, &sddl);
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            let resp = match reader.read_line(&mut line) {
                Ok(0) => None,
                Ok(_) => Some(
                    match serde_json::from_str::<GpuBrokerRequest>(line.trim()) {
                        Ok(req) => handle_request(
                            engine_root,
                            allowed_user_sid,
                            &active_vm,
                            req,
                            &stop_flag,
                        ),
                        Err(e) => GpuBrokerResponse::Error {
                            message: format!("Invalid broker JSON request: {e}"),
                        },
                    },
                ),
                Err(e) => Some(GpuBrokerResponse::Error {
                    message: format!("Broker read error: {e}"),
                }),
            };
            let mut stream = reader.into_inner();
            if let Some(reply) = resp {
                if let Ok(mut out) = serde_json::to_string(&reply) {
                    out.push('\n');
                    if let Err(e) = stream.write_all(out.as_bytes()) {
                        eprintln!("[gpu-broker] write warning: {e}");
                    }
                    if let Err(e) = stream.flush() {
                        eprintln!("[gpu-broker] flush warning: {e}");
                    }
                }
            }
            drop(stream);
            if stop_flag.load(Ordering::SeqCst) {
                break;
            }
            next_srv = match next_instance {
                Ok(s) => s,
                Err(_) => NamedPipeServer::create_instance(pipe_path, &sddl)?,
            };
        }
        Ok(())
    })();

    stop_flag.store(true, Ordering::SeqCst);
    if let Ok(mut guard) = wake.0.lock() {
        *guard = true;
        wake.1.notify_all();
    }
    if reaper.join().is_err() {
        eprintln!("[gpu-broker] idle reaper thread panicked");
    }
    if let Ok(mut guard) = active_vm.lock() {
        if let Some(vm) = guard.take() {
            drop(guard);
            vm.terminate_quietly();
        }
    }
    loop_res
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win_pipe::current_user_sid;

    #[test]
    fn broker_loopback_ping_status_and_shutdown() {
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let pipe = format!(
            r"\\.\pipe\tinbox_gpu_broker_test_{}_{ns}",
            std::process::id()
        );
        let sid = current_user_sid().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);
        let pipe_srv = pipe.clone();
        let root = std::env::temp_dir();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();

        let th = std::thread::spawn(move || {
            run_broker_server_with_ready(&pipe_srv, &root, &sid, stop_srv, Some(ready_tx))
        });
        ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        let pong = send_broker_request(&pipe, &GpuBrokerRequest::Ping).unwrap();
        assert!(matches!(pong, GpuBrokerResponse::Pong { .. }));

        let st = send_broker_request(&pipe, &GpuBrokerRequest::Status).unwrap();
        assert!(matches!(st, GpuBrokerResponse::Env(_)));

        let ack = send_broker_request(&pipe, &GpuBrokerRequest::Shutdown).unwrap();
        assert_eq!(ack, GpuBrokerResponse::Ack);

        let res = th.join().unwrap();
        assert!(res.is_ok(), "broker exit err: {:?}", res.err());
    }

    #[test]
    fn broker_handles_rapid_sequential_requests_without_pipe_gap() {
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let pipe = format!(
            r"\\.\pipe\tinbox_gpu_broker_rapid_{}_{ns}",
            std::process::id()
        );
        let sid = current_user_sid().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);
        let pipe_srv = pipe.clone();
        let root = std::env::temp_dir();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();

        let th = std::thread::spawn(move || {
            run_broker_server_with_ready(&pipe_srv, &root, &sid, stop_srv, Some(ready_tx))
        });
        ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        for i in 0..25 {
            let pong = send_broker_request(&pipe, &GpuBrokerRequest::Ping)
                .unwrap_or_else(|e| panic!("rapid request #{i} failed: {e}"));
            assert!(matches!(pong, GpuBrokerResponse::Pong { .. }));
        }

        let ack = send_broker_request(&pipe, &GpuBrokerRequest::Shutdown).unwrap();
        assert_eq!(ack, GpuBrokerResponse::Ack);
        let res = th.join().unwrap();
        assert!(res.is_ok(), "broker exit err: {:?}", res.err());
    }

    #[test]
    fn gpu_idle_timeout_reads_settings_default_and_custom() {
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let root =
            std::env::temp_dir().join(format!("tinbox_gpu_idle_{}_{ns}", std::process::id()));
        std::fs::create_dir_all(root.join(".cache")).unwrap();
        assert_eq!(resolve_gpu_idle_timeout_secs(&root), 300);

        let mut cfg = crate::settings::TinboxSettings::default();
        cfg.shared_vm.idle_shutdown_secs = 90;
        crate::settings::save_settings(&root, &cfg).unwrap();
        assert_eq!(resolve_gpu_idle_timeout_secs(&root), 90);

        std::fs::remove_dir_all(&root).unwrap();
    }
}
