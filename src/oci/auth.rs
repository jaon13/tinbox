//! Local-only OCI registry credentials (`~/.tinbox/auth.json` + read-only `~/.docker/config.json`).

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::oci::base64::encode_standard;
use crate::oci::pull::{authed_get_with_cred, build_http_agent, AuthGetError};

#[path = "dpapi.rs"]
mod dpapi;

const DOCKER_HUB_REGISTRY: &str = "registry-1.docker.io";

/// Registry username and secret with redacted `Debug` output so tokens never leak to logs.
#[derive(Clone, PartialEq, Eq)]
pub struct RegistryCredential {
    pub username: String,
    pub secret: String,
}

impl fmt::Debug for RegistryCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegistryCredential")
            .field("username", &self.username)
            .field("secret", &"***")
            .finish()
    }
}

/// Redacted summary of a stored registry credential (contains no secret field).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryAuthEntry {
    pub registry: String,
    pub username: String,
    pub source: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct AuthConfigFile {
    #[serde(default)]
    auths: BTreeMap<String, AuthEntryRaw>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct AuthEntryRaw {
    #[serde(default)]
    auth: Option<String>,
}

/// Normalizes registry aliases and URLs into a canonical host string.
#[must_use]
pub fn canonical_registry(input: &str) -> String {
    let trimmed = input.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let host = without_scheme
        .split('/')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match host.as_str() {
        "" | "docker.io" | "index.docker.io" | "registry-1.docker.io" => {
            DOCKER_HUB_REGISTRY.to_owned()
        }
        other => other.to_owned(),
    }
}

pub(crate) fn basic_auth_header(cred: &RegistryCredential) -> String {
    let raw = format!("{}:{}", cred.username, cred.secret);
    format!("Basic {}", encode_standard(raw.as_bytes()))
}

fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn tinbox_auth_path() -> Option<PathBuf> {
    if let Some(override_path) = std::env::var_os("TINBOX_AUTH_FILE").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(override_path));
    }
    user_home_dir().map(|h| h.join(".tinbox").join("auth.json"))
}

fn docker_config_path() -> Option<PathBuf> {
    user_home_dir().map(|h| h.join(".docker").join("config.json"))
}

fn decode_auth_field(encoded: &str) -> Option<RegistryCredential> {
    let bytes = dpapi::unprotect_auth_secret(encoded)?;
    let decoded = String::from_utf8(bytes).ok()?;
    let (username, secret) = decoded.split_once(':')?;
    if username.is_empty() {
        return None;
    }
    Some(RegistryCredential {
        username: username.to_owned(),
        secret: secret.to_owned(),
    })
}

fn read_auth_file(path: &Path) -> Option<AuthConfigFile> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn load_auth_file_strict(path: &Path) -> Result<AuthConfigFile, String> {
    if !path.exists() {
        return Ok(AuthConfigFile::default());
    }
    let text = fs::read_to_string(path)
        .map_err(|e| format!("Failed to read auth store '{}': {e}", path.display()))?;
    serde_json::from_str(&text)
        .map_err(|e| format!("Failed to parse auth store '{}': {e}", path.display()))
}

fn lookup_in_config(cfg: &AuthConfigFile, canonical_target: &str) -> Option<RegistryCredential> {
    for (key, entry) in &cfg.auths {
        if canonical_registry(key) == canonical_target {
            if let Some(encoded) = entry.auth.as_deref() {
                if let Some(cred) = decode_auth_field(encoded) {
                    return Some(cred);
                }
            }
        }
    }
    None
}

fn list_entries_from_config(cfg: &AuthConfigFile, source: &str) -> Vec<RegistryAuthEntry> {
    let mut entries = Vec::new();
    for (key, entry) in &cfg.auths {
        if let Some(encoded) = entry.auth.as_deref() {
            if let Some(cred) = decode_auth_field(encoded) {
                entries.push(RegistryAuthEntry {
                    registry: canonical_registry(key),
                    username: cred.username,
                    source: source.to_owned(),
                });
            }
        }
    }
    entries
}

