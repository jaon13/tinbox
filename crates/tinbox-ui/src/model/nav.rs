//! Navigation enums, tab selectors, toast banner, and byte formatting helper.

/// Left navigation sidebar destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavView {
    Containers,
    Stacks,
    Network,
    Snapshots,
    Images,
    Volumes,
    Kernels,
    Settings,
}

impl NavView {
    pub const ALL: [Self; 8] = [
        Self::Containers,
        Self::Stacks,
        Self::Network,
        Self::Snapshots,
        Self::Images,
        Self::Volumes,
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
            Self::Volumes => crate::icons::DISC,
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
            Self::Volumes => "nav.volumes",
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
            Self::Volumes => "nav.volumes.sub",
            Self::Kernels => "nav.kernels.sub",
            Self::Settings => "nav.settings.sub",
        }
    }
}

/// Simplified 4-tab layout inside the `Settings` view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    General,
    Engine,
    Registry,
    Advanced,
}

impl SettingsTab {
    pub const ALL: [Self; 4] = [Self::General, Self::Engine, Self::Registry, Self::Advanced];

    #[must_use]
    pub const fn label_key(self) -> &'static str {
        match self {
            Self::General => "settings.tab.general",
            Self::Engine => "settings.tab.engine",
            Self::Registry => "settings.tab.registry",
            Self::Advanced => "settings.tab.advanced",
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

/// Toast banner displayed at the bottom of the main workspace.
#[derive(Debug, Clone)]
pub struct ToastMessage {
    pub text: String,
    pub is_error: bool,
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
