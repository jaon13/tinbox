//! 3-pane OrbStack `Containers` view: filterable list + tabbed detail workspace.

use std::path::Path;

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, ScrollArea, Stroke, Ui, Vec2};
use tinbox::container::{ContainerMeta, ContainerStore};

use crate::app::WhpxGuiApp;
use crate::icons;
use crate::model::{format_bytes, ContainerTab};
use crate::theme::{
    backend_badge, card_frame, code_frame, icon_pill, pill_badge, port_chip,
    render_numbered_log_line, stat_progress_bar, status_dot, ACCENT_AMBER, ACCENT_AMBER_BG,
    ACCENT_BLUE, ACCENT_EMERALD, ACCENT_EMERALD_BG, ACCENT_INDIGO, ACCENT_RED, ACCENT_RED_BG,
    ACCENT_SKY, BG_CARD, BG_CARD_SELECTED, BG_ELEVATED, BG_PANEL, BORDER_ACTIVE, BORDER_SUBTLE,
    TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY,
};
use crate::win_shell::{open_container_terminal, open_in_explorer, open_url};

/// Renders the 3-pane Containers workspace (list pane + right detail pane).
pub fn render_containers_view(app: &mut WhpxGuiApp, ui: &mut Ui) {
    let available = ui.available_size();
    let list_width = (available.x * 0.34).clamp(295.0, 395.0);

    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(
            Vec2::new(list_width, available.y),
            egui::Layout::top_down(egui::Align::Min),
            |ui| render_container_list_pane(app, ui),
        );

        ui.add_space(12.0);

        ui.allocate_ui_with_layout(
            Vec2::new((available.x - list_width - 14.0).max(320.0), available.y),
            egui::Layout::top_down(egui::Align::Min),
            |ui| render_container_detail_pane(app, ui),
        );
    });
}

fn render_container_list_pane(app: &mut WhpxGuiApp, ui: &mut Ui) {
    egui::Frame::new()
        .fill(BG_PANEL)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_min_height(ui.available_height());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{} Containers", icons::CUBE))
                        .size(14.5)
                        .strong()
                        .color(TEXT_PRIMARY),
                );
                ui.label(
                    RichText::new(format!(
                        "({}/{})",
                        app.snapshot.running_count(),
                        app.snapshot.containers.len()
                    ))
                    .size(12.0)
                    .monospace()
                    .color(TEXT_SECONDARY),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let add_btn = egui::Button::new(
                        RichText::new(format!("{} New Container", icons::PLUS))
                            .size(12.0)
                            .strong()
                            .color(Color32::WHITE),
                    )
                    .fill(ACCENT_BLUE)
                    .corner_radius(CornerRadius::same(7));
                    if ui.add(add_btn).clicked() {
                        app.new_container_form.open = true;
                    }
                });
            });

            ui.add_space(8.0);
            ui.add(
                egui::TextEdit::singleline(&mut app.container_filter)
                    .hint_text(app.i18n.tf(
                        "containers.filter_hint",
                        &[("icon", icons::MAGNIFYING_GLASS)],
                    ))
                    .desired_width(f32::INFINITY),
            );
            ui.add_space(10.0);

            let query = app.container_filter.trim().to_ascii_lowercase();
            let filtered: Vec<ContainerMeta> = app
                .snapshot
                .containers
                .iter()
                .filter(|c| {
                    query.is_empty()
                        || c.name.to_ascii_lowercase().contains(&query)
                        || c.image.to_ascii_lowercase().contains(&query)
                        || c.backend.to_ascii_lowercase().contains(&query)
                        || c.id.to_ascii_lowercase().contains(&query)
                })
                .cloned()
                .collect();

            if filtered.is_empty() {
                ui.add_space(28.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new(app.i18n.t("containers.empty")).color(TEXT_MUTED));
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(app.i18n.t("containers.empty_hint"))
                            .size(11.5)
                            .color(TEXT_MUTED),
                    );
                });
                return;
            }

            ScrollArea::vertical()
                .id_salt("containers_list_scroll")
                .show(ui, |ui| {
                    for ctr in &filtered {
                        render_container_list_card(app, ui, ctr);
                        ui.add_space(8.0);
                    }
                });
        });
}

