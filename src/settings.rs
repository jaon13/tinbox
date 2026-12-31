//! Persistent desktop and engine settings stored at `<engine_root>/.cache/settings.json`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

static SAVE_COUNTER: AtomicU64 = AtomicU64::new(0);

fn default_true() -> bool {
    true
}

fn default_language() -> String {
    "auto".to_owned()
}

fn default_theme() -> String {
    "dark".to_owned()
}

fn default_docker_socket() -> String {
    "/var/run/docker.sock".to_owned()
}

/// User-configured remote Docker host inspected read-only over SSH.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteHostConfig {
    pub name: String,
    pub ssh_target: String,
    #[serde(default)]
    pub ssh_port: Option<u16>,
    #[serde(default)]
    pub identity_file: Option<String>,
    #[serde(default = "default_docker_socket")]
    pub docker_socket: String,
    #[serde(default = "default_true")]
    pub read_only: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl RemoteHostConfig {
    /// Validates user-supplied SSH host fields against option and shell injection.
    pub fn validate(&self) -> Result<(), String> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err("Remote host name cannot be empty".to_owned());
        }
        let target = self.ssh_target.trim();
        if target.is_empty() {
            return Err("SSH target cannot be empty".to_owned());
        }
        if target.starts_with('-') {
            return Err("SSH target cannot start with '-'".to_owned());
        }
        if target.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(
                    c,
                    ';' | '&' | '|' | '`' | '$' | '\'' | '"' | '\\' | '<' | '>'
                )
        }) {
            return Err(format!("SSH target '{target}' contains invalid characters"));
        }
        if self.ssh_port == Some(0) {
            return Err("SSH port must be between 1 and 65535".to_owned());
        }
        if let Some(id_file) = &self.identity_file {
            let trimmed = id_file.trim();
            if trimmed.is_empty() {
                return Err("Identity file path cannot be blank".to_owned());
            }
            if trimmed.starts_with('-') {
                return Err("Identity file path cannot start with '-'".to_owned());
            }
            if trimmed.chars().any(char::is_control) {
                return Err("Identity file path contains control characters".to_owned());
            }
        }
        let sock = self.docker_socket.trim();
        if !sock.starts_with('/')
            || sock.len() < 2
            || !sock
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-'))
        {
            return Err(format!(
                "Docker socket '{sock}' must be an absolute path with [A-Za-z0-9/._-]"
            ));
        }
        Ok(())
    }
}

/// OpenVMM external NIC backend mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OpenVmmNetMode {
    /// Zero-admin userspace `consomme` NAT (default).
    #[default]
    Consomme,
    /// Windows kernel-mode Hyper-V vmswitch (`--kernel-vmnic default`; requires Hyper-V switch).
    KernelVmnic,
    /// Direct I/O NIC backend (`--net dio`).
    Dio,
}

/// Optional network fast-path toggles for A/B benchmarking and production tuning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetTuningConfig {
    /// Route OpenVMM `-p` port forwards & mesh relays over `virtio-vsock` with 128 KiB buffers.
    #[serde(default)]
    pub openvmm_vsock_fwd: bool,
    /// WHPX `VirtioNet`: batch TX poll, 512 KiB TCP buffers, direct copy, throttled stats.
    #[serde(default)]
    pub virtio_net_fast_path: bool,
    /// WHPX `VirtioNet`: advertise MTU 9000 + `GUEST_CSUM` offload (`ChecksumCapabilities::ignored`).
    #[serde(default)]
    pub virtio_net_jumbo_mtu: bool,
    /// WHPX `VirtioVsock`: 1 MiB host buffer, 64 KiB scratch, throttled stats, faster backoff.
    #[serde(default)]
    pub virtio_vsock_fast_path: bool,
    /// External NIC backend used by OpenVMM (`consomme`, `kernel-vmnic`, `dio`).
    #[serde(default)]
    pub openvmm_net_mode: OpenVmmNetMode,
}

impl Default for NetTuningConfig {
    fn default() -> Self {
        Self {
            openvmm_vsock_fwd: false,
            virtio_net_fast_path: true,
            virtio_net_jumbo_mtu: true,
            virtio_vsock_fast_path: true,
            openvmm_net_mode: OpenVmmNetMode::Consomme,
        }
    }
}

