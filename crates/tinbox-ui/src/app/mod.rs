//! Main `eframe::App` shell: OrbStack left navigation sidebar, top bar, live refresh, and view router.

mod actions;
mod chrome;
mod events;
mod state;

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Frame, Margin};
use tinbox::settings::{load_settings, TinboxSettings};

use crate::background::BackgroundHost;
use crate::capture::CaptureController;
use crate::i18n::I18n;
use crate::model::{
    BuildImageForm, ContainerTab, EngineSnapshot, ExecTabState, KernelForm, NavView,
    NewContainerForm, PaletteState, RegistryLoginDraft, RegistrySearchState,
    SelectedContainerDetails, SettingsTab, SharedVmStatusView, SnapshotViewState, StackEditorState,
    ToastMessage,
};
use crate::ops::{load_registry_accounts, AsyncWorker};
use crate::theme::{apply_orbstack_theme, install_fonts, resolve_theme, ResolvedTheme};
use crate::tray::TrayController;
use crate::views::{
    compose::render_stacks_view, containers::render_containers_view, images::render_images_view,
    kernels::render_kernels_view, modals::render_modals, network::render_network_view,
    network_model::NetworkViewState, settings::render_settings_view,
    settings_remote::RemoteHostDraft, snapshots::render_snapshots_view,
    volumes::render_volumes_view,
};

/// Root native desktop application state for `tinbox-ui`.
pub struct WhpxGuiApp {
    pub engine_root: PathBuf,
    pub active_view: NavView,
    pub container_tab: ContainerTab,
    pub container_filter: String,
    pub selected_container_id: Option<String>,
    pub selected_details: SelectedContainerDetails,
    pub snapshot: EngineSnapshot,
    pub exec_tab: ExecTabState,
    pub new_container_form: NewContainerForm,
    pub build_image_form: BuildImageForm,
    pub kernel_form: KernelForm,
    pub stack_editor: StackEditorState,
    pub network_view: NetworkViewState,
    pub remote_host_draft: RemoteHostDraft,
    pub snapshot_view: SnapshotViewState,
    pub pull_image_input: String,
    pub registry_search: RegistrySearchState,
    pub registry_login: RegistryLoginDraft,
    pub palette: PaletteState,
    pub toast: Option<ToastMessage>,
    pub korean_font_loaded: bool,
    pub i18n: I18n,
    pub settings: TinboxSettings,
    pub settings_tab: SettingsTab,
    pub settings_search: String,
    pub active_theme_mode: ResolvedTheme,
    pub shared_vm_status: SharedVmStatusView,
    pub shared_vm_busy: bool,
    shared_vm_poll_inflight: Arc<AtomicBool>,
    last_vm_poll: Instant,
    pub background: BackgroundHost,
    pub tray: Option<TrayController>,
    window_visible: bool,
    allow_quit: bool,
    worker: AsyncWorker,
    last_refresh: Instant,
    capture: Option<CaptureController>,
    smoke_idle_deadline: Option<Instant>,
}

