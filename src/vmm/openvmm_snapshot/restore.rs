//! OpenVMM snapshot restore orchestration (`RestoreVM` -> COM1 wake -> exit verification).

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use super::relay::{next_temp_id, Com1Relay, TempDirGuard, TempFileGuard};
use super::rpc_process::{build_vm_config, teardown_rpc_cleanly, OpenVmmRpcProcess};
use super::{
    SnapshotMetadata, SnapshotRestoreConfig, SnapshotRestoreReport, SnapshotRestoreTimingsMs,
    RESTORE_OK_MARKER, SNAPSHOT_META_FILENAME,
};
use crate::oci::pull::sha256_hex_file;
use crate::vmm::openvmm_rpc::DiskType;
use crate::vmm::runner::parse_guest_exit_code;

fn clone_snapshot_dir(src_dir: &Path, dst_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dst_dir).map_err(|e| {
        format!(
            "Failed creating restore scratch directory '{}': {e}",
            dst_dir.display()
        )
    })?;
    for name in ["manifest.bin", "state.bin", "memory.bin"] {
        let src = src_dir.join(name);
        let dst = dst_dir.join(name);
        fs::copy(&src, &dst).map_err(|e| {
            format!(
                "Failed cloning snapshot file '{}' -> '{}': {e}",
                src.display(),
                dst.display()
            )
        })?;
    }
    Ok(())
}

fn load_snapshot_metadata(snapshot_dir: &Path) -> Result<SnapshotMetadata, String> {
    let meta_path = snapshot_dir.join(SNAPSHOT_META_FILENAME);
    let raw = fs::read_to_string(&meta_path)
        .map_err(|e| format!("Failed reading '{}': {e}", meta_path.display()))?;
    serde_json::from_str(&raw).map_err(|e| format!("Failed parsing '{}': {e}", meta_path.display()))
}

/// Restores a saved OpenVMM snapshot via `--rpc` `RestoreVM`, wakes the guest over COM1,
/// verifies `[WHPX-RESTORE-OK]` + guest exit code, and leaves the template directory immutable
/// unless `keep_inplace` is true.
pub fn restore_openvmm_snapshot(
    cfg: &SnapshotRestoreConfig,
) -> Result<SnapshotRestoreReport, String> {
    if !cfg.openvmm_bin.is_file() {
        return Err(format!(
            "OpenVMM binary '{}' not found",
            cfg.openvmm_bin.display()
        ));
    }
    let meta = load_snapshot_metadata(&cfg.snapshot_dir)?;
    let disk_type = DiskType::parse(&meta.disk_format).unwrap_or(DiskType::Physical);
    let template_mem_path = cfg.snapshot_dir.join("memory.bin");
    let template_sha_before = sha256_hex_file(&template_mem_path)?;

    let t_wall = Instant::now();

    let (pid, seq) = next_temp_id();
    let temp_dir = std::env::temp_dir();

    let (restore_src_dir, scratch_guard, clone_ms) = if cfg.keep_inplace {
        (cfg.snapshot_dir.clone(), None, 0.0)
    } else {
        let t_clone = Instant::now();
        let scratch = temp_dir.join(format!("whpx_snap_rst_{pid}_{seq}"));
        let guard = TempDirGuard::new(scratch.clone());
        clone_snapshot_dir(&cfg.snapshot_dir, &scratch)?;
        (
            scratch,
            Some(guard),
            t_clone.elapsed().as_secs_f64() * 1000.0,
        )
    };

    let rpc_sock_guard = TempFileGuard::new(temp_dir.join(format!("whpx_rrpc_{pid}_{seq}.sock")));
    let com1_sock_path = temp_dir.join(format!("whpx_rcom1_{pid}_{seq}.sock"));
    let log_path = temp_dir.join(format!("whpx_rsnap_{pid}_{seq}.log"));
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
        meta.memory_mib,
        None,
        meta.cpus,
        Path::new(&meta.disk_path),
        disk_type,
        relay.socket_path(),
        Path::new(&meta.kernel_path),
        &meta.cmdline,
    );

    let t_restore = Instant::now();
    let restored_id = client.restore_vm(
        &restore_src_dir,
        &vm_cfg,
        Some(&meta.snapshot_id),
        true,
        cfg.timeout_ms,
    )?;
    let restore_vm_ms = t_restore.elapsed().as_secs_f64() * 1000.0;

    let t_tx = Instant::now();
    relay.send_line(&cfg.send_line, timeout)?;
    let restore_ok_observed = relay.wait_for_substring(RESTORE_OK_MARKER, timeout)?;
    let first_post_restore_tx_ms = t_tx.elapsed().as_secs_f64() * 1000.0;

    let rem_exit = timeout
        .checked_sub(t_tx.elapsed())
        .unwrap_or(Duration::from_millis(500));
    let _saw_exit = relay.wait_for_substring("[WHPX-CTR-EXIT]", rem_exit)?;

    // Guest reboots after printing [WHPX-CTR-EXIT]; with GuestPowerAction::Exit(0),
    // openvmm.exe exits cleanly on its own. Fall back to explicit TeardownVM + Quit.
    let openvmm_exit_code = if let Some(code) = proc.wait_exit_bounded(Duration::from_millis(1_500))
    {
        drop(client);
        Some(code)
    } else {
        teardown_rpc_cleanly(client, &mut proc, cfg.timeout_ms);
        proc.exited_code
    };

    let console_output = relay.finish();
    drop(proc);
    drop(rpc_sock_guard);
    drop(scratch_guard);

    let total_wall_ms = t_wall.elapsed().as_secs_f64() * 1000.0;
    let template_sha_after = sha256_hex_file(&template_mem_path)?;
    let template_unchanged = template_sha_before == template_sha_after;
    let guest_exit_code = parse_guest_exit_code(&console_output);

    let error = if restored_id != meta.snapshot_id {
        Some(format!(
            "Restored snapshot_id '{}' != expected '{}'",
            restored_id, meta.snapshot_id
        ))
    } else if !restore_ok_observed {
        Some(format!(
            "Did not observe '{RESTORE_OK_MARKER}' on COM1 after restore"
        ))
    } else if guest_exit_code != Some(0) {
        Some(format!(
            "Unexpected guest exit code after restore: {guest_exit_code:?}"
        ))
    } else {
        None
    };

    let succeeded = error.is_none();
    Ok(SnapshotRestoreReport {
        succeeded,
        snapshot_dir: cfg.snapshot_dir.to_string_lossy().into_owned(),
        snapshot_id: restored_id,
        image_ref: meta.image_ref,
        cpus: meta.cpus,
        memory_mib: meta.memory_mib,
        disk_format: meta.disk_format,
        keep_inplace: cfg.keep_inplace,
        restore_ok_observed,
        guest_exit_code,
        openvmm_exit_code,
        template_memory_sha256_before: template_sha_before,
        template_memory_sha256_after: template_sha_after,
        template_memory_sha256_unchanged: template_unchanged,
        clone_ms,
        rpc_connect_ms,
        restore_vm_ms,
        first_post_restore_tx_ms,
        total_wall_ms,
        timings_ms: SnapshotRestoreTimingsMs {
            clone_ms,
            rpc_connect_ms,
            restore_vm_ms,
            first_post_restore_tx_ms,
            total_wall_ms,
        },
        console_output,
        error,
    })
}
