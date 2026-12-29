//! Dockge-style split `Stacks (Compose)` view: side-by-side `compose.yaml` editor and live services/logs.

use std::fs;
use std::path::PathBuf;

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, ScrollArea, Stroke, Ui, Vec2};
use tinbox::compose::sanitize_project_name;

use crate::app::WhpxGuiApp;
use crate::icons;
use crate::theme::{
    backend_badge, card_frame, code_frame, icon_pill, pill_badge, port_chip,
    render_numbered_log_line, status_dot,
};
use crate::win_shell::open_url;

/// Renders the Dockge-style Compose workspace (stack selector + toolbar + YAML <-> live status/logs split).
pub fn render_stacks_view(app: &mut WhpxGuiApp, ui: &mut Ui) {
    render_stack_selector_bar(app, ui);
    ui.add_space(10.0);
    render_stack_toolbar(app, ui);
    ui.add_space(10.0);

    let avail = ui.available_size();
    let left_w = (avail.x * 0.48).max(340.0);
    let right_w = (avail.x - left_w - 14.0).max(320.0);

    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(
            Vec2::new(left_w, avail.y),
            egui::Layout::top_down(egui::Align::Min),
            |ui| render_compose_editor_pane(app, ui),
        );
        ui.add_space(12.0);
        ui.allocate_ui_with_layout(
            Vec2::new(right_w, avail.y),
            egui::Layout::top_down(egui::Align::Min),
            |ui| render_live_services_pane(app, ui),
        );
    });
}

fn render_stack_selector_bar(app: &mut WhpxGuiApp, ui: &mut Ui) {
    egui::Frame::new()
        .fill(crate::theme::palette().bg_panel)
        .stroke(Stroke::new(1.0_f32, crate::theme::palette().border_subtle))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!("{} Stacks (Compose)", icons::STACK))
                        .size(14.5)
                        .strong()
                        .color(crate::theme::palette().text_primary),
                );
                ui.separator();

                let stacks = app.snapshot.stacks.clone();
                for st in &stacks {
                    let selected =
                        app.stack_editor.selected_project.as_deref() == Some(&st.project);
                    let running = st
                        .services
                        .iter()
                        .filter(|svc| {
                            app.snapshot
                                .containers
                                .iter()
                                .any(|c| c.id == svc.container_id && c.status == "running")
                        })
                        .count();
                    let label = format!(
                        "{}  {} ({}/{})",
                        icons::STACK,
                        st.project,
                        running,
                        st.services.len()
                    );
                    let btn = egui::Button::new(RichText::new(label).size(12.5).strong().color(
                        if selected {
                            crate::theme::palette().text_primary
                        } else {
                            crate::theme::palette().text_secondary
                        },
                    ))
                    .fill(if selected {
                        crate::theme::palette().bg_card_selected
                    } else {
                        crate::theme::palette().bg_card
                    })
                    .stroke(Stroke::new(
                        1.0_f32,
                        if selected {
                            crate::theme::palette().border_active
                        } else {
                            crate::theme::palette().border_subtle
                        },
                    ))
                    .corner_radius(CornerRadius::same(7));
                    if ui.add(btn).clicked() {
                        app.select_stack(&st.project);
                    }
                }

                if ui.button(format!("{} New Stack", icons::PLUS)).clicked() {
                    app.init_new_stack_draft();
                }
            });
        });
}

