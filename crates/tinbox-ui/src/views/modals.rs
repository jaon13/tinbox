//! Modal dialogs: `+ New Container`, `Build Dockerfile`, `Kernel Fetch/Set`, and `Ctrl+K` Command Palette.

use eframe::egui::{
    self, Align2, Color32, CornerRadius, Margin, RichText, ScrollArea, Stroke, Vec2,
};
use tinbox::vmm::VmmBackend;

use crate::app::WhpxGuiApp;
use crate::icons;
use crate::model::{build_palette_items, PaletteCommand};
use crate::theme::{
    icon_pill, ACCENT_BLUE, ACCENT_BLUE_BG, ACCENT_INDIGO, ACCENT_INDIGO_BG, BG_CARD,
    BG_CARD_SELECTED, BG_ELEVATED, BG_PANEL, BORDER_ACTIVE, BORDER_SUBTLE, TEXT_MUTED,
    TEXT_PRIMARY, TEXT_SECONDARY,
};

/// Renders all active modal windows (`+ New Container`, `Build`, `Kernel`, `Ctrl+K` Palette).
pub fn render_modals(app: &mut WhpxGuiApp, ctx: &egui::Context) {
    if app.new_container_form.open {
        render_new_container_modal(app, ctx);
    }
    if app.build_image_form.open {
        render_build_image_modal(app, ctx);
    }
    if app.kernel_form.open_fetch {
        render_kernel_fetch_modal(app, ctx);
    }
    if app.kernel_form.open_set {
        render_kernel_set_modal(app, ctx);
    }
    if app.palette.open {
        render_command_palette(app, ctx);
    }
}

fn render_new_container_modal(app: &mut WhpxGuiApp, ctx: &egui::Context) {
    let mut open = app.new_container_form.open;
    let mut submit = false;

    egui::Window::new(app.i18n.t("modals.new_container"))
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .fixed_size(Vec2::new(500.0, 445.0))
        .show(ctx, |ui| {
            egui::Grid::new("new_ctr_grid")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    ui.label(RichText::new("Name (--name)").color(TEXT_SECONDARY));
                    ui.add(
                        egui::TextEdit::singleline(&mut app.new_container_form.name)
                            .hint_text(app.i18n.t("modals.name_hint"))
                            .desired_width(310.0),
                    );
                    ui.end_row();

                    ui.label(RichText::new("Image").color(TEXT_SECONDARY));
                    ui.add(
                        egui::TextEdit::singleline(&mut app.new_container_form.image)
                            .desired_width(310.0),
                    );
                    ui.end_row();

                    ui.label(RichText::new("VMM Backend").color(TEXT_SECONDARY));
                    ui.horizontal(|ui| {
                        ui.selectable_value(
                            &mut app.new_container_form.backend,
                            VmmBackend::Whpx,
                            "WHPX (Ultra-fast)",
                        );
                        ui.selectable_value(
                            &mut app.new_container_form.backend,
                            VmmBackend::OpenVmm,
                            "OpenVMM v0.6.0 (SMP + Snapshots)",
                        );
                    });
                    ui.end_row();

                    ui.label(RichText::new("vCPUs").color(TEXT_SECONDARY));
                    ui.add(egui::Slider::new(&mut app.new_container_form.cpus, 1..=4));
                    ui.end_row();

                    ui.label(RichText::new("RAM (MiB)").color(TEXT_SECONDARY));
                    ui.add(
                        egui::Slider::new(&mut app.new_container_form.memory_mib, 128..=1024)
                            .step_by(64.0),
                    );
                    ui.end_row();

                    ui.label(RichText::new("Ports (-p)").color(TEXT_SECONDARY));
                    ui.add(
                        egui::TextEdit::singleline(&mut app.new_container_form.ports)
                            .hint_text("18085:8080, 18086:8081")
                            .desired_width(310.0),
                    );
                    ui.end_row();

                    ui.label(RichText::new("Volumes (-v)").color(TEXT_SECONDARY));
                    ui.add(
                        egui::TextEdit::singleline(&mut app.new_container_form.volumes)
                            .hint_text(r"D:\data:/mnt/data")
                            .desired_width(310.0),
                    );
                    ui.end_row();

                    ui.label(RichText::new("Env (-e)").color(TEXT_SECONDARY));
                    ui.add(
                        egui::TextEdit::singleline(&mut app.new_container_form.env)
                            .hint_text("KEY=VAL, MODE=dev")
                            .desired_width(310.0),
                    );
                    ui.end_row();

                    ui.label(RichText::new("Workdir (-w)").color(TEXT_SECONDARY));
                    ui.add(
                        egui::TextEdit::singleline(&mut app.new_container_form.workdir)
                            .hint_text("/app")
                            .desired_width(310.0),
                    );
                    ui.end_row();

                    ui.label(RichText::new("Command").color(TEXT_SECONDARY));
                    ui.add(
                        egui::TextEdit::singleline(&mut app.new_container_form.cmd)
                            .desired_width(310.0),
                    );
                    ui.end_row();

                    ui.label(RichText::new("Restart (--restart)").color(TEXT_SECONDARY));
                    ui.horizontal(|ui| {
                        for policy in ["no", "always", "unless-stopped", "on-failure"] {
                            let selected = app.new_container_form.restart_policy == policy;
                            if ui.selectable_label(selected, policy).clicked() {
                                app.new_container_form.restart_policy = policy.to_owned();
                            }
                        }
                    });
                    ui.end_row();
                });

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.checkbox(
                    &mut app.new_container_form.enable_net,
                    "Enable virtio-net (--net)",
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let launch_btn = egui::Button::new(
                        RichText::new("Launch Detached")
                            .strong()
                            .color(Color32::WHITE),
                    )
                    .fill(ACCENT_BLUE)
                    .corner_radius(CornerRadius::same(6));
                    if ui.add(launch_btn).clicked() {
                        submit = true;
                    }
                });
            });
        });

    app.new_container_form.open = open;
    if submit {
        app.new_container_form.open = false;
        let form = app.new_container_form.clone();
        app.trigger_launch_container(form);
    }
}

