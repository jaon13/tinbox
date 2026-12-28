//! TUI application state, live `.cache/` store refresh, filtering, and keyboard navigation.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::types::{
    scan_snapshots, ExecPopupState, InputMode, KernelOrSnapshot, LeftPanel, RightTab, TuiToast,
};
use crate::compose::{StackState, StackStore};
use crate::container::{ContainerMeta, ContainerStatsSnapshot, ContainerStore};
use crate::kernel::kernel_status;
use crate::oci::store::{ImageStore, LocalImageRecord};

/// Complete state of the Lazydocker-style `tinbox` TUI.
pub struct TuiApp {
    pub engine_root: PathBuf,
    pub focused_panel: LeftPanel,
    pub active_tab: RightTab,
    pub input_mode: InputMode,
    pub show_help_overlay: bool,
    pub should_quit: bool,
    pub filter_query: String,
    pub stacks: Vec<StackState>,
    pub containers: Vec<ContainerMeta>,
    pub images: Vec<LocalImageRecord>,
    pub kernels_and_snapshots: Vec<KernelOrSnapshot>,
    pub stack_idx: usize,
    pub container_idx: usize,
    pub image_idx: usize,
    pub ks_idx: usize,
    pub right_scroll: u16,
    pub log_header: String,
    pub log_tail_lines: Vec<String>,
    pub selected_stats: Vec<ContainerStatsSnapshot>,
    pub inspect_text: String,
    pub toast: Option<TuiToast>,
    pub exec_popup: ExecPopupState,
    last_refresh: Instant,
}

impl TuiApp {
    /// Creates a new TUI state backed by `engine_root` and loads live `.cache/` data.
    #[must_use]
    pub fn new(engine_root: PathBuf) -> Self {
        let mut app = Self {
            engine_root,
            focused_panel: LeftPanel::Containers,
            active_tab: RightTab::Logs,
            input_mode: InputMode::Normal,
            show_help_overlay: false,
            should_quit: false,
            filter_query: String::new(),
            stacks: Vec::new(),
            containers: Vec::new(),
            images: Vec::new(),
            kernels_and_snapshots: Vec::new(),
            stack_idx: 0,
            container_idx: 0,
            image_idx: 0,
            ks_idx: 0,
            right_scroll: 0,
            log_header: String::new(),
            log_tail_lines: Vec::new(),
            selected_stats: Vec::new(),
            inspect_text: String::new(),
            toast: None,
            exec_popup: ExecPopupState::default(),
            last_refresh: Instant::now(),
        };
        app.refresh();
        app
    }

    /// Sets a status toast message in the footer bar.
    pub fn set_toast(&mut self, message: impl Into<String>, is_error: bool) {
        self.toast = Some(TuiToast {
            message: message.into(),
            is_error,
        });
    }

    /// Refreshes all 4 left panels and right detail panes from live `.cache/` stores.
    pub fn refresh(&mut self) {
        let stack_store = StackStore::from_engine_root(&self.engine_root);
        let ctr_store = ContainerStore::from_engine_root(&self.engine_root);
        let img_store = ImageStore::new(self.engine_root.join(".cache"));

        self.stacks = stack_store.list().unwrap_or_default();
        self.containers = ctr_store.list_reconciled().unwrap_or_default();
        self.images = img_store.list_images().unwrap_or_default();

        let mut ks = Vec::new();
        if let Ok(krep) = kernel_status(&self.engine_root) {
            for b in krep.backends {
                ks.push(KernelOrSnapshot::Kernel(b));
            }
        }
        for snap in scan_snapshots(&self.engine_root.join(".cache").join("snapshots")) {
            ks.push(KernelOrSnapshot::Snapshot(snap));
        }
        self.kernels_and_snapshots = ks;

        self.clamp_selections();
        self.refresh_detail_panes();
        self.last_refresh = Instant::now();
    }

    /// Triggers an automatic refresh if `interval` has elapsed since the previous refresh.
    pub fn tick_refresh(&mut self, interval: Duration) {
        if self.input_mode == InputMode::Normal && self.last_refresh.elapsed() >= interval {
            self.refresh();
        }
    }

    /// Number of running containers across the engine.
    #[must_use]
    pub fn running_containers_count(&self) -> usize {
        self.containers
            .iter()
            .filter(|c| c.status == "running")
            .count()
    }

    /// Number of discovered snapshots in Panel 4.
    #[must_use]
    pub fn snapshots_count(&self) -> usize {
        self.kernels_and_snapshots
            .iter()
            .filter(|item| matches!(item, KernelOrSnapshot::Snapshot(_)))
            .count()
    }

