//! WHPX vCPU execution loop, exit dispatch, `WHvCancelRunVirtualProcessor` watchdog,
//! and low-latency async wakeup pacer for `virtio-vsock` / `virtio-net`.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::whpx::abi::{
    FnCancelRunVp, FnRunVp, FnSetVpRegs, WhvPartitionHandle, WhvRegisterValue, WhvRunVpExitContext,
    WHV_EXIT_CANCELED, WHV_EXIT_INVALID_VP_REGISTER_VALUE, WHV_EXIT_MEMORY_ACCESS,
    WHV_EXIT_UNRECOVERABLE_EXCEPTION, WHV_EXIT_X64_APIC_EOI, WHV_EXIT_X64_CPUID, WHV_EXIT_X64_HALT,
    WHV_EXIT_X64_IO_PORT_ACCESS, WHV_EXIT_X64_MSR_ACCESS, WHV_REG_RAX, WHV_REG_RBX, WHV_REG_RCX,
    WHV_REG_RDX, WHV_REG_RIP,
};
use crate::whpx::emul::{EmulatorContext, EmulatorGuard, WhpxEmulApi, WhvEmulatorStatus};
use crate::whpx::win_ffi::{format_hresult, Library};

const CREATE_WAITABLE_TIMER_HIGH_RESOLUTION: u32 = 0x0000_0002;
const TIMER_ALL_ACCESS: u32 = 0x001F_0003;
const INFINITE_WAIT: u32 = 0xFFFF_FFFF;

type FnCreateWaitableTimerExW =
    unsafe extern "system" fn(*const c_void, *const u16, u32, u32) -> *mut c_void;
type FnSetWaitableTimer = unsafe extern "system" fn(
    *mut c_void,
    *const i64,
    i32,
    *const c_void,
    *const c_void,
    i32,
) -> i32;
type FnWaitForSingleObject = unsafe extern "system" fn(*mut c_void, u32) -> u32;
type FnCloseHandle = unsafe extern "system" fn(*mut c_void) -> i32;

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

struct VcpuWakerInner {
    cancel_fn: Mutex<Option<FnCancelRunVp>>,
    partition_addr: AtomicUsize,
    active: AtomicBool,
    in_run_vp: AtomicBool,
    wake_pending: AtomicBool,
}

/// Thread-safe handle allowing async host I/O threads (`virtio-vsock`, `virtio-net`)
/// to immediately wake a parked or running WHPX vCPU via `WHvCancelRunVirtualProcessor`.
#[derive(Clone)]
pub struct VcpuWaker {
    inner: Arc<VcpuWakerInner>,
}

impl Default for VcpuWaker {
    fn default() -> Self {
        Self::new()
    }
}

impl VcpuWaker {
    /// Creates a dormant waker; call [`attach`](Self::attach) once the WHPX partition is ready.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new(VcpuWakerInner {
                cancel_fn: Mutex::new(None),
                partition_addr: AtomicUsize::new(0),
                active: AtomicBool::new(false),
                in_run_vp: AtomicBool::new(false),
                wake_pending: AtomicBool::new(false),
            }),
        }
    }

    /// Attaches a live WHPX partition handle and returns an RAII guard that detaches on drop.
    #[must_use]
    pub fn attach(
        &self,
        cancel_fn: Option<FnCancelRunVp>,
        partition: WhvPartitionHandle,
    ) -> WakerAttachGuard {
        if let Ok(mut guard) = self.inner.cancel_fn.lock() {
            *guard = cancel_fn;
        }
        self.inner
            .partition_addr
            .store(partition as usize, Ordering::SeqCst);
        self.inner.active.store(true, Ordering::SeqCst);
        WakerAttachGuard {
            waker: self.clone(),
        }
    }

    /// Detaches the WHPX partition handle so late calls become safe no-ops.
    pub fn detach(&self) {
        self.inner.active.store(false, Ordering::SeqCst);
        self.inner.in_run_vp.store(false, Ordering::SeqCst);
        self.inner.partition_addr.store(0, Ordering::SeqCst);
        if let Ok(mut guard) = self.inner.cancel_fn.lock() {
            *guard = None;
        }
    }

    /// Requests an immediate vCPU wakeup so pending host RX buffers and IRQs are injected.
    pub fn wake(&self) {
        self.inner.wake_pending.store(true, Ordering::SeqCst);
        if !self.inner.active.load(Ordering::SeqCst) || !self.inner.in_run_vp.load(Ordering::SeqCst)
        {
            return;
        }
        let part_addr = self.inner.partition_addr.load(Ordering::SeqCst);
        if part_addr == 0 {
            return;
        }
        let cancel_opt = self.inner.cancel_fn.lock().ok().and_then(|g| *g);
        if let Some(cancel) = cancel_opt {
            if self.inner.active.load(Ordering::SeqCst) {
                let part = part_addr as WhvPartitionHandle;
                // SAFETY: `active` is true only while `WakerAttachGuard` keeps `part` alive.
                let _hr = unsafe { (cancel)(part, 0, 0) };
            }
        }
    }

    /// Returns whether the vCPU thread is currently inside `WHvRunVirtualProcessor`.
    #[must_use]
    pub fn is_in_run_vp(&self) -> bool {
        self.inner.in_run_vp.load(Ordering::SeqCst)
    }

    fn set_in_run_vp(&self, val: bool) {
        self.inner.in_run_vp.store(val, Ordering::SeqCst);
    }

    fn take_wake_pending(&self) -> bool {
        self.inner.wake_pending.swap(false, Ordering::SeqCst)
    }
}

