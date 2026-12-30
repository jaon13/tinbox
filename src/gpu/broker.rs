//! SDDL-secured JSON-line Named Pipe broker protocol and server for `TinboxGpuBroker`.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::hcs_ffi::{HcsApi, HcsComputeSystem};
use super::hcs_schema::{
    build_gpu_mirror_modify_document, build_gpu_mirror_modify_document_v27, build_gpu_uvm_document,
    build_plan9_share_add_document, GpuVmSpec, GPU_HOST_DRIVE_BASE_PORT,
};
use super::{detect_gpu_env, GpuEnvStatus, DEFAULT_GPU_BROKER_PIPE};
use crate::win_pipe::{broker_sddl_for_user, connect_client, NamedPipeServer};

const CLIENT_TIMEOUT_MS: u32 = 3_000;
const HCS_OP_TIMEOUT_MS: u32 = 15_000;
static VM_SEQ: AtomicU64 = AtomicU64::new(1);

/// Requests accepted by `TinboxGpuBroker` over `\\.\pipe\tinbox_gpu_broker`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum GpuBrokerRequest {
    Ping,
    Status,
    ProbeGpu {
        kernel_path: String,
        lxss_lib_dir: String,
        cpus: u32,
        memory_mib: u64,
    },
    EnsureVm {
        kernel_path: String,
        initrd_path: String,
        lxss_lib_dir: String,
        cache_dir: String,
        #[serde(default)]
        host_drives: Vec<char>,
        cpus: u32,
        memory_mib: u64,
    },
    StopVm,
    VmStatus,
    Shutdown,
}

/// Result returned by [`execute_gpu_probe`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuProbeReport {
    pub vm_id: String,
    pub created: bool,
    pub started: bool,
    #[serde(default)]
    pub gpu_attached: bool,
    #[serde(default)]
    pub plan9_attached: bool,
    pub properties_json: Option<String>,
    pub detail: String,
}

/// Responses returned by `TinboxGpuBroker`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum GpuBrokerResponse {
    Pong {
        elevated: bool,
        pid: u32,
    },
    Env(GpuEnvStatus),
    Probe(GpuProbeReport),
    VmReady {
        vm_id: String,
        runtime_id: String,
        reused: bool,
    },
    VmInfo {
        running: bool,
        vm_id: Option<String>,
        runtime_id: Option<String>,
    },
    Ack,
    Error {
        message: String,
    },
}

struct ActiveGpuVm {
    vm_id: String,
    runtime_id: String,
    system: HcsComputeSystem,
}

impl ActiveGpuVm {
    fn is_running(&self) -> bool {
        let Ok(Some(props)) = self.system.get_properties(None, CLIENT_TIMEOUT_MS) else {
            return false;
        };
        serde_json::from_str::<Value>(&props)
            .ok()
            .and_then(|v| v.get("State").and_then(Value::as_str).map(str::to_owned))
            .is_some_and(|s| s.eq_ignore_ascii_case("Running"))
    }

    fn terminate_quietly(&self) {
        if let Err(err) = self.system.terminate() {
            eprintln!("[gpu-broker] terminate warning for '{}': {err}", self.vm_id);
        }
    }
}

fn generate_vm_guid() -> String {
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0u128, |d| d.as_nanos());
    let seq = VM_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = u64::from(std::process::id());
    let hi = (ns as u64) ^ (pid.rotate_left(17)) ^ seq.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let lo = ((ns >> 64) as u64) ^ seq.rotate_left(31) ^ pid.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let p1 = (hi >> 32) as u32;
    let p2 = (hi >> 16) as u16;
    let p3 = ((hi as u16) & 0x0fff) | 0x4000;
    let p4 = ((lo >> 48) as u16 & 0x3fff) | 0x8000;
    let p5 = lo & 0x0000_ffff_ffff_ffff;
    format!("{p1:08x}-{p2:04x}-{p3:04x}-{p4:04x}-{p5:012x}")
}

