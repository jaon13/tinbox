//! SDDL-secured JSON-line Named Pipe broker protocol and server for `TinboxGpuBroker`.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tinbox_proto::{GuestRequest, GuestResponse};

use super::hcn::{delete_endpoint, try_create_gpu_endpoint};
use super::hcs_ffi::{HcsApi, HcsComputeSystem};
use super::hcs_schema::{
    build_gpu_mirror_modify_document, build_gpu_mirror_modify_document_v27, build_gpu_uvm_document,
    build_network_adapter_add_document, build_plan9_share_add_document,
    build_scsi_vhdx_add_document, GpuVmSpec, GPU_HOST_DRIVE_BASE_PORT,
};
use super::hvsock::rpc_hvsock_call;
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
    AttachScsiVhdx {
        vhdx_path: String,
        #[serde(default)]
        read_only: bool,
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
        #[serde(default)]
        current_memory_mib: u64,
    },
    ScsiAttached {
        lun: u32,
        already_attached: bool,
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
    memory_mib: u64,
    #[allow(dead_code)]
    cpus: u32,
    hns_endpoint_id: Option<String>,
    api: Arc<HcsApi>,
    system: HcsComputeSystem,
    attached_scsi: HashMap<String, u32>,
    next_scsi_lun: u32,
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
        if let Some(ep_id) = &self.hns_endpoint_id {
            delete_endpoint(ep_id);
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

fn append_broker_log(cache_dir: Option<&Path>, msg: &str) {
    let Some(dir) = cache_dir else {
        return;
    };
    let log_path = dir.join("gpu_broker.log");
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
    {
        if let Err(e) = writeln!(file, "[{ts}] {msg}") {
            eprintln!("[gpu-broker] log write warning: {e}");
        }
    }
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

fn copy_if_changed(src: &Path, dst: &Path) -> Result<(), String> {
    if src == dst {
        return Ok(());
    }
    let src_meta = std::fs::metadata(src)
        .map_err(|e| format!("Failed reading metadata for '{}': {e}", src.display()))?;
    if let Ok(dst_meta) = std::fs::metadata(dst) {
        let same_size = src_meta.len() == dst_meta.len();
        let same_mtime =
            src_meta.modified().ok() == dst_meta.modified().ok() && src_meta.modified().is_ok();
        if same_size && same_mtime {
            return Ok(());
        }
    }
    std::fs::copy(src, dst).map_err(|e| {
        format!(
            "Failed staging '{}' -> '{}': {e}",
            src.display(),
            dst.display()
        )
    })?;
    Ok(())
}

/// Copies the ARM64 kernel and initrd into `<cache_dir>\gpu_vm_boot\` so both share a single
/// UEFI `VmbFsRootPath`. Skips copying when destination size and modification time already match.
pub fn stage_arm64_boot_dir(
    kernel_path: &Path,
    initrd_path: &Path,
    cache_dir: &Path,
) -> Result<(PathBuf, PathBuf, PathBuf), String> {
    let boot_dir = cache_dir.join("gpu_vm_boot");
    std::fs::create_dir_all(&boot_dir).map_err(|e| {
        format!(
            "Failed creating ARM64 boot dir '{}': {e}",
            boot_dir.display()
        )
    })?;
    let kernel_name = kernel_path
        .file_name()
        .ok_or_else(|| format!("Kernel path missing filename: '{}'", kernel_path.display()))?;
    let initrd_name = initrd_path
        .file_name()
        .ok_or_else(|| format!("Initrd path missing filename: '{}'", initrd_path.display()))?;
    let staged_kernel = boot_dir.join(kernel_name);
    let staged_initrd = boot_dir.join(initrd_name);
    copy_if_changed(kernel_path, &staged_kernel)?;
    copy_if_changed(initrd_path, &staged_initrd)?;
    Ok((boot_dir, staged_kernel, staged_initrd))
}

fn start_persistent_gpu_vm(spec: &mut GpuVmSpec) -> Result<ActiveGpuVm, String> {
    let api = HcsApi::load()?;
    if let Some(cache) = &spec.cache_dir {
        spec.console_pipe = spawn_com0_logger(&spec.vm_id, cache);
    }
    if cfg!(target_arch = "aarch64") {
        if let (Some(initrd), Some(cache)) = (spec.initrd_path.clone(), spec.cache_dir.clone()) {
            let (boot_dir, staged_kernel, staged_initrd) =
                stage_arm64_boot_dir(&spec.kernel_path, &initrd, &cache)?;
            spec.boot_dir = Some(boot_dir.clone());
            spec.kernel_path = staged_kernel.clone();
            spec.initrd_path = Some(staged_initrd.clone());
            for (label, path) in [
                ("boot_dir", &boot_dir),
                ("staged_kernel", &staged_kernel),
                ("staged_initrd", &staged_initrd),
            ] {
                if let Err(e) = api.grant_vm_access(&spec.vm_id, &path.to_string_lossy()) {
                    eprintln!("[gpu-broker] grant_vm_access({label}) warning: {e}");
                }
            }
        }
    } else {
        if let Err(e) = api.grant_vm_access(&spec.vm_id, &spec.kernel_path.to_string_lossy()) {
            eprintln!("[gpu-broker] grant_vm_access(kernel) warning: {e}");
        }
        if let Some(initrd) = &spec.initrd_path {
            if let Err(e) = api.grant_vm_access(&spec.vm_id, &initrd.to_string_lossy()) {
                eprintln!("[gpu-broker] grant_vm_access(initrd) warning: {e}");
            }
        }
    }

    let hns_endpoint_id = match try_create_gpu_endpoint(&spec.vm_id) {
        Ok(Some(ep)) => {
            append_broker_log(
                spec.cache_dir.as_deref(),
                &format!(
                    "HNS endpoint created id={} ip={}/{} gw={} dns={} mac={}",
                    ep.endpoint_id,
                    ep.ip_address,
                    ep.prefix_length,
                    ep.gateway,
                    ep.dns_server,
                    ep.mac_address
                ),
            );
            let ep_id = ep.endpoint_id.clone();
            spec.net_endpoint = Some(ep);
            Some(ep_id)
        }
        Ok(None) => {
            append_broker_log(
                spec.cache_dir.as_deref(),
                "HNS endpoint skipped: no compatible NAT/ICS network found",
            );
            None
        }
        Err(e) => {
            append_broker_log(
                spec.cache_dir.as_deref(),
                &format!("HNS endpoint warning: {e}"),
            );
            eprintln!("[gpu-broker] HNS endpoint warning: {e}");
            None
        }
    };

    let doc_json = match serde_json::to_string(&build_gpu_uvm_document(spec)) {
        Ok(s) => s,
        Err(e) => {
            if let Some(ep_id) = &hns_endpoint_id {
                delete_endpoint(ep_id);
            }
            return Err(format!("Failed serializing HCS JSON: {e}"));
        }
    };
    let sys = match api.create_compute_system(&spec.vm_id, &doc_json, HCS_OP_TIMEOUT_MS) {
        Ok(s) => s,
        Err(e) => {
            if let Some(ep_id) = &hns_endpoint_id {
                delete_endpoint(ep_id);
            }
            return Err(e);
        }
    };

    let boot_res = (|| -> Result<String, String> {
        sys.start(HCS_OP_TIMEOUT_MS)?;
        if let Some(ep) = &spec.net_endpoint {
            match serde_json::to_string(&build_network_adapter_add_document(&ep.endpoint_id, ep)) {
                Ok(nic_json) => match sys.modify(&nic_json, HCS_OP_TIMEOUT_MS) {
                    Ok(_) => append_broker_log(
                        spec.cache_dir.as_deref(),
                        &format!(
                            "NIC attached via HcsModifyComputeSystem id={}",
                            ep.endpoint_id
                        ),
                    ),
                    Err(e) => {
                        append_broker_log(
                            spec.cache_dir.as_deref(),
                            &format!("NIC attach warning: {e}"),
                        );
                        eprintln!("[gpu-broker] NIC attach warning: {e}");
                    }
                },
                Err(e) => append_broker_log(
                    spec.cache_dir.as_deref(),
                    &format!("NIC serialize warning: {e}"),
                ),
            }
        }
        let has_lxss_lib = spec.lxss_lib_dir.is_dir();
        if has_lxss_lib {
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
        } else {
            if let Err(e) = attach_mirrored_gpu(&sys) {
                let msg = format!("GPU mirror attach skipped/failed (no lxss_lib_dir): {e}");
                append_broker_log(spec.cache_dir.as_deref(), &msg);
                eprintln!("[gpu-broker] {msg}");
            }
            let msg = format!(
                "nvlib Plan9 attach skipped: '{}' does not exist",
                spec.lxss_lib_dir.display()
            );
            append_broker_log(spec.cache_dir.as_deref(), &msg);
            eprintln!("[gpu-broker] {msg}");
        }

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
            memory_mib: spec.memory_mib,
            cpus: spec.cpus,
            hns_endpoint_id,
            api,
            system: sys,
            attached_scsi: HashMap::new(),
            next_scsi_lun: 0,
        }),
        Err(err) => {
            if let Err(te) = sys.terminate() {
                eprintln!("[gpu-broker] cleanup terminate warning: {te}");
            }
            if let Some(ep_id) = &hns_endpoint_id {
                delete_endpoint(ep_id);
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
    let mut last_err = String::new();
    let mut stream_opt = None;
    for attempt in 0..5 {
        match connect_client(pipe_path, CLIENT_TIMEOUT_MS) {
            Ok(s) => {
                stream_opt = Some(s);
                break;
            }
            Err(e) => {
                let transient_not_found = e.contains("failed (2)");
                last_err = e;
                if transient_not_found && attempt < 4 {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    continue;
                }
                break;
            }
        }
    }
    let Some(mut stream) = stream_opt else {
        return Err(format!(
            "Could not connect to TinboxGpuBroker ('{pipe_path}'): {last_err}. \
             Install and start the optional helper once with `tinbox gpu install-service`."
        ));
    };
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
            let requested_mem = memory_mib.clamp(512, 262_144);
            if let Some(existing) = active_vm.as_ref() {
                if existing.is_running() {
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
                    *active_vm = Some(vm);
                    resp
                }
                Err(message) => GpuBrokerResponse::Error { message },
            }
        }
        GpuBrokerRequest::AttachScsiVhdx {
            vhdx_path,
            read_only,
        } => {
            let Some(vm) = active_vm.as_mut() else {
                return GpuBrokerResponse::Error {
                    message: "GPU UtilityVM is not running".to_owned(),
                };
            };
            if !vm.is_running() {
                return GpuBrokerResponse::Error {
                    message: "GPU UtilityVM is not running".to_owned(),
                };
            }
            let path = Path::new(&vhdx_path);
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
            if let Err(e) = vm.api.grant_vm_access(&vm.vm_id, &vhdx_path) {
                eprintln!("[gpu-broker] grant_vm_access(vhdx) warning: {e}");
            }
            let doc_json =
                match serde_json::to_string(&build_scsi_vhdx_add_document(lun, path, read_only)) {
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
    // Keep one listening pipe instance alive at all times so back-to-back clients never hit ERROR_FILE_NOT_FOUND (2).
    let mut next_srv = NamedPipeServer::create_instance(pipe_path, &sddl)?;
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
        match reader.read_line(&mut line) {
            Ok(0) => {}
            Ok(_) => {
                let resp = match serde_json::from_str::<GpuBrokerRequest>(line.trim()) {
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
                drop(stream);
            }
            Err(e) => {
                let resp = GpuBrokerResponse::Error {
                    message: format!("Broker read error: {e}"),
                };
                let mut stream = reader.into_inner();
                if let Ok(mut out) = serde_json::to_string(&resp) {
                    out.push('\n');
                    if let Err(we) = stream.write_all(out.as_bytes()) {
                        eprintln!("[gpu-broker] write warning: {we}");
                    }
                    if let Err(fe) = stream.flush() {
                        eprintln!("[gpu-broker] flush warning: {fe}");
                    }
                }
                drop(stream);
            }
        }
        if stop_flag.load(Ordering::SeqCst) {
            break;
        }
        next_srv = match next_instance {
            Ok(s) => s,
            Err(_) => NamedPipeServer::create_instance(pipe_path, &sddl)?,
        };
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

        let scsi_req = GpuBrokerRequest::AttachScsiVhdx {
            vhdx_path: r"D:\tinbox\.cache\gpu_volumes\models.vhdx".to_owned(),
            read_only: false,
        };
        let enc_s = serde_json::to_string(&scsi_req).unwrap();
        let dec_s: GpuBrokerRequest = serde_json::from_str(&enc_s).unwrap();
        assert_eq!(dec_s, scsi_req);

        let scsi_resp = GpuBrokerResponse::ScsiAttached {
            lun: 0,
            already_attached: false,
        };
        let enc_r = serde_json::to_string(&scsi_resp).unwrap();
        let dec_r: GpuBrokerResponse = serde_json::from_str(&enc_r).unwrap();
        assert_eq!(dec_r, scsi_resp);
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

        let th = std::thread::spawn(move || run_broker_server(&pipe_srv, &root, &sid, stop_srv));
        std::thread::sleep(std::time::Duration::from_millis(60));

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
    fn stage_arm64_boot_dir_copies_and_skips_unchanged_files() {
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let root =
            std::env::temp_dir().join(format!("tinbox_gpu_boot_stage_{}_{ns}", std::process::id()));
        let src_dir = root.join("src");
        let cache_dir = root.join("cache");
        std::fs::create_dir_all(&src_dir).unwrap();
        let kernel = src_dir.join("kernel-gpu-arm64.bin");
        let initrd = src_dir.join("gpu_vm_initrd.img");
        std::fs::write(&kernel, b"KERNEL_V1").unwrap();
        std::fs::write(&initrd, b"INITRD_V1").unwrap();

        let (boot_dir, staged_k, staged_i) =
            stage_arm64_boot_dir(&kernel, &initrd, &cache_dir).unwrap();
        assert_eq!(boot_dir, cache_dir.join("gpu_vm_boot"));
        assert_eq!(staged_k, boot_dir.join("kernel-gpu-arm64.bin"));
        assert_eq!(staged_i, boot_dir.join("gpu_vm_initrd.img"));
        assert_eq!(std::fs::read(&staged_k).unwrap(), b"KERNEL_V1");
        assert_eq!(std::fs::read(&staged_i).unwrap(), b"INITRD_V1");

        // Second call with unchanged files succeeds without altering content.
        let mtime_before = std::fs::metadata(&staged_k).unwrap().modified().unwrap();
        let _ = stage_arm64_boot_dir(&kernel, &initrd, &cache_dir).unwrap();
        let mtime_after = std::fs::metadata(&staged_k).unwrap().modified().unwrap();
        assert_eq!(mtime_before, mtime_after);

        // Updating source updates the staged copy.
        std::fs::write(&kernel, b"KERNEL_V2_LONGER").unwrap();
        let _ = stage_arm64_boot_dir(&kernel, &initrd, &cache_dir).unwrap();
        assert_eq!(std::fs::read(&staged_k).unwrap(), b"KERNEL_V2_LONGER");

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn vm_ready_current_memory_mib_defaults_to_zero_for_older_payloads() {
        let old = r#"{"status":"vm_ready","vm_id":"v1","runtime_id":"r1","reused":true}"#;
        let dec: GpuBrokerResponse = serde_json::from_str(old).unwrap();
        assert_eq!(
            dec,
            GpuBrokerResponse::VmReady {
                vm_id: "v1".to_owned(),
                runtime_id: "r1".to_owned(),
                reused: true,
                current_memory_mib: 0,
            }
        );
    }
}
