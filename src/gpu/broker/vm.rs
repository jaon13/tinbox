//! Persistent HCS GPU-PV UtilityVM lifecycle, Plan9/NIC/GPU attachment, and smoke probe.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::super::hcn::{delete_endpoint, try_create_gpu_endpoint};
use super::super::hcs_ffi::{HcsApi, HcsComputeSystem};
use super::super::hcs_schema::{build_gpu_uvm_document, build_plan9_share_add_document, GpuVmSpec};
use super::devices::{attach_mirrored_gpu, attach_vm_devices};
use super::protocol::{GpuProbeReport, CLIENT_TIMEOUT_MS};
use crate::win_pipe::NamedPipeServer;

pub(super) const HCS_OP_TIMEOUT_MS: u32 = 15_000;
static VM_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) struct ActiveGpuVm {
    pub(super) vm_id: String,
    pub(super) runtime_id: String,
    pub(super) memory_mib: u64,
    #[allow(dead_code)]
    pub(super) cpus: u32,
    pub(super) cache_dir: Option<PathBuf>,
    pub(super) last_active_at: Instant,
    hns_endpoint_id: Option<String>,
    pub(super) api: Arc<HcsApi>,
    pub(super) system: HcsComputeSystem,
    pub(super) attached_scsi: HashMap<String, u32>,
    pub(super) next_scsi_lun: u32,
}

impl ActiveGpuVm {
    pub(super) fn is_running(&self) -> bool {
        let Ok(Some(props)) = self.system.get_properties(None, CLIENT_TIMEOUT_MS) else {
            return false;
        };
        serde_json::from_str::<Value>(&props)
            .ok()
            .and_then(|v| v.get("State").and_then(Value::as_str).map(str::to_owned))
            .is_some_and(|s| s.eq_ignore_ascii_case("Running"))
    }

    pub(super) fn terminate_quietly(&self) {
        if let Err(err) = self.system.terminate() {
            eprintln!("[gpu-broker] terminate warning for '{}': {err}", self.vm_id);
        }
        if let Some(ep_id) = &self.hns_endpoint_id {
            delete_endpoint(ep_id);
        }
    }
}

pub(super) fn generate_vm_guid() -> String {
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

pub(super) fn append_broker_log(cache_dir: Option<&Path>, msg: &str) {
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

pub(super) fn start_persistent_gpu_vm(spec: &mut GpuVmSpec) -> Result<ActiveGpuVm, String> {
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

    let boot_res = attach_vm_devices(&sys, spec);
    match boot_res {
        Ok(runtime_id) => Ok(ActiveGpuVm {
            vm_id: spec.vm_id.clone(),
            runtime_id,
            memory_mib: spec.memory_mib,
            cpus: spec.cpus,
            cache_dir: spec.cache_dir.clone(),
            last_active_at: Instant::now(),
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

#[cfg(test)]
mod tests {
    use super::*;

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

        let mtime_before = std::fs::metadata(&staged_k).unwrap().modified().unwrap();
        let _ = stage_arm64_boot_dir(&kernel, &initrd, &cache_dir).unwrap();
        let mtime_after = std::fs::metadata(&staged_k).unwrap().modified().unwrap();
        assert_eq!(mtime_before, mtime_after);

        std::fs::write(&kernel, b"KERNEL_V2_LONGER").unwrap();
        let _ = stage_arm64_boot_dir(&kernel, &initrd, &cache_dir).unwrap();
        assert_eq!(std::fs::read(&staged_k).unwrap(), b"KERNEL_V2_LONGER");

        std::fs::remove_dir_all(&root).unwrap();
    }
}