fn render_stack_toolbar(app: &mut WhpxGuiApp, ui: &mut Ui) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Project:")
                .size(12.5)
                .color(crate::theme::palette().text_secondary),
        );
        ui.add(
            egui::TextEdit::singleline(&mut app.stack_editor.draft_project)
                .desired_width(145.0)
                .hint_text("stack-name"),
        );
        ui.label(
            RichText::new("File:")
                .size(12.5)
                .color(crate::theme::palette().text_secondary),
        );
        ui.add(
            egui::TextEdit::singleline(&mut app.stack_editor.compose_path)
                .desired_width(250.0)
                .hint_text("compose.yaml"),
        );

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let del_btn = egui::Button::new(
                RichText::new(format!("{} Delete", icons::TRASH))
                    .size(12.0)
                    .color(crate::theme::palette().accent_red),
            )
            .fill(crate::theme::palette().accent_red_bg)
            .stroke(Stroke::new(
                1.0_f32,
                crate::theme::palette().accent_red.linear_multiply(0.45),
            ))
            .corner_radius(CornerRadius::same(7));
            if ui.add(del_btn).clicked() {
                let proj = app.stack_editor.draft_project.trim().to_owned();
                if !proj.is_empty() {
                    app.trigger_stop_stack(proj);
                }
            }

            let stop_btn = egui::Button::new(
                RichText::new(format!("{} Stop", icons::STOP))
                    .size(12.0)
                    .color(crate::theme::palette().accent_amber),
            )
            .fill(crate::theme::palette().accent_amber_bg)
            .stroke(Stroke::new(
                1.0_f32,
                crate::theme::palette().accent_amber.linear_multiply(0.45),
            ))
            .corner_radius(CornerRadius::same(7));
            if ui.add(stop_btn).clicked() {
                let proj = app.stack_editor.draft_project.trim().to_owned();
                if !proj.is_empty() {
                    app.trigger_stop_stack(proj);
                }
            }

            if ui.button(format!("{} Save", icons::FLOPPY_DISK)).clicked() {
                save_compose_file(app);
            }

            let deploy_btn = egui::Button::new(
                RichText::new(format!("{} Deploy", icons::ROCKET_LAUNCH))
                    .size(12.5)
                    .strong()
                    .color(Color32::WHITE),
            )
            .fill(crate::theme::palette().accent_blue)
            .corner_radius(CornerRadius::same(7));
            if ui.add(deploy_btn).clicked() && save_compose_file(app) {
                let project = sanitize_project_name(&app.stack_editor.draft_project);
                let path = PathBuf::from(app.stack_editor.compose_path.trim());
                app.trigger_deploy_stack(project, path);
            }
        });
    });
}

fn save_compose_file(app: &mut WhpxGuiApp) -> bool {
    let raw_path = app.stack_editor.compose_path.trim();
    if raw_path.is_empty() {
        let msg = app.i18n.t("stacks.path_required").to_owned();
        app.set_toast(msg, true);
        return false;
    }
    let path = PathBuf::from(raw_path);
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            if let Err(err) = fs::create_dir_all(parent) {
                app.set_toast(format!("Failed creating directory: {err}"), true);
                return false;
            }
        }
    }
    match fs::write(&path, &app.stack_editor.yaml_text) {
        Ok(()) => {
            app.stack_editor.dirty = false;
            app.set_toast(format!("Saved {}", path.display()), false);
            true
        }
        Err(err) => {
            app.set_toast(format!("Failed writing compose file: {err}"), true);
            false
        }
    }
}

fn render_compose_editor_pane(app: &mut WhpxGuiApp, ui: &mut Ui) {
    egui::Frame::new()
        .fill(crate::theme::palette().bg_panel)
        .stroke(Stroke::new(1.0_f32, crate::theme::palette().border_subtle))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_min_height(ui.available_height());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(
                        app.i18n
                            .tf("stacks.editor_title", &[("icon", icons::SCROLL)]),
                    )
                    .size(13.5)
                    .strong()
                    .color(crate::theme::palette().text_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let lines = app.stack_editor.yaml_text.lines().count().max(1);
                    let status = if app.stack_editor.dirty {
                        "Modified"
                    } else {
                        "Synced"
                    };
                    pill_badge(
                        ui,
                        &format!("{lines} lines · {status}"),
                        if app.stack_editor.dirty {
                            crate::theme::palette().accent_amber
                        } else {
                            crate::theme::palette().accent_emerald
                        },
                        if app.stack_editor.dirty {
                            crate::theme::palette().accent_amber_bg
                        } else {
                            crate::theme::palette().accent_emerald_bg
                        },
                    );
                });
            });
            ui.add_space(8.0);

            code_frame().show(ui, |ui| {
                let h = (ui.available_height() - 8.0).max(200.0);
                ScrollArea::vertical()
                    .id_salt("compose_yaml_scroll")
                    .show(ui, |ui| {
                        let line_count = app.stack_editor.yaml_text.lines().count().max(1);
                        let gutter_text: String = (1..=line_count)
                            .map(|n| format!("{n:>2}"))
                            .collect::<Vec<_>>()
                            .join("\n");
                        ui.horizontal_top(|ui| {
                            ui.label(
                                RichText::new(gutter_text)
                                    .size(12.5)
                                    .monospace()
                                    .color(crate::theme::palette().text_muted),
                            );
                            ui.separator();
                            let resp = ui.add_sized(
                                Vec2::new((ui.available_width() - 4.0).max(220.0), h),
                                egui::TextEdit::multiline(&mut app.stack_editor.yaml_text)
                                    .code_editor()
                                    .frame(false)
                                    .lock_focus(true),
                            );
                            if resp.changed() {
                                app.stack_editor.dirty = true;
                            }
                        });
                    });
            });
        });
}

