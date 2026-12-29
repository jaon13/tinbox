//! MicroVM orchestrator: loads ELF64 `vmlinux`, configures WHPX + MP-Table + pluggable MMIO bus,
//! runs the container rootfs (`EROFS`), and returns structured telemetry.

mod devices;
mod run;
mod whpx_setup;

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use serde::Serialize;

use crate::settings::NetTuningConfig;
use crate::virtio::fs::{FsCacheMode, FsStats};
use crate::virtio::mmio_bus::MmioDevice;
use crate::virtio::net::NetStats;
use crate::virtio::vsock::{PortForwardRule, VsockStats};
use crate::vmm::elf_kernel::ElfKernelInfo;
use crate::vmm::vcpu_loop::ExitStats;
use crate::volume::BlockVolumeMount;

pub use devices::parse_guest_exit_code;
pub use run::run_microvm;

const DEFAULT_TIMEOUT_MS: u64 = 15_000;
const DEFAULT_MAX_EXITS: u64 = 1_000_000;

/// Extra VirtIO-MMIO device slot plugged into the microVM bus (Phase 2 `virtio-fs`, Phase 3 `vsock`/`net`).
pub struct ExtraMmioSlot {
    pub base: u64,
    pub size: u64,
    pub gsi: u32,
    pub device: Box<dyn MmioDevice>,
}

/// Host folder mount attached on `VR02` (`virtio-fs`, `0xD000_2000`, IRQ 7).
#[derive(Debug, Clone)]
pub struct FsMountConfig {
    pub host_dir: PathBuf,
    pub guest_dir: String,
    pub tag: String,
    pub cache_mode: FsCacheMode,
}

/// Runtime configuration for a `tinbox` microVM execution.
#[derive(Debug, Clone)]
pub struct VmConfig {
    pub kernel_path: PathBuf,
    pub rootfs_erofs_path: PathBuf,
    pub init_path: String,
    pub extra_cmdline_tokens: Vec<String>,
    pub fs_mounts: Vec<FsMountConfig>,
    pub block_volumes: Vec<BlockVolumeMount>,
    pub export_tar_mount: Option<(PathBuf, String)>,
    pub port_forwards: Vec<PortForwardRule>,
    pub enable_net: bool,
    pub mesh_dns: HashMap<String, Ipv4Addr>,
    pub mesh_tcp_routes: HashMap<(Ipv4Addr, u16), u16>,
    pub net_tuning: NetTuningConfig,
    pub stream_console: bool,
    pub interactive: bool,
    pub tty: bool,
    pub cols: u16,
    pub rows: u16,
    pub console_log_path: Option<PathBuf>,
    pub stop_flag: Option<Arc<AtomicBool>>,
    pub timeout_ms: u64,
    pub max_exits: u64,
}

impl VmConfig {
    /// Creates a standard EROFS container VM config with safe defaults.
    #[must_use]
    pub fn new(kernel_path: PathBuf, rootfs_erofs_path: PathBuf) -> Self {
        Self {
            kernel_path,
            rootfs_erofs_path,
            init_path: "/sbin/whpx-ctr-init".to_owned(),
            extra_cmdline_tokens: Vec::new(),
            fs_mounts: Vec::new(),
            block_volumes: Vec::new(),
            export_tar_mount: None,
            port_forwards: Vec::new(),
            enable_net: false,
            mesh_dns: HashMap::new(),
            mesh_tcp_routes: HashMap::new(),
            net_tuning: NetTuningConfig::default(),
            stream_console: true,
            interactive: false,
            tty: false,
            cols: 80,
            rows: 24,
            console_log_path: None,
            stop_flag: None,
            timeout_ms: DEFAULT_TIMEOUT_MS,
            max_exits: DEFAULT_MAX_EXITS,
        }
    }
}

/// Phase-by-phase timing breakdown in milliseconds.
#[derive(Debug, Default, Clone, Serialize)]
pub struct VmTimingsMs {
    pub load_kernel: f64,
    pub partition_setup: f64,
    pub ram_setup: f64,
    pub first_console_tx: Option<f64>,
    pub total_run: f64,
    pub total_wall: f64,
}

/// VirtIO-console (`VR00`) summary metrics.
#[derive(Debug, Default, Clone, Serialize)]
pub struct ConsoleSummary {
    pub total_reads: u64,
    pub total_writes: u64,
    pub queue_notifies: u64,
    pub tx_chunks: u64,
    pub emerg_writes: u64,
    pub queue_errors: u64,
    pub tx_bytes_len: usize,
    pub max_status_seen: u32,
}

/// VirtIO-blk (`VR01`) summary metrics.
#[derive(Debug, Default, Clone, Serialize)]
pub struct BlkSummary {
    pub capacity_sectors: u64,
    pub read_only: bool,
    pub total_reads: u64,
    pub total_writes: u64,
    pub queue_notifies: u64,
    pub read_ops: u64,
    pub write_ops: u64,
    pub bytes_read: u64,
    pub bytes_written: u64,
    pub io_errors: u64,
    pub max_status_seen: u32,
}

/// IOAPIC summary metrics.
#[derive(Debug, Default, Clone, Serialize)]
pub struct IoApicSummary {
    pub mmio_reads: u64,
    pub mmio_writes: u64,
    pub irq_injected: u64,
    pub irq_masked: u64,
    pub irq_errors: u64,
    pub eoi_count: u64,
}

/// Complete structured report produced by [`run_microvm`].
#[derive(Debug, Clone, Serialize)]
pub struct VmRunReport {
    pub succeeded: bool,
    pub guest_exit_code: Option<i32>,
    pub stop_reason: String,
    pub error: Option<String>,
    pub kernel_path: String,
    pub rootfs_path: String,
    pub cmdline: String,
    pub elf_kernel: Option<ElfKernelInfo>,
    pub final_rip: Option<String>,
    pub timings_ms: VmTimingsMs,
    pub exit_stats: ExitStats,
    pub virtio_console: ConsoleSummary,
    pub virtio_blk: BlkSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub virtio_fs: Option<FsStats>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub virtio_vsock: Option<VsockStats>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub virtio_net: Option<NetStats>,
    pub ioapic: IoApicSummary,
    pub console_output: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_guest_exit_code_marker() {
        let out = "3.21.3\nHELLO_FROM_WHPX_CTR\n[WHPX-CTR-EXIT] code=0\n";
        assert_eq!(parse_guest_exit_code(out), Some(0));
        let fail = "oops\n[WHPX-CTR-EXIT] code=42\n";
        assert_eq!(parse_guest_exit_code(fail), Some(42));
        assert_eq!(parse_guest_exit_code("no marker here"), None);
    }
}
