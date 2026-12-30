//! Dynamic FFI loader and RAII wrappers for Windows HCS (`computecore.dll`).

use std::ffi::{c_void, CString};
use std::mem::transmute;
use std::ptr;
use std::sync::Arc;

type Raw = *mut c_void;
type FnCreateOp = unsafe extern "system" fn(*const c_void, *const c_void) -> Raw;
type FnWaitOp = unsafe extern "system" fn(Raw, u32, *mut *mut u16) -> i32;
type FnCloseHandle = unsafe extern "system" fn(Raw);
type FnCreateSys =
    unsafe extern "system" fn(*const u16, *const u16, Raw, *const c_void, *mut Raw) -> i32;
type FnSysOpOpt = unsafe extern "system" fn(Raw, Raw, *const u16) -> i32;
type FnModifySys = unsafe extern "system" fn(Raw, Raw, *const u16, Raw) -> i32;
type FnGrantVmAccess = unsafe extern "system" fn(*const u16, *const u16) -> i32;

const INFINITE_MS: u32 = u32::MAX;

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(name: *const u16) -> Raw;
    fn FreeLibrary(module: Raw) -> i32;
    fn GetProcAddress(module: Raw, name: *const u8) -> *const c_void;
    fn GetLastError() -> u32;
}

#[link(name = "ole32")]
extern "system" {
    fn CoTaskMemFree(pv: *mut c_void);
}

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn take_cotask_string(ptr_wide: *mut u16) -> Option<String> {
    if ptr_wide.is_null() {
        return None;
    }
    let mut len = 0usize;
    // SAFETY: `ptr_wide` is a NUL-terminated UTF-16 string returned by HCS (`CoTaskMemAlloc`).
    let text = unsafe {
        while *ptr_wide.add(len) != 0 && len < 1_048_576 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr_wide, len))
    };
    // SAFETY: HCS allocates result document strings with `CoTaskMemAlloc`.
    unsafe { CoTaskMemFree(ptr_wide.cast()) };
    (!text.is_empty()).then_some(text)
}

fn load_symbol(module: Raw, name: &str) -> Result<*const c_void, String> {
    let cname = CString::new(name).map_err(|_| format!("Invalid symbol name: {name}"))?;
    // SAFETY: `module` is a live DLL handle; `cname` is NUL-terminated ASCII.
    let sym = unsafe { GetProcAddress(module, cname.as_ptr().cast()) };
    if sym.is_null() {
        return Err(format!("computecore.dll missing export '{name}'"));
    }
    Ok(sym)
}

/// Dynamically loaded Windows Host Compute Service API table.
pub struct HcsApi {
    module: Raw,
    create_op: FnCreateOp,
    wait_op: FnWaitOp,
    close_op: FnCloseHandle,
    create_sys: FnCreateSys,
    start_sys: FnSysOpOpt,
    shutdown_sys: FnSysOpOpt,
    terminate_sys: FnSysOpOpt,
    close_sys: FnCloseHandle,
    get_props: FnSysOpOpt,
    modify_sys: FnModifySys,
    grant_vm_access: Option<FnGrantVmAccess>,
}

// SAFETY: Exported HCS function pointers are process-wide immutable; `module` is freed on drop.
unsafe impl Send for HcsApi {}
// SAFETY: HCS API functions are thread-safe per Microsoft documentation.
unsafe impl Sync for HcsApi {}

impl Drop for HcsApi {
    fn drop(&mut self) {
        if !self.module.is_null() {
            // SAFETY: `self.module` was loaded by `LoadLibraryW` in `HcsApi::load`.
            let _ = unsafe { FreeLibrary(self.module) };
            self.module = ptr::null_mut();
        }
    }
}

