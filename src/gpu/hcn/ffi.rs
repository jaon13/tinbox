//! Dynamic FFI loader for Windows Host Compute Network (`computenetwork.dll`).

use std::ffi::{c_void, CString};
use std::mem::transmute;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;

use super::super::hvsock::{parse_guid, Guid};
use super::{parse_endpoint_with_network_fallback, HnsEndpointInfo};

type Raw = *mut c_void;
type FnEnumerateNetworks =
    unsafe extern "system" fn(*const u16, *mut *mut u16, *mut *mut u16) -> i32;
type FnOpenNetwork = unsafe extern "system" fn(*const Guid, *mut Raw, *mut *mut u16) -> i32;
type FnQueryProperties =
    unsafe extern "system" fn(Raw, *const u16, *mut *mut u16, *mut *mut u16) -> i32;
type FnCloseHandle = unsafe extern "system" fn(Raw) -> i32;
type FnCreateEndpoint =
    unsafe extern "system" fn(Raw, *const Guid, *const u16, *mut Raw, *mut *mut u16) -> i32;
type FnDeleteEndpoint = unsafe extern "system" fn(*const Guid, *mut *mut u16) -> i32;

static ENDPOINT_SEQ: AtomicU64 = AtomicU64::new(1);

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
    // SAFETY: `ptr_wide` is a NUL-terminated UTF-16 string allocated by HCN via `CoTaskMemAlloc`.
    let text = unsafe {
        while *ptr_wide.add(len) != 0 && len < 1_048_576 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr_wide, len))
    };
    // SAFETY: HCN allocates output JSON and error record strings with `CoTaskMemAlloc`.
    unsafe { CoTaskMemFree(ptr_wide.cast()) };
    (!text.is_empty()).then_some(text)
}

fn load_symbol(module: Raw, name: &str) -> Result<*const c_void, String> {
    let cname = CString::new(name).map_err(|_| format!("Invalid symbol name: {name}"))?;
    // SAFETY: `module` is a live DLL handle; `cname` is NUL-terminated ASCII.
    let sym = unsafe { GetProcAddress(module, cname.as_ptr().cast()) };
    if sym.is_null() {
        return Err(format!("computenetwork.dll missing export '{name}'"));
    }
    Ok(sym)
}

fn format_hr_err(op: &str, hr: i32, err_ptr: *mut u16) -> String {
    let detail = take_cotask_string(err_ptr).unwrap_or_default();
    if detail.is_empty() {
        format!("{op} failed (HRESULT 0x{:08X})", hr as u32)
    } else {
        format!("{op} failed (HRESULT 0x{:08X}): {detail}", hr as u32)
    }
}

pub(super) fn generate_endpoint_guid() -> String {
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0u128, |d| d.as_nanos());
    let seq = ENDPOINT_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = u64::from(std::process::id());
    let hi = (ns as u64) ^ pid.rotate_left(13) ^ seq.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let lo = ((ns >> 64) as u64) ^ seq.rotate_left(29) ^ pid.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let p1 = (hi >> 32) as u32;
    let p2 = (hi >> 16) as u16;
    let p3 = ((hi as u16) & 0x0fff) | 0x4000;
    let p4 = ((lo >> 48) as u16 & 0x3fff) | 0x8000;
    let p5 = lo & 0x0000_ffff_ffff_ffff;
    format!("{p1:08x}-{p2:04x}-{p3:04x}-{p4:04x}-{p5:012x}")
}

pub(super) struct HcnApi {
    module: Raw,
    enum_networks: FnEnumerateNetworks,
    open_network: FnOpenNetwork,
    query_net_props: FnQueryProperties,
    close_network: FnCloseHandle,
    create_endpoint: FnCreateEndpoint,
    query_ep_props: Option<FnQueryProperties>,
    delete_endpoint: FnDeleteEndpoint,
    close_endpoint: FnCloseHandle,
}

impl Drop for HcnApi {
    fn drop(&mut self) {
        if !self.module.is_null() {
            // SAFETY: `self.module` was returned by `LoadLibraryW` in `HcnApi::try_load`.
            let _ = unsafe { FreeLibrary(self.module) };
            self.module = ptr::null_mut();
        }
    }
}

