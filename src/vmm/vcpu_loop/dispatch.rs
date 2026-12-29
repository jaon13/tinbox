//! WHPX VM-exit dispatch and main `run_vcpu_loop` execution driver.

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::time::{Duration, Instant};

use super::waker_pacer::VcpuWaker;
use super::watchdog::CancelWatchdog;
use super::{ExitStats, RunLoopOutcome};
use crate::whpx::abi::{
    FnRunVp, FnSetVpRegs, WhvPartitionHandle, WhvRegisterValue, WhvRunVpExitContext,
    WHV_EXIT_CANCELED, WHV_EXIT_INVALID_VP_REGISTER_VALUE, WHV_EXIT_MEMORY_ACCESS,
    WHV_EXIT_UNRECOVERABLE_EXCEPTION, WHV_EXIT_X64_APIC_EOI, WHV_EXIT_X64_CPUID, WHV_EXIT_X64_HALT,
    WHV_EXIT_X64_IO_PORT_ACCESS, WHV_EXIT_X64_MSR_ACCESS, WHV_REG_RAX, WHV_REG_RBX, WHV_REG_RCX,
    WHV_REG_RDX, WHV_REG_RIP,
};
use crate::whpx::emul::{EmulatorContext, EmulatorGuard, WhpxEmulApi, WhvEmulatorStatus};
use crate::whpx::win_ffi::format_hresult;

fn exit_reason_label(code: u32) -> &'static str {
    match code {
        0x0000 => "None",
        WHV_EXIT_MEMORY_ACCESS => "MemoryAccess",
        WHV_EXIT_X64_IO_PORT_ACCESS => "X64IoPortAccess",
        WHV_EXIT_UNRECOVERABLE_EXCEPTION => "UnrecoverableException",
        WHV_EXIT_INVALID_VP_REGISTER_VALUE => "InvalidVpRegisterValue",
        0x0006 => "UnsupportedFeature",
        0x0007 => "X64InterruptWindow",
        WHV_EXIT_X64_HALT => "X64Halt",
        WHV_EXIT_X64_APIC_EOI => "X64ApicEoi",
        WHV_EXIT_X64_MSR_ACCESS => "X64MsrAccess",
        WHV_EXIT_X64_CPUID => "X64Cpuid",
        0x1002 => "Exception",
        0x1005 => "Hypercall",
        WHV_EXIT_CANCELED => "Canceled",
        _ => "Other",
    }
}

fn advance_rip_with_regs(
    set_vp_regs: FnSetVpRegs,
    partition: WhvPartitionHandle,
    extra_names: &[u32],
    extra_vals: &[WhvRegisterValue],
    next_rip: u64,
) -> Result<(), String> {
    let mut names = extra_names.to_vec();
    let mut vals = extra_vals.to_vec();
    names.push(WHV_REG_RIP);
    vals.push(WhvRegisterValue::from_u64(next_rip));
    // SAFETY: `names` and `vals` have matching lengths and valid WHPX register IDs.
    let hr = unsafe {
        (set_vp_regs)(
            partition,
            0,
            names.as_ptr(),
            names.len() as u32,
            vals.as_ptr(),
        )
    };
    if hr < 0 {
        return Err(format!(
            "WHvSetVirtualProcessorRegisters(advance RIP): {}",
            format_hresult(hr)
        ));
    }
    Ok(())
}

enum StepAction {
    Continue,
    AsyncWakeup,
    Stop(String, Option<String>),
}