impl WhpxGuiApp {
    /// Initializes theme, Korean fallback font, live `.cache/` store snapshot, tray, and background host.
    #[must_use]
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        engine_root: PathBuf,
        capture_dir: Option<PathBuf>,
        smoke_idle_ms: Option<u64>,
        start_minimized: bool,
        lang_override: Option<String>,
        theme_override: Option<String>,
    ) -> Self {
        let settings = load_settings(&engine_root);
        let initial_theme = theme_override.as_deref().unwrap_or(&settings.theme);
        let active_theme_mode = apply_orbstack_theme(&cc.egui_ctx, initial_theme);
        let initial_lang = lang_override.as_deref().unwrap_or(&settings.language);
        let i18n = I18n::new(initial_lang);
        let korean_font_loaded = install_fonts(&cc.egui_ctx, i18n.active_code());
        let mut background = BackgroundHost::new(engine_root.clone());
        background.apply_settings(&settings);
        let tray = if capture_dir.is_none() {
            match TrayController::start(cc.egui_ctx.clone()) {
                Ok(ctrl) => Some(ctrl),
                Err(err) => {
                    eprintln!("System tray unavailable: {err}");
                    None
                }
            }
        } else {
            None
        };

        let mut app = Self {
            engine_root,
            active_view: NavView::Containers,
            container_tab: ContainerTab::Info,
            container_filter: String::new(),
            selected_container_id: None,
            selected_details: SelectedContainerDetails::default(),
            snapshot: EngineSnapshot::default(),
            exec_tab: ExecTabState::default(),
            new_container_form: NewContainerForm::default(),
            build_image_form: BuildImageForm::default(),
            kernel_form: KernelForm::default(),
            stack_editor: StackEditorState::default(),
            network_view: NetworkViewState::default(),
            remote_host_draft: RemoteHostDraft::default(),
            snapshot_view: SnapshotViewState::with_defaults(),
            pull_image_input: "alpine:latest".to_owned(),
            registry_search: RegistrySearchState::default(),
            registry_login: RegistryLoginDraft {
                accounts: load_registry_accounts(),
                ..RegistryLoginDraft::default()
            },
            palette: PaletteState::default(),
            toast: None,
            korean_font_loaded,
            i18n,
            settings,
            settings_tab: SettingsTab::default(),
            settings_search: String::new(),
            active_theme_mode,
            shared_vm_status: SharedVmStatusView::default(),
            shared_vm_busy: false,
            shared_vm_poll_inflight: Arc::new(AtomicBool::new(false)),
            last_vm_poll: Instant::now(),
            background,
            tray,
            window_visible: !start_minimized,
            allow_quit: false,
            worker: AsyncWorker::default(),
            last_refresh: Instant::now(),
            capture: capture_dir.map(CaptureController::new),
            smoke_idle_deadline: smoke_idle_ms.map(|ms| Instant::now() + Duration::from_millis(ms)),
        };
        app.refresh_all();
        app
    }

    pub fn set_toast(&mut self, text: impl Into<String>, is_error: bool) {
        self.toast = Some(ToastMessage {
            text: text.into(),
            is_error,
        });
    }
}

impl eframe::App for WhpxGuiApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        egui::Rgba::from(crate::theme::palette().bg_window).to_array()
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_tray_events(ctx);
        if self
            .tray
            .as_ref()
            .is_some_and(TrayController::is_quit_requested)
        {
            self.allow_quit = true;
        }
        if self.settings.theme.eq_ignore_ascii_case("system") {
            let desired = resolve_theme("system", ctx.system_theme());
            if desired != self.active_theme_mode {
                self.active_theme_mode = apply_orbstack_theme(ctx, "system");
            }
        }
        self.poll_worker_events();
        self.handle_shortcuts(ctx);

        if ctx.input(|i| i.viewport().close_requested()) {
            if self.settings.minimize_to_tray
                && !self.allow_quit
                && self.capture.is_none()
                && self.smoke_idle_deadline.is_none()
            {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                self.window_visible = false;
            } else {
                self.background.shutdown();
            }
        }

        if self.capture.is_some() {
            self.stage_capture_shot(ctx);
        } else if self.window_visible && self.last_refresh.elapsed() >= Duration::from_secs(2) {
            self.refresh_all();
        } else if self.window_visible && self.last_vm_poll.elapsed() >= Duration::from_secs(3) {
            self.trigger_poll_shared_vm();
        }

        if let Some(deadline) = self.smoke_idle_deadline {
            if Instant::now() >= deadline {
                self.background.shutdown();
                self.allow_quit = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        }

        self.render_sidebar(ctx);
        self.render_top_bar(ctx);
        self.render_toast_footer(ctx);

        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(crate::theme::palette().bg_window)
                    .inner_margin(Margin::same(14)),
            )
            .show(ctx, |ui| match self.active_view {
                NavView::Containers => render_containers_view(self, ui),
                NavView::Stacks => render_stacks_view(self, ui),
                NavView::Network => render_network_view(self, ui),
                NavView::Snapshots => render_snapshots_view(self, ui),
                NavView::Images => render_images_view(self, ui),
                NavView::Volumes => render_volumes_view(self, ui),
                NavView::Kernels => render_kernels_view(self, ui),
                NavView::Settings => render_settings_view(self, ui),
            });

        render_modals(self, ctx);

        if let Some(ctrl) = self.capture.as_mut() {
            if let Some(err) = ctrl.error() {
                eprintln!("Screenshot capture error: {err}");
            }
            if !ctrl.is_finished() {
                ctrl.step_frame(ctx);
            }
        } else if self.window_visible {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }
}
