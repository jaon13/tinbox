//! 3-pane OrbStack `Containers` view: filterable list + tabbed detail workspace.

mod list;
mod tabs_info;
mod tabs_ops;

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke, Ui, Vec2};
use tinbox::container::ContainerMeta;

use crate::app::WhpxGuiApp;
use crate::icons;
use crate::model::ContainerTab;
use crate::theme::{backend_badge, icon_pill, pill_badge, status_dot};

use list::render_container_list_pane;
use tabs_info::render_info_tab;
use tabs_ops::{render_exec_tab, render_logs_tab, render_snapshot_tab, render_stats_tab};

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

fn render_container_detail_pane(app: &mut WhpxGuiApp, ui: &mut Ui) {
    let selected = app.selected_container().cloned();
    egui::Frame::new()
        .fill(crate::theme::palette().bg_panel)
        .stroke(Stroke::new(1.0_f32, crate::theme::palette().border_subtle))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_min_height(ui.available_height());
            let Some(ctr) = selected else {
                ui.vertical_centered(|ui| {
                    ui.add_space(64.0);
                    ui.label(
                        RichText::new(app.i18n.t("containers.select_hint"))
                            .color(crate::theme::palette().text_muted),
                    );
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
                .color(crate::theme::palette().text_primary),
        );
        backend_badge(ui, &ctr.backend);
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
                &ctr.status.to_uppercase(),
                crate::theme::palette().text_secondary,
                crate::theme::palette().bg_elevated,
            );
        }

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let rm_btn = egui::Button::new(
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
            if ui.add(rm_btn).clicked() {
                app.trigger_remove_container(&ctr.id);
            }
            if running {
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
        .color(crate::theme::palette().text_muted),
    );
}

fn render_detail_tab_bar(app: &mut WhpxGuiApp, ui: &mut Ui) {
    egui::Frame::new()
        .fill(crate::theme::palette().bg_card)
        .stroke(Stroke::new(1.0_f32, crate::theme::palette().border_subtle))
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
                            .color(if active {
                                crate::theme::palette().text_primary
                            } else {
                                crate::theme::palette().text_secondary
                            }),
                    )
                    .fill(if active {
                        crate::theme::palette().bg_elevated
                    } else {
                        Color32::TRANSPARENT
                    })
                    .stroke(Stroke::new(
                        1.0_f32,
                        if active {
                            crate::theme::palette().accent_blue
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
                            Stroke::new(2.0_f32, crate::theme::palette().accent_blue),
                        );
                    }
                    if resp.clicked() {
                        app.container_tab = tab;
                    }
                }
            });
        });
}