#[allow(clippy::too_many_arguments)]
fn dispatch_exit(
    exit_ctx: &WhvRunVpExitContext,
    set_vp_regs: FnSetVpRegs,
    emul_api: &WhpxEmulApi,
    emul: &EmulatorGuard<'_>,
    emul_ctx: &mut EmulatorContext<'_>,
    stats: &mut ExitStats,
    timeout_ms: u64,
    deadline: Option<Instant>,
    watchdog_timed_out: bool,
    watchdog_stopped: bool,
    async_devices_enabled: bool,
) -> StepAction {
    let vp_ctx = exit_ctx.vp_context_typed();
    let reason = exit_ctx.exit_reason;
    match reason {
        WHV_EXIT_X64_IO_PORT_ACCESS => {
            stats.io_port_exits += 1;
            let mut status = WhvEmulatorStatus::default();
            // SAFETY: Valid emulator handle, live `emul_ctx`, and SDK exit context pointers.
            let ehr = unsafe {
                (emul_api.try_io_emulation)(
                    emul.handle,
                    ptr::from_mut(emul_ctx).cast::<c_void>(),
                    exit_ctx.vp_context_ptr(),
                    exit_ctx.io_port_access_ptr(),
                    ptr::addr_of_mut!(status),
                )
            };
            if ehr < 0 || !status.emulation_successful() {
                stats.emul_failures += 1;
                return StepAction::Stop(
                    format!(
                        "IoEmulFailed(hr=0x{:08X},st=0x{:X})",
                        ehr as u32, status.as_u32
                    ),
                    None,
                );
            }
            if let Some(reset) = emul_ctx.bus.reset_reason {
                return StepAction::Stop(format!("GuestReset({reset})"), None);
            }
            StepAction::Continue
        }
        WHV_EXIT_MEMORY_ACCESS => {
            stats.mmio_exits += 1;
            let mmio = exit_ctx.memory_access();
            let mut status = WhvEmulatorStatus::default();
            // SAFETY: Valid emulator handle, live `emul_ctx`, and SDK exit context pointers.
            let ehr = unsafe {
                (emul_api.try_mmio_emulation)(
                    emul.handle,
                    ptr::from_mut(emul_ctx).cast::<c_void>(),
                    exit_ctx.vp_context_ptr(),
                    exit_ctx.memory_access_ptr(),
                    ptr::addr_of_mut!(status),
                )
            };
            if ehr < 0 || !status.emulation_successful() {
                stats.emul_failures += 1;
                return StepAction::Stop(
                    format!(
                        "MmioEmulFailed(gpa=0x{:X},hr=0x{:08X},st=0x{:X})",
                        mmio.gpa, ehr as u32, status.as_u32
                    ),
                    None,
                );
            }
            StepAction::Continue
        }
        WHV_EXIT_X64_APIC_EOI => {
            emul_ctx.handle_apic_eoi(exit_ctx.apic_eoi().interrupt_vector);
            StepAction::Continue
        }
        WHV_EXIT_X64_MSR_ACCESS => {
            stats.msr_exits += 1;
            let msr = exit_ctx.msr_access();
            let next_rip = vp_ctx.rip.wrapping_add(vp_ctx.instruction_length());
            let res = if (msr.access_info & 1) != 0 {
                advance_rip_with_regs(set_vp_regs, emul_ctx.partition, &[], &[], next_rip)
            } else {
                advance_rip_with_regs(
                    set_vp_regs,
                    emul_ctx.partition,
                    &[WHV_REG_RAX, WHV_REG_RDX],
                    &[WhvRegisterValue::from_u64(0), WhvRegisterValue::from_u64(0)],
                    next_rip,
                )
            };
            match res {
                Ok(()) => StepAction::Continue,
                Err(e) => StepAction::Stop("MsrAdvanceError".to_owned(), Some(e)),
            }
        }
        WHV_EXIT_X64_CPUID => {
            stats.cpuid_exits += 1;
            let cpuid = exit_ctx.cpuid_access();
            let next_rip = vp_ctx.rip.wrapping_add(vp_ctx.instruction_length());
            match advance_rip_with_regs(
                set_vp_regs,
                emul_ctx.partition,
                &[WHV_REG_RAX, WHV_REG_RBX, WHV_REG_RCX, WHV_REG_RDX],
                &[
                    WhvRegisterValue::from_u64(cpuid.default_result_rax),
                    WhvRegisterValue::from_u64(cpuid.default_result_rbx),
                    WhvRegisterValue::from_u64(cpuid.default_result_rcx),
                    WhvRegisterValue::from_u64(cpuid.default_result_rdx),
                ],
                next_rip,
            ) {
                Ok(()) => StepAction::Continue,
                Err(e) => StepAction::Stop("CpuidAdvanceError".to_owned(), Some(e)),
            }
        }
        WHV_EXIT_X64_HALT => {
            stats.halt_exits += 1;
            let within_budget = deadline.is_none_or(|dl| Instant::now() < dl);
            if async_devices_enabled && !watchdog_stopped && within_budget {
                StepAction::AsyncWakeup
            } else {
                StepAction::Stop("X64Halt".to_owned(), None)
            }
        }
        WHV_EXIT_UNRECOVERABLE_EXCEPTION => {
            stats.other_exits += 1;
            StepAction::Stop("UnrecoverableException".to_owned(), None)
        }
        WHV_EXIT_INVALID_VP_REGISTER_VALUE => {
            stats.other_exits += 1;
            StepAction::Stop("InvalidVpRegisterValue".to_owned(), None)
        }
        WHV_EXIT_CANCELED => {
            let within_budget = deadline.is_none_or(|dl| Instant::now() < dl);
            if watchdog_stopped {
                StepAction::Stop("StoppedByHost".to_owned(), None)
            } else if async_devices_enabled && !watchdog_timed_out && within_budget {
                stats.async_wakeups += 1;
                StepAction::AsyncWakeup
            } else {
                stats.other_exits += 1;
                StepAction::Stop(format!("TimeoutCanceled({timeout_ms}ms)"), None)
            }
        }
        _ => {
            stats.other_exits += 1;
            StepAction::Stop(format!("UnhandledExit(0x{reason:X})"), None)
        }
    }
}