fn spawn_com0_logger(vm_id: &str, cache_dir: &Path) -> Option<String> {
    use std::fs::File;
    use std::io::Read;
    let short_id = &vm_id[..vm_id.len().min(8)];
    let pipe_name = format!(r"\\.\pipe\tinbox_gpu_com0_{short_id}");
    const COM0_SDDL: &str = "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;S-1-5-83-0)";
    let mut srv = match NamedPipeServer::create_instance(&pipe_name, COM0_SDDL) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[gpu-broker] COM0 pipe create warning: {e}");
            return None;
        }
    };
    let log_path = cache_dir.join("gpu_vm_console.log");
    let mut log_file = match File::create(&log_path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("[gpu-broker] COM0 log create warning: {e}");
            return None;
        }
    };
    let _th = std::thread::spawn(move || {
        let Ok(mut stream) = srv.accept_one() else {
            return;
        };
        let mut buf = [0u8; 4096];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if let Err(e) = log_file
                        .write_all(&buf[..n])
                        .and_then(|()| log_file.flush())
                    {
                        eprintln!("[gpu-broker] COM0 log write warning: {e}");
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    Some(pipe_name)
}

fn attach_mirrored_gpu(sys: &HcsComputeSystem) -> Result<(), String> {
    let v27_json = serde_json::to_string(&build_gpu_mirror_modify_document_v27(true, true, true))
        .map_err(|e| format!("Failed serializing GPU v2.7 modify JSON: {e}"))?;
    if sys.modify(&v27_json, HCS_OP_TIMEOUT_MS).is_ok() {
        return Ok(());
    }
    let fallback_json = serde_json::to_string(&build_gpu_mirror_modify_document(true))
        .map_err(|e| format!("Failed serializing GPU modify JSON: {e}"))?;
    sys.modify(&fallback_json, HCS_OP_TIMEOUT_MS).map(|_| ())
}

fn start_persistent_gpu_vm(spec: &mut GpuVmSpec) -> Result<ActiveGpuVm, String> {
    let api = HcsApi::load()?;
    if let Some(cache) = &spec.cache_dir {
        spec.console_pipe = spawn_com0_logger(&spec.vm_id, cache);
    }
    if let Some(initrd) = &spec.initrd_path {
        if let Err(e) = api.grant_vm_access(&spec.vm_id, &initrd.to_string_lossy()) {
            eprintln!("[gpu-broker] grant_vm_access(initrd) warning: {e}");
        }
    }
    let doc_json = serde_json::to_string(&build_gpu_uvm_document(spec))
        .map_err(|e| format!("Failed serializing HCS JSON: {e}"))?;
    let sys = api.create_compute_system(&spec.vm_id, &doc_json, HCS_OP_TIMEOUT_MS)?;

    let boot_res = (|| -> Result<String, String> {
        sys.start(HCS_OP_TIMEOUT_MS)?;
        attach_mirrored_gpu(&sys).map_err(|e| format!("GPU mirror attach failed: {e}"))?;

        let nvlib_json = serde_json::to_string(&build_plan9_share_add_document(
            "nvlib",
            "nvlib",
            &spec.lxss_lib_dir,
            50001,
            true,
        ))
        .map_err(|e| format!("Failed serializing nvlib Plan9 JSON: {e}"))?;
        sys.modify(&nvlib_json, HCS_OP_TIMEOUT_MS)
            .map_err(|e| format!("nvlib Plan9 attach failed: {e}"))?;

        if let Some(cache) = &spec.cache_dir {
            let cache_json = serde_json::to_string(&build_plan9_share_add_document(
                "tinbox_cache",
                "tinbox_cache",
                cache,
                50002,
                false,
            ))
            .map_err(|e| format!("Failed serializing tinbox_cache Plan9 JSON: {e}"))?;
            sys.modify(&cache_json, HCS_OP_TIMEOUT_MS)
                .map_err(|e| format!("tinbox_cache Plan9 attach failed: {e}"))?;
        }

        if let Some(drivers) = &spec.drivers_dir {
            if drivers.is_dir() {
                let drv_json = serde_json::to_string(&build_plan9_share_add_document(
                    "nvdrivers",
                    "nvdrivers",
                    drivers,
                    50003,
                    true,
                ))
                .map_err(|e| format!("Failed serializing nvdrivers Plan9 JSON: {e}"))?;
                sys.modify(&drv_json, HCS_OP_TIMEOUT_MS)
                    .map_err(|e| format!("nvdrivers Plan9 attach failed: {e}"))?;
            }
        }

        if let Some(pkg_lib) = &spec.wsl_pkg_lib_dir {
            if pkg_lib.is_dir() {
                let pkg_json = serde_json::to_string(&build_plan9_share_add_document(
                    "nvlib_pkg",
                    "nvlib_pkg",
                    pkg_lib,
                    50004,
                    true,
                ))
                .map_err(|e| format!("Failed serializing nvlib_pkg Plan9 JSON: {e}"))?;
                sys.modify(&pkg_json, HCS_OP_TIMEOUT_MS)
                    .map_err(|e| format!("nvlib_pkg Plan9 attach failed: {e}"))?;
            }
        }

        for (idx, &drive) in spec.host_drives.iter().enumerate() {
            if !drive.is_ascii_alphabetic() {
                continue;
            }
            let lower = drive.to_ascii_lowercase();
            let upper = drive.to_ascii_uppercase();
            let host_root = PathBuf::from(format!(r"{upper}:\"));
            if !host_root.is_dir() {
                continue;
            }
            let tag = format!("host_{lower}");
            let port = GPU_HOST_DRIVE_BASE_PORT + idx as u32;
            match serde_json::to_string(&build_plan9_share_add_document(
                &tag, &tag, &host_root, port, false,
            )) {
                Ok(json) => {
                    if let Err(e) = sys.modify(&json, HCS_OP_TIMEOUT_MS) {
                        eprintln!("[gpu-broker] {tag} Plan9 attach warning: {e}");
                    }
                }
                Err(e) => eprintln!("[gpu-broker] {tag} Plan9 serialize warning: {e}"),
            }
        }

        let props = sys
            .get_properties(None, HCS_OP_TIMEOUT_MS)?
            .ok_or_else(|| "HcsGetComputeSystemProperties returned empty JSON".to_owned())?;
        let val: Value = serde_json::from_str(&props)
            .map_err(|e| format!("Failed parsing VM properties JSON: {e}"))?;
        val.get("RuntimeId")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| format!("VM properties missing RuntimeId: {props}"))
    })();

    match boot_res {
        Ok(runtime_id) => Ok(ActiveGpuVm {
            vm_id: spec.vm_id.clone(),
            runtime_id,
            system: sys,
        }),
        Err(err) => {
            if let Err(te) = sys.terminate() {
                eprintln!("[gpu-broker] cleanup terminate warning: {te}");
            }
            Err(err)
        }
    }
}

/// Sends a single JSON-line request to `pipe_path` and parses the response.
pub fn send_broker_request(
    pipe_path: &str,
    req: &GpuBrokerRequest,
) -> Result<GpuBrokerResponse, String> {
    let mut stream = connect_client(pipe_path, CLIENT_TIMEOUT_MS).map_err(|e| {
        format!(
            "Could not connect to TinboxGpuBroker ('{pipe_path}'): {e}. \
             Install and start the optional helper once with `tinbox gpu install-service`."
        )
    })?;
    let mut line = serde_json::to_string(req)
        .map_err(|e| format!("Failed serializing broker request: {e}"))?;
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .map_err(|e| format!("Failed writing broker request: {e}"))?;
    stream
        .flush()
        .map_err(|e| format!("Failed flushing broker request: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut reply = String::new();
    let read = reader
        .read_line(&mut reply)
        .map_err(|e| format!("Failed reading broker reply: {e}"))?;
    if read == 0 {
        return Err("TinboxGpuBroker closed connection without replying".to_owned());
    }
    serde_json::from_str(reply.trim()).map_err(|e| format!("Failed decoding broker reply: {e}"))
}

/// Convenience helper targeting [`DEFAULT_GPU_BROKER_PIPE`].
pub fn call_default_broker(req: &GpuBrokerRequest) -> Result<GpuBrokerResponse, String> {
    send_broker_request(DEFAULT_GPU_BROKER_PIPE, req)
}

/// Performs a live HCS GPU-PV UtilityVM create → start → attach GPU/Plan9 → query → terminate smoke probe.
pub fn execute_gpu_probe(spec: &GpuVmSpec) -> Result<GpuProbeReport, String> {
    let api = HcsApi::load()?;
    let doc = build_gpu_uvm_document(spec);
    let doc_json =
        serde_json::to_string(&doc).map_err(|e| format!("Failed serializing HCS JSON: {e}"))?;

    let sys = api.create_compute_system(&spec.vm_id, &doc_json, HCS_OP_TIMEOUT_MS)?;
    let start_res = sys.start(HCS_OP_TIMEOUT_MS);
    let (started, gpu_attached, plan9_attached, properties_json, detail) = match start_res {
        Ok(_) => {
            let mut notes = Vec::new();
            let gpu_attached = match attach_mirrored_gpu(&sys) {
                Ok(()) => true,
                Err(e) => {
                    notes.push(format!("gpu modify failed: {e}"));
                    false
                }
            };

            let plan9_doc =
                build_plan9_share_add_document("nvlib", "nvlib", &spec.lxss_lib_dir, 50001, true);
            let plan9_attached = match serde_json::to_string(&plan9_doc) {
                Ok(json) => match sys.modify(&json, HCS_OP_TIMEOUT_MS) {
                    Ok(_) => true,
                    Err(e) => {
                        notes.push(format!("plan9 modify failed: {e}"));
                        false
                    }
                },
                Err(e) => {
                    notes.push(format!("plan9 modify serialize failed: {e}"));
                    false
                }
            };

            let props = sys.get_properties(None, HCS_OP_TIMEOUT_MS).ok().flatten();
            let detail = if notes.is_empty() {
                "HCS GPU-PV UtilityVM started; GPU mirror and nvlib Plan9 share attached".to_owned()
            } else {
                format!("HCS UtilityVM started with warnings: {}", notes.join("; "))
            };
            (true, gpu_attached, plan9_attached, props, detail)
        }
        Err(e) => (
            false,
            false,
            false,
            None,
            format!("HCS UtilityVM created but start failed: {e}"),
        ),
    };
    if let Err(term_err) = sys.terminate() {
        eprintln!(
            "[gpu-probe] terminate warning for '{}': {term_err}",
            spec.vm_id
        );
    }

    Ok(GpuProbeReport {
        vm_id: spec.vm_id.clone(),
        created: true,
        started,
        gpu_attached,
        plan9_attached,
        properties_json,
        detail,
    })
}

fn handle_request(
    engine_root: &Path,
    allowed_user_sid: &str,
    active_vm: &mut Option<ActiveGpuVm>,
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
        } => {
            if let Some(existing) = active_vm.as_ref() {
                if existing.is_running() {
                    return GpuBrokerResponse::VmReady {
                        vm_id: existing.vm_id.clone(),
                        runtime_id: existing.runtime_id.clone(),
                        reused: true,
                    };
                }
            }
            if let Some(stale) = active_vm.take() {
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
                memory_mib,
                Some(hvsock_sddl),
            );
            match start_persistent_gpu_vm(&mut spec) {
                Ok(vm) => {
                    let resp = GpuBrokerResponse::VmReady {
                        vm_id: vm.vm_id.clone(),
                        runtime_id: vm.runtime_id.clone(),
                        reused: false,
                    };
                    *active_vm = Some(vm);
                    resp
                }
                Err(message) => GpuBrokerResponse::Error { message },
            }
        }
        GpuBrokerRequest::StopVm => {
            if let Some(vm) = active_vm.take() {
                vm.terminate_quietly();
            }
            GpuBrokerResponse::Ack
        }
        GpuBrokerRequest::VmStatus => match active_vm.as_ref() {
            Some(vm) if vm.is_running() => GpuBrokerResponse::VmInfo {
                running: true,
                vm_id: Some(vm.vm_id.clone()),
                runtime_id: Some(vm.runtime_id.clone()),
            },
            _ => GpuBrokerResponse::VmInfo {
                running: false,
                vm_id: None,
                runtime_id: None,
            },
        },
        GpuBrokerRequest::Shutdown => {
            if let Some(vm) = active_vm.take() {
                vm.terminate_quietly();
            }
            stop_flag.store(true, Ordering::SeqCst);
            GpuBrokerResponse::Ack
        }
    }
}

/// Runs the SDDL-secured broker pipe server until `stop_flag` becomes `true`.
pub fn run_broker_server(
    pipe_path: &str,
    engine_root: &Path,
    allowed_user_sid: &str,
    stop_flag: Arc<AtomicBool>,
) -> Result<(), String> {
    let sddl = broker_sddl_for_user(allowed_user_sid)?;
    let mut active_vm: Option<ActiveGpuVm> = None;
    while !stop_flag.load(Ordering::SeqCst) {
        let mut srv = NamedPipeServer::create_instance(pipe_path, &sddl)?;
        let stream = match srv.accept_one() {
            Ok(s) => s,
            Err(e) => {
                if stop_flag.load(Ordering::SeqCst) {
                    break;
                }
                eprintln!("[gpu-broker] accept warning: {e}");
                continue;
            }
        };
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        let resp = match reader.read_line(&mut line) {
            Ok(0) => continue,
            Ok(_) => match serde_json::from_str::<GpuBrokerRequest>(line.trim()) {
                Ok(req) => handle_request(
                    engine_root,
                    allowed_user_sid,
                    &mut active_vm,
                    req,
                    &stop_flag,
                ),
                Err(e) => GpuBrokerResponse::Error {
                    message: format!("Invalid broker JSON request: {e}"),
                },
            },
            Err(e) => GpuBrokerResponse::Error {
                message: format!("Broker read error: {e}"),
            },
        };
        let mut stream = reader.into_inner();
        if let Ok(mut out) = serde_json::to_string(&resp) {
            out.push('\n');
            if let Err(e) = stream.write_all(out.as_bytes()) {
                eprintln!("[gpu-broker] write warning: {e}");
            }
            if let Err(e) = stream.flush() {
                eprintln!("[gpu-broker] flush warning: {e}");
            }
        }
    }
    if let Some(vm) = active_vm.take() {
        vm.terminate_quietly();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win_pipe::current_user_sid;

    #[test]
    fn broker_json_round_trip() {
        let req = GpuBrokerRequest::ProbeGpu {
            kernel_path: r"C:\Program Files\WSL\tools\kernel".to_owned(),
            lxss_lib_dir: r"C:\Windows\System32\lxss\lib".to_owned(),
            cpus: 2,
            memory_mib: 1024,
        };
        let enc = serde_json::to_string(&req).unwrap();
        let dec: GpuBrokerRequest = serde_json::from_str(&enc).unwrap();
        assert_eq!(dec, req);
    }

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

        let th = std::thread::spawn(move || run_broker_server(&pipe_srv, &root, &sid, stop_srv));
        std::thread::sleep(std::time::Duration::from_millis(60));

        let pong = send_broker_request(&pipe, &GpuBrokerRequest::Ping).unwrap();
        assert!(matches!(pong, GpuBrokerResponse::Pong { .. }));

        let st = send_broker_request(&pipe, &GpuBrokerRequest::Status).unwrap();
        assert!(matches!(st, GpuBrokerResponse::Env(_)));

        let ack = send_broker_request(&pipe, &GpuBrokerRequest::Shutdown).unwrap();
        assert_eq!(ack, GpuBrokerResponse::Ack);

        let res = th.join().unwrap();
        assert!(res.is_ok(), "broker exit err: {:?}", res.err());
    }
}