fn parse_env_bool(key: &str) -> Option<bool> {
    let raw = std::env::var(key).ok()?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

impl NetTuningConfig {
    /// Applies `TINBOX_NET_*` environment overrides on top of saved settings for A/B testing.
    #[must_use]
    pub fn with_env_overrides(&self) -> Self {
        let mut cfg = self.clone();
        if let Some(v) = parse_env_bool("TINBOX_NET_OPENVMM_VSOCK_FWD") {
            cfg.openvmm_vsock_fwd = v;
        }
        if let Some(v) = parse_env_bool("TINBOX_NET_VIRTIO_FAST") {
            cfg.virtio_net_fast_path = v;
        }
        if let Some(v) = parse_env_bool("TINBOX_NET_JUMBO_MTU") {
            cfg.virtio_net_jumbo_mtu = v;
        }
        if let Some(v) = parse_env_bool("TINBOX_NET_VSOCK_FAST") {
            cfg.virtio_vsock_fast_path = v;
        }
        if let Ok(mode) = std::env::var("TINBOX_NET_OPENVMM_MODE") {
            match mode.trim().to_ascii_lowercase().as_str() {
                "consomme" => cfg.openvmm_net_mode = OpenVmmNetMode::Consomme,
                "kernel-vmnic" | "vmnic" => cfg.openvmm_net_mode = OpenVmmNetMode::KernelVmnic,
                "dio" => cfg.openvmm_net_mode = OpenVmmNetMode::Dio,
                _ => {}
            }
        }
        cfg
    }
}

fn default_shared_vm_memory_mib() -> u64 {
    2048
}

fn default_shared_vm_idle_secs() -> u64 {
    300
}

fn default_proxy_domain_suffix() -> String {
    "tinbox.local".to_owned()
}

fn default_proxy_http_port() -> u16 {
    8080
}

fn default_proxy_https_port() -> u16 {
    8443
}

/// Configuration for the local `*.tinbox.local` HTTP/HTTPS reverse proxy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_proxy_domain_suffix")]
    pub domain_suffix: String,
    #[serde(default = "default_proxy_http_port")]
    pub http_port: u16,
    #[serde(default = "default_proxy_https_port")]
    pub https_port: u16,
    #[serde(default)]
    pub auto_hosts: bool,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            domain_suffix: default_proxy_domain_suffix(),
            http_port: default_proxy_http_port(),
            https_port: default_proxy_https_port(),
            auto_hosts: false,
        }
    }
}

/// Configuration for the persistent shared OpenVMM Linux VM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedVmConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub cpus: Option<u32>,
    #[serde(default = "default_shared_vm_memory_mib")]
    pub memory_mib: u64,
    #[serde(default = "default_shared_vm_idle_secs")]
    pub idle_shutdown_secs: u64,
}

impl Default for SharedVmConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            cpus: None,
            memory_mib: default_shared_vm_memory_mib(),
            idle_shutdown_secs: default_shared_vm_idle_secs(),
        }
    }
}

impl SharedVmConfig {
    /// Resolves the vCPU count for the shared VM.
    /// When `cpus` is `None`, returns `(available_parallelism / 2).clamp(2, 8)`.
    #[must_use]
    pub fn resolved_cpus(&self) -> u32 {
        match self.cpus {
            Some(c) => c.clamp(1, 64),
            None => {
                let host = std::thread::available_parallelism()
                    .map(|n| n.get() as u32)
                    .unwrap_or(4);
                (host / 2).clamp(2, 8)
            }
        }
    }
}

/// User-configurable Tinbox settings shared by the engine and desktop GUI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TinboxSettings {
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default = "default_true")]
    pub minimize_to_tray: bool,
    #[serde(default)]
    pub start_with_windows: bool,
    #[serde(default)]
    pub start_minimized: bool,
    #[serde(default = "default_true")]
    pub auto_restart_enabled: bool,
    #[serde(default = "default_true")]
    pub docker_api_enabled: bool,
    #[serde(default)]
    pub docker_compat_pipe: bool,
    #[serde(default)]
    pub custom_pipe_name: Option<String>,
    #[serde(default)]
    pub remote_hosts: Vec<RemoteHostConfig>,
    #[serde(default)]
    pub net_tuning: NetTuningConfig,
    #[serde(default)]
    pub shared_vm: SharedVmConfig,
    #[serde(default)]
    pub proxy: ProxyConfig,
}