fn write_auth_file_atomic(path: &Path, cfg: &AuthConfigFile) -> Result<(), String> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| {
            format!(
                "Failed to create auth store directory '{}': {e}",
                parent.display()
            )
        })?;
    }
    let payload = serde_json::to_string_pretty(cfg)
        .map_err(|e| format!("Failed to serialize auth store: {e}"))?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("auth.json");
    let tmp_path = path.with_file_name(format!("{file_name}.tmp.{}", std::process::id()));
    if let Err(err) = fs::write(&tmp_path, payload) {
        return Err(format!(
            "Failed to write temp auth file '{}': {err}",
            tmp_path.display()
        ));
    }
    if let Err(err) = fs::rename(&tmp_path, path) {
        if let Err(rm_err) = fs::remove_file(&tmp_path) {
            eprintln!(
                "Warning: failed to remove temp auth file '{}': {rm_err}",
                tmp_path.display()
            );
        }
        return Err(format!(
            "Failed to commit auth store '{}': {err}",
            path.display()
        ));
    }
    Ok(())
}

/// Looks up a credential in `~/.tinbox/auth.json` (or `TINBOX_AUTH_FILE`), falling back read-only
/// to `~/.docker/config.json`.
#[must_use]
pub fn lookup_credential(registry: &str) -> Option<RegistryCredential> {
    let target = canonical_registry(registry);
    if let Some(path) = tinbox_auth_path() {
        if let Some(cfg) = read_auth_file(&path) {
            if let Some(cred) = lookup_in_config(&cfg, &target) {
                return Some(cred);
            }
        }
    }
    if let Some(path) = docker_config_path() {
        if let Some(cfg) = read_auth_file(&path) {
            if let Some(cred) = lookup_in_config(&cfg, &target) {
                return Some(cred);
            }
        }
    }
    None
}

/// Saves or updates registry credentials atomically in `~/.tinbox/auth.json` (or `TINBOX_AUTH_FILE`).
pub fn save_login(registry: &str, username: &str, secret: &str) -> Result<PathBuf, String> {
    if username.trim().is_empty() {
        return Err("Username cannot be empty".to_owned());
    }
    if username.contains(':') {
        return Err("Username cannot contain ':'".to_owned());
    }
    let path = tinbox_auth_path().ok_or_else(|| {
        "Unable to resolve auth store path (set USERPROFILE or TINBOX_AUTH_FILE)".to_owned()
    })?;
    let target = canonical_registry(registry);
    let mut cfg = load_auth_file_strict(&path)?;
    cfg.auths.retain(|k, _| canonical_registry(k) != target);
    let encoded = dpapi::protect_auth_secret(format!("{username}:{secret}").as_bytes())?;
    cfg.auths.insert(
        target,
        AuthEntryRaw {
            auth: Some(encoded),
        },
    );
    write_auth_file_atomic(&path, &cfg)?;
    Ok(path)
}

/// Removes saved credentials for `registry` from `~/.tinbox/auth.json` (or `TINBOX_AUTH_FILE`).
pub fn remove_login(registry: &str) -> Result<bool, String> {
    let path = tinbox_auth_path().ok_or_else(|| {
        "Unable to resolve auth store path (set USERPROFILE or TINBOX_AUTH_FILE)".to_owned()
    })?;
    if !path.exists() {
        return Ok(false);
    }
    let target = canonical_registry(registry);
    let mut cfg = load_auth_file_strict(&path)?;
    let before = cfg.auths.len();
    cfg.auths.retain(|k, _| canonical_registry(k) != target);
    if cfg.auths.len() == before {
        return Ok(false);
    }
    write_auth_file_atomic(&path, &cfg)?;
    Ok(true)
}

/// Lists redacted registry auth entries from `~/.tinbox/auth.json` and `~/.docker/config.json`.
#[must_use]
pub fn list_logged_in_registries() -> Vec<RegistryAuthEntry> {
    let mut out = Vec::new();
    let mut seen = Vec::new();
    if let Some(path) = tinbox_auth_path() {
        if let Some(cfg) = read_auth_file(&path) {
            for entry in list_entries_from_config(&cfg, "tinbox") {
                if !seen.contains(&entry.registry) {
                    seen.push(entry.registry.clone());
                    out.push(entry);
                }
            }
        }
    }
    if let Some(path) = docker_config_path() {
        if let Some(cfg) = read_auth_file(&path) {
            for entry in list_entries_from_config(&cfg, "docker") {
                if !seen.contains(&entry.registry) {
                    seen.push(entry.registry.clone());
                    out.push(entry);
                }
            }
        }
    }
    out
}

