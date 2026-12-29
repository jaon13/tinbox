//! Container metadata schema, persistent `.cache/containers/<id>/` store, and PID reconciliation.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::mesh::{MeshHostMapping, MeshTcpRoute};
use crate::virtio::vsock::PortForwardRule;
use crate::vmm::runner::FsMountConfig;
use crate::vmm::VmmBackend;
use crate::volume::BlockVolumeMount;

use super::win_proc::is_pid_alive;

static ID_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(super) fn next_id_seq() -> u64 {
    ID_COUNTER.fetch_add(1, Ordering::Relaxed)
}

/// Persisted port-forwarding specification stored in `meta.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredPortForward {
    pub host_port: u16,
    pub guest_port: u16,
}

/// Persisted volume mount specification stored in `meta.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredVolumeMount {
    pub host_dir: String,
    pub guest_dir: String,
    pub tag: String,
    pub cache_mode: String,
}

/// Persisted named block volume mount stored in `meta.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredBlockVolumeMount {
    pub volume_name: String,
    pub image_path: String,
    pub guest_dir: String,
}

/// Structured telemetry recorded when stopping a container via [`super::stop_container`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShutdownTelemetry {
    pub graceful: bool,
    pub used_force_kill: bool,
    pub method: String,
    pub stop_ms: f64,
    pub ports_released: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remaining_bound_ports: Vec<u16>,
}

/// Persistent container metadata written to `.cache/containers/<id>/meta.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContainerMeta {
    pub id: String,
    pub name: String,
    pub image: String,
    pub backend: String,
    pub cpus: u32,
    pub memory_mib: u64,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child_pid: Option<u32>,
    pub created_at_unix_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at_unix_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at_unix_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default = "default_restart_policy")]
    pub restart_policy: String,
    #[serde(default)]
    pub restart_count: u32,
    #[serde(default)]
    pub manually_stopped: bool,
    pub port_forwards: Vec<StoredPortForward>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mesh_port_forwards: Vec<StoredPortForward>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mesh_hosts: Vec<MeshHostMapping>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mesh_tcp_routes: Vec<MeshTcpRoute>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume: Option<StoredVolumeMount>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volumes: Vec<StoredVolumeMount>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub block_volumes: Vec<StoredBlockVolumeMount>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default)]
    pub auto_remove: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec_host_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec_guest_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec_token: Option<String>,
    pub enable_net: bool,
    pub cmd: Vec<String>,
    pub kernel_path: String,
    pub erofs_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub openvmm_bin: Option<String>,
    pub timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_stop: Option<ShutdownTelemetry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Input parameters for launching a detached container.
#[derive(Debug, Clone)]
pub struct DetachedLaunchSpec {
    pub name: Option<String>,
    pub image: String,
    pub backend: VmmBackend,
    pub cpus: u32,
    pub memory_mib: u64,
    pub port_forwards: Vec<PortForwardRule>,
    pub mesh_port_forwards: Vec<PortForwardRule>,
    pub mesh_hosts: Vec<MeshHostMapping>,
    pub mesh_tcp_routes: Vec<MeshTcpRoute>,
    pub fs_mounts: Vec<FsMountConfig>,
    pub block_volumes: Vec<BlockVolumeMount>,
    pub env: Vec<String>,
    pub workdir: Option<String>,
    pub user: Option<String>,
    pub auto_remove: bool,
    pub enable_net: bool,
    pub cmd: Vec<String>,
    pub kernel_path: PathBuf,
    pub erofs_path: PathBuf,
    pub openvmm_bin: Option<PathBuf>,
    pub timeout_ms: u64,
    pub restart_policy: String,
}

fn default_restart_policy() -> String {
    "no".to_owned()
}

/// Resolves the supervisor binary, preferring a sibling `tinbox.exe` next to `current_exe()`
/// so GUI launches from `tinbox-ui.exe` spawn lightweight `tinbox.exe __supervise <id>`.
pub(super) fn resolve_supervisor_exe() -> Result<PathBuf, String> {
    let current_exe = std::env::current_exe()
        .map_err(|e| format!("Failed to locate current tinbox executable: {e}"))?;
    if let Some(dir) = current_exe.parent() {
        let sibling = dir.join("tinbox.exe");
        if sibling.is_file() {
            return Ok(sibling);
        }
    }
    Ok(current_exe)
}

/// Manages `.cache/containers/<id>/` directories.
#[derive(Debug, Clone)]
pub struct ContainerStore {
    root: PathBuf,
}

impl ContainerStore {
    /// Creates a store rooted at `<engine_root>/.cache/containers`.
    #[must_use]
    pub fn from_engine_root(engine_root: &Path) -> Self {
        Self {
            root: engine_root.join(".cache").join("containers"),
        }
    }

    /// Creates a store rooted at an explicit directory (useful for tests).
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// Derives the engine root directory from `<engine_root>/.cache/containers`.
    #[must_use]
    pub fn engine_root(&self) -> &Path {
        self.root
            .parent()
            .and_then(Path::parent)
            .unwrap_or(&self.root)
    }

    /// Directory path for container `id`.
    #[must_use]
    pub fn container_dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    /// Metadata file path `.cache/containers/<id>/meta.json`.
    #[must_use]
    pub fn meta_path(&self, id: &str) -> PathBuf {
        self.container_dir(id).join("meta.json")
    }

    /// Live console log path `.cache/containers/<id>/console.log`.
    #[must_use]
    pub fn log_path(&self, id: &str) -> PathBuf {
        self.container_dir(id).join("console.log")
    }

    /// Stop flag sentinel path `.cache/containers/<id>/stop.flag`.
    #[must_use]
    pub fn stop_flag_path(&self, id: &str) -> PathBuf {
        self.container_dir(id).join("stop.flag")
    }