impl HcnApi {
    pub(super) fn try_load() -> Result<Option<Self>, String> {
        let name = wide_null("computenetwork.dll");
        // SAFETY: `name` is a valid NUL-terminated UTF-16 DLL name.
        let module = unsafe { LoadLibraryW(name.as_ptr()) };
        if module.is_null() {
            // SAFETY: Reads thread-local Win32 error code immediately after failed load.
            let _err = unsafe { GetLastError() };
            return Ok(None);
        }

        let init = (|| -> Result<Self, String> {
            let p_enum = load_symbol(module, "HcnEnumerateNetworks")?;
            let p_open = load_symbol(module, "HcnOpenNetwork")?;
            let p_query_net = load_symbol(module, "HcnQueryNetworkProperties")?;
            let p_close_net = load_symbol(module, "HcnCloseNetwork")?;
            let p_create_ep = load_symbol(module, "HcnCreateEndpoint")?;
            let p_delete_ep = load_symbol(module, "HcnDeleteEndpoint")?;
            let p_close_ep = load_symbol(module, "HcnCloseEndpoint")?;
            let p_query_ep = load_symbol(module, "HcnQueryEndpointProperties").ok();

            // SAFETY: Each symbol was resolved from `computenetwork.dll` with matching HCN ABI.
            unsafe {
                Ok(Self {
                    module,
                    enum_networks: transmute::<*const c_void, FnEnumerateNetworks>(p_enum),
                    open_network: transmute::<*const c_void, FnOpenNetwork>(p_open),
                    query_net_props: transmute::<*const c_void, FnQueryProperties>(p_query_net),
                    close_network: transmute::<*const c_void, FnCloseHandle>(p_close_net),
                    create_endpoint: transmute::<*const c_void, FnCreateEndpoint>(p_create_ep),
                    query_ep_props: p_query_ep
                        .map(|p| transmute::<*const c_void, FnQueryProperties>(p)),
                    delete_endpoint: transmute::<*const c_void, FnDeleteEndpoint>(p_delete_ep),
                    close_endpoint: transmute::<*const c_void, FnCloseHandle>(p_close_ep),
                })
            }
        })();

        match init {
            Ok(api) => Ok(Some(api)),
            Err(e) => {
                // SAFETY: Releases DLL handle when required symbol resolution fails.
                let _ = unsafe { FreeLibrary(module) };
                Err(e)
            }
        }
    }

    pub(super) fn enumerate_networks(&self) -> Result<Vec<String>, String> {
        let query = wide_null("");
        let mut out_ptr: *mut u16 = ptr::null_mut();
        let mut err_ptr: *mut u16 = ptr::null_mut();
        // SAFETY: `query` is NUL-terminated UTF-16; output pointers are valid writable locals.
        let hr = unsafe { (self.enum_networks)(query.as_ptr(), &mut out_ptr, &mut err_ptr) };
        if hr < 0 {
            let _ = take_cotask_string(out_ptr);
            return Err(format_hr_err("HcnEnumerateNetworks", hr, err_ptr));
        }
        let _ = take_cotask_string(err_ptr);
        let Some(raw) = take_cotask_string(out_ptr) else {
            return Ok(Vec::new());
        };
        serde_json::from_str::<Vec<String>>(&raw)
            .map_err(|e| format!("Failed parsing HcnEnumerateNetworks JSON: {e}"))
    }

    pub(super) fn query_network_properties(&self, network_id: &str) -> Result<String, String> {
        let guid = parse_guid(network_id)?;
        let mut handle: Raw = ptr::null_mut();
        let mut err_ptr: *mut u16 = ptr::null_mut();
        // SAFETY: `guid` is a valid `GUID`; `handle` and `err_ptr` are writable out-params.
        let hr = unsafe { (self.open_network)(&guid, &mut handle, &mut err_ptr) };
        if hr < 0 || handle.is_null() {
            return Err(format_hr_err("HcnOpenNetwork", hr, err_ptr));
        }
        let _ = take_cotask_string(err_ptr);

        let query = wide_null("");
        let mut props_ptr: *mut u16 = ptr::null_mut();
        let mut qerr_ptr: *mut u16 = ptr::null_mut();
        // SAFETY: `handle` is an open `HCN_NETWORK`; `query` is NUL-terminated UTF-16.
        let qhr = unsafe {
            (self.query_net_props)(handle, query.as_ptr(), &mut props_ptr, &mut qerr_ptr)
        };
        // SAFETY: `handle` was opened by `HcnOpenNetwork` above and is closed exactly once.
        let _ = unsafe { (self.close_network)(handle) };

        if qhr < 0 {
            let _ = take_cotask_string(props_ptr);
            return Err(format_hr_err("HcnQueryNetworkProperties", qhr, qerr_ptr));
        }
        let _ = take_cotask_string(qerr_ptr);
        Ok(take_cotask_string(props_ptr).unwrap_or_default())
    }

