//! OpenVMM snapshot save orchestration (`CreateVM` -> boot to marker -> `PauseVM` -> `SaveVM`).

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::relay::{next_temp_id, Com1Relay, TempFileGuard};
use super::rpc_process::{build_vm_config, teardown_rpc_cleanly, OpenVmmRpcProcess};
use super::vhd1::{build_snapshot_cmdline, utc_now_iso8601};
use super::{SnapshotMetadata, SnapshotSaveConfig, SnapshotSaveReport, SNAPSHOT_META_FILENAME};
use crate::oci::pull::sha256_hex_file;
use crate::vmm::openvmm_rpc::DiskType;

fn validate_save_config(cfg: &SnapshotSaveConfig) -> Result<PathBuf, String> {
    if !cfg.openvmm_bin.is_file() {
        return Err(format!(
            "OpenVMM binary '{}' not found",
            cfg.openvmm_bin.display()
        ));
    }
    if !cfg.kernel_path.is_file() {
        return Err(format!(
            "OpenVMM kernel '{}' not found",
            cfg.kernel_path.display()
        ));
    }
    if !cfg.rootfs_erofs_path.is_file() {
        return Err(format!(
            "EROFS rootfs '{}' not found",
            cfg.rootfs_erofs_path.display()
        ));
    }
    if cfg.cpus == 0 || cfg.cpus > 64 {
        return Err(format!("Invalid --cpus {}: expected 1..=64", cfg.cpus));
    }
    if cfg.memory_mib < 64 || cfg.memory_mib > 65_536 {
        return Err(format!(
            "Invalid --memory {} MiB: expected 64..=65536",
            cfg.memory_mib
        ));
    }
    if cfg.ready_marker.is_empty() || cfg.ready_marker.contains('\'') {
        return Err("Invalid --ready-marker: must be non-empty without single quotes".to_owned());
    }
    if cfg.out_dir.exists() {
        return Err(format!(
            "Snapshot output directory '{}' already exists (OpenVMM SaveVM requires a fresh path)",
            cfg.out_dir.display()
        ));
    }
    let abs_out = if cfg.out_dir.is_absolute() {
        cfg.out_dir.clone()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("Failed resolving current directory: {e}"))?
            .join(&cfg.out_dir)
    };
    let parent = abs_out.parent().ok_or_else(|| {
        format!(
            "Snapshot output directory '{}' has no parent directory",
            abs_out.display()
        )
    })?;
    fs::create_dir_all(parent).map_err(|e| {
        format!(
            "Failed creating parent directory '{}': {e}",
            parent.display()
        )
    })?;
    Ok(abs_out)
}

