//! Windows Host Compute Network (`computenetwork.dll`) endpoint creation and JSON parsing.
//!
//! Creates NAT/ICS endpoints on an existing HNS network (`Default Switch`, `WSL`, or any
//! `NAT`/`ICS` network) so the HCS GPU-PV UtilityVM gets outbound internet access via `hv_netvsc`.

mod ffi;

use serde_json::Value;

use self::ffi::{generate_endpoint_guid, HcnApi};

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
