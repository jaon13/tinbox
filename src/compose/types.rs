//! Core Docker Compose data types, stack persistence store, and name/file/memory helpers.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::health::{DependsOnCondition, HealthcheckConfig};
use crate::container::StoredPortForward;
use crate::virtio::vsock::PortForwardRule;
use crate::vmm::VmmBackend;

/// Build specification declared under a service's `build:` field.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ComposeBuildConfig {
    pub context: PathBuf,
    pub dockerfile: Option<PathBuf>,
    pub args: Vec<(String, String)>,
}

/// Optional runtime flags passed to [`super::compose_up_with_options`].
#[derive(Debug, Clone, Default)]
pub struct ComposeUpOptions {
    pub profiles: Vec<String>,
}

/// Parsed service definition from a `compose.yaml` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposeService {
    pub name: String,
    pub image: String,
    pub build: Option<ComposeBuildConfig>,
    pub command: Vec<String>,
    pub ports: Vec<PortForwardRule>,
    pub expose: Vec<u16>,
    pub depends_on: Vec<String>,
    pub depends_on_conditions: BTreeMap<String, DependsOnCondition>,
    pub volumes: Vec<(PathBuf, String)>,
    pub environment: Vec<String>,
    pub env_files: Vec<PathBuf>,
    pub profiles: Vec<String>,
    pub healthcheck: Option<HealthcheckConfig>,
    pub working_dir: Option<String>,
    pub cpus: Option<u32>,
    pub memory_mib: Option<u64>,
    pub backend: Option<VmmBackend>,
    pub shared_explicit: bool,
    pub gpu: bool,
    pub enable_net: bool,
    pub restart: String,
}

impl ComposeService {
    /// Returns the configured `depends_on` condition for `dep`, defaulting to
    /// [`DependsOnCondition::ServiceStarted`].
    #[must_use]
    pub fn depends_on_condition(&self, dep: &str) -> DependsOnCondition {
        self.depends_on_conditions
            .get(dep)
            .copied()
            .unwrap_or(DependsOnCondition::ServiceStarted)
    }
}

impl Default for ComposeService {
    fn default() -> Self {
        Self {
            name: String::new(),
            image: String::new(),
            build: None,
            command: Vec::new(),
            ports: Vec::new(),
            expose: Vec::new(),
            depends_on: Vec::new(),
            depends_on_conditions: BTreeMap::new(),
            volumes: Vec::new(),
            environment: Vec::new(),
            env_files: Vec::new(),
            profiles: Vec::new(),
            healthcheck: None,
            working_dir: None,
            cpus: None,
            memory_mib: None,
            backend: None,
            shared_explicit: false,
            gpu: false,
            enable_net: false,
            restart: "no".to_owned(),
        }
    }
}

/// Parsed `compose.yaml` document.
#[derive(Debug, Clone, Default)]
pub struct ComposeFile {
    pub services: BTreeMap<String, ComposeService>,
    pub volumes: Vec<String>,
}

/// Persisted service entry inside `.cache/stacks/<project>.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StackServiceState {
    pub service: String,
    pub container_id: String,
    pub container_name: String,
    pub image: String,
    pub backend: String,
    pub ports: Vec<StoredPortForward>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expose: Vec<u16>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mesh_ports: Vec<StoredPortForward>,
}

/// Persisted stack metadata written to `.cache/stacks/<project>.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StackState {
    pub project: String,
    pub compose_file: String,
    pub created_at_unix_ms: u64,
    pub services: Vec<StackServiceState>,
}

/// Reconciled status entry returned by `tinbox compose ps`.
#[derive(Debug, Clone, Serialize)]
pub struct ComposePsEntry {
    pub project: String,
    pub service: String,
    pub container_id: String,
    pub container_name: String,
    pub image: String,
    pub backend: String,
    pub status: String,
    pub pid: Option<u32>,
    pub ports: Vec<StoredPortForward>,
}

/// Manages `.cache/stacks/<project>.json`.
#[derive(Debug, Clone)]
pub struct StackStore {
    root: PathBuf,
}

impl StackStore {
    /// Creates a store rooted at `<engine_root>/.cache/stacks`.
    #[must_use]
    pub fn from_engine_root(engine_root: &Path) -> Self {
        Self {
            root: engine_root.join(".cache").join("stacks"),
        }
    }

    /// Creates a store at an explicit directory.
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// Path to `<root>/<project>.json`.
    #[must_use]
    pub fn stack_path(&self, project: &str) -> PathBuf {
        self.root.join(format!("{project}.json"))
    }

    /// Persists a [`StackState`].
    pub fn save(&self, state: &StackState) -> Result<(), String> {
        fs::create_dir_all(&self.root)
            .map_err(|e| format!("Failed creating stacks dir '{}': {e}", self.root.display()))?;
        let text = serde_json::to_string_pretty(state)
            .map_err(|e| format!("Failed serializing stack state: {e}"))?;
        let path = self.stack_path(&state.project);
        fs::write(&path, text)
            .map_err(|e| format!("Failed writing stack file '{}': {e}", path.display()))
    }