impl HcsApi {
    /// Loads `computecore.dll` and resolves required HCS v2 entry points.
    pub fn load() -> Result<Arc<Self>, String> {
        let name = wide_null("computecore.dll");
        // SAFETY: `name` is a valid NUL-terminated UTF-16 DLL name.
        let module = unsafe { LoadLibraryW(name.as_ptr()) };
        if module.is_null() {
            // SAFETY: Reads thread-local Win32 error state.
            let err = unsafe { GetLastError() };
            return Err(format!("LoadLibraryW(computecore.dll) failed ({err})"));
        }

        let init = (|| -> Result<Arc<Self>, String> {
            let p_create_op = load_symbol(module, "HcsCreateOperation")?;
            let p_wait_op = load_symbol(module, "HcsWaitForOperationResult")?;
            let p_close_op = load_symbol(module, "HcsCloseOperation")?;
            let p_create_sys = load_symbol(module, "HcsCreateComputeSystem")?;
            let p_start_sys = load_symbol(module, "HcsStartComputeSystem")?;
            let p_shutdown_sys = load_symbol(module, "HcsShutDownComputeSystem")?;
            let p_terminate_sys = load_symbol(module, "HcsTerminateComputeSystem")?;
            let p_close_sys = load_symbol(module, "HcsCloseComputeSystem")?;
            let p_get_props = load_symbol(module, "HcsGetComputeSystemProperties")?;
            let p_modify_sys = load_symbol(module, "HcsModifyComputeSystem")?;
            let p_grant = load_symbol(module, "HcsGrantVmAccess").ok();

            // SAFETY: Each pointer was resolved from `computecore.dll` with matching HCS ABI.
            unsafe {
                Ok(Arc::new(Self {
                    module,
                    create_op: transmute::<*const c_void, FnCreateOp>(p_create_op),
                    wait_op: transmute::<*const c_void, FnWaitOp>(p_wait_op),
                    close_op: transmute::<*const c_void, FnCloseHandle>(p_close_op),
                    create_sys: transmute::<*const c_void, FnCreateSys>(p_create_sys),
                    start_sys: transmute::<*const c_void, FnSysOpOpt>(p_start_sys),
                    shutdown_sys: transmute::<*const c_void, FnSysOpOpt>(p_shutdown_sys),
                    terminate_sys: transmute::<*const c_void, FnSysOpOpt>(p_terminate_sys),
                    close_sys: transmute::<*const c_void, FnCloseHandle>(p_close_sys),
                    get_props: transmute::<*const c_void, FnSysOpOpt>(p_get_props),
                    modify_sys: transmute::<*const c_void, FnModifySys>(p_modify_sys),
                    grant_vm_access: p_grant
                        .map(|p| transmute::<*const c_void, FnGrantVmAccess>(p)),
                }))
            }
        })();

        if init.is_err() {
            // SAFETY: Release DLL handle when symbol resolution fails.
            let _ = unsafe { FreeLibrary(module) };
        }
        init
    }

    /// Grants a compute system worker process access to `file_path` (best-effort optional API).
    pub fn grant_vm_access(&self, vm_id: &str, file_path: &str) -> Result<(), String> {
        let Some(func) = self.grant_vm_access else {
            return Ok(());
        };
        let id_w = wide_null(vm_id);
        let path_w = wide_null(file_path);
        // SAFETY: Both arguments are valid NUL-terminated UTF-16 strings.
        let hr = unsafe { func(id_w.as_ptr(), path_w.as_ptr()) };
        if hr < 0 {
            return Err(format!(
                "HcsGrantVmAccess({vm_id}, {file_path}) failed (HRESULT 0x{:08X})",
                hr as u32
            ));
        }
        Ok(())
    }

    fn new_op(&self) -> Result<Raw, String> {
        // SAFETY: Null context/callback creates a synchronous-wait HCS operation handle.
        let op = unsafe { (self.create_op)(ptr::null(), ptr::null()) };
        if op.is_null() {
            return Err("HcsCreateOperation returned null handle".to_owned());
        }
        Ok(op)
    }

    fn wait_op(&self, op: Raw, label: &str, timeout_ms: u32) -> Result<Option<String>, String> {
        let mut res_wide: *mut u16 = ptr::null_mut();
        // SAFETY: `op` is a valid HCS operation handle; `res_wide` receives optional JSON string.
        let hr = unsafe { (self.wait_op)(op, timeout_ms, &mut res_wide) };
        let doc = take_cotask_string(res_wide);
        if hr < 0 {
            let detail = doc.unwrap_or_default();
            return Err(format!(
                "{label} failed (HRESULT 0x{:08X}) {detail}",
                hr as u32
            ));
        }
        Ok(doc)
    }

    /// Creates a new HCS compute system handle from an HCS JSON v2 configuration document.
    pub fn create_compute_system(
        self: &Arc<Self>,
        id: &str,
        config_json: &str,
        timeout_ms: u32,
    ) -> Result<HcsComputeSystem, String> {
        let op = self.new_op()?;
        let _op_guard = OpGuard { api: self, op };
        let id_w = wide_null(id);
        let cfg_w = wide_null(config_json);
        let mut sys_h: Raw = ptr::null_mut();
        // SAFETY: `id_w` and `cfg_w` are NUL-terminated UTF-16; `sys_h` is writable.
        let hr = unsafe {
            (self.create_sys)(id_w.as_ptr(), cfg_w.as_ptr(), op, ptr::null(), &mut sys_h)
        };
        if hr < 0 {
            return Err(format!(
                "HcsCreateComputeSystem failed (HRESULT 0x{:08X})",
                hr as u32
            ));
        }
        let guard = HcsComputeSystem {
            api: Arc::clone(self),
            handle: sys_h,
        };
        let wait_res = self.wait_op(op, "HcsCreateComputeSystem", timeout_ms);
        if let Err(e) = wait_res {
            let _ = guard.handle;
            return Err(e);
        }
        Ok(guard)
    }