fn render_container_list_card(app: &mut WhpxGuiApp, ui: &mut Ui, ctr: &ContainerMeta) {
    let selected = app.selected_container_id.as_deref() == Some(ctr.id.as_str());
    let running = ctr.status == "running";
    let frame = egui::Frame::new()
        .fill(if selected { BG_CARD_SELECTED } else { BG_CARD })
        .stroke(Stroke::new(
            1.0_f32,
            if selected {
                BORDER_ACTIVE
            } else {
                BORDER_SUBTLE
            },
        ))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::same(12));

    let resp = frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            status_dot(ui, running, ctr.error.is_some());
            ui.label(
                RichText::new(&ctr.name)
                    .size(13.5)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                backend_badge(ui, &ctr.backend);
            });
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(&ctr.image)
                    .size(11.5)
                    .monospace()
                    .color(TEXT_SECONDARY),
            );
            ui.label(RichText::new("·").size(11.0).color(TEXT_MUTED));
            ui.label(
                RichText::new(format!("{} vCPU · {} MiB", ctr.cpus, ctr.memory_mib))
                    .size(11.5)
                    .color(TEXT_MUTED),
            );
        });
        if !ctr.port_forwards.is_empty() {
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                for pf in &ctr.port_forwards {
                    if port_chip(ui, pf.host_port, pf.guest_port) {
                        let url = format!("http://127.0.0.1:{}", pf.host_port);
                        if let Err(err) = open_url(&url) {
                            app.set_toast(err, true);
                        } else {
                            app.set_toast(format!("Opened {url}"), false);
                        }
                    }
                }
            });
        }
    });

    if resp.response.interact(egui::Sense::click()).clicked() {
        app.select_container(ctr.id.clone());
    }
}

fn render_container_detail_pane(app: &mut WhpxGuiApp, ui: &mut Ui) {
    let selected = app.selected_container().cloned();
    egui::Frame::new()
        .fill(BG_PANEL)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_min_height(ui.available_height());
            let Some(ctr) = selected else {
                ui.vertical_centered(|ui| {
                    ui.add_space(64.0);
                    ui.label(RichText::new(app.i18n.t("containers.select_hint")).color(TEXT_MUTED));
                });
                return;
            };

            render_detail_header(app, ui, &ctr);
            ui.add_space(10.0);
            render_detail_tab_bar(app, ui);
            ui.add_space(10.0);

            match app.container_tab {
                ContainerTab::Info => render_info_tab(app, ui, &ctr),
                ContainerTab::Stats => render_stats_tab(app, ui, &ctr),
                ContainerTab::Logs => render_logs_tab(app, ui, &ctr),
                ContainerTab::Exec => render_exec_tab(app, ui, &ctr),
                ContainerTab::Snapshot => render_snapshot_tab(app, ui, &ctr),
            }
        });
}

