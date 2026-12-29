//! WHPX vCPU execution loop, exit dispatch, `WHvCancelRunVirtualProcessor` watchdog,
//! and low-latency async wakeup pacer for `virtio-vsock` / `virtio-net`.

mod dispatch;
mod waker_pacer;
mod watchdog;

use std::collections::BTreeMap;

use serde::Serialize;

pub use dispatch::run_vcpu_loop;
pub use waker_pacer::{AsyncPacer, VcpuWaker, WakerAttachGuard};
pub use watchdog::CancelWatchdog;

/// Aggregated VM exit counters captured across a microVM run.
#[derive(Debug, Default, Clone, Serialize)]
pub struct ExitStats {
    pub total_exits: u64,
    pub io_port_exits: u64,
    pub mmio_exits: u64,
    pub msr_exits: u64,
    pub cpuid_exits: u64,
    pub halt_exits: u64,
    pub async_wakeups: u64,
    pub other_exits: u64,
    pub emul_failures: u64,
    pub io_reads: u64,
    pub io_writes: u64,
    pub other_mmio_reads: u64,
    pub other_mmio_writes: u64,
    pub by_reason: BTreeMap<String, u64>,
}

/// Outcome returned when the WHPX vCPU loop terminates.
#[derive(Debug)]
pub struct RunLoopOutcome {
    pub stop_reason: String,
    pub final_rip: Option<u64>,
    pub error: Option<String>,
    pub exit_stats: ExitStats,
}
