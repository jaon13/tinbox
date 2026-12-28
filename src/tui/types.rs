//! Core TUI data types, snapshot directory scanner, and log sanitizer.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::kernel::BackendKernelStatus;
use crate::vmm::openvmm_snapshot::{SnapshotMetadata, SNAPSHOT_META_FILENAME};

/// Focusable panels in the left Lazydocker-style column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftPanel {
    Stacks,
    Containers,
    Images,
    KernelsAndSnapshots,
}

impl LeftPanel {
    /// All left panels in display order.
    pub const ALL: [Self; 4] = [
        Self::Stacks,
        Self::Containers,
        Self::Images,
        Self::KernelsAndSnapshots,
    ];

    /// Cycles focus to the next left panel.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Stacks => Self::Containers,
            Self::Containers => Self::Images,
            Self::Images => Self::KernelsAndSnapshots,
            Self::KernelsAndSnapshots => Self::Stacks,
        }
    }

    /// Cycles focus to the previous left panel.
    #[must_use]
    pub const fn prev(self) -> Self {
        match self {
            Self::Stacks => Self::KernelsAndSnapshots,
            Self::Containers => Self::Stacks,
            Self::Images => Self::Containers,
            Self::KernelsAndSnapshots => Self::Images,
        }
    }

    /// Maps shortcut digits `'1'..='4'` to their corresponding panel.
    #[must_use]
    pub const fn from_digit(ch: char) -> Option<Self> {
        match ch {
            '1' => Some(Self::Stacks),
            '2' => Some(Self::Containers),
            '3' => Some(Self::Images),
            '4' => Some(Self::KernelsAndSnapshots),
            _ => None,
        }
    }

    /// Human-readable panel name.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Stacks => "Stacks (Compose)",
            Self::Containers => "Containers",
            Self::Images => "Images (EROFS)",
            Self::KernelsAndSnapshots => "Kernels & Snapshots",
        }
    }
}

/// Tabbed detail views in the right column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RightTab {
    Logs,
    Stats,
    Inspect,
    Help,
}

impl RightTab {
    /// All right-column tabs in display order.
    pub const ALL: [Self; 4] = [Self::Logs, Self::Stats, Self::Inspect, Self::Help];

    /// Advances to the next tab (`]`).
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Logs => Self::Stats,
            Self::Stats => Self::Inspect,
            Self::Inspect => Self::Help,
            Self::Help => Self::Logs,
        }
    }

    /// Moves to the previous tab (`[`).
    #[must_use]
    pub const fn prev(self) -> Self {
        match self {
            Self::Logs => Self::Help,
            Self::Stats => Self::Logs,
            Self::Inspect => Self::Stats,
            Self::Help => Self::Inspect,
        }
    }

    /// Zero-based index for `ratatui::widgets::Tabs`.
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::Logs => 0,
            Self::Stats => 1,
            Self::Inspect => 2,
            Self::Help => 3,
        }
    }

    /// Tab label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Logs => "Logs",
            Self::Stats => "Stats",
            Self::Inspect => "Inspect",
            Self::Help => "Help",
        }
    }
}

/// Active keyboard input mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    Normal,
    Filter,
    ExecPopup,
}

/// Discovered OpenVMM snapshot template under `.cache/snapshots/<name>/`.
#[derive(Debug, Clone, Serialize)]
pub struct SnapshotItem {
    pub name: String,
    pub dir: PathBuf,
    pub meta: Option<SnapshotMetadata>,
    pub total_bytes: u64,
}

/// Unified list item for Panel 4 (`Kernels & Snapshots`).
#[derive(Debug, Clone)]
pub enum KernelOrSnapshot {
    Kernel(BackendKernelStatus),
    Snapshot(SnapshotItem),
}

/// Transient feedback toast displayed in the bottom status strip.
#[derive(Debug, Clone)]
pub struct TuiToast {
    pub message: String,
    pub is_error: bool,
}

/// State for the interactive `e` exec modal popup.
#[derive(Debug, Clone, Default)]
pub struct ExecPopupState {
    pub container_id: String,
    pub container_name: String,
    pub input: String,
    pub last_output: Option<String>,
    pub last_exit_code: Option<i32>,
    pub last_rtt_ms: Option<f64>,
}

/// Scans `<engine_root>/.cache/snapshots/*` for saved OpenVMM snapshot directories.
#[must_use]
pub fn scan_snapshots(snapshots_dir: &Path) -> Vec<SnapshotItem> {
    let Ok(entries) = fs::read_dir(snapshots_dir) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let Some(name) = dir.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
            continue;
        };
        let meta_path = dir.join(SNAPSHOT_META_FILENAME);
        let meta: Option<SnapshotMetadata> = fs::read_to_string(&meta_path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok());
        let has_bin = dir.join("manifest.bin").exists() || dir.join("state.bin").exists();
        if meta.is_none() && !has_bin {
            continue;
        }
        let total_bytes = dir_file_size_sum(&dir);
        items.push(SnapshotItem {
            name,
            dir,
            meta,
            total_bytes,
        });
    }
    items.sort_by(|a, b| a.name.cmp(&b.name));
    items
}

fn dir_file_size_sum(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .fold(0u64, u64::saturating_add)
}

/// Strips ANSI CSI escape sequences and carriage returns from guest console logs so they render
/// cleanly inside `ratatui` cells.
#[must_use]
pub fn sanitize_log_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            if chars.peek() == Some(&'[') {
                let _ = chars.next();
                for seq in chars.by_ref() {
                    if ('@'..='~').contains(&seq) {
                        break;
                    }
                }
            }
        } else if ch == '\r' {
            continue;
        } else if ch == '\t' {
            out.push_str("    ");
        } else if !ch.is_control() || ch == '\n' {
            out.push(ch);
        }
    }
    out
}