    fn run_sys_op(
        &self,
        handle: Raw,
        func: FnSysOpOpt,
        label: &str,
        opt_json: Option<&str>,
        timeout_ms: u32,
    ) -> Result<Option<String>, String> {
        let op = self.new_op()?;
        let _op_guard = OpGuard { api: self, op };
        let opt_w = opt_json.map(wide_null);
        let opt_ptr = opt_w.as_ref().map_or(ptr::null(), |v| v.as_ptr());
        // SAFETY: `handle` and `op` are valid HCS handles; `opt_ptr` is null or UTF-16 NUL-terminated.
        let hr = unsafe { func(handle, op, opt_ptr) };
        if hr < 0 {
            return Err(format!(
                "{label} submit failed (HRESULT 0x{:08X})",
                hr as u32
            ));
        }
        self.wait_op(op, label, timeout_ms)
    }
}

struct OpGuard<'a> {
    api: &'a HcsApi,
    op: Raw,
}

impl Drop for OpGuard<'_> {
    fn drop(&mut self) {
        if !self.op.is_null() {
            // SAFETY: `self.op` is an owned HCS operation handle closed once on drop.
            unsafe { (self.api.close_op)(self.op) };
            self.op = ptr::null_mut();
        }
    }
}

/// Owned HCS compute system handle that closes automatically on drop.
pub struct HcsComputeSystem {
    api: Arc<HcsApi>,
    handle: Raw,
}

// SAFETY: `handle` is owned exclusively by this struct and HCS API calls are thread-safe.
unsafe impl Send for HcsComputeSystem {}

impl HcsComputeSystem {
    pub fn start(&self, timeout_ms: u32) -> Result<Option<String>, String> {
        self.api.run_sys_op(
            self.handle,
            self.api.start_sys,
            "HcsStartComputeSystem",
            None,
            timeout_ms,
        )
    }

    pub fn get_properties(
        &self,
        query_json: Option<&str>,
        timeout_ms: u32,
    ) -> Result<Option<String>, String> {
        self.api.run_sys_op(
            self.handle,
            self.api.get_props,
            "HcsGetComputeSystemProperties",
            query_json,
            timeout_ms,
        )
    }

    pub fn modify(&self, config_json: &str, timeout_ms: u32) -> Result<Option<String>, String> {
        let op = self.api.new_op()?;
        let _op_guard = OpGuard { api: &self.api, op };
        let cfg_w = wide_null(config_json);
        // SAFETY: `self.handle` and `op` are valid HCS handles; `cfg_w` is NUL-terminated UTF-16;
        // null identity uses the calling process token (LocalSystem in the broker service).
        let hr = unsafe { (self.api.modify_sys)(self.handle, op, cfg_w.as_ptr(), ptr::null_mut()) };
        if hr < 0 {
            return Err(format!(
                "HcsModifyComputeSystem submit failed (HRESULT 0x{:08X})",
                hr as u32
            ));
        }
        self.api.wait_op(op, "HcsModifyComputeSystem", timeout_ms)
    }

    pub fn shutdown(&self, timeout_ms: u32) -> Result<Option<String>, String> {
        self.api.run_sys_op(
            self.handle,
            self.api.shutdown_sys,
            "HcsShutDownComputeSystem",
            None,
            timeout_ms,
        )
    }

    pub fn terminate(&self) -> Result<Option<String>, String> {
        self.api.run_sys_op(
            self.handle,
            self.api.terminate_sys,
            "HcsTerminateComputeSystem",
            None,
            INFINITE_MS,
        )
    }
}

impl Drop for HcsComputeSystem {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` is an owned HCS compute system handle closed once on drop.
            unsafe { (self.api.close_sys)(self.handle) };
            self.handle = ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_computecore_dll_and_exports() {
        let api = HcsApi::load();
        assert!(
            api.is_ok(),
            "expected computecore.dll load ok: {:?}",
            api.err()
        );
    }
}
