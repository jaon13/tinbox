//! Form modal dialogs: `+ New Container`, `Build Dockerfile`, and `Kernel Fetch/Set`.

use eframe::egui::{self, Align2, Color32, CornerRadius, RichText, Vec2};
use tinbox::vmm::VmmBackend;

use crate::app::WhpxGuiApp;

pub(super) fn render_new_container_modal(app: &mut WhpxGuiApp, ctx: &egui::Context) {
    let mut open = app.new_container_form.open;
    let mut submit = false;
    let modal_height = if app.new_container_form.isolate {
        485.0
    } else {
        380.0
    };

    egui::Window::new(app.i18n.t("modals.new_container"))
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .fixed_size(Vec2::new(520.0, modal_height))
        .show(ctx, |ui| {
            egui::Grid::new("new_ctr_grid")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    ui.label(
                        RichText::new("Name (--name)")
                            .color(crate::theme::palette().text_secondary),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut app.new_container_form.name)
                            .hint_text(app.i18n.t("modals.name_hint"))
                            .desired_width(320.0),
                    );
                    ui.end_row();

                    ui.label(RichText::new("Image").color(crate::theme::palette().text_secondary));
                    ui.add(
                        egui::TextEdit::singleline(&mut app.new_container_form.image)
                            .desired_width(320.0),
                    );
                    ui.end_row();

                    ui.label(
                        RichText::new(app.i18n.t("modals.runtime_mode"))
                            .color(crate::theme::palette().text_secondary),
                    );
                    ui.horizontal(|ui| {
                        ui.selectable_value(
                            &mut app.new_container_form.isolate,
                            false,
                            app.i18n.t("modals.mode_shared"),
                        );
                        ui.selectable_value(
                            &mut app.new_container_form.isolate,
                            true,
                            app.i18n.t("modals.mode_isolated"),
                        );
                    });
                    ui.end_row();

                    if app.new_container_form.isolate {
                        ui.label(
                            RichText::new("VMM Backend")
                                .color(crate::theme::palette().text_secondary),
                        );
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

                        ui.label(
                            RichText::new("vCPUs").color(crate::theme::palette().text_secondary),
                        );
                        ui.add(egui::Slider::new(&mut app.new_container_form.cpus, 1..=4));
                        ui.end_row();

                        ui.label(
                            RichText::new("RAM (MiB)")
                                .color(crate::theme::palette().text_secondary),
                        );
                        ui.add(
                            egui::Slider::new(&mut app.new_container_form.memory_mib, 128..=1024)
                                .step_by(64.0),
                        );
                        ui.end_row();
                    }

                    ui.label(
                        RichText::new("Ports (-p)").color(crate::theme::palette().text_secondary),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut app.new_container_form.ports)
                            .hint_text("18085:8080, 18086:8081")
                            .desired_width(320.0),
                    );
                    ui.end_row();

                    ui.label(
                        RichText::new("Volumes (-v)").color(crate::theme::palette().text_secondary),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut app.new_container_form.volumes)
                            .hint_text(r"D:\data:/mnt/data")
                            .desired_width(320.0),
                    );
                    ui.end_row();

                    ui.label(
                        RichText::new("Env (-e)").color(crate::theme::palette().text_secondary),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut app.new_container_form.env)
                            .hint_text("KEY=VAL, MODE=dev")
                            .desired_width(320.0),
                    );
                    ui.end_row();

                    ui.label(
                        RichText::new("Workdir (-w)").color(crate::theme::palette().text_secondary),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut app.new_container_form.workdir)
                            .hint_text("/app")
                            .desired_width(320.0),
                    );
                    ui.end_row();

                    ui.label(
                        RichText::new("Command").color(crate::theme::palette().text_secondary),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut app.new_container_form.cmd)
                            .hint_text(app.i18n.t("modals.cmd_hint"))
                            .desired_width(320.0),
                    );
                    ui.end_row();

                    ui.label(
                        RichText::new("Restart (--restart)")
                            .color(crate::theme::palette().text_secondary),
                    );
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

            if !app.new_container_form.isolate {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(app.i18n.t("modals.shared_hint"))
                        .size(11.0)
                        .color(crate::theme::palette().text_muted),
                );
            }

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if app.new_container_form.isolate {
                    ui.checkbox(
                        &mut app.new_container_form.enable_net,
                        "Enable virtio-net (--net)",
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let launch_btn = egui::Button::new(
                        RichText::new("Launch Detached")
                            .strong()
                            .color(Color32::WHITE),
                    )
                    .fill(crate::theme::palette().accent_blue)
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

pub(super) fn render_build_image_modal(app: &mut WhpxGuiApp, ctx: &egui::Context) {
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
                    ui.label(
                        RichText::new("Tag (-t)").color(crate::theme::palette().text_secondary),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut app.build_image_form.tag)
                            .desired_width(290.0),
                    );
                    ui.end_row();

                    ui.label(
                        RichText::new("Context Dir").color(crate::theme::palette().text_secondary),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut app.build_image_form.context_dir)
                            .desired_width(290.0),
                    );
                    ui.end_row();

                    ui.label(
                        RichText::new("Dockerfile (-f)")
                            .color(crate::theme::palette().text_secondary),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut app.build_image_form.dockerfile_path)
                            .hint_text(app.i18n.t("modals.dockerfile_hint"))
                            .desired_width(290.0),
                    );
                    ui.end_row();

                    ui.label(
                        RichText::new("RUN Backend").color(crate::theme::palette().text_secondary),
                    );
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
                        .fill(crate::theme::palette().accent_blue);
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

pub(super) fn render_kernel_fetch_modal(app: &mut WhpxGuiApp, ctx: &egui::Context) {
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
                    ui.label(
                        RichText::new("Profile").color(crate::theme::palette().text_secondary),
                    );
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut app.kernel_form.profile, VmmBackend::Whpx, "WHPX");
                        ui.selectable_value(
                            &mut app.kernel_form.profile,
                            VmmBackend::OpenVmm,
                            "OpenVMM",
                        );
                    });
                    ui.end_row();

                    ui.label(
                        RichText::new("Manifest URL").color(crate::theme::palette().text_secondary),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut app.kernel_form.manifest_url)
                            .hint_text("https://.../kernels-manifest.json")
                            .desired_width(330.0),
                    );
                    ui.end_row();

                    ui.label(
                        RichText::new("Ed25519 PubKey")
                            .color(crate::theme::palette().text_secondary),
                    );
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
                .fill(crate::theme::palette().accent_blue);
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

pub(super) fn render_kernel_set_modal(app: &mut WhpxGuiApp, ctx: &egui::Context) {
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
                    ui.label(
                        RichText::new("Backend").color(crate::theme::palette().text_secondary),
                    );
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut app.kernel_form.profile, VmmBackend::Whpx, "WHPX");
                        ui.selectable_value(
                            &mut app.kernel_form.profile,
                            VmmBackend::OpenVmm,
                            "OpenVMM",
                        );
                    });
                    ui.end_row();

                    ui.label(
                        RichText::new("vmlinux Path").color(crate::theme::palette().text_secondary),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut app.kernel_form.local_path)
                            .hint_text(r"D:\path\to\vmlinux-openvmm.elf")
                            .desired_width(330.0),
                    );
                    ui.end_row();

                    ui.label(
                        RichText::new("Expected SHA-256")
                            .color(crate::theme::palette().text_secondary),
                    );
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
                .fill(crate::theme::palette().accent_blue);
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
