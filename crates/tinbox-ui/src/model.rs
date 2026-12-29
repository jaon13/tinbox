//! UI state models, navigation enums, modal drafts, and `Ctrl+K` fuzzy command palette.

use std::path::PathBuf;

use tinbox::compose::StackState;
use tinbox::container::{ContainerMeta, ContainerStatsSnapshot};
use tinbox::kernel::KernelStatusReport;
use tinbox::oci::store::LocalImageRecord;
use tinbox::vmm::openvmm_snapshot::{SnapshotMetadata, SnapshotRestoreReport};
use tinbox::vmm::VmmBackend;

/// Left navigation sidebar destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavView {
    Containers,
    Stacks,
    Network,
    Snapshots,
    Images,
    Kernels,
    Settings,
}

impl NavView {
    pub const ALL: [Self; 7] = [
        Self::Containers,
        Self::Stacks,
        Self::Network,
        Self::Snapshots,
        Self::Images,
        Self::Kernels,
        Self::Settings,
    ];

    #[must_use]
    pub const fn icon(self) -> &'static str {
        match self {
            Self::Containers => crate::icons::CUBE,
            Self::Stacks => crate::icons::STACK,
            Self::Network => crate::icons::GLOBE,
            Self::Snapshots => crate::icons::CAMERA,
            Self::Images => crate::icons::HARD_DRIVES,
            Self::Kernels => crate::icons::CPU,
            Self::Settings => crate::icons::SLIDERS,
        }
    }

    #[must_use]
    pub const fn title_key(self) -> &'static str {
        match self {
            Self::Containers => "nav.containers",
            Self::Stacks => "nav.stacks",
            Self::Network => "nav.network",
            Self::Snapshots => "nav.snapshots",
            Self::Images => "nav.images",
            Self::Kernels => "nav.kernels",
            Self::Settings => "nav.settings",
        }
    }

    #[must_use]
    pub const fn subtitle_key(self) -> &'static str {
        match self {
            Self::Containers => "nav.containers.sub",
            Self::Stacks => "nav.stacks.sub",
            Self::Network => "nav.network.sub",
            Self::Snapshots => "nav.snapshots.sub",
            Self::Images => "nav.images.sub",
            Self::Kernels => "nav.kernels.sub",
            Self::Settings => "nav.settings.sub",
        }
    }
}

/// Tabs in the Containers right detail pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerTab {
    Info,
    Stats,
    Logs,
    Exec,
    Snapshot,
}

impl ContainerTab {
    pub const ALL: [Self; 5] = [
        Self::Info,
        Self::Stats,
        Self::Logs,
        Self::Exec,
        Self::Snapshot,
    ];

    #[must_use]
    pub const fn icon(self) -> &'static str {
        match self {
            Self::Info => crate::icons::INFO,
            Self::Stats => crate::icons::CHART_BAR,
            Self::Logs => crate::icons::SCROLL,
            Self::Exec => crate::icons::TERMINAL_WINDOW,
            Self::Snapshot => crate::icons::CAMERA,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Info => "Info",
            Self::Stats => "Stats",
            Self::Logs => "Logs",
            Self::Exec => "Exec",
            Self::Snapshot => "Snapshot",
        }
    }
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
    pub stacks: Vec<StackState>,
    pub images: Vec<LocalImageRecord>,
    pub snapshots: Vec<SnapshotEntry>,
    pub kernel_report: Option<KernelStatusReport>,
    pub openvmm_available: bool,
}

impl EngineSnapshot {
    #[must_use]
    pub fn running_count(&self) -> usize {
        self.containers
            .iter()
            .filter(|c| c.status == "running")
            .count()
    }
}

/// Interactive exec runner state per UI session.
#[derive(Debug, Clone, Default)]
pub struct ExecTabState {
    pub command_input: String,
    pub last_output: String,
    pub last_exit_code: Option<i32>,
    pub last_rtt_ms: Option<f64>,
    pub last_container_id: String,
}

/// Form state for the `+ New Container` modal.
#[derive(Debug, Clone)]
pub struct NewContainerForm {
    pub open: bool,
    pub name: String,
    pub image: String,
    pub backend: VmmBackend,
    pub cpus: u32,
    pub memory_mib: u64,
    pub ports: String,
    pub volumes: String,
    pub env: String,
    pub workdir: String,
    pub cmd: String,
    pub restart_policy: String,
    pub enable_net: bool,
}

impl Default for NewContainerForm {
    fn default() -> Self {
        Self {
            open: false,
            name: String::new(),
            image: "alpine:latest".to_owned(),
            backend: VmmBackend::Whpx,
            cpus: 1,
            memory_mib: 256,
            ports: String::new(),
            volumes: String::new(),
            env: String::new(),
            workdir: String::new(),
            cmd: "/bin/sh -c \"while true; do sleep 5; done\"".to_owned(),
            restart_policy: "no".to_owned(),
            enable_net: false,
        }
    }
}

