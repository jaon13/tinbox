//! Post-start HCS device attachment (NIC, GPU mirror, Plan9 shares) for GPU-PV UtilityVMs.

use std::path::PathBuf;

use serde_json::Value;

use super::super::hcs_ffi::HcsComputeSystem;
use super::super::hcs_schema::{
    build_gpu_mirror_modify_document, build_gpu_mirror_modify_document_v27,
    build_network_adapter_add_document, build_plan9_share_add_document, GpuVmSpec,
    GPU_HOST_DRIVE_BASE_PORT,
};
use super::vm::{append_broker_log, HCS_OP_TIMEOUT_MS};

pub(super) fn attach_mirrored_gpu(sys: &HcsComputeSystem) -> Result<(), String> {
    let v27_json = serde_json::to_string(&build_gpu_mirror_modify_document_v27(true, true, true))
        .map_err(|e| format!("Failed serializing GPU v2.7 modify JSON: {e}"))?;
    if sys.modify(&v27_json, HCS_OP_TIMEOUT_MS).is_ok() {
        return Ok(());
    }
    let fallback_json = serde_json::to_string(&build_gpu_mirror_modify_document(true))
        .map_err(|e| format!("Failed serializing GPU modify JSON: {e}"))?;
    sys.modify(&fallback_json, HCS_OP_TIMEOUT_MS).map(|_| ())
}

fn attach_plan9_share(
    sys: &HcsComputeSystem,
    name: &str,
    path: &std::path::Path,
    port: u32,
    read_only: bool,
) -> Result<(), String> {
    let json = serde_json::to_string(&build_plan9_share_add_document(
        name, name, path, port, read_only,
    ))
    .map_err(|e| format!("Failed serializing {name} Plan9 JSON: {e}"))?;
    sys.modify(&json, HCS_OP_TIMEOUT_MS)
        .map_err(|e| format!("{name} Plan9 attach failed: {e}"))?;
    Ok(())
}

pub(super) fn attach_vm_devices(
    sys: &HcsComputeSystem,
    spec: &GpuVmSpec,
) -> Result<String, String> {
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

    if spec.lxss_lib_dir.is_dir() {
        attach_mirrored_gpu(sys).map_err(|e| format!("GPU mirror attach failed: {e}"))?;
        attach_plan9_share(sys, "nvlib", &spec.lxss_lib_dir, 50001, true)?;
    } else {
        if let Err(e) = attach_mirrored_gpu(sys) {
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
        attach_plan9_share(sys, "tinbox_cache", cache, 50002, false)?;
    }
    if let Some(drivers) = &spec.drivers_dir {
        if drivers.is_dir() {
            attach_plan9_share(sys, "nvdrivers", drivers, 50003, true)?;
        }
    }
    if let Some(pkg_lib) = &spec.wsl_pkg_lib_dir {
        if pkg_lib.is_dir() {
            attach_plan9_share(sys, "nvlib_pkg", pkg_lib, 50004, true)?;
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
        if let Err(e) = attach_plan9_share(sys, &tag, &host_root, port, false) {
            eprintln!("[gpu-broker] {e}");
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
}