/// RAII guard that detaches a [`VcpuWaker`] before the WHPX partition is destroyed.
pub struct WakerAttachGuard {
    waker: VcpuWaker,
}

impl Drop for WakerAttachGuard {
    fn drop(&mut self) {
        self.waker.detach();
    }
}

struct HighResTimer {
    _lib: Library,
    handle: *mut c_void,
    set_timer: FnSetWaitableTimer,
    wait_single: FnWaitForSingleObject,
    close_handle: FnCloseHandle,
}

impl HighResTimer {
    fn try_create() -> Option<Self> {
        let lib = Library::load("kernel32.dll").ok()?;
        let create_sym = lib.get_raw_symbol("CreateWaitableTimerExW")?;
        let set_sym = lib.get_raw_symbol("SetWaitableTimer")?;
        let wait_sym = lib.get_raw_symbol("WaitForSingleObject")?;
        let close_sym = lib.get_raw_symbol("CloseHandle")?;
        // SAFETY: All four symbols are standard Win32 `kernel32.dll` exports with matching signatures.
        let create_fn: FnCreateWaitableTimerExW = unsafe { std::mem::transmute_copy(&create_sym) };
        // SAFETY: Standard Win32 `SetWaitableTimer` signature in `kernel32.dll`.
        let set_timer: FnSetWaitableTimer = unsafe { std::mem::transmute_copy(&set_sym) };
        // SAFETY: Standard Win32 `WaitForSingleObject` signature in `kernel32.dll`.
        let wait_single: FnWaitForSingleObject = unsafe { std::mem::transmute_copy(&wait_sym) };
        // SAFETY: Standard Win32 `CloseHandle` signature in `kernel32.dll`.
        let close_handle: FnCloseHandle = unsafe { std::mem::transmute_copy(&close_sym) };

        // SAFETY: Creating an anonymous high-resolution waitable timer with valid flags.
        let handle = unsafe {
            (create_fn)(
                ptr::null(),
                ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            )
        };
        if handle.is_null() {
            return None;
        }
        Some(Self {
            _lib: lib,
            handle,
            set_timer,
            wait_single,
            close_handle,
        })
    }

    fn sleep_us(&self, micros: i64) -> bool {
        let due_time = -(micros.max(100) * 10);
        // SAFETY: `self.handle` is a live timer handle and `due_time` is a valid relative 100ns interval.
        let ok = unsafe {
            (self.set_timer)(
                self.handle,
                ptr::addr_of!(due_time),
                0,
                ptr::null(),
                ptr::null(),
                0,
            )
        };
        if ok == 0 {
            return false;
        }
        // SAFETY: Waiting on our live timer handle.
        let _wait_rc = unsafe { (self.wait_single)(self.handle, INFINITE_WAIT) };
        true
    }
}

impl Drop for HighResTimer {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: Closing the waitable timer handle created by `CreateWaitableTimerExW`.
            let _closed = unsafe { (self.close_handle)(self.handle) };
            self.handle = ptr::null_mut();
        }
    }
}