fn render_live_services_pane(app: &mut WhpxGuiApp, ui: &mut Ui) {
    let selected_stack = app
        .stack_editor
        .selected_project
        .as_deref()
        .and_then(|proj| app.snapshot.stacks.iter().find(|s| s.project == proj))
        .cloned();

    egui::Frame::new()
        .fill(crate::theme::palette().bg_panel)
        .stroke(Stroke::new(1.0_f32, crate::theme::palette().border_subtle))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_min_height(ui.available_height());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(
                        app.i18n
                            .tf("stacks.logs_title", &[("icon", icons::CHART_BAR)]),
                    )
                    .size(13.5)
                    .strong()
                    .color(crate::theme::palette().text_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button(format!("{} Refresh Logs", icons::ARROWS_CLOCKWISE))
                        .clicked()
                    {
                        app.refresh_stack_logs();
                    }
                });
            });
            ui.add_space(8.0);

            if let Some(stack) = selected_stack {
                for svc in &stack.services {
                    let live = app
                        .snapshot
                        .containers
                        .iter()
                        .find(|c| c.id == svc.container_id);
                    let running = live.is_some_and(|c| c.status == "running");
                    let pid_str = live
                        .and_then(|c| c.pid)
                        .map_or_else(|| "-".to_owned(), |p| p.to_string());

                    card_frame().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            status_dot(ui, running, false);
                            ui.label(
                                RichText::new(&svc.service)
                                    .size(13.5)
                                    .strong()
                                    .color(crate::theme::palette().text_primary),
                            );
                            ui.label(
                                RichText::new(&svc.container_name)
                                    .size(11.5)
                                    .monospace()
                                    .color(crate::theme::palette().text_muted),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    backend_badge(ui, &svc.backend);
                                    if running {
                                        icon_pill(
                                            ui,
                                            icons::CHECK_CIRCLE,
                                            "RUNNING",
                                            crate::theme::palette().accent_emerald,
                                            crate::theme::palette().accent_emerald_bg,
                                        );
                                    } else {
                                        pill_badge(
                                            ui,
                                            "STOPPED",
                                            crate::theme::palette().text_secondary,
                                            crate::theme::palette().bg_elevated,
                                        );
                                    }
                                },
                            );
                        });
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(format!("Image: {}  ·  PID: {}", svc.image, pid_str))
                                    .size(11.5)
                                    .monospace()
                                    .color(crate::theme::palette().text_secondary),
                            );
                            for pf in &svc.ports {
                                if port_chip(ui, pf.host_port, pf.guest_port) {
                                    let url = format!("http://127.0.0.1:{}", pf.host_port);
                                    if let Err(err) = open_url(&url) {
                                        app.set_toast(err, true);
                                    }
                                }
                            }
                        });
                    });
                    ui.add_space(8.0);
                }
            } else {
                ui.label(
                    RichText::new(app.i18n.t("stacks.empty"))
                        .color(crate::theme::palette().text_muted),
                );
                ui.add_space(8.0);
            }

            ui.label(
                RichText::new(format!("{} Aggregated Stack Logs", icons::TERMINAL_WINDOW))
                    .size(12.5)
                    .strong()
                    .color(crate::theme::palette().text_secondary),
            );
            ui.add_space(6.0);
            code_frame().show(ui, |ui| {
                ui.set_min_size(Vec2::new(ui.available_width(), ui.available_height() - 8.0));
                ScrollArea::vertical()
                    .id_salt("stack_logs_scroll")
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        if app.stack_editor.logs_text.trim().is_empty() {
                            ui.label(
                                RichText::new(app.i18n.t("stacks.no_logs"))
                                    .size(11.5)
                                    .monospace()
                                    .color(crate::theme::palette().text_muted),
                            );
                        } else {
                            for (idx, line) in app.stack_editor.logs_text.lines().enumerate() {
                                render_numbered_log_line(ui, idx + 1, line);
                            }
                        }
                    });
            });
        });
}
