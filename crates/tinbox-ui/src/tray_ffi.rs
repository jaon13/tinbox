//! Pure Win32 FFI bindings (`kernel32`, `user32`, `gdi32`, `shell32`) for the system tray icon.

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;

pub const ICON_SIZE: i32 = 32;
pub const TRAY_ICON_ID: u32 = 1;
pub const WM_NULL: u32 = 0x0000;
pub const WM_DESTROY: u32 = 0x0002;
pub const WM_CLOSE: u32 = 0x0010;
pub const WM_CONTEXTMENU: u32 = 0x007B;
pub const WM_LBUTTONUP: u32 = 0x0202;
pub const WM_LBUTTONDBLCLK: u32 = 0x0203;
pub const WM_RBUTTONUP: u32 = 0x0205;
pub const WM_TRAY_CALLBACK: u32 = 0x8001; // WM_APP + 1
pub const WM_TRAY_REFRESH: u32 = 0x8002; // WM_APP + 2

pub const NIM_ADD: u32 = 0;
pub const NIM_MODIFY: u32 = 1;
pub const NIM_DELETE: u32 = 2;
pub const NIF_MESSAGE: u32 = 1;
pub const NIF_ICON: u32 = 2;
pub const NIF_TIP: u32 = 4;

pub const MF_STRING: u32 = 0x0000;
pub const MF_GRAYED: u32 = 0x0001;
pub const MF_DISABLED: u32 = 0x0002;
pub const MF_SEPARATOR: u32 = 0x0800;
pub const TPM_RIGHTBUTTON: u32 = 0x0002;
pub const TPM_NONOTIFY: u32 = 0x0080;
pub const TPM_RETURNCMD: u32 = 0x0100;
pub const SW_RESTORE: i32 = 9;
pub const GWLP_USERDATA: i32 = -21;

pub type Hwnd = *mut c_void;
pub type HInstance = *mut c_void;
pub type HIcon = *mut c_void;
pub type HMenu = *mut c_void;
pub type Hdc = *mut c_void;
pub type HBitmap = *mut c_void;
pub type WndProc = unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize;

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
pub struct Msg {
    pub hwnd: Hwnd,
    pub message: u32,
    pub w_param: usize,
    pub l_param: isize,
    pub time: u32,
    pub pt: Point,
}

