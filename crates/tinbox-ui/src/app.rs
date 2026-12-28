//! Main `eframe::App` shell: OrbStack left navigation sidebar, top bar, live refresh, and view router.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, Frame, Margin, RichText, Stroke, Ui};
use tinbox::container::ContainerMeta;

use crate::capture::CaptureController;
use crate::icons;
use crate::model::{
    BuildImageForm, ContainerTab, EngineSnapshot, ExecTabState, KernelForm, NavView,
    NewContainerForm, PaletteCommand, PaletteState, SelectedContainerDetails, SnapshotViewState,
    StackEditorState, ToastMessage,
};
use crate::ops::{
    action_build_image, action_fetch_kernel, action_pull_image, action_remove_container,
    action_remove_image, action_restore_snapshot, action_save_snapshot, action_set_kernel,
    action_stop_container, action_stop_stack, deploy_compose_via_cli, launch_detached_via_cli,
    load_container_details, load_engine_snapshot, load_stack_logs, locate_cli_binary,
    run_exec_command, AsyncWorker, WorkerEvent,
};
use crate::theme::{
    apply_orbstack_theme, icon_pill, install_fonts, status_dot, ACCENT_AMBER, ACCENT_AMBER_BG,
    ACCENT_BLUE, ACCENT_EMERALD, ACCENT_EMERALD_BG, ACCENT_RED, ACCENT_RED_BG, ACCENT_SKY,
    ACCENT_SKY_BG, BG_CARD, BG_CARD_SELECTED, BG_ELEVATED, BG_PANEL, BG_SIDEBAR, BG_WINDOW,
    BORDER_ACTIVE, BORDER_SUBTLE, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY,
};
use crate::views::{
    compose::render_stacks_view, containers::render_containers_view, images::render_images_view,
    kernels::render_kernels_view, modals::render_modals, snapshots::render_snapshots_view,
};
use crate::win_shell::open_container_terminal;

const SAMPLE_COMPOSE_YAML: &str = r#"services:
  web:
    image: alpine:latest
    x-backend: openvmm
    cpus: 1
    mem_limit: 256m
    ports:
      - "18086:8080"
    command: "/bin/sh -c 'mkdir -p /srv/www && echo OK > /srv/www/index.html && busybox httpd -f -p 8080 -h /srv/www'"
"#;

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
    pub snapshot_view: SnapshotViewState,
    pub pull_image_input: String,
    pub palette: PaletteState,
    pub toast: Option<ToastMessage>,
    pub korean_font_loaded: bool,
    worker: AsyncWorker,
    last_refresh: Instant,
    capture: Option<CaptureController>,
    smoke_idle_deadline: Option<Instant>,
}