    /// Counts `(running_services, total_services)` for a Compose stack.
    #[must_use]
    pub fn stack_service_counts(&self, stack: &StackState) -> (usize, usize) {
        let running = stack
            .services
            .iter()
            .filter(|svc| {
                self.containers
                    .iter()
                    .any(|c| c.id == svc.container_id && c.status == "running")
            })
            .count();
        (running, stack.services.len())
    }

    /// Stacks matching the current filter query.
    #[must_use]
    pub fn filtered_stacks(&self) -> Vec<&StackState> {
        let q = self.filter_query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return self.stacks.iter().collect();
        }
        self.stacks
            .iter()
            .filter(|s| {
                s.project.to_ascii_lowercase().contains(&q)
                    || s.compose_file.to_ascii_lowercase().contains(&q)
                    || s.services
                        .iter()
                        .any(|svc| svc.service.to_ascii_lowercase().contains(&q))
            })
            .collect()
    }

    /// Containers matching the current filter query.
    #[must_use]
    pub fn filtered_containers(&self) -> Vec<&ContainerMeta> {
        let q = self.filter_query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return self.containers.iter().collect();
        }
        self.containers
            .iter()
            .filter(|c| {
                c.name.to_ascii_lowercase().contains(&q)
                    || c.id.to_ascii_lowercase().contains(&q)
                    || c.image.to_ascii_lowercase().contains(&q)
                    || c.backend.to_ascii_lowercase().contains(&q)
                    || c.status.to_ascii_lowercase().contains(&q)
            })
            .collect()
    }

    /// Images matching the current filter query.
    #[must_use]
    pub fn filtered_images(&self) -> Vec<&LocalImageRecord> {
        let q = self.filter_query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return self.images.iter().collect();
        }
        self.images
            .iter()
            .filter(|img| {
                img.reference.to_ascii_lowercase().contains(&q)
                    || img.resolved_registry.to_ascii_lowercase().contains(&q)
            })
            .collect()
    }

    /// Kernels and snapshots matching the current filter query.
    #[must_use]
    pub fn filtered_ks(&self) -> Vec<&KernelOrSnapshot> {
        let q = self.filter_query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return self.kernels_and_snapshots.iter().collect();
        }
        self.kernels_and_snapshots
            .iter()
            .filter(|item| match item {
                KernelOrSnapshot::Kernel(k) => {
                    k.backend.as_str().contains(&q)
                        || k.configured_path.to_ascii_lowercase().contains(&q)
                        || "kernel".contains(&q)
                }
                KernelOrSnapshot::Snapshot(s) => {
                    s.name.to_ascii_lowercase().contains(&q)
                        || s.meta
                            .as_ref()
                            .is_some_and(|m| m.image_ref.to_ascii_lowercase().contains(&q))
                        || "snapshot".contains(&q)
                }
            })
            .collect()
    }

    fn clamp_selections(&mut self) {
        self.stack_idx = clamp_index(self.stack_idx, self.filtered_stacks().len());
        self.container_idx = clamp_index(self.container_idx, self.filtered_containers().len());
        self.image_idx = clamp_index(self.image_idx, self.filtered_images().len());
        self.ks_idx = clamp_index(self.ks_idx, self.filtered_ks().len());
    }

    pub(super) fn selected_container_for_context(&self) -> Option<ContainerMeta> {
        match self.focused_panel {
            LeftPanel::Containers => self
                .filtered_containers()
                .get(self.container_idx)
                .map(|c| (*c).clone()),
            LeftPanel::Stacks => {
                let stack = self.filtered_stacks().get(self.stack_idx).copied()?;
                stack
                    .services
                    .iter()
                    .find_map(|svc| {
                        self.containers
                            .iter()
                            .find(|c| c.id == svc.container_id && c.status == "running")
                    })
                    .or_else(|| {
                        stack.services.iter().find_map(|svc| {
                            self.containers.iter().find(|c| c.id == svc.container_id)
                        })
                    })
                    .cloned()
            }
            LeftPanel::Images | LeftPanel::KernelsAndSnapshots => self
                .filtered_containers()
                .get(self.container_idx)
                .map(|c| (*c).clone()),
        }
    }

    /// Processes a single crossterm keyboard event.
    pub fn handle_key(&mut self, key: KeyEvent) {
        if key.kind != KeyEventKind::Press {
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }
        match self.input_mode {
            InputMode::Filter => self.handle_filter_key(key.code),
            InputMode::ExecPopup => self.handle_exec_popup_key(key.code),
            InputMode::Normal => self.handle_normal_key(key.code),
        }
    }

    fn handle_filter_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Esc => {
                self.filter_query.clear();
                self.input_mode = InputMode::Normal;
                self.clamp_selections();
                self.refresh_detail_panes();
                self.set_toast("Filter cleared", false);
            }
            KeyCode::Enter => {
                self.input_mode = InputMode::Normal;
                let msg = if self.filter_query.is_empty() {
                    "Filter cleared".to_owned()
                } else {
                    format!("Filter active: '{}'", self.filter_query)
                };
                self.set_toast(msg, false);
            }
            KeyCode::Backspace => {
                self.filter_query.pop();
                self.clamp_selections();
                self.refresh_detail_panes();
            }
            KeyCode::Char(c) => {
                self.filter_query.push(c);
                self.clamp_selections();
                self.refresh_detail_panes();
            }
            _ => {}
        }
    }

    fn handle_exec_popup_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Esc => self.input_mode = InputMode::Normal,
            KeyCode::Backspace => {
                self.exec_popup.input.pop();
            }
            KeyCode::Enter => self.execute_exec_popup(),
            KeyCode::Char(c) => self.exec_popup.input.push(c),
            _ => {}
        }
    }

    fn handle_normal_key(&mut self, code: KeyCode) {
        if self.show_help_overlay {
            if matches!(code, KeyCode::Char('?') | KeyCode::Esc | KeyCode::Char('q')) {
                self.show_help_overlay = false;
            }
            return;
        }
        match code {
            KeyCode::Char('q') | KeyCode::Esc => self.should_quit = true,
            KeyCode::Char('?') => self.show_help_overlay = true,
            KeyCode::Char('/') => self.input_mode = InputMode::Filter,
            KeyCode::Char(d @ ('1' | '2' | '3' | '4')) => {
                if let Some(panel) = LeftPanel::from_digit(d) {
                    self.focused_panel = panel;
                    self.right_scroll = 0;
                    self.refresh_detail_panes();
                }
            }
            KeyCode::Tab => {
                self.focused_panel = self.focused_panel.next();
                self.right_scroll = 0;
                self.refresh_detail_panes();
            }
            KeyCode::BackTab => {
                self.focused_panel = self.focused_panel.prev();
                self.right_scroll = 0;
                self.refresh_detail_panes();
            }
            KeyCode::Char('j') | KeyCode::Down => self.move_selection(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_selection(-1),
            KeyCode::Char('[') => {
                self.active_tab = self.active_tab.prev();
                self.right_scroll = 0;
            }
            KeyCode::Char(']') => {
                self.active_tab = self.active_tab.next();
                self.right_scroll = 0;
            }
            KeyCode::PageDown | KeyCode::Char('J') => {
                self.right_scroll = self.right_scroll.saturating_add(5);
            }
            KeyCode::PageUp | KeyCode::Char('K') => {
                self.right_scroll = self.right_scroll.saturating_sub(5);
            }
            KeyCode::Char('R') => {
                self.refresh();
                self.set_toast("Refreshed engine state from .cache/", false);
            }
            KeyCode::Char('s') => self.action_start_stop(),
            KeyCode::Char('c') => self.action_save_snapshot(),
            KeyCode::Char('r') => self.action_restore_snapshot(),
            KeyCode::Char('e') => self.action_open_exec_popup(),
            KeyCode::Char('d') => self.action_remove_selected(),
            _ => {}
        }
    }

    fn move_selection(&mut self, delta: isize) {
        let len = match self.focused_panel {
            LeftPanel::Stacks => self.filtered_stacks().len(),
            LeftPanel::Containers => self.filtered_containers().len(),
            LeftPanel::Images => self.filtered_images().len(),
            LeftPanel::KernelsAndSnapshots => self.filtered_ks().len(),
        };
        if len == 0 {
            return;
        }
        let slot = match self.focused_panel {
            LeftPanel::Stacks => &mut self.stack_idx,
            LeftPanel::Containers => &mut self.container_idx,
            LeftPanel::Images => &mut self.image_idx,
            LeftPanel::KernelsAndSnapshots => &mut self.ks_idx,
        };
        let next = if delta > 0 {
            (*slot + 1).min(len - 1)
        } else {
            slot.saturating_sub(1)
        };
        if next != *slot {
            *slot = next;
            self.right_scroll = 0;
            self.refresh_detail_panes();
        }
    }
}

fn clamp_index(idx: usize, len: usize) -> usize {
    if len == 0 {
        0
    } else {
        idx.min(len - 1)
    }
}