    /// Loads a [`StackState`] by project name.
    pub fn load(&self, project: &str) -> Result<StackState, String> {
        let path = self.stack_path(project);
        let text = fs::read_to_string(&path)
            .map_err(|e| format!("Stack '{}' not found ('{}'): {e}", project, path.display()))?;
        serde_json::from_str(&text)
            .map_err(|e| format!("Failed parsing stack '{}': {e}", path.display()))
    }

    /// Deletes a stack state file if present.
    pub fn delete(&self, project: &str) -> Result<(), String> {
        let path = self.stack_path(project);
        if path.exists() {
            fs::remove_file(&path)
                .map_err(|e| format!("Failed removing stack '{}': {e}", path.display()))?;
        }
        Ok(())
    }

    /// Lists all persisted stacks.
    pub fn list(&self) -> Result<Vec<StackState>, String> {
        if !self.root.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let entries = fs::read_dir(&self.root)
            .map_err(|e| format!("Failed reading stacks dir '{}': {e}", self.root.display()))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(text) = fs::read_to_string(&path) {
                if let Ok(st) = serde_json::from_str::<StackState>(&text) {
                    out.push(st);
                }
            }
        }
        out.sort_by(|a, b| a.project.cmp(&b.project));
        Ok(out)
    }
}

/// Sanitizes a compose project name to `[A-Za-z0-9_.-]`.
#[must_use]
pub fn sanitize_project_name(raw: &str) -> String {
    let mut out: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    while out.starts_with(|c: char| !c.is_ascii_alphanumeric()) {
        out.remove(0);
    }
    if out.is_empty() {
        "default".to_owned()
    } else {
        out.chars().take(32).collect()
    }
}

/// Resolves the default compose file (`compose.yaml`, `compose.yml`, `docker-compose.yml`).
pub fn resolve_compose_file(explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
        return Err(format!("Compose file '{}' does not exist", p.display()));
    }
    for name in [
        "compose.yaml",
        "compose.yml",
        "docker-compose.yaml",
        "docker-compose.yml",
    ] {
        let p = PathBuf::from(name);
        if p.is_file() {
            return Ok(p);
        }
    }
    Err(
        "No compose.yaml / docker-compose.yml found in current directory (pass -f <file>)"
            .to_owned(),
    )
}

/// Parses a Docker `mem_limit` string (`256m`, `512M`, `1g`, `256`) into MiB.
pub fn parse_mem_limit_mib(raw: &str) -> Result<u64, String> {
    let s = super::parser::unquote_yaml_scalar(raw)
        .trim()
        .to_ascii_lowercase();
    if s.is_empty() {
        return Err("Empty mem_limit".to_owned());
    }
    let (num_str, unit) = if let Some(n) = s.strip_suffix("gb").or_else(|| s.strip_suffix('g')) {
        (n, "g")
    } else if let Some(n) = s.strip_suffix("mb").or_else(|| s.strip_suffix('m')) {
        (n, "m")
    } else if let Some(n) = s.strip_suffix("kb").or_else(|| s.strip_suffix('k')) {
        (n, "k")
    } else if let Some(n) = s.strip_suffix('b') {
        (n, "b")
    } else {
        (s.as_str(), "m")
    };
    let val = num_str
        .trim()
        .parse::<u64>()
        .map_err(|_| format!("Invalid mem_limit '{raw}'"))?;
    let mib = match unit {
        "g" => val.saturating_mul(1024),
        "m" => val,
        "k" => val.div_ceil(1024).max(1),
        "b" => val.div_ceil(1024 * 1024).max(1),
        _ => val,
    };
    Ok(mib)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stack_store_roundtrips_json() {
        let dir = std::env::temp_dir().join(format!("tinbox_stack_test_{}", std::process::id()));
        let store = StackStore::new(dir.clone());
        let st = StackState {
            project: "demo".to_owned(),
            compose_file: "compose.yaml".to_owned(),
            created_at_unix_ms: 12345,
            services: vec![StackServiceState {
                service: "web".to_owned(),
                container_id: "aabbcc112233".to_owned(),
                container_name: "demo-web".to_owned(),
                image: "alpine:latest".to_owned(),
                backend: "whpx".to_owned(),
                ports: vec![StoredPortForward {
                    host_port: 18080,
                    guest_port: 8080,
                }],
                expose: vec![8080],
                depends_on: Vec::new(),
                virtual_ip: Some("10.89.0.10".to_owned()),
                mesh_ports: vec![StoredPortForward {
                    host_port: 18080,
                    guest_port: 8080,
                }],
            }],
        };
        store.save(&st).unwrap();
        let loaded = store.load("demo").unwrap();
        assert_eq!(loaded.services.len(), 1);
        assert_eq!(store.list().unwrap().len(), 1);
        store.delete("demo").unwrap();
        assert!(store.list().unwrap().is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }
}