impl WhpxGuiApp {
    /// Initializes theme, Korean fallback font, live `.cache/` store snapshot, and optional capture mode.
    #[must_use]
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        engine_root: PathBuf,
        capture_dir: Option<PathBuf>,
        smoke_idle_ms: Option<u64>,
    ) -> Self {
        apply_orbstack_theme(&cc.egui_ctx);
        let korean_font_loaded = install_fonts(&cc.egui_ctx);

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
            snapshot_view: SnapshotViewState::with_defaults(),
            pull_image_input: "alpine:latest".to_owned(),
            palette: PaletteState::default(),
            toast: None,
            korean_font_loaded,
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

    pub fn refresh_all(&mut self) {
        self.snapshot = load_engine_snapshot(&self.engine_root);
        if self
            .selected_container_id
            .as_deref()
            .is_none_or(|id| !self.snapshot.containers.iter().any(|c| c.id == id))
        {
            self.selected_container_id = self
                .snapshot
                .containers
                .iter()
                .find(|c| c.status == "running" && !c.port_forwards.is_empty())
                .or_else(|| {
                    self.snapshot
                        .containers
                        .iter()
                        .find(|c| c.status == "running")
                })
                .or_else(|| self.snapshot.containers.first())
                .map(|c| c.id.clone());
        }
        self.refresh_selected_details();

        if self.stack_editor.selected_project.is_none() {
            if let Some(first_stack) = self.snapshot.stacks.first().cloned() {
                self.select_stack(&first_stack.project);
            } else if self.stack_editor.yaml_text.is_empty() {
                self.init_new_stack_draft();
            }
        } else {
            self.refresh_stack_logs();
        }
        self.last_refresh = Instant::now();
    }

    pub fn select_container(&mut self, id: String) {
        self.selected_container_id = Some(id);
        self.refresh_selected_details();
    }

    #[must_use]
    pub fn selected_container(&self) -> Option<&ContainerMeta> {
        let id = self.selected_container_id.as_deref()?;
        self.snapshot.containers.iter().find(|c| c.id == id)
    }

    pub fn refresh_selected_details(&mut self) {
        if let Some(id) = self.selected_container_id.clone() {
            self.selected_details = load_container_details(&self.engine_root, &id);
        } else {
            self.selected_details = SelectedContainerDetails::default();
        }
    }

    pub fn select_stack(&mut self, project: &str) {
        let Some(stack) = self
            .snapshot
            .stacks
            .iter()
            .find(|s| s.project == project)
            .cloned()
        else {
            return;
        };
        self.stack_editor.selected_project = Some(stack.project.clone());
        self.stack_editor.draft_project = stack.project.clone();
        self.stack_editor.compose_path = stack.compose_file.clone();
        self.stack_editor.yaml_text = fs::read_to_string(&stack.compose_file)
            .unwrap_or_else(|_| SAMPLE_COMPOSE_YAML.to_owned());
        self.stack_editor.dirty = false;
        self.refresh_stack_logs();
    }

    pub fn init_new_stack_draft(&mut self) {
        self.stack_editor.selected_project = None;
        self.stack_editor.draft_project = "demo-stack".to_owned();
        self.stack_editor.compose_path = self
            .engine_root
            .join(".cache")
            .join("stacks")
            .join("demo-stack.compose.yaml")
            .to_string_lossy()
            .into_owned();
        self.stack_editor.yaml_text = SAMPLE_COMPOSE_YAML.to_owned();
        self.stack_editor.dirty = true;
        self.stack_editor.logs_text.clear();
    }

    pub fn refresh_stack_logs(&mut self) {
        if let Some(proj) = self.stack_editor.selected_project.clone() {
            self.stack_editor.logs_text = load_stack_logs(&self.engine_root, &proj);
        }
    }

    pub fn trigger_launch_container(&mut self, form: NewContainerForm) {
        let root = self.engine_root.clone();
        self.set_toast("Starting detached container...", false);
        self.worker
            .spawn_toast(move || launch_detached_via_cli(&root, &form));
    }

    pub fn trigger_stop_container(&mut self, id: &str) {
        let root = self.engine_root.clone();
        let target = id.to_owned();
        self.set_toast(format!("Stopping container {target}..."), false);
        self.worker
            .spawn_toast(move || action_stop_container(&root, &target));
    }

    pub fn trigger_remove_container(&mut self, id: &str) {
        let root = self.engine_root.clone();
        let target = id.to_owned();
        self.set_toast(format!("Removing container {target}..."), false);
        self.worker
            .spawn_toast(move || action_remove_container(&root, &target));
    }

    pub fn trigger_exec(&mut self, container_id: &str, command: String) {
        let root = self.engine_root.clone();
        let cid = container_id.to_owned();
        let tx = self.worker.sender();
        self.set_toast(format!("Running exec in {cid}..."), false);
        std::thread::spawn(move || {
            let ev = match run_exec_command(&root, &cid, &command) {
                Ok((output, exit_code, rtt_ms)) => WorkerEvent::ExecFinished {
                    container_id: cid,
                    output,
                    exit_code: Some(exit_code),
                    rtt_ms: Some(rtt_ms),
                    error: None,
                },
                Err(err) => WorkerEvent::ExecFinished {
                    container_id: cid,
                    output: String::new(),
                    exit_code: None,
                    rtt_ms: None,
                    error: Some(err),
                },
            };
            if let Err(send_err) = tx.send(ev) {
                eprintln!("GUI exec channel closed: {send_err}");
            }
        });
    }

    pub fn trigger_deploy_stack(&mut self, project: String, compose_file: PathBuf) {
        let root = self.engine_root.clone();
        self.set_toast(format!("Deploying stack '{project}'..."), false);
        self.worker
            .spawn_toast(move || deploy_compose_via_cli(&root, &project, &compose_file));
    }

    pub fn trigger_stop_stack(&mut self, project: String) {
        let root = self.engine_root.clone();
        self.set_toast(format!("Stopping stack '{project}'..."), false);
        self.worker
            .spawn_toast(move || action_stop_stack(&root, &project));
    }

    pub fn trigger_save_snapshot(&mut self, image_ref: String, cpus: u32, memory_mib: u64) {
        let root = self.engine_root.clone();
        self.set_toast(format!("Saving OpenVMM snapshot for {image_ref}..."), false);
        self.worker
            .spawn_toast(move || action_save_snapshot(&root, &image_ref, cpus, memory_mib));
    }

    pub fn trigger_restore_snapshot(&mut self, snapshot_dir: PathBuf) {
        let root = self.engine_root.clone();
        let tx = self.worker.sender();
        self.set_toast("Restoring OpenVMM snapshot (~33-46 ms)...", false);
        std::thread::spawn(move || {
            let report = Box::new(action_restore_snapshot(&root, &snapshot_dir));
            if let Err(send_err) = tx.send(WorkerEvent::SnapshotRestored { report }) {
                eprintln!("GUI restore channel closed: {send_err}");
            }
        });
    }

    pub fn trigger_pull_image(&mut self, reference: String) {
        let root = self.engine_root.clone();
        self.set_toast(format!("Pulling '{reference}' & building EROFS..."), false);
        self.worker
            .spawn_toast(move || action_pull_image(&root, &reference));
    }

    pub fn trigger_build_image(&mut self, form: BuildImageForm) {
        let root = self.engine_root.clone();
        self.set_toast(format!("Building '{}'...", form.tag), false);
        self.worker
            .spawn_toast(move || action_build_image(&root, &form));
    }

    pub fn trigger_remove_image(&mut self, reference: String) {
        let root = self.engine_root.clone();
        self.worker
            .spawn_toast(move || action_remove_image(&root, &reference));
    }

    pub fn trigger_set_kernel(&mut self, form: KernelForm) {
        let root = self.engine_root.clone();
        self.worker
            .spawn_toast(move || action_set_kernel(&root, &form));
    }

    pub fn trigger_fetch_kernel(&mut self, form: KernelForm) {
        let root = self.engine_root.clone();
        self.set_toast("Fetching & verifying signed kernel manifest...", false);
        self.worker
            .spawn_toast(move || action_fetch_kernel(&root, &form));
    }

    pub fn execute_palette_command(&mut self, cmd: PaletteCommand) {
        match cmd {
            PaletteCommand::SwitchView(view) => self.active_view = view,
            PaletteCommand::OpenNewContainer => self.new_container_form.open = true,
            PaletteCommand::OpenBuildImage => self.build_image_form.open = true,
            PaletteCommand::RefreshAll => {
                self.refresh_all();
                self.set_toast("Refreshed all .cache/ stores", false);
            }
            PaletteCommand::StopContainer(id) => self.trigger_stop_container(&id),
            PaletteCommand::RemoveContainer(id) => self.trigger_remove_container(&id),
            PaletteCommand::OpenTerminal(id) => {
                let cli = locate_cli_binary(&self.engine_root);
                if let Err(err) = open_container_terminal(&cli, &self.engine_root, &id) {
                    self.set_toast(err, true);
                }
            }
            PaletteCommand::SaveSnapshot(img) => self.trigger_save_snapshot(img, 1, 256),
            PaletteCommand::RestoreSnapshot(dir) => self.trigger_restore_snapshot(dir),
            PaletteCommand::PullAlpine => self.trigger_pull_image("alpine:latest".to_owned()),
        }
    }

    fn poll_worker_events(&mut self) {
        for ev in self.worker.drain_events() {
            match ev {
                WorkerEvent::Toast {
                    text,
                    is_error,
                    refresh,
                } => {
                    self.set_toast(text, is_error);
                    if refresh {
                        self.refresh_all();
                    }
                }
                WorkerEvent::ExecFinished {
                    container_id,
                    output,
                    exit_code,
                    rtt_ms,
                    error,
                } => {
                    self.exec_tab.last_container_id = container_id;
                    if let Some(err) = error {
                        self.exec_tab.last_output = format!("ERROR: {err}");
                        self.exec_tab.last_exit_code = None;
                        self.set_toast(err, true);
                    } else {
                        self.exec_tab.last_output = output;
                        self.exec_tab.last_exit_code = exit_code;
                        self.exec_tab.last_rtt_ms = rtt_ms;
                        self.set_toast(
                            format!(
                                "Exec exited {} ({:.1} ms)",
                                exit_code.unwrap_or(-1),
                                rtt_ms.unwrap_or(0.0)
                            ),
                            exit_code != Some(0),
                        );
                    }
                }
                WorkerEvent::SnapshotRestored { report } => match *report {
                    Ok(rep) => {
                        let msg = format!(
                            "Restored '{}' in {:.1} ms (tx {:.1} ms, immutable={})",
                            rep.snapshot_id,
                            rep.restore_vm_ms,
                            rep.first_post_restore_tx_ms,
                            rep.template_memory_sha256_unchanged
                        );
                        self.snapshot_view.last_restore = Some(rep);
                        self.set_toast(msg, false);
                        self.refresh_all();
                    }
                    Err(err) => self.set_toast(format!("Restore failed: {err}"), true),
                },
            }
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let open_palette = ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::K));
        if open_palette {
            self.palette.open = !self.palette.open;
            if self.palette.open {
                self.palette.query.clear();
                self.palette.selected_idx = 0;
                self.palette.just_opened = true;
            }
        }
        let do_refresh = ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::R));
        if do_refresh {
            self.refresh_all();
            self.set_toast("Refreshed engine state", false);
        }
    }

    fn stage_capture_shot(&mut self, ctx: &egui::Context) {
        if let Some(ctrl) = self.capture.as_mut() {
            ctrl.handle_events(ctx);
            if let Some(shot) = ctrl.current_shot() {
                self.active_view = shot.target_view();
                self.container_tab = shot.container_tab();
                self.palette.open = shot.open_palette();
                if self.palette.open {
                    self.palette.query.clear();
                    self.palette.selected_idx = 0;
                }
            }
        }
    }

    fn render_sidebar(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("orb_sidebar")
            .exact_width(226.0)
            .frame(
                Frame::new()
                    .fill(BG_SIDEBAR)
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .inner_margin(Margin::same(14)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    icon_pill(ui, icons::LIGHTNING, "WHPX", ACCENT_AMBER, ACCENT_AMBER_BG);
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("tinbox")
                                .size(15.5)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.label(
                            RichText::new("Native MicroVM GUI")
                                .size(10.5)
                                .color(TEXT_MUTED),
                        );
                    });
                });
                ui.add_space(12.0);
                ui.separator();
                ui.add_space(8.0);

                for view in NavView::ALL {
                    self.render_sidebar_button(ui, view);
                    ui.add_space(4.0);
                }

                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    self.render_engine_status_card(ui);
                });
            });
    }

    fn render_sidebar_button(&mut self, ui: &mut Ui, view: NavView) {
        let active = self.active_view == view;
        let count_text = match view {
            NavView::Containers => format!(
                "{}/{}",
                self.snapshot.running_count(),
                self.snapshot.containers.len()
            ),
            NavView::Stacks => self.snapshot.stacks.len().to_string(),
            NavView::Snapshots => self.snapshot.snapshots.len().to_string(),
            NavView::Images => self.snapshot.images.len().to_string(),
            NavView::Kernels => self
                .snapshot
                .kernel_report
                .as_ref()
                .map_or_else(|| "0".to_owned(), |r| r.backends.len().to_string()),
        };

        let frame = Frame::new()
            .fill(if active {
                BG_CARD_SELECTED
            } else {
                Color32::TRANSPARENT
            })
            .stroke(Stroke::new(
                1.0_f32,
                if active {
                    BORDER_ACTIVE
                } else {
                    Color32::TRANSPARENT
                },
            ))
            .corner_radius(CornerRadius::same(7))
            .inner_margin(Margin::symmetric(10, 7));

        let resp = frame.show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(view.icon()).size(16.0).color(if active {
                    ACCENT_BLUE
                } else {
                    TEXT_SECONDARY
                }));
                ui.add_space(2.0);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(view.title())
                            .size(13.0)
                            .strong()
                            .color(if active { TEXT_PRIMARY } else { TEXT_SECONDARY }),
                    );
                    ui.label(
                        RichText::new(view.subtitle_ko())
                            .size(10.5)
                            .color(TEXT_MUTED),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    Frame::new()
                        .fill(if active { BG_ELEVATED } else { BG_CARD })
                        .corner_radius(CornerRadius::same(5))
                        .inner_margin(Margin::symmetric(6, 2))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(count_text)
                                    .size(11.0)
                                    .monospace()
                                    .color(if active { ACCENT_BLUE } else { TEXT_MUTED }),
                            );
                        });
                });
            });
        });

        if resp.response.interact(egui::Sense::click()).clicked() {
            self.active_view = view;
        }
    }

    fn render_engine_status_card(&self, ui: &mut Ui) {
        Frame::new()
            .fill(BG_CARD)
            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        status_dot(ui, true, false);
                        ui.label(
                            RichText::new("Engine Ready")
                                .size(12.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                    });
                    ui.add_space(5.0);
                    ui.horizontal_wrapped(|ui| {
                        icon_pill(ui, icons::LIGHTNING, "WHPX", ACCENT_AMBER, ACCENT_AMBER_BG);
                        if self.snapshot.openvmm_available {
                            icon_pill(
                                ui,
                                icons::STACK,
                                "OpenVMM v0.6.0",
                                ACCENT_SKY,
                                ACCENT_SKY_BG,
                            );
                        } else {
                            icon_pill(ui, icons::STACK, "OpenVMM N/A", TEXT_MUTED, BG_PANEL);
                        }
                    });
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!(
                            "Run: {} · Stacks: {} · Snap: {}{}",
                            self.snapshot.running_count(),
                            self.snapshot.stacks.len(),
                            self.snapshot.snapshots.len(),
                            if self.korean_font_loaded {
                                " · KR"
                            } else {
                                ""
                            }
                        ))
                        .size(11.0)
                        .monospace()
                        .color(TEXT_SECONDARY),
                    );
                });
            });
    }

    fn render_top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("orb_topbar")
            .exact_height(46.0)
            .frame(
                Frame::new()
                    .fill(BG_PANEL)
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .inner_margin(Margin::symmetric(14, 8)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(self.active_view.icon())
                            .size(16.5)
                            .color(ACCENT_BLUE),
                    );
                    ui.label(
                        RichText::new(self.active_view.title())
                            .size(15.5)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    ui.label(
                        RichText::new(format!("· {}", self.active_view.subtitle_ko()))
                            .size(12.5)
                            .color(TEXT_MUTED),
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let cmd_btn = egui::Button::new(
                            RichText::new(format!("{}  Ctrl+K  Command Palette", icons::COMMAND))
                                .size(12.0)
                                .color(TEXT_PRIMARY),
                        )
                        .fill(BG_ELEVATED)
                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                        .corner_radius(CornerRadius::same(7));
                        if ui.add(cmd_btn).clicked() {
                            self.palette.open = true;
                            self.palette.query.clear();
                            self.palette.selected_idx = 0;
                            self.palette.just_opened = true;
                        }

                        if ui
                            .button(format!("{}  Refresh", icons::ARROWS_CLOCKWISE))
                            .clicked()
                        {
                            self.refresh_all();
                            self.set_toast("Refreshed .cache/ state", false);
                        }
                    });
                });
            });
    }

    fn render_toast_footer(&mut self, ctx: &egui::Context) {
        let Some(toast) = self.toast.clone() else {
            return;
        };
        let (bg, border, fg) = if toast.is_error {
            (ACCENT_RED_BG, ACCENT_RED, ACCENT_RED)
        } else {
            (ACCENT_EMERALD_BG, ACCENT_EMERALD, ACCENT_EMERALD)
        };
        egui::TopBottomPanel::bottom("orb_toast_bar")
            .frame(
                Frame::new()
                    .fill(bg)
                    .stroke(Stroke::new(1.0_f32, border.linear_multiply(0.5)))
                    .inner_margin(Margin::symmetric(14, 6)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&toast.text).size(12.0).color(fg));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Dismiss").clicked() {
                            self.toast = None;
                        }
                    });
                });
            });
    }
}

