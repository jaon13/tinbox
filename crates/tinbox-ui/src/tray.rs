//! Native Windows system tray controller (dedicated Win32 message thread + popup menu).

use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use eframe::egui;

use crate::tray_ffi as ffi;
pub use crate::tray_ffi::build_tray_icon_bgra;
use crate::tray_win;

const MAIN_WINDOW_TITLE: &str = "Tinbox — Native Windows MicroVM Containers";
const CMD_OPEN: u32 = 1001;
const CMD_STATUS: u32 = 1002;
const CMD_STOP_ALL: u32 = 1003;
const CMD_QUIT: u32 = 1004;

static CLASS_SEQ: AtomicU64 = AtomicU64::new(1);

/// User-triggered actions emitted from the Windows system tray icon/menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    ShowWindow,
    StopAllContainers,
    Quit,
}

/// Localized text shown in the Windows tray hover tooltip and context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayStrings {
    pub open: String,
    pub stop_all: String,
    pub quit: String,
    pub status_line: String,
    pub tooltip: String,
}

impl Default for TrayStrings {
    fn default() -> Self {
        Self {
            open: "Open Tinbox".to_owned(),
            stop_all: "Stop All Containers".to_owned(),
            quit: "Quit Tinbox".to_owned(),
            status_line: "Containers: 0 running · API: Off".to_owned(),
            tooltip: "Tinbox — 0 running".to_owned(),
        }
    }
}

/// Live status snapshot reflected in the tray tooltip and context menu.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrayStatus {
    pub running_count: usize,
    pub api_active: bool,
    pub compat_active: bool,
    pub strings: TrayStrings,
}

/// Formats the tray hover tooltip (`Tinbox — N running`).
#[must_use]
pub fn format_tooltip(status: &TrayStatus) -> String {
    format!("Tinbox — {} running", status.running_count)
}

/// Formats the disabled status line inside the tray popup menu.
#[cfg(test)]
#[must_use]
pub fn format_menu_status(status: &TrayStatus) -> String {
    let api = if status.api_active || status.compat_active {
        "On"
    } else {
        "Off"
    };
    format!("Containers: {} running · API: {api}", status.running_count)
}

struct SharedTrayState {
    status: TrayStatus,
    last_tooltip: String,
}

struct TrayWindowState {
    egui_ctx: egui::Context,
    event_tx: Sender<TrayEvent>,
    shared: Arc<Mutex<SharedTrayState>>,
    quit_requested: Arc<AtomicBool>,
    hicon: ffi::HIcon,
    icon_added: bool,
}

impl TrayWindowState {
    fn trigger_show_window(&self) {
        if let Err(err) = self.event_tx.send(TrayEvent::ShowWindow) {
            eprintln!("Tray show-window channel closed: {err}");
        }
        self.egui_ctx
            .send_viewport_cmd(egui::ViewportCommand::Visible(true));
        self.egui_ctx
            .send_viewport_cmd(egui::ViewportCommand::Focus);
        self.egui_ctx.request_repaint();
        tray_win::nudge_own_window(MAIN_WINDOW_TITLE);
    }

