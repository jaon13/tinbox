//! Container detail `Info` tab: quick actions, runtime metadata grid, volumes, and env vars.

use std::path::Path;

use eframe::egui::{self, RichText, ScrollArea, Ui};
use tinbox::container::{ContainerMeta, ContainerStore};

use crate::app::WhpxGuiApp;
use crate::icons;
use crate::theme::{card_frame, pill_badge, port_chip};
use crate::win_shell::{open_container_terminal, open_in_explorer, open_url};

pub(super) fn render_info_tab(app: &mut WhpxGuiApp, ui: &mut Ui, ctr: &ContainerMeta) {
    ScrollArea::vertical()
        .id_salt("ctr_info_scroll")
        .show(ui, |ui| {
            card_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(
                        app.i18n
                            .tf("containers.quick_actions", &[("icon", icons::LIGHTNING)]),
                    )
                    .size(13.0)
                    .strong()
                    .color(crate::theme::palette().text_primary),
                );
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    if ctr.status == "running"
                        && ui
                            .button(format!("{}  Terminal", icons::TERMINAL_WINDOW))
                            .clicked()
                    {
                        let cli = crate::ops::locate_cli_binary(&app.engine_root);
                        if let Err(err) = open_container_terminal(&cli, &app.engine_root, &ctr.id) {
                            app.set_toast(err, true);
                        } else {
                            app.set_toast(format!("Launched terminal for {}", ctr.name), false);
                        }
                    }
                    if ui
                        .button(format!("{}  Explorer", icons::FOLDER_OPEN))
                        .clicked()
                    {
                        let store = ContainerStore::from_engine_root(&app.engine_root);
                        let dir = store.container_dir(&ctr.id);
                        if let Err(err) = open_in_explorer(&dir) {
                            app.set_toast(err, true);
                        }
                    }
                    for pf in &ctr.port_forwards {
                        if port_chip(ui, pf.host_port, pf.guest_port) {
                            let url = format!("http://127.0.0.1:{}", pf.host_port);
                            if let Err(err) = open_url(&url) {
                                app.set_toast(err, true);
                            }
                        }
                    }
                });
            });

            ui.add_space(10.0);
            card_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(format!("{} MicroVM Runtime Configuration", icons::SLIDERS))
                        .size(13.0)
                        .strong()
                        .color(crate::theme::palette().text_primary),
                );
                ui.add_space(8.0);
                let val_max_w = (ui.available_width() - 128.0).max(240.0);
                egui::Grid::new("ctr_meta_grid")
                    .num_columns(2)
                    .spacing([16.0, 7.0])
                    .max_col_width(val_max_w)
                    .show(ui, |ui| {
                        info_row(ui, "Backend", &ctr.backend);
                        ui.label(
                            RichText::new("Restart Policy")
                                .size(12.0)
                                .color(crate::theme::palette().text_muted),
                        );
                        ui.horizontal(|ui| {
                            let policy = if ctr.restart_policy.is_empty() {
                                "no"
                            } else {
                                ctr.restart_policy.as_str()
                            };
                            let (fg, bg) = if policy == "no" {
                                (
                                    crate::theme::palette().text_secondary,
                                    crate::theme::palette().bg_elevated,
                                )
                            } else {
                                (
                                    crate::theme::palette().accent_emerald,
                                    crate::theme::palette().accent_emerald_bg,
                                )
                            };
                            pill_badge(ui, policy, fg, bg);
                            if ctr.restart_count > 0 {
                                pill_badge(
                                    ui,
                                    &format!("restarts: {}", ctr.restart_count),
                                    crate::theme::palette().accent_amber,
                                    crate::theme::palette().accent_amber_bg,
                                );
                            }
                        });
                        ui.end_row();
                        info_row(
                            ui,
                            "Resources",
                            &format!("{} vCPU / {} MiB RAM", ctr.cpus, ctr.memory_mib),
                        );
                        info_row(ui, "Working Dir", ctr.workdir.as_deref().unwrap_or("/"));
                        info_row(
                            ui,
                            "Exec Agent",
                            &ctr.exec_host_port.map_or_else(
                                || "Disabled".to_owned(),
                                |p| format!("127.0.0.1:{p} (token authenticated)"),
                            ),
                        );
                        info_row(ui, "Kernel ELF64", &ctr.kernel_path);
                        info_row(ui, "RootFS EROFS", &ctr.erofs_path);
                        let cmd_text = if ctr.cmd.is_empty() {
                            "(image default)".to_owned()
                        } else {
                            ctr.cmd.join(" ")
                        };
                        info_row(ui, "Command", &cmd_text);
                    });
            });

            if !ctr.volumes.is_empty() || !ctr.env.is_empty() {
                ui.add_space(10.0);
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new("Volumes & Environment")
                            .size(13.0)
                            .strong()
                            .color(crate::theme::palette().text_primary),
                    );
                    ui.add_space(6.0);
                    for v in &ctr.volumes {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("{}  ->  {}", v.host_dir, v.guest_dir))
                                    .size(11.5)
                                    .monospace()
                                    .color(crate::theme::palette().text_secondary),
                            );
                            if ui
                                .small_button(format!("{} Open", icons::FOLDER_OPEN))
                                .clicked()
                            {
                                if let Err(err) = open_in_explorer(Path::new(&v.host_dir)) {
                                    app.set_toast(err, true);
                                }
                            }
                        });
                    }
                    ui.horizontal_wrapped(|ui| {
                        for env in &ctr.env {
                            pill_badge(
                                ui,
                                env,
                                crate::theme::palette().accent_indigo,
                                crate::theme::palette().bg_elevated,
                            );
                        }
                    });
                });
            }
        });
}

fn info_row(ui: &mut Ui, key: &str, value: &str) {
    ui.label(
        RichText::new(key)
            .size(12.0)
            .color(crate::theme::palette().text_muted),
    );
    ui.add(
        egui::Label::new(
            RichText::new(value)
                .size(11.5)
                .monospace()
                .color(crate::theme::palette().text_primary),
        )
        .wrap(),
    );
    ui.end_row();
}
