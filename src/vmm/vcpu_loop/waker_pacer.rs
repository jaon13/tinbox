//! Cross-thread vCPU wakeup handle and high-resolution timer pacer for async VirtIO devices.

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::whpx::abi::{FnCancelRunVp, WhvPartitionHandle};
use crate::whpx::win_ffi::Library;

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

    pub(super) fn set_in_run_vp(&self, val: bool) {
        self.inner.in_run_vp.store(val, Ordering::SeqCst);
    }

    pub(super) fn take_wake_pending(&self) -> bool {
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