/// Form state for the `Build Dockerfile` modal.
#[derive(Debug, Clone)]
pub struct BuildImageForm {
    pub open: bool,
    pub tag: String,
    pub context_dir: String,
    pub dockerfile_path: String,
    pub backend: VmmBackend,
}

impl Default for BuildImageForm {
    fn default() -> Self {
        Self {
            open: false,
            tag: "custom-app:latest".to_owned(),
            context_dir: ".".to_owned(),
            dockerfile_path: String::new(),
            backend: VmmBackend::Whpx,
        }
    }
}

/// Form state for external kernel configuration modals.
#[derive(Debug, Clone)]
pub struct KernelForm {
    pub open_fetch: bool,
    pub open_set: bool,
    pub profile: VmmBackend,
    pub manifest_url: String,
    pub pubkey_hex: String,
    pub local_path: String,
    pub expected_sha256: String,
}

impl Default for KernelForm {
    fn default() -> Self {
        Self {
            open_fetch: false,
            open_set: false,
            profile: VmmBackend::OpenVmm,
            manifest_url: String::new(),
            pubkey_hex: tinbox::kernel::DEFAULT_KERNEL_RELEASE_PUBKEY_HEX.to_owned(),
            local_path: String::new(),
            expected_sha256: String::new(),
        }
    }
}

/// Dockge-style Compose stack editor state.
#[derive(Debug, Clone, Default)]
pub struct StackEditorState {
    pub selected_project: Option<String>,
    pub draft_project: String,
    pub compose_path: String,
    pub yaml_text: String,
    pub dirty: bool,
    pub logs_text: String,
}

/// Toast banner displayed at the bottom of the main workspace.
#[derive(Debug, Clone)]
pub struct ToastMessage {
    pub text: String,
    pub is_error: bool,
}

/// Command executed when an item is picked from the `Ctrl+K` Command Palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteCommand {
    SwitchView(NavView),
    OpenNewContainer,
    OpenBuildImage,
    RefreshAll,
    StopContainer(String),
    RemoveContainer(String),
    OpenTerminal(String),
    SaveSnapshot(String),
    RestoreSnapshot(PathBuf),
    PullAlpine,
}

/// Display entry inside the `Ctrl+K` Command Palette.
#[derive(Debug, Clone)]
pub struct PaletteItem {
    pub title: String,
    pub subtitle: String,
    pub category: &'static str,
    pub shortcut: &'static str,
    pub command: PaletteCommand,
}

/// State for the `Ctrl+K` Command Palette modal.
#[derive(Debug, Clone, Default)]
pub struct PaletteState {
    pub open: bool,
    pub query: String,
    pub selected_idx: usize,
    pub just_opened: bool,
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

/// Subsequence / substring fuzzy match score (`Some(score)` when matched, higher is better).
#[must_use]
pub fn fuzzy_score(query: &str, haystack: &str) -> Option<i32> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Some(0);
    }
    let h = haystack.to_ascii_lowercase();
    if let Some(pos) = h.find(&q) {
        return Some(1000 - (pos as i32));
    }
    let mut score = 0i32;
    let mut last_idx: Option<usize> = None;
    let h_chars: Vec<char> = h.chars().collect();
    let mut cursor = 0usize;
    for qc in q.chars() {
        let mut found = None;
        for (idx, &hc) in h_chars.iter().enumerate().skip(cursor) {
            if hc == qc {
                found = Some(idx);
                break;
            }
        }
        let idx = found?;
        if let Some(prev) = last_idx {
            if idx == prev + 1 {
                score += 18;
            } else {
                score += 6;
            }
        } else {
            score += 12;
        }
        last_idx = Some(idx);
        cursor = idx + 1;
    }
    Some(score)
}