fn render_detail_header(app: &mut WhpxGuiApp, ui: &mut Ui, ctr: &ContainerMeta) {
    let running = ctr.status == "running";
    ui.horizontal(|ui| {
        status_dot(ui, running, ctr.error.is_some());
        ui.label(
            RichText::new(&ctr.name)
                .size(17.5)
                .strong()
                .color(TEXT_PRIMARY),
        );
        backend_badge(ui, &ctr.backend);
        if running {
            icon_pill(
                ui,
                icons::CHECK_CIRCLE,
                "RUNNING",
                ACCENT_EMERALD,
                ACCENT_EMERALD_BG,
            );
        } else {
            pill_badge(ui, &ctr.status.to_uppercase(), TEXT_SECONDARY, BG_ELEVATED);
        }

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let rm_btn = egui::Button::new(
                RichText::new(format!("{} Delete", icons::TRASH))
                    .size(12.0)
                    .color(ACCENT_RED),
            )
            .fill(ACCENT_RED_BG)
            .stroke(Stroke::new(1.0_f32, ACCENT_RED.linear_multiply(0.45)))
            .corner_radius(CornerRadius::same(7));
            if ui.add(rm_btn).clicked() {
                app.trigger_remove_container(&ctr.id);
            }
            if running {
                let stop_btn = egui::Button::new(
                    RichText::new(format!("{} Stop", icons::STOP))
                        .size(12.0)
                        .color(ACCENT_AMBER),
                )
                .fill(ACCENT_AMBER_BG)
                .stroke(Stroke::new(1.0_f32, ACCENT_AMBER.linear_multiply(0.45)))
                .corner_radius(CornerRadius::same(7));
                if ui.add(stop_btn).clicked() {
                    app.trigger_stop_container(&ctr.id);
                }
            }
        });
    });
    ui.add_space(2.0);
    ui.label(
        RichText::new(format!(
            "ID: {}   ·   Image: {}   ·   PID: {}   ·   Child VMM PID: {}",
            ctr.id,
            ctr.image,
            ctr.pid.map_or_else(|| "-".to_owned(), |p| p.to_string()),
            ctr.child_pid
                .map_or_else(|| "-".to_owned(), |p| p.to_string())
        ))
        .size(11.5)
        .monospace()
        .color(TEXT_MUTED),
    );
}

fn render_detail_tab_bar(app: &mut WhpxGuiApp, ui: &mut Ui) {
    egui::Frame::new()
        .fill(BG_CARD)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(4))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                for tab in ContainerTab::ALL {
                    let active = app.container_tab == tab;
                    let btn = egui::Button::new(
                        RichText::new(format!("{}  {}", tab.icon(), tab.label()))
                            .size(12.5)
                            .strong()
                            .color(if active { TEXT_PRIMARY } else { TEXT_SECONDARY }),
                    )
                    .fill(if active {
                        BG_ELEVATED
                    } else {
                        Color32::TRANSPARENT
                    })
                    .stroke(Stroke::new(
                        1.0_f32,
                        if active {
                            ACCENT_BLUE
                        } else {
                            Color32::TRANSPARENT
                        },
                    ))
                    .corner_radius(CornerRadius::same(6));
                    let resp = ui.add(btn);
                    if active {
                        let r = resp.rect;
                        ui.painter().line_segment(
                            [
                                egui::pos2(r.left() + 8.0, r.bottom() - 1.0),
                                egui::pos2(r.right() - 8.0, r.bottom() - 1.0),
                            ],
                            Stroke::new(2.0_f32, ACCENT_BLUE),
                        );
                    }
                    if resp.clicked() {
                        app.container_tab = tab;
                    }
                }
            });
        });
}

fn render_info_tab(app: &mut WhpxGuiApp, ui: &mut Ui, ctr: &ContainerMeta) {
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
                    .color(TEXT_PRIMARY),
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
                        .color(TEXT_PRIMARY),
                );
                ui.add_space(8.0);
                let val_max_w = (ui.available_width() - 128.0).max(240.0);
                egui::Grid::new("ctr_meta_grid")
                    .num_columns(2)
                    .spacing([16.0, 7.0])
                    .max_col_width(val_max_w)
                    .show(ui, |ui| {
                        info_row(ui, "Backend", &ctr.backend);
                        ui.label(RichText::new("Restart Policy").size(12.0).color(TEXT_MUTED));
                        ui.horizontal(|ui| {
                            let policy = if ctr.restart_policy.is_empty() {
                                "no"
                            } else {
                                ctr.restart_policy.as_str()
                            };
                            let (fg, bg) = if policy == "no" {
                                (TEXT_SECONDARY, BG_ELEVATED)
                            } else {
                                (ACCENT_EMERALD, ACCENT_EMERALD_BG)
                            };
                            pill_badge(ui, policy, fg, bg);
                            if ctr.restart_count > 0 {
                                pill_badge(
                                    ui,
                                    &format!("restarts: {}", ctr.restart_count),
                                    ACCENT_AMBER,
                                    ACCENT_AMBER_BG,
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
                            .color(TEXT_PRIMARY),
                    );
                    ui.add_space(6.0);
                    for v in &ctr.volumes {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("{}  ->  {}", v.host_dir, v.guest_dir))
                                    .size(11.5)
                                    .monospace()
                                    .color(TEXT_SECONDARY),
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
                            pill_badge(ui, env, ACCENT_INDIGO, BG_ELEVATED);
                        }
                    });
                });
            }
        });
}