fn render_build_image_modal(app: &mut WhpxGuiApp, ctx: &egui::Context) {
    let mut open = app.build_image_form.open;
    let mut submit = false;

    egui::Window::new(app.i18n.t("modals.build_dockerfile"))
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .fixed_size(Vec2::new(460.0, 230.0))
        .show(ctx, |ui| {
            egui::Grid::new("build_img_grid")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    ui.label(RichText::new("Tag (-t)").color(TEXT_SECONDARY));
                    ui.add(
                        egui::TextEdit::singleline(&mut app.build_image_form.tag)
                            .desired_width(290.0),
                    );
                    ui.end_row();

                    ui.label(RichText::new("Context Dir").color(TEXT_SECONDARY));
                    ui.add(
                        egui::TextEdit::singleline(&mut app.build_image_form.context_dir)
                            .desired_width(290.0),
                    );
                    ui.end_row();

                    ui.label(RichText::new("Dockerfile (-f)").color(TEXT_SECONDARY));
                    ui.add(
                        egui::TextEdit::singleline(&mut app.build_image_form.dockerfile_path)
                            .hint_text(app.i18n.t("modals.dockerfile_hint"))
                            .desired_width(290.0),
                    );
                    ui.end_row();

                    ui.label(RichText::new("RUN Backend").color(TEXT_SECONDARY));
                    ui.horizontal(|ui| {
                        ui.selectable_value(
                            &mut app.build_image_form.backend,
                            VmmBackend::Whpx,
                            "WHPX",
                        );
                        ui.selectable_value(
                            &mut app.build_image_form.backend,
                            VmmBackend::OpenVmm,
                            "OpenVMM",
                        );
                    });
                    ui.end_row();
                });

            ui.add_space(12.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let btn =
                    egui::Button::new(RichText::new("Build EROFS").strong().color(Color32::WHITE))
                        .fill(ACCENT_BLUE);
                if ui.add(btn).clicked() {
                    submit = true;
                }
            });
        });

    app.build_image_form.open = open;
    if submit {
        app.build_image_form.open = false;
        let form = app.build_image_form.clone();
        app.trigger_build_image(form);
    }
}

