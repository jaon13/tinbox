//! Docker Engine API v1.45 `/networks` handlers.
//!
//! Exposes built-in `bridge` and `tinbox` networks, read-only Compose stack networks
//! from [`StackStore`], and persisted custom networks under `.cache/networks.json`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::compose::StackStore;
use crate::docker_api::{HttpRequest, HttpResponse as Resp};

use super::volumes::unix_ms_to_rfc3339;
use super::{e400, e404, e409, e500, now_ms, ok_json, ApiRes};

static NET_SEQ: AtomicU64 = AtomicU64::new(1);

const BUILTIN_BRIDGE_ID: &str = "tinbox-net-bridge";
const BUILTIN_TINBOX_ID: &str = "tinbox-net-tinbox";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CustomNetwork {
    id: String,
    name: String,
    driver: String,
    scope: String,
    #[serde(default)]
    internal: bool,
    #[serde(default = "default_true")]
    attachable: bool,
    #[serde(default)]
    labels: BTreeMap<String, String>,
    #[serde(default)]
    options: BTreeMap<String, String>,
    #[serde(default)]
    subnet: Option<String>,
    #[serde(default)]
    gateway: Option<String>,
    created_at_unix_ms: u64,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct NetworkIndex {
    networks: Vec<CustomNetwork>,
}

fn networks_path(root: &Path) -> PathBuf {
    root.join(".cache").join("networks.json")
}

fn load_custom_networks(root: &Path) -> Vec<CustomNetwork> {
    let path = networks_path(root);
    let Ok(text) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    serde_json::from_str::<NetworkIndex>(&text)
        .map(|idx| idx.networks)
        .unwrap_or_default()
}

fn save_custom_networks(root: &Path, networks: Vec<CustomNetwork>) -> Result<(), String> {
    let path = networks_path(root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating cache dir '{}': {e}", parent.display()))?;
    }
    let body = serde_json::to_string_pretty(&NetworkIndex { networks })
        .map_err(|e| format!("Failed serializing networks.json: {e}"))?;
    fs::write(&path, body).map_err(|e| format!("Failed writing '{}': {e}", path.display()))
}

fn validate_network_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 64 {
        return Err("Network name must be 1..=64 characters".to_owned());
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err("Network name cannot be empty".to_owned());
    };
    if !first.is_ascii_alphanumeric() {
        return Err(format!(
            "Invalid network name '{name}': must start with an ASCII letter or digit"
        ));
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')) {
        return Err(format!(
            "Invalid network name '{name}': allowed characters are [A-Za-z0-9_.-]"
        ));
    }
    Ok(())
}

fn format_ipam(subnet: Option<&str>, gateway: Option<&str>) -> Value {
    let mut cfg = Vec::new();
    if subnet.is_some() || gateway.is_some() {
        let mut entry = serde_json::Map::new();
        if let Some(s) = subnet {
            entry.insert("Subnet".to_owned(), json!(s));
        }
        if let Some(g) = gateway {
            entry.insert("Gateway".to_owned(), json!(g));
        }
        cfg.push(Value::Object(entry));
    }
    json!({
        "Driver": "default",
        "Options": {},
        "Config": cfg,
    })
}

fn builtin_networks() -> Vec<Value> {
    vec![
        json!({
            "Name": "bridge",
            "Id": BUILTIN_BRIDGE_ID,
            "Created": "2025-01-01T00:00:00Z",
            "Scope": "local",
            "Driver": "bridge",
            "EnableIPv6": false,
            "IPAM": format_ipam(Some("172.17.0.0/16"), Some("172.17.0.1")),
            "Internal": false,
            "Attachable": true,
            "Ingress": false,
            "ConfigOnly": false,
            "Containers": {},
            "Options": { "com.docker.network.bridge.default_bridge": "true" },
            "Labels": { "tinbox.builtin": "true" },
        }),
        json!({
            "Name": "tinbox",
            "Id": BUILTIN_TINBOX_ID,
            "Created": "2025-01-01T00:00:00Z",
            "Scope": "local",
            "Driver": "bridge",
            "EnableIPv6": false,
            "IPAM": format_ipam(Some("10.89.0.0/24"), Some("10.89.0.1")),
            "Internal": false,
            "Attachable": true,
            "Ingress": false,
            "ConfigOnly": false,
            "Containers": {},
            "Options": {},
            "Labels": { "tinbox.builtin": "true" },
        }),
    ]
}

fn custom_to_json(n: &CustomNetwork) -> Value {
    json!({
        "Name": n.name,
        "Id": n.id,
        "Created": unix_ms_to_rfc3339(n.created_at_unix_ms),
        "Scope": n.scope,
        "Driver": n.driver,
        "EnableIPv6": false,
        "IPAM": format_ipam(n.subnet.as_deref(), n.gateway.as_deref()),
        "Internal": n.internal,
        "Attachable": n.attachable,
        "Ingress": false,
        "ConfigOnly": false,
        "Containers": {},
        "Options": n.options,
        "Labels": n.labels,
    })
}