impl Default for TinboxSettings {
    fn default() -> Self {
        Self {
            language: default_language(),
            theme: default_theme(),
            minimize_to_tray: true,
            start_with_windows: false,
            start_minimized: false,
            auto_restart_enabled: true,
            docker_api_enabled: true,
            docker_compat_pipe: false,
            custom_pipe_name: None,
            remote_hosts: Vec::new(),
            net_tuning: NetTuningConfig::default(),
            shared_vm: SharedVmConfig::default(),
            proxy: ProxyConfig::default(),
        }
    }
}

/// Returns the canonical path `<engine_root>/.cache/settings.json`.
#[must_use]
pub fn settings_path(engine_root: &Path) -> PathBuf {
    engine_root.join(".cache").join("settings.json")
}

/// Loads persisted settings from `<engine_root>/.cache/settings.json`.
/// Returns [`TinboxSettings::default`] if the file is missing, unreadable, or corrupt.
#[must_use]
pub fn load_settings(engine_root: &Path) -> TinboxSettings {
    let path = settings_path(engine_root);
    let Ok(text) = fs::read_to_string(&path) else {
        return TinboxSettings::default();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

/// Persists settings atomically via temp file + rename, with direct-write fallback on Windows.
pub fn save_settings(engine_root: &Path, settings: &TinboxSettings) -> Result<(), String> {
    let target = settings_path(engine_root);
    let Some(dir) = target.parent() else {
        return Err(format!(
            "Settings path '{}' has no parent directory",
            target.display()
        ));
    };
    fs::create_dir_all(dir)
        .map_err(|e| format!("Failed to create settings dir '{}': {e}", dir.display()))?;

    let text = serde_json::to_string_pretty(settings)
        .map_err(|e| format!("Failed to serialize settings: {e}"))?;
    let tmp = dir.join(format!(
        "settings.{}.{}.tmp",
        std::process::id(),
        SAVE_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::write(&tmp, &text)
        .map_err(|e| format!("Failed to write temp settings '{}': {e}", tmp.display()))?;

    if fs::rename(&tmp, &target).is_err() {
        // Windows rename cannot replace an existing open file; fall back to direct write.
        if let Err(rm_err) = fs::remove_file(&tmp) {
            eprintln!(
                "Warning: failed removing temp settings '{}': {rm_err}",
                tmp.display()
            );
        }
        fs::write(&target, text)
            .map_err(|e| format!("Failed to write settings '{}': {e}", target.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_engine_root(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        std::env::temp_dir().join(format!(
            "tinbox_settings_{tag}_{}_{nanos}",
            std::process::id()
        ))
    }

    #[test]
    fn defaults_match_spec_and_missing_file_returns_defaults() {
        let root = temp_engine_root("defaults");
        let loaded = load_settings(&root);
        assert_eq!(loaded, TinboxSettings::default());
        assert_eq!(loaded.language, "auto");
        assert!(loaded.minimize_to_tray);
        assert!(!loaded.start_with_windows);
        assert!(!loaded.start_minimized);
        assert!(loaded.auto_restart_enabled);
        assert!(loaded.docker_api_enabled);
        assert!(!loaded.docker_compat_pipe);
        assert_eq!(loaded.custom_pipe_name, None);
    }

    #[test]
    fn round_trips_settings_json() {
        let root = temp_engine_root("roundtrip");
        let custom = TinboxSettings {
            language: "ja".to_owned(),
            theme: "light".to_owned(),
            minimize_to_tray: false,
            start_with_windows: true,
            start_minimized: true,
            auto_restart_enabled: false,
            docker_api_enabled: true,
            docker_compat_pipe: true,
            custom_pipe_name: Some(r"\\.\pipe\tinbox_custom".to_owned()),
            remote_hosts: vec![RemoteHostConfig {
                name: "prod-ssh".to_owned(),
                ssh_target: "ops@example.internal".to_owned(),
                ssh_port: Some(2222),
                identity_file: Some(r"C:\Users\me\.ssh\id_ed25519".to_owned()),
                docker_socket: "/var/run/docker.sock".to_owned(),
                read_only: true,
                enabled: true,
            }],
            net_tuning: NetTuningConfig {
                openvmm_vsock_fwd: true,
                virtio_net_fast_path: true,
                virtio_net_jumbo_mtu: true,
                virtio_vsock_fast_path: true,
                openvmm_net_mode: OpenVmmNetMode::Dio,
            },
            shared_vm: SharedVmConfig {
                enabled: false,
                cpus: Some(4),
                memory_mib: 4096,
                idle_shutdown_secs: 600,
            },
            proxy: ProxyConfig {
                enabled: true,
                domain_suffix: "dev.local".to_owned(),
                http_port: 8088,
                https_port: 8448,
                auto_hosts: true,
            },
        };

        save_settings(&root, &custom).unwrap();
        assert!(settings_path(&root).is_file());
        let loaded = load_settings(&root);
        assert_eq!(loaded, custom);

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn corrupt_and_partial_json_fall_back_gracefully() {
        let root = temp_engine_root("corrupt");
        let path = settings_path(&root);
        fs::create_dir_all(path.parent().unwrap()).unwrap();

        fs::write(&path, "{ not valid json !!!").unwrap();
        assert_eq!(load_settings(&root), TinboxSettings::default());

        fs::write(&path, r#"{"start_with_windows": true}"#).unwrap();
        let partial = load_settings(&root);
        assert_eq!(partial.language, "auto");
        assert!(partial.start_with_windows);
        assert!(partial.minimize_to_tray);
        assert!(partial.auto_restart_enabled);
        assert!(partial.docker_api_enabled);
        assert!(!partial.docker_compat_pipe);
        assert_eq!(partial.custom_pipe_name, None);
        assert!(partial.remote_hosts.is_empty());
        assert_eq!(partial.net_tuning, NetTuningConfig::default());
        assert_eq!(partial.shared_vm, SharedVmConfig::default());
        assert_eq!(partial.proxy, ProxyConfig::default());
        assert!(!partial.proxy.enabled);
        assert_eq!(partial.proxy.domain_suffix, "tinbox.local");
        assert_eq!(partial.proxy.http_port, 8080);
        assert_eq!(partial.proxy.https_port, 8443);
        assert!(!partial.proxy.auto_hosts);
        assert!(partial.shared_vm.enabled);
        assert_eq!(partial.shared_vm.cpus, None);
        assert_eq!(partial.shared_vm.memory_mib, 2048);
        assert_eq!(partial.shared_vm.idle_shutdown_secs, 300);
        let auto_cpus = partial.shared_vm.resolved_cpus();
        assert!((2..=8).contains(&auto_cpus));
        let capped = SharedVmConfig {
            cpus: Some(128),
            ..SharedVmConfig::default()
        };
        assert_eq!(capped.resolved_cpus(), 64);
        let min_cpu = SharedVmConfig {
            cpus: Some(0),
            ..SharedVmConfig::default()
        };
        assert_eq!(min_cpu.resolved_cpus(), 1);

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn validates_remote_host_config_against_injection() {
        let valid = RemoteHostConfig {
            name: "box".to_owned(),
            ssh_target: "my-alias".to_owned(),
            ssh_port: Some(22),
            identity_file: None,
            docker_socket: "/var/run/docker.sock".to_owned(),
            read_only: true,
            enabled: true,
        };
        assert!(valid.validate().is_ok());

        for bad_target in [
            "",
            "   ",
            "-oProxyCommand=bad",
            "host;rm -rf /",
            "user@host name",
            "host$(whoami)",
            "host|cat",
            "host`id`",
            "host'x",
        ] {
            let mut cfg = valid.clone();
            cfg.ssh_target = bad_target.to_owned();
            assert!(
                cfg.validate().is_err(),
                "expected error for ssh_target={bad_target:?}"
            );
        }

        for bad_sock in ["", "var/run/docker.sock", "/var/run/docker.sock;id", "/"] {
            let mut cfg = valid.clone();
            cfg.docker_socket = bad_sock.to_owned();
            assert!(
                cfg.validate().is_err(),
                "expected error for docker_socket={bad_sock:?}"
            );
        }

        let mut bad_id = valid.clone();
        bad_id.identity_file = Some("-F/tmp/bad".to_owned());
        assert!(bad_id.validate().is_err());

        let mut bad_port = valid;
        bad_port.ssh_port = Some(0);
        assert!(bad_port.validate().is_err());
    }

    #[test]
    fn theme_defaults_to_dark_and_roundtrips() {
        let legacy: TinboxSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.theme, "dark");

        for val in ["dark", "light", "system"] {
            let s = TinboxSettings {
                theme: val.to_owned(),
                ..TinboxSettings::default()
            };
            let json = serde_json::to_string(&s).unwrap();
            let decoded: TinboxSettings = serde_json::from_str(&json).unwrap();
            assert_eq!(decoded.theme, val);
        }
    }
}