fn render_kernel_fetch_modal(app: &mut WhpxGuiApp, ctx: &egui::Context) {
    let mut open = app.kernel_form.open_fetch;
    let mut submit = false;

    egui::Window::new("Fetch Signed Kernel (Ed25519 + SHA-256)")
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .fixed_size(Vec2::new(500.0, 210.0))
        .show(ctx, |ui| {
            egui::Grid::new("kernel_fetch_grid")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    ui.label(RichText::new("Profile").color(TEXT_SECONDARY));
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut app.kernel_form.profile, VmmBackend::Whpx, "WHPX");
                        ui.selectable_value(
                            &mut app.kernel_form.profile,
                            VmmBackend::OpenVmm,
                            "OpenVMM",
                        );
                    });
                    ui.end_row();

                    ui.label(RichText::new("Manifest URL").color(TEXT_SECONDARY));
                    ui.add(
                        egui::TextEdit::singleline(&mut app.kernel_form.manifest_url)
                            .hint_text("https://.../kernels-manifest.json")
                            .desired_width(330.0),
                    );
                    ui.end_row();

                    ui.label(RichText::new("Ed25519 PubKey").color(TEXT_SECONDARY));
                    ui.add(
                        egui::TextEdit::singleline(&mut app.kernel_form.pubkey_hex)
                            .desired_width(330.0),
                    );
                    ui.end_row();
                });

            ui.add_space(10.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let btn = egui::Button::new(
                    RichText::new("Verify & Download")
                        .strong()
                        .color(Color32::WHITE),
                )
                .fill(ACCENT_BLUE);
                if ui.add(btn).clicked() {
                    submit = true;
                }
            });
        });

    app.kernel_form.open_fetch = open;
    if submit {
        app.kernel_form.open_fetch = false;
        let form = app.kernel_form.clone();
        app.trigger_fetch_kernel(form);
    }
}

fn render_kernel_set_modal(app: &mut WhpxGuiApp, ctx: &egui::Context) {
    let mut open = app.kernel_form.open_set;
    let mut submit = false;

    egui::Window::new(app.i18n.t("modals.set_kernel"))
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .fixed_size(Vec2::new(500.0, 210.0))
        .show(ctx, |ui| {
            egui::Grid::new("kernel_set_grid")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    ui.label(RichText::new("Backend").color(TEXT_SECONDARY));
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut app.kernel_form.profile, VmmBackend::Whpx, "WHPX");
                        ui.selectable_value(
                            &mut app.kernel_form.profile,
                            VmmBackend::OpenVmm,
                            "OpenVMM",
                        );
                    });
                    ui.end_row();

                    ui.label(RichText::new("vmlinux Path").color(TEXT_SECONDARY));
                    ui.add(
                        egui::TextEdit::singleline(&mut app.kernel_form.local_path)
                            .hint_text(r"D:\path\to\vmlinux-openvmm.elf")
                            .desired_width(330.0),
                    );
                    ui.end_row();

                    ui.label(RichText::new("Expected SHA-256").color(TEXT_SECONDARY));
                    ui.add(
                        egui::TextEdit::singleline(&mut app.kernel_form.expected_sha256)
                            .hint_text(app.i18n.t("modals.sha256_hint"))
                            .desired_width(330.0),
                    );
                    ui.end_row();
                });

            ui.add_space(10.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let btn = egui::Button::new(
                    RichText::new("Validate ELF64 & Save")
                        .strong()
                        .color(Color32::WHITE),
                )
                .fill(ACCENT_BLUE);
                if ui.add(btn).clicked() {
                    submit = true;
                }
            });
        });

    app.kernel_form.open_set = open;
    if submit {
        app.kernel_form.open_set = false;
        let form = app.kernel_form.clone();
        app.trigger_set_kernel(form);
    }
}