/// Builds the live list of `Ctrl+K` palette commands filtered and ranked by `query`.
#[must_use]
pub fn build_palette_items(snapshot: &EngineSnapshot, query: &str) -> Vec<PaletteItem> {
    let mut all = vec![
        PaletteItem {
            title: "Containers".to_owned(),
            subtitle: "3-pane OrbStack container workspace".to_owned(),
            category: "Navigate",
            shortcut: "1",
            command: PaletteCommand::SwitchView(NavView::Containers),
        },
        PaletteItem {
            title: "Stacks (Compose)".to_owned(),
            subtitle: "Dockge-style compose.yaml editor & live services".to_owned(),
            category: "Navigate",
            shortcut: "2",
            command: PaletteCommand::SwitchView(NavView::Stacks),
        },
        PaletteItem {
            title: "Network".to_owned(),
            subtitle: "External Host ports & internal Compose Mesh connections".to_owned(),
            category: "Navigate",
            shortcut: "3",
            command: PaletteCommand::SwitchView(NavView::Network),
        },
        PaletteItem {
            title: "Snapshots".to_owned(),
            subtitle: "OpenVMM instant snapshot save & restore (~33-46 ms)".to_owned(),
            category: "Navigate",
            shortcut: "4",
            command: PaletteCommand::SwitchView(NavView::Snapshots),
        },
        PaletteItem {
            title: "Images".to_owned(),
            subtitle: "Pull OCI images, Build Dockerfile, inspect EROFS".to_owned(),
            category: "Navigate",
            shortcut: "5",
            command: PaletteCommand::SwitchView(NavView::Images),
        },
        PaletteItem {
            title: "Kernels".to_owned(),
            subtitle: "ELF64 + SHA-256 + Ed25519 verification & fetch".to_owned(),
            category: "Navigate",
            shortcut: "6",
            command: PaletteCommand::SwitchView(NavView::Kernels),
        },
        PaletteItem {
            title: "Settings".to_owned(),
            subtitle: "Language, tray, startup, auto-restart & Docker pipe API".to_owned(),
            category: "Navigate",
            shortcut: "7",
            command: PaletteCommand::SwitchView(NavView::Settings),
        },
        PaletteItem {
            title: "+ New Container".to_owned(),
            subtitle: "Launch detached WHPX or OpenVMM microVM container".to_owned(),
            category: "Action",
            shortcut: "N",
            command: PaletteCommand::OpenNewContainer,
        },
        PaletteItem {
            title: "Build Dockerfile Image".to_owned(),
            subtitle: "Build pure-Rust EROFS image from Dockerfile".to_owned(),
            category: "Action",
            shortcut: "B",
            command: PaletteCommand::OpenBuildImage,
        },
        PaletteItem {
            title: "Pull alpine:latest".to_owned(),
            subtitle: "Pull OCI image from registry into .cache/images/".to_owned(),
            category: "Image",
            shortcut: "",
            command: PaletteCommand::PullAlpine,
        },
        PaletteItem {
            title: "Refresh Engine State".to_owned(),
            subtitle: "Reload .cache/containers, stacks, images, snapshots, kernels".to_owned(),
            category: "System",
            shortcut: "Ctrl+R",
            command: PaletteCommand::RefreshAll,
        },
    ];

    for ctr in &snapshot.containers {
        if ctr.status == "running" {
            all.push(PaletteItem {
                title: format!("Open Terminal: {}", ctr.name),
                subtitle: format!("Launch Windows Terminal -> tinbox exec -it {}", ctr.id),
                category: "Container",
                shortcut: "",
                command: PaletteCommand::OpenTerminal(ctr.id.clone()),
            });
            all.push(PaletteItem {
                title: format!("Stop Container: {}", ctr.name),
                subtitle: format!("Gracefully stop {} ({})", ctr.id, ctr.backend),
                category: "Container",
                shortcut: "",
                command: PaletteCommand::StopContainer(ctr.id.clone()),
            });
        } else {
            all.push(PaletteItem {
                title: format!("Remove Container: {}", ctr.name),
                subtitle: format!("Delete stopped container {}", ctr.id),
                category: "Container",
                shortcut: "",
                command: PaletteCommand::RemoveContainer(ctr.id.clone()),
            });
        }
    }

    for snap in &snapshot.snapshots {
        all.push(PaletteItem {
            title: format!("Instant Restore Snapshot: {}", snap.name),
            subtitle: format!(
                "Restore immutable OpenVMM template ({:.1} MiB)",
                snap.total_bytes as f64 / (1024.0 * 1024.0)
            ),
            category: "Snapshot",
            shortcut: "",
            command: PaletteCommand::RestoreSnapshot(snap.dir.clone()),
        });
    }

    if let Some(first_img) = snapshot.images.first() {
        all.push(PaletteItem {
            title: format!("Save OpenVMM Snapshot ({})", first_img.reference),
            subtitle: "Boot OpenVMM template and save manifest/state/memory".to_owned(),
            category: "Snapshot",
            shortcut: "",
            command: PaletteCommand::SaveSnapshot(first_img.reference.clone()),
        });
    }

    let mut scored: Vec<(i32, PaletteItem)> = all
        .into_iter()
        .filter_map(|item| {
            let text = format!("{} {} {}", item.category, item.title, item.subtitle);
            fuzzy_score(query, &text).map(|s| (s, item))
        })
        .collect();
    scored.sort_by_key(|a| std::cmp::Reverse(a.0));
    scored.into_iter().map(|(_, item)| item).collect()
}

/// Formats bytes into human-readable KiB / MiB / GiB.
#[must_use]
pub fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.2} GiB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{} KiB", bytes / 1024)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
