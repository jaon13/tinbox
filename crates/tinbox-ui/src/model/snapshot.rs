//! Live `.cache/` engine snapshot, shared OpenVMM VM view models, and detail caches.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tinbox::compose::StackState;
use tinbox::container::{ContainerMeta, ContainerStatsSnapshot};
use tinbox::kernel::KernelStatusReport;
use tinbox::oci::store::LocalImageRecord;
use tinbox::vmm::openvmm_snapshot::{SnapshotMetadata, SnapshotRestoreReport};

/// Parsed JSON status snapshot returned by `tinbox.exe vm status --json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedVmStatusView {
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub openvmm_pid: Option<u32>,
    #[serde(default)]
    pub cpus: u32,
    #[serde(default)]
    pub memory_mib: u64,
    #[serde(default)]
    pub memory_used_mb: u64,
    #[serde(default)]
    pub uptime_secs: u64,
    #[serde(default)]
    pub container_count: usize,
    #[serde(default)]
    pub running_count: usize,
    #[serde(default)]
    pub idle_secs: u64,
    #[serde(default)]
    pub idle_shutdown_secs: u64,
    #[serde(default)]
    pub kernel_release: String,
    #[serde(default)]
    pub vsock_path: String,
    #[serde(default)]
    pub pipe_name: String,
}

/// Port forwarding mapping reported by `tinbox.exe ps -a --json` for shared VM containers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedPortForwardView {
    #[serde(default)]
    pub host_port: u16,
    #[serde(default)]
    pub guest_port: u16,
}

/// Container running inside the shared OpenVMM VM (`br0` / `172.20.0.0/16`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedVmContainerView {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub image: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub ip: String,
    #[serde(default)]
    pub port_forwards: Vec<SharedPortForwardView>,
}

/// Discovered OpenVMM snapshot template under `.cache/snapshots/<name>/`.
#[derive(Debug, Clone)]
pub struct SnapshotEntry {
    pub name: String,
    pub dir: PathBuf,
    pub meta: Option<SnapshotMetadata>,
    pub manifest_bytes: u64,
    pub state_bytes: u64,
    pub memory_bytes: u64,
    pub total_bytes: u64,
    pub sha256_present: bool,
}

/// Complete live store snapshot refreshed from `.cache/`.
#[derive(Debug, Clone, Default)]
pub struct EngineSnapshot {
    pub containers: Vec<ContainerMeta>,
    pub shared_containers: Vec<SharedVmContainerView>,
    pub stacks: Vec<StackState>,
    pub images: Vec<LocalImageRecord>,
    pub snapshots: Vec<SnapshotEntry>,
    pub kernel_report: Option<KernelStatusReport>,
    pub openvmm_available: bool,
}

impl EngineSnapshot {
    #[must_use]
    pub fn running_count(&self) -> usize {
        let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::with_capacity(
            self.containers.len() + self.shared_containers.len(),
        );
        let mut running = 0usize;
        for c in &self.containers {
            if seen.insert(c.id.as_str()) && c.status == "running" {
                running += 1;
            }
        }
        for sc in &self.shared_containers {
            if seen.insert(sc.id.as_str()) && sc.status == "running" {
                running += 1;
            }
        }
        running
    }

    #[must_use]
    pub fn total_count(&self) -> usize {
        let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::with_capacity(
            self.containers.len() + self.shared_containers.len(),
        );
        for c in &self.containers {
            seen.insert(c.id.as_str());
        }
        for sc in &self.shared_containers {
            seen.insert(sc.id.as_str());
        }
        seen.len()
    }
}

/// Cached detail view data for the selected container.
#[derive(Debug, Clone, Default)]
pub struct SelectedContainerDetails {
    pub stats: Option<ContainerStatsSnapshot>,
    pub log_lines: Vec<String>,
}

/// Snapshot view auxiliary state.
#[derive(Debug, Clone, Default)]
pub struct SnapshotViewState {
    pub new_image_ref: String,
    pub new_cpus: u32,
    pub new_memory_mib: u64,
    pub last_restore: Option<SnapshotRestoreReport>,
}

impl SnapshotViewState {
    #[must_use]
    pub fn with_defaults() -> Self {
        Self {
            new_image_ref: "alpine:latest".to_owned(),
            new_cpus: 1,
            new_memory_mib: 256,
            last_restore: None,
        }
    }
}