/// Verifies registry credentials against `GET https://<registry>/v2/` without echoing secrets.
pub fn verify_registry_login(registry: &str, username: &str, secret: &str) -> Result<(), String> {
    let canonical = canonical_registry(registry);
    let url = format!("https://{canonical}/v2/");
    let agent = build_http_agent()?;
    let cred = RegistryCredential {
        username: username.to_owned(),
        secret: secret.to_owned(),
    };
    let mut token = None;
    match authed_get_with_cred(&agent, &url, None, &mut token, Some(&cred)) {
        Ok(_resp) => Ok(()),
        Err(AuthGetError::RateLimited(msg) | AuthGetError::Other(msg)) => {
            Err(format!("Login verification failed for {canonical}: {msg}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn canonicalizes_docker_hub_aliases_and_custom_registries() {
        assert_eq!(canonical_registry(""), "registry-1.docker.io");
        assert_eq!(canonical_registry("docker.io"), "registry-1.docker.io");
        assert_eq!(
            canonical_registry("index.docker.io"),
            "registry-1.docker.io"
        );
        assert_eq!(
            canonical_registry("https://index.docker.io/v1/"),
            "registry-1.docker.io"
        );
        assert_eq!(canonical_registry("https://GHCR.IO/org/repo/"), "ghcr.io");
        assert_eq!(canonical_registry("quay.io/"), "quay.io");
    }

    #[test]
    fn debug_impl_redacts_secret() {
        let cred = RegistryCredential {
            username: "alice".to_owned(),
            secret: "super-secret-token-123".to_owned(),
        };
        let rendered = format!("{cred:?}");
        assert!(rendered.contains("alice"));
        assert!(rendered.contains("***"));
        assert!(!rendered.contains("super-secret-token-123"));
    }

    #[test]
    fn parses_docker_config_auths_json() {
        let json = r#"{
            "auths": {
                "https://index.docker.io/v1/": { "auth": "YWxpY2U6dG9rZW4x" },
                "ghcr.io": { "auth": "Ym9iOnNlY3JldDI=" }
            }
        }"#;
        let cfg: AuthConfigFile = serde_json::from_str(json).unwrap();
        let hub = lookup_in_config(&cfg, "registry-1.docker.io").unwrap();
        assert_eq!(hub.username, "alice");
        assert_eq!(hub.secret, "token1");
        let entries = list_entries_from_config(&cfg, "docker");
        assert_eq!(entries.len(), 2);
        assert!(entries
            .iter()
            .any(|e| e.registry == "ghcr.io" && e.source == "docker"));
    }

    #[test]
    fn saves_loads_and_removes_login_via_env_override() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("tinbox_auth_test_{}", std::process::id()));
        let auth_file = dir.join("auth.json");
        if dir.exists() {
            fs::remove_dir_all(&dir).unwrap();
        }
        std::env::set_var("TINBOX_AUTH_FILE", &auth_file);

        let saved_path = save_login("docker.io", "tester", "s3cr3t").unwrap();
        assert_eq!(saved_path, auth_file);
        #[cfg(windows)]
        {
            let raw = fs::read_to_string(&auth_file).unwrap();
            assert!(raw.contains(dpapi::DPAPI_PREFIX));
            assert!(!raw.contains("s3cr3t"));
        }
        let found = lookup_credential("index.docker.io").unwrap();
        assert_eq!(found.username, "tester");
        assert_eq!(found.secret, "s3cr3t");

        let list = list_logged_in_registries();
        assert!(list.iter().any(|e| {
            e.registry == "registry-1.docker.io" && e.username == "tester" && e.source == "tinbox"
        }));

        assert!(remove_login("https://index.docker.io/v1/").unwrap());
        assert!(!remove_login("docker.io").unwrap());
        assert!(fs::read_to_string(&auth_file).unwrap().contains("{}"));

        std::env::remove_var("TINBOX_AUTH_FILE");
        if dir.exists() {
            fs::remove_dir_all(&dir).unwrap();
        }
    }
}