    fn show_context_menu(&mut self, hwnd: ffi::Hwnd) {
        // SAFETY: Creates a popup menu destroyed unconditionally below.
        let menu = unsafe { ffi::CreatePopupMenu() };
        if menu.is_null() {
            return;
        }
        let strings = self
            .shared
            .lock()
            .map(|g| g.status.strings.clone())
            .unwrap_or_default();
        let open_w = ffi::to_wide_null(&strings.open);
        let status_w = ffi::to_wide_null(&strings.status_line);
        let stop_w = ffi::to_wide_null(&strings.stop_all);
        let quit_w = ffi::to_wide_null(&strings.quit);
        // SAFETY: `menu` is valid and all item text pointers are NUL-terminated UTF-16.
        unsafe {
            let _ = ffi::AppendMenuW(menu, ffi::MF_STRING, CMD_OPEN as usize, open_w.as_ptr());
            let _ = ffi::SetMenuDefaultItem(menu, CMD_OPEN, 0);
            let _ = ffi::AppendMenuW(
                menu,
                ffi::MF_STRING | ffi::MF_GRAYED | ffi::MF_DISABLED,
                CMD_STATUS as usize,
                status_w.as_ptr(),
            );
            let _ = ffi::AppendMenuW(menu, ffi::MF_SEPARATOR, 0, ptr::null());
            let _ = ffi::AppendMenuW(menu, ffi::MF_STRING, CMD_STOP_ALL as usize, stop_w.as_ptr());
            let _ = ffi::AppendMenuW(menu, ffi::MF_SEPARATOR, 0, ptr::null());
            let _ = ffi::AppendMenuW(menu, ffi::MF_STRING, CMD_QUIT as usize, quit_w.as_ptr());
        }
        let mut pt = ffi::Point::default();
        // SAFETY: Displays popup menu at cursor and posts `WM_NULL` per MSDN tray pattern.
        let cmd = unsafe {
            let _ = ffi::GetCursorPos(&mut pt);
            let _ = ffi::SetForegroundWindow(hwnd);
            let picked = ffi::TrackPopupMenuEx(
                menu,
                ffi::TPM_RETURNCMD | ffi::TPM_NONOTIFY | ffi::TPM_RIGHTBUTTON,
                pt.x,
                pt.y,
                hwnd,
                ptr::null(),
            );
            let _ = ffi::PostMessageW(hwnd, ffi::WM_NULL, 0, 0);
            let _ = ffi::DestroyMenu(menu);
            picked as u32
        };
        match cmd {
            CMD_OPEN => self.trigger_show_window(),
            CMD_STOP_ALL => {
                if let Err(err) = self.event_tx.send(TrayEvent::StopAllContainers) {
                    eprintln!("Tray stop-all channel closed: {err}");
                }
                self.egui_ctx.request_repaint();
                tray_win::nudge_own_window(MAIN_WINDOW_TITLE);
            }
            CMD_QUIT => {
                if self.icon_added {
                    let nid = ffi::new_notify_icon_data(hwnd, self.hicon, "");
                    // SAFETY: Immediately removes the tray icon for responsive quit feedback.
                    let _ = unsafe { ffi::Shell_NotifyIconW(ffi::NIM_DELETE, &nid) };
                    self.icon_added = false;
                }
                self.quit_requested.store(true, Ordering::Release);
                if let Err(err) = self.event_tx.send(TrayEvent::Quit) {
                    eprintln!("Tray quit channel closed: {err}");
                }
                self.egui_ctx
                    .send_viewport_cmd(egui::ViewportCommand::Close);
                self.egui_ctx.request_repaint();
                tray_win::wake_and_close_own_window(MAIN_WINDOW_TITLE);
            }
            _ => {}
        }
    }

    fn refresh_tooltip(&self, hwnd: ffi::Hwnd) {
        if !self.icon_added {
            return;
        }
        let tip = self
            .shared
            .lock()
            .map(|g| g.last_tooltip.clone())
            .unwrap_or_else(|_| "Tinbox — 0 running".to_owned());
        let mut nid = ffi::new_notify_icon_data(hwnd, self.hicon, &tip);
        nid.u_flags = ffi::NIF_TIP;
        // SAFETY: `nid` has valid `cb_size`, `h_wnd`, and NUL-terminated `sz_tip`.
        let _ = unsafe { ffi::Shell_NotifyIconW(ffi::NIM_MODIFY, &nid) };
    }
}

/// # Safety
/// Invoked solely by the Win32 window message dispatcher for windows owned by `tray.rs`.
unsafe extern "system" fn tray_wnd_proc(
    hwnd: ffi::Hwnd,
    msg: u32,
    w_param: usize,
    l_param: isize,
) -> isize {
    // SAFETY: Reads the `TrayWindowState` pointer stored in `GWLP_USERDATA` on the tray thread.
    let state_ptr =
        unsafe { ffi::GetWindowLongPtrW(hwnd, ffi::GWLP_USERDATA) } as *mut TrayWindowState;
    if !state_ptr.is_null() {
        // SAFETY: `state_ptr` stays valid until the message loop exits after `WM_DESTROY`.
        let state = unsafe { &mut *state_ptr };
        match msg {
            ffi::WM_TRAY_CALLBACK => match (l_param as u32) & 0xFFFF {
                ffi::WM_LBUTTONUP | ffi::WM_LBUTTONDBLCLK => {
                    state.trigger_show_window();
                    return 0;
                }
                ffi::WM_RBUTTONUP | ffi::WM_CONTEXTMENU => {
                    state.show_context_menu(hwnd);
                    return 0;
                }
                _ => {}
            },
            ffi::WM_TRAY_REFRESH => {
                state.refresh_tooltip(hwnd);
                return 0;
            }
            ffi::WM_DESTROY => {
                if state.icon_added {
                    let nid = ffi::new_notify_icon_data(hwnd, state.hicon, "");
                    // SAFETY: Removes the tray icon belonging to `hwnd`.
                    let _ = unsafe { ffi::Shell_NotifyIconW(ffi::NIM_DELETE, &nid) };
                    state.icon_added = false;
                }
                if !state.hicon.is_null() {
                    // SAFETY: Destroys the HICON created for this tray host.
                    let _ = unsafe { ffi::DestroyIcon(state.hicon) };
                    state.hicon = ptr::null_mut();
                }
                // SAFETY: Clears user data pointer and exits the Win32 message loop.
                unsafe {
                    let _ = ffi::SetWindowLongPtrW(hwnd, ffi::GWLP_USERDATA, 0);
                    ffi::PostQuitMessage(0);
                }
                return 0;
            }
            _ => {}
        }
    }
    // SAFETY: Forwards unhandled messages to Win32 default window procedure.
    unsafe { ffi::DefWindowProcW(hwnd, msg, w_param, l_param) }
}