    /// Validates a user-supplied container name (`[A-Za-z0-9][A-Za-z0-9_.-]{0,63}`).
    pub fn validate_name(name: &str) -> Result<(), String> {
        if name.is_empty() || name.len() > 64 {
            return Err("Container --name must be 1..=64 characters".to_owned());
        }
        let mut chars = name.chars();
        let Some(first) = chars.next() else {
            return Err("Container --name cannot be empty".to_owned());
        };
        if !first.is_ascii_alphanumeric() {
            return Err(format!(
                "Invalid container --name '{name}': must start with an ASCII letter or digit"
            ));
        }
        if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')) {
            return Err(format!(
                "Invalid container --name '{name}': allowed characters are [A-Za-z0-9_.-]"
            ));
        }
        Ok(())
    }

    /// Generates a unique 12-character lowercase hex container ID.
    pub fn generate_id(&self) -> String {
        for _ in 0..32 {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0u128, |d| d.as_nanos());
            let seq = next_id_seq();
            let pid = std::process::id();
            let mut hasher = Sha256::new();
            hasher.update(nanos.to_le_bytes());
            hasher.update(seq.to_le_bytes());
            hasher.update(pid.to_le_bytes());
            let digest = hasher.finalize();
            let mut id = String::with_capacity(12);
            for &b in &digest[..6] {
                id.push_str(&format!("{b:02x}"));
            }
            if !self.container_dir(&id).exists() {
                return id;
            }
        }
        format!("{:012x}", now_unix_ms())
    }

    /// Saves `meta.json` atomically via temp file + rename (fallback to direct write on Windows lock).
    pub fn save_meta(&self, meta: &ContainerMeta) -> Result<(), String> {
        let dir = self.container_dir(&meta.id);
        fs::create_dir_all(&dir)
            .map_err(|e| format!("Failed to create container dir '{}': {e}", dir.display()))?;
        let text = serde_json::to_string_pretty(meta)
            .map_err(|e| format!("Failed to serialize container meta: {e}"))?;
        let target = self.meta_path(&meta.id);
        let tmp = dir.join(format!("meta.{}.{}.tmp", std::process::id(), next_id_seq()));
        fs::write(&tmp, &text)
            .map_err(|e| format!("Failed to write temp meta '{}': {e}", tmp.display()))?;
        if fs::rename(&tmp, &target).is_err() {
            // Windows rename cannot replace an existing open file; fall back cleanly.
            if let Err(rm_err) = fs::remove_file(&tmp) {
                eprintln!(
                    "Warning: failed removing temp meta '{}': {rm_err}",
                    tmp.display()
                );
            }
            fs::write(&target, text)
                .map_err(|e| format!("Failed to write meta '{}': {e}", target.display()))?;
        }
        Ok(())
    }

    /// Loads `meta.json` for `id`.
    pub fn load_meta(&self, id: &str) -> Result<ContainerMeta, String> {
        let path = self.meta_path(id);
        let text = fs::read_to_string(&path)
            .map_err(|e| format!("Failed to read '{}': {e}", path.display()))?;
        serde_json::from_str(&text)
            .map_err(|e| format!("Failed to parse '{}': {e}", path.display()))
    }

    /// Lists all containers, reconciling live Windows PIDs and sorting newest-first.
    pub fn list_reconciled(&self) -> Result<Vec<ContainerMeta>, String> {
        if !self.root.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let entries = fs::read_dir(&self.root)
            .map_err(|e| format!("Failed to read '{}': {e}", self.root.display()))?;
        for entry in entries {
            let Ok(entry) = entry else {
                continue;
            };
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(id) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !self.meta_path(id).is_file() {
                continue;
            }
            if let Ok(mut meta) = self.load_meta(id) {
                if reconcile_meta(&mut meta) {
                    if let Err(err) = self.save_meta(&meta) {
                        eprintln!(
                            "Warning: failed saving reconciled meta for {}: {err}",
                            meta.id
                        );
                    }
                }
                out.push(meta);
            }
        }
        out.sort_by_key(|a| std::cmp::Reverse(a.created_at_unix_ms));
        Ok(out)
    }

    /// Resolves a container by exact `id`, exact `name`, or unique `id` prefix.
    pub fn resolve(&self, query: &str) -> Result<ContainerMeta, String> {
        let all = self.list_reconciled()?;
        if let Some(found) = all.iter().find(|m| m.id == query || m.name == query) {
            return Ok(found.clone());
        }
        let prefix_matches: Vec<&ContainerMeta> =
            all.iter().filter(|m| m.id.starts_with(query)).collect();
        match prefix_matches.len() {
            0 => Err(format!("No such container: '{query}'")),
            1 => Ok(prefix_matches[0].clone()),
            n => Err(format!(
                "Ambiguous container prefix '{query}': matched {n} containers"
            )),
        }
    }
}

pub(super) fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Reconciles a `ContainerMeta`'s status against live Windows PIDs. Returns `true` if modified.
fn reconcile_meta(meta: &mut ContainerMeta) -> bool {
    if meta.status == "running" || meta.status == "created" {
        let alive = meta.pid.is_some_and(is_pid_alive);
        if !alive {
            // Avoid prematurely marking freshly created containers before supervisor writes PID.
            if meta.status == "created"
                && meta.pid.is_none()
                && now_unix_ms().saturating_sub(meta.created_at_unix_ms) < 5_000
            {
                return false;
            }
            meta.status = if meta.exit_code == Some(0) {
                "exited".to_owned()
            } else {
                "stopped".to_owned()
            };
            if meta.finished_at_unix_ms.is_none() {
                meta.finished_at_unix_ms = Some(now_unix_ms());
            }
            return true;
        }
    }
    false
}