fn info_row(ui: &mut Ui, key: &str, value: &str) {
    ui.label(RichText::new(key).size(12.0).color(TEXT_MUTED));
    ui.add(
        egui::Label::new(
            RichText::new(value)
                .size(11.5)
                .monospace()
                .color(TEXT_PRIMARY),
        )
        .wrap(),
    );
    ui.end_row();
}

fn render_stats_tab(app: &mut WhpxGuiApp, ui: &mut Ui, ctr: &ContainerMeta) {
    let Some(stats) = app.selected_details.stats.as_ref() else {
        ui.label(RichText::new(app.i18n.t("containers.stats_loading")).color(TEXT_MUTED));
        return;
    };

    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new(
                app.i18n
                    .tf("containers.stats_title", &[("icon", icons::CHART_BAR)]),
            )
            .size(13.5)
            .strong()
            .color(TEXT_PRIMARY),
        );
        ui.add_space(10.0);

        let ram_ratio = (stats.memory_percent / 100.0) as f32;
        stat_progress_bar(
            ui,
            "Host Working Set RAM",
            &format!(
                "{} / {} ({:.1}%)",
                format_bytes(stats.working_set_bytes),
                format_bytes(stats.memory_limit_bytes),
                stats.memory_percent
            ),
            ram_ratio,
            ACCENT_EMERALD,
        );
        ui.add_space(12.0);

        let cpu_ratio = ((stats.cpu_ms / 2_000.0) as f32).min(1.0);
        stat_progress_bar(
            ui,
            "Cumulative Host CPU Time",
            &format!("{:.2} ms ({} vCPU)", stats.cpu_ms, ctr.cpus),
            cpu_ratio,
            ACCENT_BLUE,
        );
    });

    ui.add_space(10.0);
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new("Process Breakdown")
                .size(13.0)
                .strong()
                .color(TEXT_PRIMARY),
        );
        ui.add_space(6.0);
        if let Some(sup) = stats.supervisor_metrics {
            ui.label(
                RichText::new(format!(
                    "Supervisor PID {}  |  Working Set: {}  |  Peak: {}  |  CPU: {:.2} ms",
                    sup.pid,
                    format_bytes(sup.working_set_bytes),
                    format_bytes(sup.peak_working_set_bytes),
                    sup.cpu_total_ms
                ))
                .size(12.0)
                .monospace()
                .color(TEXT_PRIMARY),
            );
        }
        if let Some(child) = stats.child_metrics {
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!(
                    "Child VMM PID {}  |  Working Set: {}  |  Peak: {}  |  CPU: {:.2} ms",
                    child.pid,
                    format_bytes(child.working_set_bytes),
                    format_bytes(child.peak_working_set_bytes),
                    child.cpu_total_ms
                ))
                .size(12.0)
                .monospace()
                .color(ACCENT_SKY),
            );
        }
    });
}

fn render_logs_tab(app: &mut WhpxGuiApp, ui: &mut Ui, ctr: &ContainerMeta) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!(
                "{}  .cache/containers/{}/console.log",
                icons::SCROLL,
                ctr.id
            ))
            .size(11.5)
            .monospace()
            .color(TEXT_MUTED),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .small_button(format!("{} Refresh", icons::ARROWS_CLOCKWISE))
                .clicked()
            {
                app.refresh_selected_details();
            }
            if ui.small_button(format!("{} Copy", icons::COPY)).clicked() {
                let text = app.selected_details.log_lines.join("\n");
                ui.ctx().copy_text(text);
                app.set_toast("Copied console logs to clipboard", false);
            }
        });
    });
    ui.add_space(6.0);

    code_frame().show(ui, |ui| {
        ui.set_min_size(Vec2::new(
            ui.available_width(),
            ui.available_height() - 12.0,
        ));
        ScrollArea::vertical()
            .id_salt("ctr_logs_scroll")
            .stick_to_bottom(true)
            .show(ui, |ui| {
                if app.selected_details.log_lines.is_empty() {
                    ui.label(
                        RichText::new("(console output empty)")
                            .monospace()
                            .color(TEXT_MUTED),
                    );
                } else {
                    for (idx, line) in app.selected_details.log_lines.iter().enumerate() {
                        render_numbered_log_line(ui, idx + 1, line);
                    }
                }
            });
    });
}

