//! Dynamic FFI loader and helpers for Windows Host Compute Network (`computenetwork.dll`).
//!
//! Creates NAT/ICS endpoints on an existing HNS network (`Default Switch`, `WSL`, or any
//! `NAT`/`ICS` network) so the HCS GPU-PV UtilityVM gets outbound internet access via `hv_netvsc`.

use std::ffi::{c_void, CString};
use std::mem::transmute;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use super::hvsock::{parse_guid, Guid};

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

/// Network configuration assigned by Windows HNS to an HCS UtilityVM endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HnsEndpointInfo {
    pub endpoint_id: String,
    pub mac_address: String,
    pub ip_address: String,
    pub prefix_length: u8,
    pub gateway: String,
    pub dns_server: String,
    pub is_ics_fallback: bool,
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

fn generate_endpoint_guid() -> String {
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

struct HcnApi {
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
    fn try_load() -> Result<Option<Self>, String> {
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

    fn enumerate_networks(&self) -> Result<Vec<String>, String> {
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

    fn query_network_properties(&self, network_id: &str) -> Result<String, String> {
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

    fn create_and_query_endpoint(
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

    fn delete_endpoint_raw(&self, endpoint_id: &str) -> Result<(), String> {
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

/// Selects the best HNS network ID from `(id, properties_json)` pairs:
/// prefers `NAT` networks (including `WSL` / `WSL (...)` NAT), then `Default Switch` / `ICS`.
#[must_use]
pub fn select_nat_network(networks: &[(String, String)]) -> Option<String> {
    let mut nat_type_fallback: Option<&str> = None;
    let mut default_switch_fallback: Option<&str> = None;
    let mut wsl_ics_fallback: Option<&str> = None;
    let mut ics_fallback: Option<&str> = None;
    for (id, props_json) in networks {
        let Ok(val) = serde_json::from_str::<Value>(props_json) else {
            continue;
        };
        let name = val.get("Name").and_then(Value::as_str).unwrap_or("");
        let net_type = val.get("Type").and_then(Value::as_str).unwrap_or("");
        let is_wsl =
            name.eq_ignore_ascii_case("WSL") || name.to_ascii_lowercase().starts_with("wsl (");
        if net_type.eq_ignore_ascii_case("NAT") {
            if is_wsl {
                return Some(id.clone());
            }
            if nat_type_fallback.is_none() {
                nat_type_fallback = Some(id.as_str());
            }
            continue;
        }
        if name.eq_ignore_ascii_case("Default Switch") && default_switch_fallback.is_none() {
            default_switch_fallback = Some(id.as_str());
        } else if is_wsl && wsl_ics_fallback.is_none() {
            wsl_ics_fallback = Some(id.as_str());
        } else if net_type.eq_ignore_ascii_case("ICS") && ics_fallback.is_none() {
            ics_fallback = Some(id.as_str());
        }
    }
    nat_type_fallback
        .or(default_switch_fallback)
        .or(wsl_ics_fallback)
        .or(ics_fallback)
        .map(str::to_owned)
}

fn parse_ipv4_u32(s: &str) -> Option<u32> {
    s.trim().parse::<std::net::Ipv4Addr>().ok().map(u32::from)
}

fn truncate_snippet(s: &str, max_chars: usize) -> String {
    let clean: String = s.chars().filter(|c| *c != '\r' && *c != '\n').collect();
    clean.chars().take(max_chars).collect()
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Extracts `(assigned_ip, prefix_len, gateway, optional_dns)` from an HNS/HCN network properties JSON,
/// choosing a deterministic FNV-1a hash-derived fallback host offset from `endpoint_id`.
#[must_use]
pub fn parse_network_subnet_fallback(
    endpoint_id: &str,
    net_props_json: &str,
) -> Option<(String, u8, String, Option<String>)> {
    let val: Value = serde_json::from_str(net_props_json).ok()?;
    let subnet = val
        .get("Ipams")
        .and_then(Value::as_array)
        .and_then(|ipams| ipams.first())
        .and_then(|ipam| ipam.get("Subnets"))
        .and_then(Value::as_array)
        .and_then(|subs| subs.first())
        .or_else(|| {
            val.get("Subnets")
                .and_then(Value::as_array)
                .and_then(|subs| subs.first())
        })?;
    let prefix_str = subnet
        .get("IpAddressPrefix")
        .or_else(|| subnet.get("AddressPrefix"))
        .and_then(Value::as_str)?
        .trim();
    let (base_str, pfx_str) = prefix_str.split_once('/')?;
    let base_u32 = parse_ipv4_u32(base_str)?;
    let prefix_len: u8 = pfx_str.trim().parse().ok()?;
    if prefix_len == 0 || prefix_len > 30 {
        return None;
    }
    let host_mask: u32 = (!0u32) >> prefix_len;
    let net_u32 = base_u32 & !host_mask;
    let gw_u32 = subnet
        .get("GatewayAddress")
        .and_then(Value::as_str)
        .and_then(parse_ipv4_u32)
        .unwrap_or_else(|| net_u32.saturating_add(1));
    let min_host = net_u32.saturating_add(2);
    let max_host = (net_u32 | host_mask).saturating_sub(2);
    if min_host > max_host {
        return None;
    }
    // Prefer [net+64 ..= broadcast-16] to avoid low static/router and tail reserved addresses.
    let pref_lo = net_u32.saturating_add(64).clamp(min_host, max_host);
    let pref_hi = (net_u32 | host_mask)
        .saturating_sub(16)
        .clamp(pref_lo, max_host);
    let span = u64::from(pref_hi.saturating_sub(pref_lo).saturating_add(1));
    let offset = (fnv1a_64(endpoint_id.as_bytes()) % span) as u32;
    let mut cand = pref_lo.saturating_add(offset);
    if cand == gw_u32 {
        cand = if cand < max_host { cand + 1 } else { min_host };
    }
    let dns = val
        .get("Dns")
        .and_then(|d| d.get("ServerList"))
        .and_then(Value::as_str)
        .and_then(|s| {
            s.split(',')
                .map(str::trim)
                .find(|entry| !entry.is_empty())
                .map(str::to_owned)
        });
    Some((
        std::net::Ipv4Addr::from(cand).to_string(),
        prefix_len,
        std::net::Ipv4Addr::from(gw_u32).to_string(),
        dns,
    ))
}

/// Parses an HNS endpoint JSON, falling back to the parent network subnet when `ICS`
/// (`Default Switch`) omits static `IpConfigurations` on the endpoint object.
pub fn parse_endpoint_with_network_fallback(
    endpoint_id: &str,
    ep_json: &str,
    net_props_json: &str,
) -> Result<HnsEndpointInfo, String> {
    let direct_err = match parse_endpoint_json(endpoint_id, ep_json) {
        Ok(info) => return Ok(info),
        Err(e) => e,
    };
    let val = serde_json::from_str::<Value>(ep_json).ok();
    let mac_opt = val
        .as_ref()
        .and_then(|v| v.get("MacAddress"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let (Some(mac_address), Some((ip_address, prefix_length, gateway, dns_opt))) = (
        mac_opt,
        parse_network_subnet_fallback(endpoint_id, net_props_json),
    ) {
        return Ok(HnsEndpointInfo {
            endpoint_id: endpoint_id.to_owned(),
            mac_address,
            ip_address,
            prefix_length,
            dns_server: dns_opt.unwrap_or_else(|| gateway.clone()),
            gateway,
            is_ics_fallback: true,
        });
    }
    Err(format!(
        "{direct_err} | ep_json={} | net_props={}",
        truncate_snippet(ep_json, 240),
        truncate_snippet(net_props_json, 240)
    ))
}

/// Parses an HNS endpoint properties JSON document into [`HnsEndpointInfo`].
pub fn parse_endpoint_json(endpoint_id: &str, json: &str) -> Result<HnsEndpointInfo, String> {
    let val: Value =
        serde_json::from_str(json).map_err(|e| format!("Failed parsing HNS endpoint JSON: {e}"))?;

    let mac_address = val
        .get("MacAddress")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "HNS endpoint JSON missing MacAddress".to_owned())?
        .to_owned();

    let (ip_opt, prefix_opt) = val
        .get("IpConfigurations")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .map(|cfg| {
            let ip = cfg
                .get("IpAddress")
                .or_else(|| cfg.get("IPAddress"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let pfx = cfg
                .get("PrefixLength")
                .and_then(Value::as_u64)
                .and_then(|n| u8::try_from(n).ok());
            (ip, pfx)
        })
        .unwrap_or((None, None));

    let ip_address = ip_opt
        .or_else(|| {
            val.get("IPAddress")
                .or_else(|| val.get("IpAddress"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .ok_or_else(|| "HNS endpoint JSON missing IpAddress".to_owned())?;

    let prefix_length = prefix_opt
        .or_else(|| {
            val.get("PrefixLength")
                .and_then(Value::as_u64)
                .and_then(|n| u8::try_from(n).ok())
        })
        .unwrap_or(24);

    let gateway = val
        .get("Routes")
        .and_then(Value::as_array)
        .and_then(|routes| {
            routes
                .iter()
                .find(|r| r.get("DestinationPrefix").and_then(Value::as_str) == Some("0.0.0.0/0"))
                .or_else(|| routes.first())
                .and_then(|r| r.get("NextHop").and_then(Value::as_str))
        })
        .or_else(|| val.get("GatewayAddress").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "HNS endpoint JSON missing gateway/NextHop".to_owned())?
        .to_owned();

    let dns_from_obj = val
        .get("Dns")
        .and_then(|d| d.get("ServerList"))
        .and_then(|sl| match sl {
            Value::String(s) => s
                .split(',')
                .map(str::trim)
                .find(|entry| !entry.is_empty())
                .map(str::to_owned),
            Value::Array(arr) => arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .find(|entry| !entry.is_empty())
                .map(str::to_owned),
            _ => None,
        });

    let dns_server = dns_from_obj
        .or_else(|| {
            val.get("DNSServerList")
                .and_then(Value::as_str)
                .and_then(|s| {
                    s.split(',')
                        .map(str::trim)
                        .find(|entry| !entry.is_empty())
                        .map(str::to_owned)
                })
        })
        .unwrap_or_else(|| gateway.clone());

    Ok(HnsEndpointInfo {
        endpoint_id: endpoint_id.to_owned(),
        mac_address,
        ip_address,
        prefix_length,
        gateway,
        dns_server,
        is_ics_fallback: false,
    })
}

/// Attempts to create an HNS NAT/ICS endpoint for a GPU-PV UtilityVM.
///
/// Returns `Ok(None)` gracefully when `computenetwork.dll` is unavailable or no compatible
/// `Default Switch` / `WSL` / `NAT` / `ICS` network exists.
pub fn try_create_gpu_endpoint(vm_hint: &str) -> Result<Option<HnsEndpointInfo>, String> {
    let Some(api) = HcnApi::try_load()? else {
        return Ok(None);
    };
    let ids = api.enumerate_networks()?;
    let mut nets = Vec::with_capacity(ids.len());
    for id in ids {
        match api.query_network_properties(&id) {
            Ok(props) => nets.push((id, props)),
            Err(e) => eprintln!("[gpu-hcn] query network '{id}' warning: {e}"),
        }
    }
    let Some(net_id) = select_nat_network(&nets) else {
        return Ok(None);
    };
    let net_props = nets
        .iter()
        .find(|(id, _)| id == &net_id)
        .map(|(_, props)| props.as_str())
        .unwrap_or("");
    let ep_id = generate_endpoint_guid();
    api.create_and_query_endpoint(&net_id, net_props, &ep_id, vm_hint)
        .map(Some)
}

/// Best-effort deletion of a previously created HNS endpoint.
pub fn delete_endpoint(endpoint_id: &str) {
    match HcnApi::try_load() {
        Ok(Some(api)) => {
            if let Err(e) = api.delete_endpoint_raw(endpoint_id) {
                eprintln!("[gpu-hcn] delete endpoint '{endpoint_id}' warning: {e}");
            }
        }
        Ok(None) => {}
        Err(e) => eprintln!("[gpu-hcn] load computenetwork.dll warning: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hcn_v2_endpoint_json() {
        let raw = r#"{
            "ID": "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee",
            "MacAddress": "00-15-5D-12-34-56",
            "IpConfigurations": [
                { "IpAddress": "172.24.160.15", "PrefixLength": 20 }
            ],
            "Routes": [
                { "DestinationPrefix": "0.0.0.0/0", "NextHop": "172.24.160.1" }
            ],
            "Dns": {
                "ServerList": "172.24.160.1, 8.8.8.8"
            }
        }"#;
        let info = parse_endpoint_json("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee", raw).unwrap();
        assert_eq!(info.endpoint_id, "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee");
        assert_eq!(info.mac_address, "00-15-5D-12-34-56");
        assert_eq!(info.ip_address, "172.24.160.15");
        assert_eq!(info.prefix_length, 20);
        assert_eq!(info.gateway, "172.24.160.1");
        assert_eq!(info.dns_server, "172.24.160.1");
    }

    #[test]
    fn parses_hns_v1_fallback_fields_and_defaults_dns_to_gateway() {
        let raw = r#"{
            "MacAddress": "00-15-5D-AA-BB-CC",
            "IPAddress": "172.30.10.5",
            "PrefixLength": 24,
            "GatewayAddress": "172.30.10.1"
        }"#;
        let info = parse_endpoint_json("ep-1", raw).unwrap();
        assert_eq!(info.ip_address, "172.30.10.5");
        assert_eq!(info.prefix_length, 24);
        assert_eq!(info.gateway, "172.30.10.1");
        assert_eq!(info.dns_server, "172.30.10.1");
    }

    #[test]
    fn rejects_incomplete_endpoint_json() {
        assert!(parse_endpoint_json("ep-bad", r#"{"MacAddress":"00-15-5D-00-00-01"}"#).is_err());
        assert!(parse_endpoint_json(
            "ep-bad",
            r#"{"IpConfigurations":[{"IpAddress":"10.0.0.2"}]}"#
        )
        .is_err());
        assert!(parse_endpoint_json(
            "ep-bad",
            r#"{"MacAddress":"00-15-5D-00-00-01","IpConfigurations":[{"IpAddress":"10.0.0.2"}]}"#
        )
        .is_err());
    }

    #[test]
    fn selects_default_switch_then_wsl_then_nat_or_ics() {
        let all = vec![
            (
                "ics-other".to_owned(),
                r#"{"Name":"Other","Type":"ICS"}"#.to_owned(),
            ),
            (
                "def-1".to_owned(),
                r#"{"Name":"Default Switch","Type":"ICS"}"#.to_owned(),
            ),
            (
                "nat-1".to_owned(),
                r#"{"Name":"custom","Type":"NAT"}"#.to_owned(),
            ),
            (
                "wsl-nat".to_owned(),
                r#"{"Name":"WSL (Hyper-V firewall)","Type":"NAT"}"#.to_owned(),
            ),
        ];
        assert_eq!(select_nat_network(&all).as_deref(), Some("wsl-nat"));
        assert_eq!(select_nat_network(&all[..3]).as_deref(), Some("nat-1"));
        assert_eq!(select_nat_network(&all[..2]).as_deref(), Some("def-1"));
        assert_eq!(select_nat_network(&all[..1]).as_deref(), Some("ics-other"));
        let non_nat = vec![(
            "l2".to_owned(),
            r#"{"Name":"Bridge","Type":"Transparent"}"#.to_owned(),
        )];
        assert_eq!(select_nat_network(&non_nat), None);
    }

    #[test]
    fn falls_back_to_network_subnet_for_ics_endpoint_without_ip() {
        let ep_json = r#"{"ID":"ep-ics","MacAddress":"00-15-5D-77-88-99"}"#;
        let net_json = r#"{
            "Name": "Default Switch",
            "Type": "ICS",
            "Ipams": [{
                "Subnets": [{
                    "IpAddressPrefix": "172.29.240.0/20",
                    "GatewayAddress": "172.29.240.1"
                }]
            }]
        }"#;
        let info = parse_endpoint_with_network_fallback("ep-ics", ep_json, net_json).unwrap();
        assert_eq!(info.endpoint_id, "ep-ics");
        assert_eq!(info.mac_address, "00-15-5D-77-88-99");
        assert_eq!(info.prefix_length, 20);
        assert_eq!(info.gateway, "172.29.240.1");
        assert_eq!(info.dns_server, "172.29.240.1");
        assert!(info.is_ics_fallback);

        let ip_a: std::net::Ipv4Addr = info.ip_address.parse().unwrap();
        let net_u32 = u32::from(std::net::Ipv4Addr::new(172, 29, 240, 0));
        let ip_u32 = u32::from(ip_a);
        assert!(ip_u32 >= net_u32 + 64 && ip_u32 <= (net_u32 | 0x0fff) - 16);

        let info_b =
            parse_endpoint_with_network_fallback("ep-ics-other", ep_json, net_json).unwrap();
        assert_ne!(info.ip_address, info_b.ip_address);
        let info_repeat =
            parse_endpoint_with_network_fallback("ep-ics", ep_json, net_json).unwrap();
        assert_eq!(info.ip_address, info_repeat.ip_address);
    }
}