/// Executes the vCPU loop until guest reset, halt, exception, max exits, or timeout.
#[allow(clippy::too_many_arguments)]
pub fn run_vcpu_loop(
    run_vp: FnRunVp,
    set_vp_regs: FnSetVpRegs,
    emul_api: &WhpxEmulApi,
    emul: &EmulatorGuard<'_>,
    emul_ctx: &mut EmulatorContext<'_>,
    waker: &VcpuWaker,
    watchdog: &CancelWatchdog,
    async_devices_enabled: bool,
    timeout_ms: u64,
    max_exits: u64,
) -> RunLoopOutcome {
    let mut stats = ExitStats::default();
    let deadline = (timeout_ms > 0).then(|| Instant::now() + Duration::from_millis(timeout_ms));
    let mut exit_ctx = WhvRunVpExitContext::default();
    let mut final_rip: Option<u64> = None;
    let mut stop_reason = String::from("MaxExitsReached");
    let mut error: Option<String> = None;
    let mut non_wakeup_exits: u64 = 0;

    while non_wakeup_exits < max_exits {
        if watchdog.is_stopped() {
            stop_reason = "StoppedByHost".to_owned();
            break;
        }
        if deadline.is_some_and(|dl| Instant::now() >= dl) {
            stop_reason = format!("Timeout({timeout_ms}ms)");
            break;
        }
        let _ = waker.take_wake_pending();
        emul_ctx.poll_devices();
        waker.set_in_run_vp(true);
        if async_devices_enabled && waker.take_wake_pending() {
            waker.set_in_run_vp(false);
            continue;
        }
        // SAFETY: `exit_ctx` is 224 bytes, 16-byte aligned, matching AMD64 `WHV_RUN_VP_EXIT_CONTEXT`.
        let hr = unsafe {
            (run_vp)(
                emul_ctx.partition,
                0,
                ptr::addr_of_mut!(exit_ctx).cast::<c_void>(),
                size_of::<WhvRunVpExitContext>() as u32,
            )
        };
        waker.set_in_run_vp(false);

        if hr < 0 {
            stop_reason = "RunVpError".to_owned();
            error = Some(format!("WHvRunVirtualProcessor: {}", format_hresult(hr)));
            break;
        }

        let vp_ctx = exit_ctx.vp_context_typed();
        final_rip = Some(vp_ctx.rip);
        stats.total_exits += 1;
        *stats
            .by_reason
            .entry(exit_reason_label(exit_ctx.exit_reason).to_owned())
            .or_insert(0) += 1;

        match dispatch_exit(
            &exit_ctx,
            set_vp_regs,
            emul_api,
            emul,
            emul_ctx,
            &mut stats,
            timeout_ms,
            deadline,
            watchdog.is_timed_out(),
            watchdog.is_stopped(),
            async_devices_enabled,
        ) {
            StepAction::Continue => {
                non_wakeup_exits += 1;
            }
            StepAction::AsyncWakeup => {}
            StepAction::Stop(reason, err) => {
                stop_reason = reason;
                error = err;
                break;
            }
        }
    }

    stats.io_reads = emul_ctx.bus.io_reads;
    stats.io_writes = emul_ctx.bus.io_writes;
    stats.other_mmio_reads = emul_ctx.bus.other_mmio_reads;
    stats.other_mmio_writes = emul_ctx.bus.other_mmio_writes;
    RunLoopOutcome {
        stop_reason,
        final_rip,
        error,
        exit_stats: stats,
    }
}