fn render_exec_tab(app: &mut WhpxGuiApp, ui: &mut Ui, ctr: &ContainerMeta) {
    if ctr.status != "running" {
        ui.label(RichText::new(app.i18n.t("containers.exec_requires_run")).color(TEXT_MUTED));
        return;
    }

    ui.horizontal(|ui| {
        let resp = ui.add(
            egui::TextEdit::singleline(&mut app.exec_tab.command_input)
                .hint_text(app.i18n.t("containers.exec_hint"))
                .desired_width((ui.available_width() - 106.0).max(160.0)),
        );
        let run_clicked = ui.button(format!("{} Run Exec", icons::PLAY)).clicked()
            || (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
        if run_clicked && !app.exec_tab.command_input.trim().is_empty() {
            let cmd = app.exec_tab.command_input.trim().to_owned();
            app.trigger_exec(&ctr.id, cmd);
        }
    });
    ui.add_space(8.0);

    if let Some(code) = app.exec_tab.last_exit_code {
        let rtt = app.exec_tab.last_rtt_ms.unwrap_or(0.0);
        ui.horizontal(|ui| {
            let (fg, bg) = if code == 0 {
                (ACCENT_EMERALD, ACCENT_EMERALD_BG)
            } else {
                (ACCENT_RED, ACCENT_RED_BG)
            };
            pill_badge(ui, &format!("exit {code}"), fg, bg);
            ui.label(
                RichText::new(format!("RTT: {rtt:.2} ms"))
                    .size(12.0)
                    .monospace()
                    .color(TEXT_SECONDARY),
            );
        });
        ui.add_space(6.0);
    }

    code_frame().show(ui, |ui| {
        ui.set_min_size(Vec2::new(
            ui.available_width(),
            ui.available_height() - 16.0,
        ));
        ScrollArea::vertical()
            .id_salt("ctr_exec_scroll")
            .show(ui, |ui| {
                let out = if app.exec_tab.last_output.is_empty() {
                    app.i18n.t("containers.exec_empty")
                } else {
                    app.exec_tab.last_output.as_str()
                };
                ui.label(
                    RichText::new(out)
                        .size(12.0)
                        .monospace()
                        .color(TEXT_PRIMARY),
                );
            });
    });
}

fn render_snapshot_tab(app: &mut WhpxGuiApp, ui: &mut Ui, ctr: &ContainerMeta) {
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new(
                app.i18n
                    .tf("containers.snap_title", &[("icon", icons::CAMERA)]),
            )
            .size(14.0)
            .strong()
            .color(TEXT_PRIMARY),
        );
        ui.add_space(4.0);
        let cpus_s = ctr.cpus.to_string();
        let mem_s = ctr.memory_mib.to_string();
        ui.label(
            RichText::new(app.i18n.tf(
                "containers.snap_desc",
                &[("image", &ctr.image), ("cpus", &cpus_s), ("mem", &mem_s)],
            ))
            .size(12.5)
            .color(TEXT_SECONDARY),
        );
        ui.add_space(10.0);
        let btn = egui::Button::new(
            RichText::new(format!("{}  Save Snapshot Now", icons::FLOPPY_DISK))
                .size(13.0)
                .strong()
                .color(Color32::WHITE),
        )
        .fill(ACCENT_BLUE)
        .corner_radius(CornerRadius::same(7));
        if ui.add(btn).clicked() {
            app.trigger_save_snapshot(ctr.image.clone(), ctr.cpus, ctr.memory_mib);
        }
    });
}