/// Manages the background Win32 system tray thread, icon tooltip, and event queue.
pub struct TrayController {
    hwnd_raw: usize,
    event_rx: Receiver<TrayEvent>,
    shared: Arc<Mutex<SharedTrayState>>,
    quit_requested: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl TrayController {
    /// Starts the dedicated Win32 tray thread and registers the Tinbox system tray icon.
    pub fn start(egui_ctx: egui::Context) -> Result<Self, String> {
        let (event_tx, event_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<usize, String>>();
        let status = TrayStatus::default();
        let shared = Arc::new(Mutex::new(SharedTrayState {
            last_tooltip: format_tooltip(&status),
            status,
        }));
        let quit_requested = Arc::new(AtomicBool::new(false));
        let shared_bg = Arc::clone(&shared);
        let quit_bg = Arc::clone(&quit_requested);
        let handle = thread::Builder::new()
            .name("tinbox-tray".to_owned())
            .spawn(move || run_tray_thread(egui_ctx, event_tx, shared_bg, quit_bg, ready_tx))
            .map_err(|e| format!("Failed spawning tray thread: {e}"))?;
        let hwnd_raw = ready_rx
            .recv()
            .map_err(|e| format!("Tray thread exited before ready: {e}"))??;
        Ok(Self {
            hwnd_raw,
            event_rx,
            shared,
            quit_requested,
            thread: Some(handle),
        })
    }

    /// Updates the cached status shown in the tooltip and popup menu, sending `NIM_MODIFY` on change.
    pub fn update_status(&self, status: TrayStatus) {
        let tooltip = if status.strings.tooltip.is_empty() {
            format_tooltip(&status)
        } else {
            status.strings.tooltip.clone()
        };
        let changed = self.shared.lock().is_ok_and(|mut g| {
            let tip_changed = g.last_tooltip != tooltip;
            g.status = status;
            g.last_tooltip = tooltip;
            tip_changed
        });
        if changed && self.hwnd_raw != 0 {
            // SAFETY: `hwnd_raw` is valid until `Drop` posts `WM_CLOSE` and joins the tray thread.
            let _ = unsafe {
                ffi::PostMessageW(self.hwnd_raw as ffi::Hwnd, ffi::WM_TRAY_REFRESH, 0, 0)
            };
        }
    }

    /// Returns `true` once the user clicks `Quit` in the tray context menu.
    #[must_use]
    pub fn is_quit_requested(&self) -> bool {
        self.quit_requested.load(Ordering::Acquire)
    }

    /// Drains all pending tray events without blocking.
    #[must_use]
    pub fn drain_events(&self) -> Vec<TrayEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.event_rx.try_recv() {
            out.push(ev);
        }
        out
    }
}

impl Drop for TrayController {
    fn drop(&mut self) {
        if self.hwnd_raw != 0 {
            // SAFETY: Posts `WM_CLOSE` to destroy the hidden tray host window cleanly.
            let _ = unsafe { ffi::PostMessageW(self.hwnd_raw as ffi::Hwnd, ffi::WM_CLOSE, 0, 0) };
            self.hwnd_raw = 0;
        }
        if let Some(handle) = self.thread.take() {
            if let Err(err) = handle.join() {
                eprintln!("Tray thread panicked during shutdown: {err:?}");
            }
        }
    }
}

fn send_ready(tx: &Sender<Result<usize, String>>, result: Result<usize, String>) -> bool {
    if let Err(err) = tx.send(result) {
        eprintln!("Tray startup receiver dropped: {err}");
        return false;
    }
    true
}

fn run_tray_thread(
    egui_ctx: egui::Context,
    event_tx: Sender<TrayEvent>,
    shared: Arc<Mutex<SharedTrayState>>,
    quit_requested: Arc<AtomicBool>,
    ready_tx: Sender<Result<usize, String>>,
) {
    let seq = CLASS_SEQ.fetch_add(1, Ordering::Relaxed);
    let class_w = ffi::to_wide_null(&format!("TinboxTrayHost_{}_{}", std::process::id(), seq));
    let (h_inst, hwnd) = match ffi::register_tray_host_window(&class_w, tray_wnd_proc) {
        Ok(pair) => pair,
        Err(err) => {
            send_ready(&ready_tx, Err(err));
            return;
        }
    };
    let hicon = match ffi::create_hicon_from_bgra(&build_tray_icon_bgra()) {
        Ok(icon) => icon,
        Err(err) => {
            // SAFETY: Destroys hidden window and unregisters class on icon error.
            unsafe {
                let _ = ffi::DestroyWindow(hwnd);
                let _ = ffi::UnregisterClassW(class_w.as_ptr(), h_inst);
            }
            send_ready(&ready_tx, Err(err));
            return;
        }
    };
    let tip = shared
        .lock()
        .map(|g| g.last_tooltip.clone())
        .unwrap_or_else(|_| "Tinbox — 0 running".to_owned());
    let nid = ffi::new_notify_icon_data(hwnd, hicon, &tip);
    // SAFETY: `nid` points to a valid `NOTIFYICONDATAW` for `hwnd` and `hicon`.
    if unsafe { ffi::Shell_NotifyIconW(ffi::NIM_ADD, &nid) } == 0 {
        // SAFETY: Cleans up HICON, window, and class when notification area is unavailable.
        unsafe {
            let _ = ffi::DestroyIcon(hicon);
            let _ = ffi::DestroyWindow(hwnd);
            let _ = ffi::UnregisterClassW(class_w.as_ptr(), h_inst);
        }
        send_ready(
            &ready_tx,
            Err("Shell_NotifyIconW(NIM_ADD) failed".to_owned()),
        );
        return;
    }
    let state_ptr = Box::into_raw(Box::new(TrayWindowState {
        egui_ctx,
        event_tx,
        shared,
        quit_requested,
        hicon,
        icon_added: true,
    }));
    // SAFETY: Associates `state_ptr` with `hwnd` for the duration of the message loop.
    let _ = unsafe { ffi::SetWindowLongPtrW(hwnd, ffi::GWLP_USERDATA, state_ptr as isize) };
    if !send_ready(&ready_tx, Ok(hwnd as usize)) {
        // SAFETY: Posts `WM_CLOSE` if the caller dropped `ready_rx` during startup.
        let _ = unsafe { ffi::PostMessageW(hwnd, ffi::WM_CLOSE, 0, 0) };
    }
    let mut msg = ffi::Msg {
        hwnd: ptr::null_mut(),
        message: 0,
        w_param: 0,
        l_param: 0,
        time: 0,
        pt: ffi::Point::default(),
    };
    // SAFETY: Standard Win32 thread message loop for `hwnd`.
    while unsafe { ffi::GetMessageW(&mut msg, ptr::null_mut(), 0, 0) } > 0 {
        // SAFETY: Dispatches message to `tray_wnd_proc`.
        unsafe {
            let _ = ffi::TranslateMessage(&msg);
            let _ = ffi::DispatchMessageW(&msg);
        }
    }
    // SAFETY: Message loop ended and `GWLP_USERDATA` was zeroed in `WM_DESTROY`; reclaim once.
    let _state = unsafe { Box::from_raw(state_ptr) };
    // SAFETY: Unregisters the unique window class after the window is destroyed.
    let _ = unsafe { ffi::UnregisterClassW(class_w.as_ptr(), h_inst) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_tooltip_and_menu_status() {
        let idle = TrayStatus::default();
        assert_eq!(format_tooltip(&idle), "Tinbox — 0 running");
        assert_eq!(
            format_menu_status(&idle),
            "Containers: 0 running · API: Off"
        );
        let active = TrayStatus {
            running_count: 3,
            api_active: true,
            compat_active: false,
            ..TrayStatus::default()
        };
        assert_eq!(format_tooltip(&active), "Tinbox — 3 running");
        assert_eq!(
            format_menu_status(&active),
            "Containers: 3 running · API: On"
        );
    }

    #[test]
    fn builds_32x32_argb_icon_buffer_with_visible_center_and_transparent_corners() {
        let buf = build_tray_icon_bgra();
        assert_eq!(buf.len(), 32 * 32 * 4);
        assert_eq!(buf[3], 0);
        let center = (16 * 32 + 16) * 4;
        assert_eq!(buf[center + 3], 255);
        // Emerald micro-container core sits in the upper half of the Open Tin Box icon.
        let core = (11 * 32 + 16) * 4;
        assert_eq!(buf[core + 3], 255);
        assert!(buf[core + 1] > 150);
        assert!(buf[core] > 100);
    }

    #[test]
    fn quit_requested_flag_transitions_from_false_to_true() {
        let flag = Arc::new(AtomicBool::new(false));
        let shared_flag = Arc::clone(&flag);
        assert!(!flag.load(Ordering::Acquire));
        shared_flag.store(true, Ordering::Release);
        assert!(flag.load(Ordering::Acquire));
    }
}