fn compose_networks(root: &Path, existing_names: &[String]) -> Vec<Value> {
    let store = StackStore::from_engine_root(root);
    let Ok(stacks) = store.list() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for stack in stacks {
        let name = format!("{}_default", stack.project);
        if existing_names.iter().any(|n| n == &name) || matches!(name.as_str(), "bridge" | "tinbox")
        {
            continue;
        }
        let mut containers = serde_json::Map::new();
        for svc in &stack.services {
            containers.insert(
                svc.container_id.clone(),
                json!({
                    "Name": svc.container_name,
                    "EndpointID": "",
                    "MacAddress": "",
                    "IPv4Address": svc.virtual_ip.as_deref().unwrap_or(""),
                    "IPv6Address": "",
                }),
            );
        }
        out.push(json!({
            "Name": name,
            "Id": format!("compose-{}", stack.project),
            "Created": unix_ms_to_rfc3339(stack.created_at_unix_ms),
            "Scope": "local",
            "Driver": "bridge",
            "EnableIPv6": false,
            "IPAM": format_ipam(None, None),
            "Internal": false,
            "Attachable": true,
            "Ingress": false,
            "ConfigOnly": false,
            "Containers": containers,
            "Options": {},
            "Labels": {
                "com.docker.compose.project": stack.project,
                "com.docker.compose.network": "default",
                "tinbox.readonly": "true",
            },
        }));
    }
    out
}

fn all_networks(root: &Path) -> Vec<Value> {
    let custom = load_custom_networks(root);
    let custom_names: Vec<String> = custom.iter().map(|n| n.name.clone()).collect();
    let mut out = builtin_networks();
    out.extend(custom.iter().map(custom_to_json));
    out.extend(compose_networks(root, &custom_names));
    out
}

fn matches_network(val: &Value, query: &str) -> bool {
    let id = val["Id"].as_str().unwrap_or("");
    let name = val["Name"].as_str().unwrap_or("");
    name == query || id == query || (!query.is_empty() && id.starts_with(query))
}

fn string_map(val: &Value) -> BTreeMap<String, String> {
    val.as_object()
        .map(|obj| {
            obj.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

/// Handles `GET /networks`.
pub(super) fn handle_networks_list(root: &Path) -> ApiRes {
    Ok(ok_json(&all_networks(root)))
}

/// Handles `GET /networks/{id}`.
pub(super) fn handle_network_inspect(root: &Path, id: &str) -> ApiRes {
    all_networks(root)
        .into_iter()
        .find(|n| matches_network(n, id))
        .map(|n| ok_json(&n))
        .ok_or_else(|| e404(format!("network {id} not found")))
}

/// Handles `POST /networks/create`.
pub(super) fn handle_network_create(root: &Path, req: &HttpRequest) -> ApiRes {
    let body: Value =
        serde_json::from_slice(&req.body).map_err(|e| e400(format!("Bad JSON: {e}")))?;
    let name = body["Name"].as_str().unwrap_or("").trim().to_owned();
    validate_network_name(&name).map_err(e400)?;
    if matches!(name.as_str(), "bridge" | "tinbox") {
        return Err(e409(format!("network with name {name} already exists")));
    }
    let mut custom = load_custom_networks(root);
    if custom.iter().any(|n| n.name == name) {
        return Err(e409(format!("network with name {name} already exists")));
    }
    let seq = NET_SEQ.fetch_add(1, Ordering::Relaxed);
    let id = format!(
        "net-{:08x}{:04x}",
        (now_ms() as u32).wrapping_add(seq as u32),
        std::process::id() as u16
    );
    let driver = body["Driver"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("bridge")
        .to_owned();
    let ipam_first = body["IPAM"]["Config"]
        .as_array()
        .and_then(|arr| arr.first());
    let subnet = ipam_first
        .and_then(|c| c["Subnet"].as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let gateway = ipam_first
        .and_then(|c| c["Gateway"].as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let rec = CustomNetwork {
        id: id.clone(),
        name,
        driver,
        scope: "local".to_owned(),
        internal: body["Internal"].as_bool().unwrap_or(false),
        attachable: body["Attachable"].as_bool().unwrap_or(true),
        labels: string_map(&body["Labels"]),
        options: string_map(&body["Options"]),
        subnet,
        gateway,
        created_at_unix_ms: now_ms(),
    };
    custom.push(rec);
    save_custom_networks(root, custom).map_err(e500)?;
    Ok(Resp::json(
        201,
        "Created",
        &json!({ "Id": id, "Warning": "" }),
    ))
}

/// Handles `DELETE /networks/{id}`.
pub(super) fn handle_network_delete(root: &Path, id: &str) -> ApiRes {
    if builtin_networks().iter().any(|n| matches_network(n, id)) {
        return Err(Resp::docker_error(
            403,
            "Forbidden",
            format!("network {id} is a pre-defined network and cannot be removed"),
        ));
    }
    let mut custom = load_custom_networks(root);
    let custom_names: Vec<String> = custom.iter().map(|n| n.name.clone()).collect();
    if let Some(pos) = custom
        .iter()
        .position(|n| n.name == id || n.id == id || (!id.is_empty() && n.id.starts_with(id)))
    {
        custom.remove(pos);
        save_custom_networks(root, custom).map_err(e500)?;
        return Ok(Resp::no_content());
    }
    if compose_networks(root, &custom_names)
        .iter()
        .any(|n| matches_network(n, id))
    {
        return Err(Resp::docker_error(
            403,
            "Forbidden",
            format!("compose stack network {id} is read-only and managed by tinbox compose"),
        ));
    }
    Err(e404(format!("network {id} not found")))
}
