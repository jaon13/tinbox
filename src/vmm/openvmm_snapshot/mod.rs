//! Non-interactive OpenVMM `v0.6.0` snapshot save & restore orchestration via `--rpc` (`ttrpc`).
//!
//! Uses only snapshot-capable OpenVMM devices (16550 COM1 serial over `AF_UNIX` +
//! VMBus `StorVsp` `SCSIDisk` for read-only EROFS rootfs). Keeps saved snapshot directories
//! immutable by cloning `manifest.bin`, `state.bin`, and `memory.bin` into a temporary
//! scratch directory before each restore (unless `--keep-inplace` is explicitly requested).

mod relay;
mod restore;
mod rpc_process;
mod save;
mod vhd1;

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub use restore::restore_openvmm_snapshot;
pub use save::save_openvmm_snapshot;
pub use vhd1::{
    build_fixed_vhd1_footer, build_snapshot_cmdline, utc_now_iso8601, write_fixed_vhd1_from_raw,
};

/// Default marker emitted by the guest shell when ready to be paused and snapshotted.
pub const DEFAULT_READY_MARKER: &str = "[WHPX-SNAP-READY]";
/// Default wake line sent over COM1 immediately after `RestoreVM`.
pub const DEFAULT_RESTORE_SEND_LINE: &str = "whpx-restore-ok";
/// Marker emitted by the guest shell after waking from `read LINE` post-restore.
pub const RESTORE_OK_MARKER: &str = "[WHPX-RESTORE-OK]";
/// Metadata file written inside every saved snapshot directory.
pub const SNAPSHOT_META_FILENAME: &str = "whpx_snapshot_meta.json";

/// Configuration for [`save_openvmm_snapshot`].
#[derive(Debug, Clone)]
pub struct SnapshotSaveConfig {
    pub openvmm_bin: PathBuf,
    pub kernel_path: PathBuf,
    pub rootfs_erofs_path: PathBuf,
    pub image_ref: String,
    pub out_dir: PathBuf,
    pub cpus: u32,
    pub memory_mib: u64,
    pub ready_marker: String,
    pub timeout_ms: u64,
    pub stream_console: bool,
}

/// Configuration for [`restore_openvmm_snapshot`].
#[derive(Debug, Clone)]
pub struct SnapshotRestoreConfig {
    pub openvmm_bin: PathBuf,
    pub snapshot_dir: PathBuf,
    pub keep_inplace: bool,
    pub send_line: String,
    pub timeout_ms: u64,
    pub stream_console: bool,
}

/// Persistent metadata stored in `<snapshot_dir>/whpx_snapshot_meta.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotMetadata {
    pub schema_version: u32,
    pub snapshot_id: String,
    pub image_ref: String,
    pub cpus: u32,
    pub memory_mib: u64,
    pub kernel_path: String,
    pub disk_path: String,
    pub disk_format: String,
    pub cmdline: String,
    pub ready_marker: String,
    pub created_at_utc: String,
    pub save_ms: f64,
    pub boot_to_ready_ms: f64,
    pub state_bytes: u64,
    pub manifest_bytes: u64,
    pub memory_bytes: u64,
    pub memory_sha256: String,
}

/// Structured result returned by [`save_openvmm_snapshot`].
#[derive(Debug, Clone, Serialize)]
pub struct SnapshotSaveReport {
    pub succeeded: bool,
    pub snapshot_dir: String,
    pub snapshot_id: String,
    pub image_ref: String,
    pub cpus: u32,
    pub memory_mib: u64,
    pub disk_format: String,
    pub disk_path: String,
    pub ready_marker: String,
    pub created_at_utc: String,
    pub rpc_connect_ms: f64,
    pub create_vm_ms: f64,
    pub boot_to_ready_ms: f64,
    pub pause_vm_ms: f64,
    pub save_ms: f64,
    pub teardown_ms: f64,
    pub total_wall_ms: f64,
    pub state_bytes: u64,
    pub manifest_bytes: u64,
    pub memory_bytes: u64,
    pub memory_sha256: String,
    pub console_output: String,
}

/// Structured timing breakdown for [`restore_openvmm_snapshot`].
#[derive(Debug, Clone, Serialize)]
pub struct SnapshotRestoreTimingsMs {
    pub clone_ms: f64,
    pub rpc_connect_ms: f64,
    pub restore_vm_ms: f64,
    pub first_post_restore_tx_ms: f64,
    pub total_wall_ms: f64,
}

/// Structured result returned by [`restore_openvmm_snapshot`].
#[derive(Debug, Clone, Serialize)]
pub struct SnapshotRestoreReport {
    pub succeeded: bool,
    pub snapshot_dir: String,
    pub snapshot_id: String,
    pub image_ref: String,
    pub cpus: u32,
    pub memory_mib: u64,
    pub disk_format: String,
    pub keep_inplace: bool,
    pub restore_ok_observed: bool,
    pub guest_exit_code: Option<i32>,
    pub openvmm_exit_code: Option<i32>,
    pub template_memory_sha256_before: String,
    pub template_memory_sha256_after: String,
    pub template_memory_sha256_unchanged: bool,
    pub clone_ms: f64,
    pub rpc_connect_ms: f64,
    pub restore_vm_ms: f64,
    pub first_post_restore_tx_ms: f64,
    pub total_wall_ms: f64,
    pub timings_ms: SnapshotRestoreTimingsMs,
    pub console_output: String,
    pub error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::vhd1::format_unix_secs_iso8601;
    use super::*;

    #[test]
    fn builds_valid_fixed_vhd1_footer_and_checksum() {
        let raw_size = 10 * 1024 * 1024 + 100; // non-512-aligned
        let footer = build_fixed_vhd1_footer(raw_size);
        assert_eq!(&footer[0..8], b"conectix");
        assert_eq!(
            u32::from_be_bytes([footer[8], footer[9], footer[10], footer[11]]),
            2
        );
        assert_eq!(
            u32::from_be_bytes([footer[12], footer[13], footer[14], footer[15]]),
            0x0001_0000
        );
        assert_eq!(
            u64::from_be_bytes([
                footer[16], footer[17], footer[18], footer[19], footer[20], footer[21], footer[22],
                footer[23]
            ]),
            u64::MAX
        );
        assert_eq!(
            u32::from_be_bytes([footer[60], footer[61], footer[62], footer[63]]),
            2
        );

        // Verify one's-complement checksum matches spec.
        let stored = u32::from_be_bytes([footer[64], footer[65], footer[66], footer[67]]);
        let mut copy = footer;
        copy[64..68].fill(0);
        let sum: u32 = copy.iter().map(|&b| u32::from(b)).sum();
        assert_eq!(stored, !sum);
    }

    #[test]
    fn formats_utc_iso8601_epoch_and_known_date() {
        assert_eq!(format_unix_secs_iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(
            format_unix_secs_iso8601(1_735_689_600),
            "2025-01-01T00:00:00Z"
        );
    }

    #[test]
    fn builds_snapshot_cmdline_with_tty_s0_and_sda() {
        let cmd = build_snapshot_cmdline("[WHPX-SNAP-READY]");
        assert!(cmd.contains("console=ttyS0"));
        assert!(cmd.contains("root=/dev/sda"));
        assert!(cmd.contains("rootfstype=erofs"));
        assert!(cmd.contains("whpx.sh="));
    }
}