/// Lightweight high-resolution pacer thread that periodically wakes a parked vCPU
/// when async devices (`virtio-vsock` / `virtio-net`) are attached.
pub struct AsyncPacer {
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl AsyncPacer {
    /// Starts a pacer ticking every `interval_us` microseconds when the vCPU is inside `run_vp`.
    #[must_use]
    pub fn start(waker: VcpuWaker, interval_us: i64) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            let timer = HighResTimer::try_create();
            while !stop_clone.load(Ordering::Relaxed) {
                let slept = timer.as_ref().is_some_and(|t| t.sleep_us(interval_us));
                if !slept {
                    thread::sleep(Duration::from_millis(1));
                }
                if stop_clone.load(Ordering::Relaxed) {
                    break;
                }
                if waker.is_in_run_vp() {
                    waker.wake();
                }
            }
        });
        Self {
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for AsyncPacer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            if h.join().is_err() {
                eprintln!("WHPX async pacer thread panicked");
            }
        }
    }
}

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

/// Host watchdog thread that invokes `WHvCancelRunVirtualProcessor` on wall-clock timeout
/// or when an external `stop_flag` is raised.
pub struct CancelWatchdog {
    state: Arc<(Mutex<bool>, Condvar)>,
    timed_out: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl CancelWatchdog {
    /// Starts a watchdog that cancels VP 0 if not dropped within `timeout_ms` (0 = unlimited)
    /// or immediately when `stop_flag` becomes `true`.
    #[must_use]
    pub fn start(
        cancel_fn: Option<FnCancelRunVp>,
        partition: WhvPartitionHandle,
        timeout_ms: u64,
        stop_flag: Option<Arc<AtomicBool>>,
    ) -> Self {
        let state = Arc::new((Mutex::new(false), Condvar::new()));
        let timed_out = Arc::new(AtomicBool::new(false));
        let stopped = Arc::new(AtomicBool::new(false));
        let Some(cancel) = cancel_fn else {
            return Self {
                state,
                timed_out,
                stopped,
                handle: None,
            };
        };
        let state_clone = Arc::clone(&state);
        let timed_out_clone = Arc::clone(&timed_out);
        let stopped_clone = Arc::clone(&stopped);
        let part_addr = partition as usize;
        let handle = thread::spawn(move || {
            let (lock, cvar) = &*state_clone;
            let deadline =
                (timeout_ms > 0).then(|| Instant::now() + Duration::from_millis(timeout_ms));
            let Ok(mut guard) = lock.lock() else {
                return;
            };
            while !*guard {
                if stop_flag.as_ref().is_some_and(|f| f.load(Ordering::SeqCst)) {
                    stopped_clone.store(true, Ordering::SeqCst);
                    let part = part_addr as WhvPartitionHandle;
                    // SAFETY: `part` remains live until `CancelWatchdog` is dropped and joined.
                    let _hr = unsafe { (cancel)(part, 0, 0) };
                    break;
                }
                if let Some(dl) = deadline {
                    let now = Instant::now();
                    if now >= dl {
                        timed_out_clone.store(true, Ordering::SeqCst);
                        let part = part_addr as WhvPartitionHandle;
                        // SAFETY: `part` remains live until `CancelWatchdog` is dropped and joined.
                        let hr = unsafe { (cancel)(part, 0, 0) };
                        if hr < 0 {
                            eprintln!(
                                "WHvCancelRunVirtualProcessor watchdog failed: {}",
                                format_hresult(hr)
                            );
                        }
                        break;
                    }
                    let wait_for = if stop_flag.is_some() {
                        (dl - now).min(Duration::from_millis(50))
                    } else {
                        dl - now
                    };
                    match cvar.wait_timeout(guard, wait_for) {
                        Ok((g, _)) => guard = g,
                        Err(_) => break,
                    }
                } else {
                    match cvar.wait_timeout(guard, Duration::from_millis(50)) {
                        Ok((g, _)) => guard = g,
                        Err(_) => break,
                    }
                }
            }
        });
        Self {
            state,
            timed_out,
            stopped,
            handle: Some(handle),
        }
    }

    /// Returns `true` if the wall-clock timeout expired and triggered cancellation.
    #[must_use]
    pub fn is_timed_out(&self) -> bool {
        self.timed_out.load(Ordering::SeqCst)
    }

    /// Returns `true` if an external host stop flag triggered cancellation.
    #[must_use]
    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }
}

impl Drop for CancelWatchdog {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.state;
        if let Ok(mut done) = lock.lock() {
            *done = true;
            cvar.notify_all();
        }
        if let Some(h) = self.handle.take() {
            if h.join().is_err() {
                eprintln!("WHPX cancel watchdog thread panicked");
            }
        }
    }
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