/// Boots an OpenVMM container via `--rpc`, pauses on `ready_marker`, saves a snapshot,
/// writes `whpx_snapshot_meta.json`, and cleans up all temporary files and processes.
pub fn save_openvmm_snapshot(cfg: &SnapshotSaveConfig) -> Result<SnapshotSaveReport, String> {
    let t_wall = Instant::now();
    let abs_out = validate_save_config(cfg)?;
    let out_parent = abs_out
        .parent()
        .ok_or_else(|| "Snapshot output directory has no parent".to_owned())?;

    let (pid, seq) = next_temp_id();
    let temp_dir = std::env::temp_dir();
    // Place RAM backing file on the SAME filesystem as `--out`, outside `--out`,
    // because OpenVMM hard-links it into `<out>/memory.bin`.
    let ram_guard = TempFileGuard::new(out_parent.join(format!(".whpx_ram_{pid}_{seq}.bin")));
    let rpc_sock_guard = TempFileGuard::new(temp_dir.join(format!("whpx_rpc_{pid}_{seq}.sock")));
    let com1_sock_path = temp_dir.join(format!("whpx_com1_{pid}_{seq}.sock"));
    let log_path = temp_dir.join(format!("whpx_snap_{pid}_{seq}.log"));

    let disk_type = DiskType::Physical;
    let disk_path = cfg.rootfs_erofs_path.clone();
    let cmdline = build_snapshot_cmdline(&cfg.ready_marker);
    let timeout = Duration::from_millis(cfg.timeout_ms);

    let relay = Com1Relay::start(com1_sock_path, timeout, cfg.stream_console)?;

    let t_rpc = Instant::now();
    let (mut proc, mut client) = OpenVmmRpcProcess::spawn_and_connect(
        &cfg.openvmm_bin,
        rpc_sock_guard.path(),
        log_path,
        timeout,
    )?;
    let rpc_connect_ms = t_rpc.elapsed().as_secs_f64() * 1000.0;

    let vm_cfg = build_vm_config(
        cfg.memory_mib,
        Some(ram_guard.path()),
        cfg.cpus,
        &disk_path,
        disk_type,
        relay.socket_path(),
        &cfg.kernel_path,
        &cmdline,
    );

    let t_create = Instant::now();
    client.create_vm(&vm_cfg, "tinbox-snapshot-save", cfg.timeout_ms)?;
    let create_vm_ms = t_create.elapsed().as_secs_f64() * 1000.0;

    let t_boot = Instant::now();
    client.resume_vm(cfg.timeout_ms)?;
    let saw_marker = relay.wait_for_substring(&cfg.ready_marker, timeout)?;
    let boot_to_ready_ms = t_boot.elapsed().as_secs_f64() * 1000.0;
    if !saw_marker {
        let log_tail = proc.read_log_tail();
        teardown_rpc_cleanly(client, &mut proc, cfg.timeout_ms);
        let console_out = relay.finish();
        return Err(format!(
            "Timed out waiting for ready marker '{}' on COM1 (console='{}', log='{}')",
            cfg.ready_marker,
            console_out.trim(),
            log_tail
        ));
    }

    let t_pause = Instant::now();
    client.pause_vm(cfg.timeout_ms)?;
    let pause_vm_ms = t_pause.elapsed().as_secs_f64() * 1000.0;

    let t_save = Instant::now();
    let save_res = client.save_vm(&abs_out, cfg.timeout_ms);
    let save_ms = t_save.elapsed().as_secs_f64() * 1000.0;

    let t_teardown = Instant::now();
    teardown_rpc_cleanly(client, &mut proc, cfg.timeout_ms);
    let teardown_ms = t_teardown.elapsed().as_secs_f64() * 1000.0;
    let console_output = relay.finish();
    drop(proc);

    let snapshot_id = save_res?;
    // Remove temporary RAM backing file and RPC socket now that OpenVMM exited.
    drop(ram_guard);
    drop(rpc_sock_guard);

    let state_bytes = fs::metadata(abs_out.join("state.bin"))
        .map(|m| m.len())
        .map_err(|e| format!("Snapshot missing state.bin: {e}"))?;
    let manifest_bytes = fs::metadata(abs_out.join("manifest.bin"))
        .map(|m| m.len())
        .map_err(|e| format!("Snapshot missing manifest.bin: {e}"))?;
    let memory_path = abs_out.join("memory.bin");
    let memory_bytes = fs::metadata(&memory_path)
        .map(|m| m.len())
        .map_err(|e| format!("Snapshot missing memory.bin: {e}"))?;
    let memory_sha256 = sha256_hex_file(&memory_path)?;
    let created_at_utc = utc_now_iso8601();

    let meta = SnapshotMetadata {
        schema_version: 1,
        snapshot_id: snapshot_id.clone(),
        image_ref: cfg.image_ref.clone(),
        cpus: cfg.cpus,
        memory_mib: cfg.memory_mib,
        kernel_path: cfg.kernel_path.to_string_lossy().into_owned(),
        disk_path: disk_path.to_string_lossy().into_owned(),
        disk_format: disk_type.as_str().to_owned(),
        cmdline,
        ready_marker: cfg.ready_marker.clone(),
        created_at_utc: created_at_utc.clone(),
        save_ms,
        boot_to_ready_ms,
        state_bytes,
        manifest_bytes,
        memory_bytes,
        memory_sha256: memory_sha256.clone(),
    };
    let meta_json = serde_json::to_string_pretty(&meta)
        .map_err(|e| format!("Failed serializing snapshot metadata: {e}"))?;
    fs::write(abs_out.join(SNAPSHOT_META_FILENAME), meta_json)
        .map_err(|e| format!("Failed writing {SNAPSHOT_META_FILENAME}: {e}"))?;

    Ok(SnapshotSaveReport {
        succeeded: true,
        snapshot_dir: abs_out.to_string_lossy().into_owned(),
        snapshot_id,
        image_ref: cfg.image_ref.clone(),
        cpus: cfg.cpus,
        memory_mib: cfg.memory_mib,
        disk_format: disk_type.as_str().to_owned(),
        disk_path: disk_path.to_string_lossy().into_owned(),
        ready_marker: cfg.ready_marker.clone(),
        created_at_utc,
        rpc_connect_ms,
        create_vm_ms,
        boot_to_ready_ms,
        pause_vm_ms,
        save_ms,
        teardown_ms,
        total_wall_ms: t_wall.elapsed().as_secs_f64() * 1000.0,
        state_bytes,
        manifest_bytes,
        memory_bytes,
        memory_sha256,
        console_output,
    })
}