    pub(super) fn create_and_query_endpoint(
        &self,
        network_id: &str,
        net_props_json: &str,
        endpoint_id: &str,
        vm_hint: &str,
    ) -> Result<HnsEndpointInfo, String> {
        let net_guid = parse_guid(network_id)?;
        let ep_guid = parse_guid(endpoint_id)?;
        let mut net_handle: Raw = ptr::null_mut();
        let mut err_ptr: *mut u16 = ptr::null_mut();
        // SAFETY: `net_guid` is a valid `GUID`; out-params are writable locals.
        let hr = unsafe { (self.open_network)(&net_guid, &mut net_handle, &mut err_ptr) };
        if hr < 0 || net_handle.is_null() {
            return Err(format_hr_err("HcnOpenNetwork", hr, err_ptr));
        }
        let _ = take_cotask_string(err_ptr);

        let short_hint: String = vm_hint.chars().take(16).collect();
        let settings = json!({
            "SchemaVersion": { "Major": 2, "Minor": 0 },
            "Owner": "tinbox-gpu-broker",
            "Name": format!("tinbox-gpu-{short_hint}"),
            "HostComputeNetwork": network_id
        });
        let settings_w = wide_null(&settings.to_string());

        let mut ep_handle: Raw = ptr::null_mut();
        let mut cerr_ptr: *mut u16 = ptr::null_mut();
        // SAFETY: `net_handle` is live; `ep_guid` and `settings_w` are valid inputs.
        let chr = unsafe {
            (self.create_endpoint)(
                net_handle,
                &ep_guid,
                settings_w.as_ptr(),
                &mut ep_handle,
                &mut cerr_ptr,
            )
        };
        // SAFETY: `net_handle` is closed exactly once after endpoint creation.
        let _ = unsafe { (self.close_network)(net_handle) };

        if chr < 0 || ep_handle.is_null() {
            return Err(format_hr_err("HcnCreateEndpoint", chr, cerr_ptr));
        }
        let _ = take_cotask_string(cerr_ptr);

        let props_res = match self.query_ep_props {
            Some(query_ep) => {
                let query = wide_null("");
                let mut props_ptr: *mut u16 = ptr::null_mut();
                let mut qerr_ptr: *mut u16 = ptr::null_mut();
                // SAFETY: `ep_handle` is an open `HCN_ENDPOINT`; `query` is NUL-terminated UTF-16.
                let qhr =
                    unsafe { query_ep(ep_handle, query.as_ptr(), &mut props_ptr, &mut qerr_ptr) };
                if qhr < 0 {
                    let _ = take_cotask_string(props_ptr);
                    Err(format_hr_err("HcnQueryEndpointProperties", qhr, qerr_ptr))
                } else {
                    let _ = take_cotask_string(qerr_ptr);
                    Ok(take_cotask_string(props_ptr).unwrap_or_default())
                }
            }
            None => {
                Err("computenetwork.dll missing export 'HcnQueryEndpointProperties'".to_owned())
            }
        };

        // SAFETY: `ep_handle` was created by `HcnCreateEndpoint` and is closed exactly once.
        let _ = unsafe { (self.close_endpoint)(ep_handle) };

        let info_res = props_res.and_then(|json_str| {
            parse_endpoint_with_network_fallback(endpoint_id, &json_str, net_props_json)
        });
        if info_res.is_err() {
            let mut derr_ptr: *mut u16 = ptr::null_mut();
            // SAFETY: Best-effort cleanup of endpoint created above when query/parse fails.
            let _ = unsafe { (self.delete_endpoint)(&ep_guid, &mut derr_ptr) };
            let _ = take_cotask_string(derr_ptr);
        }
        info_res
    }

    pub(super) fn delete_endpoint_raw(&self, endpoint_id: &str) -> Result<(), String> {
        let ep_guid = parse_guid(endpoint_id)?;
        let mut err_ptr: *mut u16 = ptr::null_mut();
        // SAFETY: `ep_guid` is a valid `GUID`; `err_ptr` is a writable out-param.
        let hr = unsafe { (self.delete_endpoint)(&ep_guid, &mut err_ptr) };
        if hr < 0 {
            return Err(format_hr_err("HcnDeleteEndpoint", hr, err_ptr));
        }
        let _ = take_cotask_string(err_ptr);
        Ok(())
    }
}
