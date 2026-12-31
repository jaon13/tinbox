//! Local `*.tinbox.local` HTTP/HTTPS reverse proxy, route table, dev CA, and hosts sync helpers.

pub mod ca;
pub mod hosts;
mod http;
pub mod router;
pub mod server;

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub use ca::{ca_status, default_ca_dir, init_ca, CaStatus};
pub use hosts::{
    default_windows_hosts_path, merge_hosts_content, render_hosts_block, sync_hosts_file,
    HostsSyncResult, DEFAULT_HOSTS_SUFFIX,
};
pub use router::{
    build_route_table_from_sources, collect_route_table, normalize_host, normalize_suffix,
    sanitize_dns_label, RouteEntry, RouteTable,
};
pub use server::{ProxyServer, RouteResolver};

/// Persisted runtime state for a foreground `tinbox proxy start` instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyRuntimeState {
    pub pid: u32,
    pub http_port: u16,
    pub https_port: u16,
    pub domain_suffix: String,
    pub started_at_unix_ms: u64,
}

/// Path to `<engine_root>/.cache/proxy.json`.
#[must_use]
pub fn proxy_state_path(engine_root: &Path) -> PathBuf {
    engine_root.join(".cache").join("proxy.json")
}

/// Path to `<engine_root>/.cache/proxy.stop`.
#[must_use]
pub fn proxy_stop_flag_path(engine_root: &Path) -> PathBuf {
    engine_root.join(".cache").join("proxy.stop")
}

/// Loads persisted proxy runtime state if present and valid.
#[must_use]
pub fn load_proxy_state(engine_root: &Path) -> Option<ProxyRuntimeState> {
    let text = fs::read_to_string(proxy_state_path(engine_root)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Saves proxy runtime state atomically under `<engine_root>/.cache/proxy.json`.
pub fn save_proxy_state(engine_root: &Path, state: &ProxyRuntimeState) -> Result<(), String> {
    let path = proxy_state_path(engine_root);
    let Some(dir) = path.parent() else {
        return Err(format!(
            "Proxy state path '{}' has no parent",
            path.display()
        ));
    };
    fs::create_dir_all(dir)
        .map_err(|e| format!("Failed to create cache dir '{}': {e}", dir.display()))?;
    let json = serde_json::to_string_pretty(state)
        .map_err(|e| format!("Failed to serialize proxy state: {e}"))?;
    let tmp = dir.join(format!("proxy.{}.tmp", std::process::id()));
    fs::write(&tmp, &json)
        .map_err(|e| format!("Failed to write temp proxy state '{}': {e}", tmp.display()))?;
    if fs::rename(&tmp, &path).is_err() {
        if let Err(rm_err) = fs::remove_file(&tmp) {
            eprintln!(
                "Warning: failed removing temp proxy state '{}': {rm_err}",
                tmp.display()
            );
        }
        fs::write(&path, json)
            .map_err(|e| format!("Failed to write proxy state '{}': {e}", path.display()))?;
    }
    Ok(())
}

/// Removes persisted proxy runtime state (best effort).
pub fn remove_proxy_state(engine_root: &Path) {
    let path = proxy_state_path(engine_root);
    if path.exists() {
        if let Err(err) = fs::remove_file(&path) {
            eprintln!(
                "Warning: failed removing proxy state '{}': {err}",
                path.display()
            );
        }
    }
}
