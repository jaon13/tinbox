//! Win32 single-instance guard and PID-accurate top-level window helpers for `tinbox-ui`.

use std::ptr;

pub use tinbox::win_pipe::SingleInstanceGuard;

use crate::tray_ffi::{
    to_wide_null, FindWindowW, GetWindowThreadProcessId, Hwnd, PostMessageW, SetForegroundWindow,
    ShowWindow, SW_RESTORE, WM_CLOSE,
};

const SW_SHOWNOACTIVATE: i32 = 4;

type EnumWindowsProc = unsafe extern "system" fn(Hwnd, isize) -> i32;

#[link(name = "user32")]
extern "system" {
    fn EnumWindows(cb: EnumWindowsProc, lparam: isize) -> i32;
    fn GetWindowTextW(hwnd: Hwnd, buf: *mut u16, max_count: i32) -> i32;
}

struct WindowSearch<'a> {
    target_pid: u32,
    target_title: &'a str,
    found: Hwnd,
}

/// # Safety
/// Invoked solely by Win32 `EnumWindows` with `lparam` pointing to a live `WindowSearch`.
unsafe extern "system" fn match_own_window(hwnd: Hwnd, lparam: isize) -> i32 {
    // SAFETY: `lparam` is `&mut WindowSearch` passed from `find_own_main_window` for this call.
    let search = unsafe { &mut *(lparam as *mut WindowSearch<'_>) };
    let mut pid: u32 = 0;
    // SAFETY: `hwnd` is supplied by `EnumWindows` and `pid` is writable.
    let _ = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if pid != search.target_pid {
        return 1;
    }
    let mut buf = [0_u16; 256];
    // SAFETY: `buf` is writable for `buf.len()` UTF-16 code units.
    let len = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if len <= 0 {
        return 1;
    }
    let title = String::from_utf16_lossy(&buf[..len as usize]);
    if title == search.target_title {
        search.found = hwnd;
        0
    } else {
        1
    }
}

/// Finds this process's top-level window matching `title` accurately across multiple instances.
#[must_use]
pub fn find_own_main_window(title: &str) -> Hwnd {
    let mut search = WindowSearch {
        target_pid: std::process::id(),
        target_title: title,
        found: ptr::null_mut(),
    };
    let lparam = (&mut search as *mut WindowSearch<'_>) as isize;
    // SAFETY: Synchronous `EnumWindows` call; `search` stays valid for the entire callback loop.
    let _ = unsafe { EnumWindows(match_own_window, lparam) };
    search.found
}

/// Restores and brings this process's main window to the foreground.
pub fn nudge_own_window(title: &str) {
    let hwnd = find_own_main_window(title);
    if !hwnd.is_null() {
        // SAFETY: `hwnd` belongs to this process (verified via `EnumWindows` PID + title).
        let _ = unsafe { ShowWindow(hwnd, SW_RESTORE) };
        // SAFETY: Brings the unhidden Tinbox window to foreground.
        let _ = unsafe { SetForegroundWindow(hwnd) };
    }
}

/// Unhides this process's main window without stealing focus (`SW_SHOWNOACTIVATE`) so `eframe`
/// receives `WM_PAINT`, then posts `WM_CLOSE` to execute clean shutdown immediately.
pub fn wake_and_close_own_window(title: &str) {
    let hwnd = find_own_main_window(title);
    if !hwnd.is_null() {
        // SAFETY: `hwnd` belongs to this process; `SW_SHOWNOACTIVATE` sets `WS_VISIBLE` so
        // `eframe` wakes from its hidden state and processes `WM_CLOSE` in `update()`.
        let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
        // SAFETY: Posts `WM_CLOSE` to this process's main window.
        let _ = unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
    }
}

/// Finds any existing top-level Tinbox window matching `title` and raises it.
#[must_use]
pub fn focus_existing_window_by_title(title: &str) -> bool {
    let title_w = to_wide_null(title);
    // SAFETY: `title_w` is NUL-terminated UTF-16; null class name matches any window class.
    let hwnd = unsafe { FindWindowW(ptr::null(), title_w.as_ptr()) };
    if hwnd.is_null() {
        return false;
    }
    // SAFETY: `hwnd` is a valid window handle returned by `FindWindowW`.
    let _ = unsafe { ShowWindow(hwnd, SW_RESTORE) };
    // SAFETY: Raises the already-running Tinbox window instead of launching a duplicate tray icon.
    let _ = unsafe { SetForegroundWindow(hwnd) };
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_instance_guard_blocks_duplicate_acquire_until_dropped() {
        let name = format!("Local\\TinboxGuardTest_{}", std::process::id());
        let first = SingleInstanceGuard::try_acquire(&name);
        assert!(first.is_some());
        let second = SingleInstanceGuard::try_acquire(&name);
        assert!(second.is_none());
        drop(first);
        let third = SingleInstanceGuard::try_acquire(&name);
        assert!(third.is_some());
    }
}
