//! Windows interactive console TTY management: raw VT mode RAII guard,
//! screen size detection, resize polling (`\x1b]9999;resize;<cols>;<rows>\x07`),
//! and `SetConsoleCtrlHandler` forwarding `0x03` (`Ctrl+C`) into the guest PTY.

use std::ffi::c_void;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
const INVALID_HANDLE_VALUE: *mut c_void = (-1isize) as *mut c_void;

const ENABLE_PROCESSED_INPUT: u32 = 0x0001;
const ENABLE_LINE_INPUT: u32 = 0x0002;
const ENABLE_ECHO_INPUT: u32 = 0x0004;
const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x0200;

const ENABLE_PROCESSED_OUTPUT: u32 = 0x0001;
const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;

const CTRL_C_EVENT: u32 = 0;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Coord {
    x: i16,
    y: i16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SmallRect {
    left: i16,
    top: i16,
    right: i16,
    bottom: i16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ConsoleScreenBufferInfo {
    dw_size: Coord,
    dw_cursor_position: Coord,
    w_attributes: u16,
    sr_window: SmallRect,
    dw_maximum_window_size: Coord,
}

type CtrlHandlerFn = unsafe extern "system" fn(ctrl_type: u32) -> i32;

#[link(name = "kernel32")]
extern "system" {
    fn GetStdHandle(n_std_handle: u32) -> *mut c_void;
    fn GetConsoleMode(h_console_handle: *mut c_void, lp_mode: *mut u32) -> i32;
    fn SetConsoleMode(h_console_handle: *mut c_void, dw_mode: u32) -> i32;
    fn GetConsoleScreenBufferInfo(
        h_console_output: *mut c_void,
        lp_console_screen_buffer_info: *mut ConsoleScreenBufferInfo,
    ) -> i32;
    fn SetConsoleCtrlHandler(handler_routine: Option<CtrlHandlerFn>, add: i32) -> i32;
}

/// Formats the in-band OSC 9999 resize sequence intercepted by guest `/sbin/whpx-ctr-init`.
#[must_use]
pub fn format_resize_sequence(cols: u16, rows: u16) -> Vec<u8> {
    format!("\x1b]9999;resize;{cols};{rows}\x07").into_bytes()
}

/// Queries the current Windows console window `(cols, rows)`, returning `None` if stdout is not a console.
#[must_use]
pub fn query_console_size() -> Option<(u16, u16)> {
    // SAFETY: `GetStdHandle` with standard constant `STD_OUTPUT_HANDLE` has no safety preconditions.
    let handle = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut info = ConsoleScreenBufferInfo::default();
    // SAFETY: `handle` is a valid stdout handle and `info` is a properly aligned output struct.
    let ok = unsafe { GetConsoleScreenBufferInfo(handle, &mut info) };
    if ok == 0 {
        return None;
    }
    let cols = i32::from(info.sr_window.right) - i32::from(info.sr_window.left) + 1;
    let rows = i32::from(info.sr_window.bottom) - i32::from(info.sr_window.top) + 1;
    if cols <= 0 || rows <= 0 {
        return None;
    }
    Some((
        cols.clamp(1, i32::from(u16::MAX)) as u16,
        rows.clamp(1, i32::from(u16::MAX)) as u16,
    ))
}

/// RAII guard that enables Windows raw VT mode on stdin/stdout when attached to a console
/// and unconditionally restores original console modes on [`Drop`].
pub struct RawTerminalGuard {
    in_handle: Option<*mut c_void>,
    orig_in_mode: u32,
    out_handle: Option<*mut c_void>,
    orig_out_mode: u32,
}

impl RawTerminalGuard {
    /// Enters raw VT mode if stdin/stdout are real Windows consoles; no-op when redirected to pipes.
    #[must_use]
    pub fn enter(tty: bool) -> Self {
        let mut guard = Self {
            in_handle: None,
            orig_in_mode: 0,
            out_handle: None,
            orig_out_mode: 0,
        };

        // SAFETY: Querying standard output handle.
        let out_h = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
        if !out_h.is_null() && out_h != INVALID_HANDLE_VALUE {
            let mut mode = 0u32;
            // SAFETY: `out_h` is a valid handle and `mode` is a writable `u32`.
            if unsafe { GetConsoleMode(out_h, &mut mode) } != 0 {
                let new_mode = mode | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING;
                // SAFETY: `out_h` is a valid console output handle.
                if unsafe { SetConsoleMode(out_h, new_mode) } != 0 {
                    guard.out_handle = Some(out_h);
                    guard.orig_out_mode = mode;
                }
            }
        }

        if tty {
            // SAFETY: Querying standard input handle.
            let in_h = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
            if !in_h.is_null() && in_h != INVALID_HANDLE_VALUE {
                let mut mode = 0u32;
                // SAFETY: `in_h` is a valid handle and `mode` is a writable `u32`.
                if unsafe { GetConsoleMode(in_h, &mut mode) } != 0 {
                    let raw_mode = (mode
                        & !(ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT | ENABLE_PROCESSED_INPUT))
                        | ENABLE_VIRTUAL_TERMINAL_INPUT;
                    // SAFETY: `in_h` is a valid console input handle.
                    if unsafe { SetConsoleMode(in_h, raw_mode) } != 0 {
                        guard.in_handle = Some(in_h);
                        guard.orig_in_mode = mode;
                    }
                }
            }
        }

        guard
    }

    /// Returns `true` if stdin was attached to a real Windows console and switched to raw mode.
    #[must_use]
    pub fn stdin_is_console(&self) -> bool {
        self.in_handle.is_some()
    }

    /// Returns `true` if stdout was attached to a real Windows console.
    #[must_use]
    pub fn stdout_is_console(&self) -> bool {
        self.out_handle.is_some()
    }
}

impl Drop for RawTerminalGuard {
    fn drop(&mut self) {
        if let Some(in_h) = self.in_handle.take() {
            // SAFETY: Restoring the original console input mode captured in `enter()`.
            let _ok = unsafe { SetConsoleMode(in_h, self.orig_in_mode) };
        }
        if let Some(out_h) = self.out_handle.take() {
            // SAFETY: Restoring the original console output mode captured in `enter()`.
            let _ok = unsafe { SetConsoleMode(out_h, self.orig_out_mode) };
        }
    }
}

type CtrlCCallback = Box<dyn Fn() + Send + 'static>;
static CTRL_C_CALLBACK: Mutex<Option<CtrlCCallback>> = Mutex::new(None);

/// # Safety
/// Called asynchronously by the Windows console control-handler thread on `CTRL_*_EVENT`.
unsafe extern "system" fn console_ctrl_handler(ctrl_type: u32) -> i32 {
    if ctrl_type == CTRL_C_EVENT {
        if let Ok(guard) = CTRL_C_CALLBACK.lock() {
            if let Some(cb) = guard.as_ref() {
                cb();
                return 1;
            }
        }
    }
    0
}

/// RAII guard installing a `SetConsoleCtrlHandler` callback that forwards `Ctrl+C` (`0x03`)
/// to the guest TTY instead of terminating the host `tinbox` process.
pub struct CtrlCHandlerGuard {
    installed: bool,
}

impl CtrlCHandlerGuard {
    /// Installs the `Ctrl+C` forwarding callback; automatically uninstalled on [`Drop`].
    #[must_use]
    pub fn install<F>(on_ctrl_c: F) -> Self
    where
        F: Fn() + Send + 'static,
    {
        if let Ok(mut guard) = CTRL_C_CALLBACK.lock() {
            *guard = Some(Box::new(on_ctrl_c));
        }
        // SAFETY: `console_ctrl_handler` has the exact Win32 `PHANDLER_ROUTINE` ABI.
        let ok = unsafe { SetConsoleCtrlHandler(Some(console_ctrl_handler), 1) };
        Self { installed: ok != 0 }
    }
}

impl Drop for CtrlCHandlerGuard {
    fn drop(&mut self) {
        if self.installed {
            // SAFETY: Removing the exact handler registered in `install()`.
            let _ok = unsafe { SetConsoleCtrlHandler(Some(console_ctrl_handler), 0) };
            self.installed = false;
        }
        if let Ok(mut guard) = CTRL_C_CALLBACK.lock() {
            *guard = None;
        }
    }
}

/// Polls Windows console window dimensions while a TTY session is active and invokes `on_resize`.
pub struct ResizePoller {
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl ResizePoller {
    /// Starts polling `query_console_size()` every 100 ms when stdout is a console.
    #[must_use]
    pub fn start<F>(initial_cols: u16, initial_rows: u16, on_resize: F) -> Self
    where
        F: Fn(u16, u16) + Send + 'static,
    {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            let mut last = (initial_cols, initial_rows);
            while !stop_clone.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(100));
                if stop_clone.load(Ordering::Relaxed) {
                    break;
                }
                if let Some(cur) = query_console_size() {
                    if cur != last {
                        last = cur;
                        on_resize(cur.0, cur.1);
                    }
                }
            }
        });
        Self {
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for ResizePoller {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            if h.join().is_err() {
                eprintln!("TTY resize poller thread panicked");
            }
        }
    }
}

/// Spawns a background reader thread forwarding bytes from host `stdin` to `on_bytes` until
/// `stop` is set or `stdin` reaches EOF.
pub fn spawn_stdin_forwarder<F>(stop: Arc<AtomicBool>, on_bytes: F)
where
    F: Fn(&[u8]) + Send + 'static,
{
    let _detached = thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut buf = [0u8; 4096];
        while !stop.load(Ordering::Relaxed) {
            match stdin.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    on_bytes(&buf[..n]);
                }
                Err(err) => {
                    if err.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_resize_osc_sequence() {
        assert_eq!(
            format_resize_sequence(120, 40),
            b"\x1b]9999;resize;120;40\x07"
        );
    }

    #[test]
    fn raw_terminal_guard_is_safe_on_pipes_and_consoles() {
        let guard = RawTerminalGuard::enter(true);
        drop(guard);
    }
}
