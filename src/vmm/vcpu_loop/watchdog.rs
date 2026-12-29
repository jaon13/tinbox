//! Wall-clock timeout and external stop-flag cancellation watchdog for WHPX VP 0.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::whpx::abi::{FnCancelRunVp, WhvPartitionHandle};
use crate::whpx::win_ffi::format_hresult;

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
