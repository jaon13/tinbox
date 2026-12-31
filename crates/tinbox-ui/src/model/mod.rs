//! UI state models, navigation enums, modal drafts, and `Ctrl+K` fuzzy command palette.

mod forms;
mod nav;
mod palette;
mod snapshot;

use serde::{Deserialize, Serialize};

pub use forms::*;
pub use nav::*;
pub use palette::*;
pub use snapshot::*;

/// Parsed JSON status snapshot returned by `tinbox.exe gpu status --json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuStatusView {
    #[serde(default)]
    pub computecore_available: bool,
    #[serde(default)]
    pub computecore_error: Option<String>,
    #[serde(default)]
    pub lxss_lib_dir: String,
    #[serde(default)]
    pub lxss_lib_exists: bool,
    #[serde(default)]
    pub nvidia_lib_count: usize,
    #[serde(default)]
    pub missing_nvidia_libs: Vec<String>,
    #[serde(default)]
    pub kernel_source: String,
    #[serde(default)]
    pub kernel_path: Option<String>,
    #[serde(default)]
    pub broker_pipe_live: bool,
    #[serde(default)]
    pub process_elevated: bool,
    #[serde(default)]
    pub ready_for_probe: bool,
}

/// GPU-PV container row parsed from `tinbox.exe ps -a --json` where `backend == "gpu"`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuContainerView {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub image: String,
    #[serde(default)]
    pub backend: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub ip: String,
    #[serde(default)]
    pub port_forwards: Vec<SharedPortForwardView>,
}

/// Returns `true` for container backends hosted inside the Shared VM or GPU-PV UtilityVM.
#[must_use]
pub fn is_vm_container_backend(backend: &str) -> bool {
    matches!(backend, "shared" | "gpu")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tinbox::container::ContainerMeta;

    #[test]
    fn fuzzy_score_ranks_exact_prefix_above_subsequence() {
        let exact = fuzzy_score("snap", "Snapshots 보기").unwrap();
        let subseq = fuzzy_score("snap", "s---n---a---p").unwrap();
        assert!(exact > subseq);
        assert!(fuzzy_score("zzz", "Containers").is_none());
    }

    #[test]
    fn palette_builder_filters_commands() {
        let snap = EngineSnapshot::default();
        let items = build_palette_items(&snap, "compose");
        assert!(!items.is_empty());
        assert_eq!(
            items[0].command,
            PaletteCommand::SwitchView(NavView::Stacks)
        );
    }

    #[test]
    fn format_bytes_scales_cleanly() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(10 * 1024), "10 KiB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MiB");
    }

    #[test]
    fn snapshot_counts_include_shared_and_deduplicate_ids() {
        let make = |id: &str, name: &str, backend: &str| ContainerMeta {
            id: id.to_owned(),
            name: name.to_owned(),
            image: "alpine:latest".to_owned(),
            backend: backend.to_owned(),
            cpus: 1,
            memory_mib: 256,
            status: "running".to_owned(),
            pid: None,
            child_pid: None,
            created_at_unix_ms: 0,
            started_at_unix_ms: None,
            finished_at_unix_ms: None,
            exit_code: None,
            port_forwards: Vec::new(),
            mesh_port_forwards: Vec::new(),
            mesh_hosts: Vec::new(),
            mesh_tcp_routes: Vec::new(),
            volume: None,
            volumes: Vec::new(),
            block_volumes: Vec::new(),
            env: Vec::new(),
            workdir: None,
            user: None,
            auto_remove: false,
            exec_host_port: None,
            exec_guest_port: None,
            exec_token: None,
            enable_net: false,
            cmd: Vec::new(),
            kernel_path: String::new(),
            erofs_path: String::new(),
            openvmm_bin: None,
            timeout_ms: 0,
            last_stop: None,
            error: None,
            restart_policy: "no".to_owned(),
            restart_count: 0,
            manually_stopped: false,
        };
        let iso = make("iso-1", "isoqa", "openvmm");
        let dup_shared = make("s-1", "p2qa-srv", "shared");

        let snap = EngineSnapshot {
            containers: vec![iso, dup_shared],
            shared_containers: vec![
                SharedVmContainerView {
                    id: "s-1".to_owned(),
                    name: "p2qa-srv".to_owned(),
                    status: "running".to_owned(),
                    ..SharedVmContainerView::default()
                },
                SharedVmContainerView {
                    id: "s-2".to_owned(),
                    name: "p2qa-cli".to_owned(),
                    status: "running".to_owned(),
                    ..SharedVmContainerView::default()
                },
                SharedVmContainerView {
                    id: "s-3".to_owned(),
                    name: "stopped-shared".to_owned(),
                    status: "stopped".to_owned(),
                    ..SharedVmContainerView::default()
                },
            ],
            ..EngineSnapshot::default()
        };
        assert_eq!(snap.running_count(), 3);
        assert_eq!(snap.total_count(), 4);
    }
}