#[repr(C)]
pub struct WndClassExW {
    pub cb_size: u32,
    pub style: u32,
    pub lpfn_wnd_proc: WndProc,
    pub cb_cls_extra: i32,
    pub cb_wnd_extra: i32,
    pub h_instance: HInstance,
    pub h_icon: HIcon,
    pub h_cursor: *mut c_void,
    pub hbr_background: *mut c_void,
    pub lpsz_menu_name: *const u16,
    pub lpsz_class_name: *const u16,
    pub h_icon_sm: HIcon,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

#[repr(C)]
pub struct NotifyIconDataW {
    pub cb_size: u32,
    pub h_wnd: Hwnd,
    pub u_id: u32,
    pub u_flags: u32,
    pub u_callback_message: u32,
    pub h_icon: HIcon,
    pub sz_tip: [u16; 128],
    pub dw_state: u32,
    pub dw_state_mask: u32,
    pub sz_info: [u16; 256],
    pub u_timeout_or_version: u32,
    pub sz_info_title: [u16; 64],
    pub dw_info_flags: u32,
    pub guid_item: Guid,
    pub h_balloon_icon: HIcon,
}

#[repr(C)]
struct BitmapInfoHeader {
    bi_size: u32,
    bi_width: i32,
    bi_height: i32,
    bi_planes: u16,
    bi_bit_count: u16,
    bi_compression: u32,
    bi_size_image: u32,
    bi_x_pels_per_meter: i32,
    bi_y_pels_per_meter: i32,
    bi_clr_used: u32,
    bi_clr_important: u32,
}

#[repr(C)]
struct BitmapInfo {
    bmi_header: BitmapInfoHeader,
    bmi_colors: [u32; 1],
}

#[repr(C)]
struct IconInfo {
    f_icon: i32,
    x_hotspot: u32,
    y_hotspot: u32,
    hbm_mask: HBitmap,
    hbm_color: HBitmap,
}

#[link(name = "kernel32")]
extern "system" {
    pub fn GetModuleHandleW(name: *const u16) -> HInstance;
}

#[link(name = "user32")]
extern "system" {
    pub fn RegisterClassExW(wcx: *const WndClassExW) -> u16;
    pub fn UnregisterClassW(cls: *const u16, inst: HInstance) -> i32;
    pub fn CreateWindowExW(
        ex: u32,
        cls: *const u16,
        title: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: Hwnd,
        menu: HMenu,
        inst: HInstance,
        param: *mut c_void,
    ) -> Hwnd;
    pub fn DestroyWindow(hwnd: Hwnd) -> i32;
    pub fn DefWindowProcW(hwnd: Hwnd, msg: u32, wp: usize, lp: isize) -> isize;
    pub fn GetMessageW(msg: *mut Msg, hwnd: Hwnd, min: u32, max: u32) -> i32;
    pub fn TranslateMessage(msg: *const Msg) -> i32;
    pub fn DispatchMessageW(msg: *const Msg) -> isize;
    pub fn PostMessageW(hwnd: Hwnd, msg: u32, wp: usize, lp: isize) -> i32;
    pub fn PostQuitMessage(code: i32);
    pub fn SetWindowLongPtrW(hwnd: Hwnd, idx: i32, val: isize) -> isize;
    pub fn GetWindowLongPtrW(hwnd: Hwnd, idx: i32) -> isize;
    pub fn CreatePopupMenu() -> HMenu;
    pub fn AppendMenuW(menu: HMenu, flags: u32, id: usize, item: *const u16) -> i32;
    pub fn SetMenuDefaultItem(menu: HMenu, item: u32, by_pos: u32) -> i32;
    pub fn TrackPopupMenuEx(
        menu: HMenu,
        flags: u32,
        x: i32,
        y: i32,
        hwnd: Hwnd,
        tpm: *const c_void,
    ) -> i32;
    pub fn DestroyMenu(menu: HMenu) -> i32;
    pub fn GetCursorPos(pt: *mut Point) -> i32;
    pub fn SetForegroundWindow(hwnd: Hwnd) -> i32;
    pub fn FindWindowW(cls: *const u16, title: *const u16) -> Hwnd;
    pub fn ShowWindow(hwnd: Hwnd, cmd: i32) -> i32;
    fn GetDC(hwnd: Hwnd) -> Hdc;
    fn ReleaseDC(hwnd: Hwnd, hdc: Hdc) -> i32;
    fn CreateIconIndirect(info: *const IconInfo) -> HIcon;
    pub fn DestroyIcon(icon: HIcon) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateDIBSection(
        hdc: Hdc,
        bmi: *const BitmapInfo,
        usage: u32,
        bits: *mut *mut c_void,
        sec: *mut c_void,
        off: u32,
    ) -> HBitmap;
    fn CreateBitmap(w: i32, h: i32, planes: u32, bpp: u32, bits: *const c_void) -> HBitmap;
    fn DeleteObject(obj: *mut c_void) -> i32;
}

#[link(name = "shell32")]
extern "system" {
    pub fn Shell_NotifyIconW(msg: u32, data: *const NotifyIconDataW) -> i32;
}

pub fn to_wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Generates a 32x32 premultiplied BGRA icon buffer (dark-navy rounded tile + cyan box motif).
#[must_use]
pub fn build_tray_icon_bgra() -> Vec<u8> {
    let size = ICON_SIZE as usize;
    let mut buf = vec![0_u8; size * size * 4];
    let r_corner = 6.0_f32;
    let half = (size as f32 - 1.0) * 0.5;
    let inner_half = half - r_corner;
    for y in 0..size {
        for x in 0..size {
            let dx = ((x as f32 - half).abs() - inner_half).max(0.0);
            let dy = ((y as f32 - half).abs() - inner_half).max(0.0);
            let dist = (dx * dx + dy * dy).sqrt();
            if dist > r_corner + 0.6 {
                continue;
            }
            let alpha = if dist > r_corner - 0.5 {
                ((r_corner + 0.6 - dist) / 1.1).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let on_rim = dist > r_corner - 1.6;
            let in_frame = (7..=24).contains(&x)
                && (7..=24).contains(&y)
                && (x <= 9 || x >= 22 || y <= 9 || y >= 22);
            let in_top_cap = (7..=24).contains(&x) && (7..=12).contains(&y);
            let in_core = (13..=18).contains(&x) && (15..=20).contains(&y);
            let (r, g, b) = if in_core || (in_top_cap && in_frame) {
                (56_u8, 189_u8, 248_u8)
            } else if in_frame {
                (59_u8, 130_u8, 246_u8)
            } else if on_rim {
                (48_u8, 66_u8, 102_u8)
            } else {
                (17_u8, 24_u8, 39_u8)
            };
            let off = (y * size + x) * 4;
            buf[off] = (f32::from(b) * alpha) as u8;
            buf[off + 1] = (f32::from(g) * alpha) as u8;
            buf[off + 2] = (f32::from(r) * alpha) as u8;
            buf[off + 3] = (255.0 * alpha) as u8;
        }
    }
    buf
}

pub fn new_notify_icon_data(hwnd: Hwnd, hicon: HIcon, tooltip: &str) -> NotifyIconDataW {
    let mut sz_tip = [0_u16; 128];
    for (slot, ch) in sz_tip.iter_mut().take(127).zip(tooltip.encode_utf16()) {
        *slot = ch;
    }
    NotifyIconDataW {
        cb_size: size_of::<NotifyIconDataW>() as u32,
        h_wnd: hwnd,
        u_id: TRAY_ICON_ID,
        u_flags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        u_callback_message: WM_TRAY_CALLBACK,
        h_icon: hicon,
        sz_tip,
        dw_state: 0,
        dw_state_mask: 0,
        sz_info: [0; 256],
        u_timeout_or_version: 0,
        sz_info_title: [0; 64],
        dw_info_flags: 0,
        guid_item: Guid {
            data1: 0,
            data2: 0,
            data3: 0,
            data4: [0; 8],
        },
        h_balloon_icon: ptr::null_mut(),
    }
}

pub fn create_hicon_from_bgra(pixels: &[u8]) -> Result<HIcon, String> {
    let bmi = BitmapInfo {
        bmi_header: BitmapInfoHeader {
            bi_size: size_of::<BitmapInfoHeader>() as u32,
            bi_width: ICON_SIZE,
            bi_height: -ICON_SIZE,
            bi_planes: 1,
            bi_bit_count: 32,
            bi_compression: 0,
            bi_size_image: 0,
            bi_x_pels_per_meter: 0,
            bi_y_pels_per_meter: 0,
            bi_clr_used: 0,
            bi_clr_important: 0,
        },
        bmi_colors: [0],
    };
    // SAFETY: Acquires screen DC for DIB creation; released immediately below.
    let hdc = unsafe { GetDC(ptr::null_mut()) };
    let mut bits_ptr: *mut c_void = ptr::null_mut();
    // SAFETY: `bmi` describes a top-down 32x32 BGRA DIB; `bits_ptr` receives the GDI buffer.
    let color_bmp = unsafe { CreateDIBSection(hdc, &bmi, 0, &mut bits_ptr, ptr::null_mut(), 0) };
    if !hdc.is_null() {
        // SAFETY: Releases the screen DC acquired above.
        let _ = unsafe { ReleaseDC(ptr::null_mut(), hdc) };
    }
    if color_bmp.is_null() || bits_ptr.is_null() {
        if !color_bmp.is_null() {
            // SAFETY: Frees partially allocated bitmap on error.
            let _ = unsafe { DeleteObject(color_bmp) };
        }
        return Err("CreateDIBSection failed for tray icon".to_owned());
    }
    // SAFETY: `bits_ptr` holds `32 * 32 * 4` writable bytes allocated by `CreateDIBSection`.
    unsafe { ptr::copy_nonoverlapping(pixels.as_ptr(), bits_ptr.cast::<u8>(), pixels.len()) };
    // SAFETY: Allocates 1-bpp mask bitmap required by `CreateIconIndirect`.
    let mask_bmp = unsafe { CreateBitmap(ICON_SIZE, ICON_SIZE, 1, 1, ptr::null()) };
    if mask_bmp.is_null() {
        // SAFETY: Releases `color_bmp` before returning error.
        let _ = unsafe { DeleteObject(color_bmp) };
        return Err("CreateBitmap failed for tray icon mask".to_owned());
    }
    let info = IconInfo {
        f_icon: 1,
        x_hotspot: 0,
        y_hotspot: 0,
        hbm_mask: mask_bmp,
        hbm_color: color_bmp,
    };
    // SAFETY: Both GDI bitmaps are valid; `CreateIconIndirect` duplicates their pixel data.
    let hicon = unsafe { CreateIconIndirect(&info) };
    // SAFETY: Deletes temporary GDI color bitmap after `CreateIconIndirect`.
    let _ = unsafe { DeleteObject(color_bmp) };
    // SAFETY: Deletes temporary GDI mask bitmap after `CreateIconIndirect`.
    let _ = unsafe { DeleteObject(mask_bmp) };
    if hicon.is_null() {
        return Err("CreateIconIndirect returned null HICON".to_owned());
    }
    Ok(hicon)
}

pub fn register_tray_host_window(
    class_w: &[u16],
    wnd_proc: WndProc,
) -> Result<(HInstance, Hwnd), String> {
    let title_w = to_wide_null("TinboxTrayHost");
    // SAFETY: Null module name queries the current process HINSTANCE.
    let h_inst = unsafe { GetModuleHandleW(ptr::null()) };
    let wcx = WndClassExW {
        cb_size: size_of::<WndClassExW>() as u32,
        style: 0,
        lpfn_wnd_proc: wnd_proc,
        cb_cls_extra: 0,
        cb_wnd_extra: 0,
        h_instance: h_inst,
        h_icon: ptr::null_mut(),
        h_cursor: ptr::null_mut(),
        hbr_background: ptr::null_mut(),
        lpsz_menu_name: ptr::null(),
        lpsz_class_name: class_w.as_ptr(),
        h_icon_sm: ptr::null_mut(),
    };
    // SAFETY: `wcx` is initialized with valid size, callback, and NUL-terminated class name.
    if unsafe { RegisterClassExW(&wcx) } == 0 {
        return Err("RegisterClassExW failed for tray window".to_owned());
    }
    // SAFETY: Creates a hidden host window for `Shell_NotifyIconW` messages.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_w.as_ptr(),
            title_w.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            h_inst,
            ptr::null_mut(),
        )
    };
    if hwnd.is_null() {
        // SAFETY: Cleans up the registered window class on creation failure.
        let _ = unsafe { UnregisterClassW(class_w.as_ptr(), h_inst) };
        return Err("CreateWindowExW failed for tray window".to_owned());
    }
    Ok((h_inst, hwnd))
}

pub fn nudge_window_by_title(title: &str) {
    let title_w = to_wide_null(title);
    // SAFETY: `title_w` is NUL-terminated UTF-16; null class name matches any window class.
    let hwnd = unsafe { FindWindowW(ptr::null(), title_w.as_ptr()) };
    if !hwnd.is_null() {
        // SAFETY: `hwnd` was returned by `FindWindowW` as an existing window handle.
        let _ = unsafe { ShowWindow(hwnd, SW_RESTORE) };
        // SAFETY: Brings the unhidden Tinbox window to foreground.
        let _ = unsafe { SetForegroundWindow(hwnd) };
    }
}
