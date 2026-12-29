//! `Ctrl+K` fuzzy command palette models, scoring, and live command builder.

use std::path::PathBuf;

use super::nav::NavView;
use super::snapshot::EngineSnapshot;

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