fn render_command_palette(app: &mut WhpxGuiApp, ctx: &egui::Context) {
    // Dim backdrop over underlying view
    let screen = ctx.screen_rect();
    egui::Area::new(egui::Id::new("palette_backdrop"))
        .order(egui::Order::Middle)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            let (_rect, resp) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
            ui.painter()
                .rect_filled(screen, 0.0, Color32::from_rgba_unmultiplied(8, 10, 15, 115));
            if resp.clicked() {
                app.palette.open = false;
            }
        });

    let items = build_palette_items(&app.snapshot, &app.palette.query);
    if !items.is_empty() {
        app.palette.selected_idx = app.palette.selected_idx.min(items.len() - 1);
    } else {
        app.palette.selected_idx = 0;
    }

    let mut chosen: Option<PaletteCommand> = None;
    let key_down = ctx.input(|i| i.key_pressed(egui::Key::ArrowDown));
    let key_up = ctx.input(|i| i.key_pressed(egui::Key::ArrowUp));
    let key_enter = ctx.input(|i| i.key_pressed(egui::Key::Enter));
    let key_esc = ctx.input(|i| i.key_pressed(egui::Key::Escape));

    if key_esc {
        app.palette.open = false;
        return;
    }
    if key_down && !items.is_empty() {
        app.palette.selected_idx = (app.palette.selected_idx + 1) % items.len();
    }
    if key_up && !items.is_empty() {
        app.palette.selected_idx = (app.palette.selected_idx + items.len() - 1) % items.len();
    }
    if key_enter {
        if let Some(item) = items.get(app.palette.selected_idx) {
            chosen = Some(item.command.clone());
        }
    }

    egui::Window::new("Command Palette")
        .title_bar(false)
        .collapsible(false)
        .resizable(false)
        .order(egui::Order::Foreground)
        .anchor(Align2::CENTER_TOP, Vec2::new(0.0, 290.0))
        .fixed_size(Vec2::new(580.0, 412.0))
        .frame(
            egui::Frame::new()
                .fill(BG_PANEL)
                .stroke(Stroke::new(1.5_f32, BORDER_ACTIVE))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(Margin::same(14)),
        )
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                icon_pill(ui, icons::COMMAND, "Ctrl+K", ACCENT_BLUE, ACCENT_BLUE_BG);
                ui.label(
                    RichText::new(app.i18n.t("palette.title"))
                        .size(13.5)
                        .strong()
                        .color(TEXT_PRIMARY),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(app.i18n.t("palette.hints"))
                            .size(11.0)
                            .color(TEXT_MUTED),
                    );
                });
            });
            ui.add_space(8.0);

            let input_resp = ui.add(
                egui::TextEdit::singleline(&mut app.palette.query)
                    .hint_text(
                        app.i18n
                            .tf("palette.search_hint", &[("icon", icons::MAGNIFYING_GLASS)]),
                    )
                    .desired_width(f32::INFINITY),
            );
            if app.palette.just_opened {
                input_resp.request_focus();
                app.palette.just_opened = false;
            }
            ui.add_space(8.0);
            ui.separator();
            ui.add_space(6.0);

            ScrollArea::vertical()
                .id_salt("palette_items_scroll")
                .max_height(312.0)
                .show(ui, |ui| {
                    if items.is_empty() {
                        ui.label(RichText::new(app.i18n.t("palette.empty")).color(TEXT_MUTED));
                        return;
                    }
                    for (idx, item) in items.iter().enumerate() {
                        let is_sel = idx == app.palette.selected_idx;
                        let frame = egui::Frame::new()
                            .fill(if is_sel { BG_CARD_SELECTED } else { BG_CARD })
                            .stroke(Stroke::new(
                                1.0_f32,
                                if is_sel { BORDER_ACTIVE } else { BORDER_SUBTLE },
                            ))
                            .corner_radius(CornerRadius::same(7))
                            .inner_margin(Margin::symmetric(10, 7));
                        let resp = frame.show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let cat_icon = match item.category {
                                    "Navigate" => icons::CUBE,
                                    "Container" => icons::TERMINAL_WINDOW,
                                    "Snapshot" => icons::CAMERA,
                                    "Image" => icons::DISC,
                                    "System" => icons::ARROWS_CLOCKWISE,
                                    _ => icons::LIGHTNING,
                                };
                                icon_pill(
                                    ui,
                                    cat_icon,
                                    item.category,
                                    ACCENT_INDIGO,
                                    ACCENT_INDIGO_BG,
                                );
                                ui.vertical(|ui| {
                                    ui.label(
                                        RichText::new(&item.title)
                                            .size(13.0)
                                            .strong()
                                            .color(TEXT_PRIMARY),
                                    );
                                    ui.label(
                                        RichText::new(&item.subtitle)
                                            .size(11.0)
                                            .color(TEXT_SECONDARY),
                                    );
                                });
                                if !item.shortcut.is_empty() {
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            egui::Frame::new()
                                                .fill(BG_ELEVATED)
                                                .corner_radius(CornerRadius::same(5))
                                                .inner_margin(Margin::symmetric(6, 2))
                                                .show(ui, |ui| {
                                                    ui.label(
                                                        RichText::new(item.shortcut)
                                                            .size(11.0)
                                                            .monospace()
                                                            .color(TEXT_SECONDARY),
                                                    );
                                                });
                                        },
                                    );
                                }
                            });
                        });
                        if resp.response.interact(egui::Sense::click()).clicked() {
                            chosen = Some(item.command.clone());
                        }
                        ui.add_space(4.0);
                    }
                });
        });

    if let Some(cmd) = chosen {
        app.palette.open = false;
        app.execute_palette_command(cmd);
    }
}