impl eframe::App for WhpxGuiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_worker_events();
        self.handle_shortcuts(ctx);

        if self.capture.is_some() {
            self.stage_capture_shot(ctx);
        } else if self.last_refresh.elapsed() >= Duration::from_secs(2) {
            self.refresh_all();
        }

        if let Some(deadline) = self.smoke_idle_deadline {
            if Instant::now() >= deadline {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        }

        self.render_sidebar(ctx);
        self.render_top_bar(ctx);
        self.render_toast_footer(ctx);

        egui::CentralPanel::default()
            .frame(Frame::new().fill(BG_WINDOW).inner_margin(Margin::same(14)))
            .show(ctx, |ui| match self.active_view {
                NavView::Containers => render_containers_view(self, ui),
                NavView::Stacks => render_stacks_view(self, ui),
                NavView::Snapshots => render_snapshots_view(self, ui),
                NavView::Images => render_images_view(self, ui),
                NavView::Kernels => render_kernels_view(self, ui),
            });

        render_modals(self, ctx);

        if let Some(ctrl) = self.capture.as_mut() {
            if let Some(err) = ctrl.error() {
                eprintln!("Screenshot capture error: {err}");
            }
            if !ctrl.is_finished() {
                ctrl.step_frame(ctx);
            }
        } else {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }
}
