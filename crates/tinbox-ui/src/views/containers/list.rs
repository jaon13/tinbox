//! Filterable container list pane and selectable container card.

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, ScrollArea, Stroke, Ui};
use tinbox::container::ContainerMeta;

use crate::app::WhpxGuiApp;
use crate::icons;
use crate::model::GpuContainerView;
use crate::ops_gpu::gpu_containers_snapshot;
use crate::theme::{backend_badge, icon_pill, port_chip, status_dot};
use crate::win_shell::open_url;

pub(super) fn render_container_list_pane(app: &mut WhpxGuiApp, ui: &mut Ui) {
    egui::Frame::new()
        .fill(crate::theme::palette().bg_panel)
        .stroke(Stroke::new(1.0_f32, crate::theme::palette().border_subtle))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_min_height(ui.available_height());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{} Containers", icons::CUBE))
                        .size(14.5)
                        .strong()
                        .color(crate::theme::palette().text_primary),
                );
                ui.label(
                    RichText::new(format!(
                        "({}/{})",
                        app.snapshot.running_count(),
                        app.snapshot.total_count()
                    ))
                    .size(12.0)
                    .monospace()
                    .color(crate::theme::palette().text_secondary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let add_btn = egui::Button::new(
                        RichText::new(format!("{} New Container", icons::PLUS))
                            .size(12.0)
                            .strong()
                            .color(Color32::WHITE),
                    )
                    .fill(crate::theme::palette().accent_blue)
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
            let filtered_gpu: Vec<GpuContainerView> = gpu_containers_snapshot()
                .into_iter()
                .filter(|g| !app.snapshot.containers.iter().any(|c| c.id == g.id))
                .filter(|g| {
                    query.is_empty()
                        || g.name.to_ascii_lowercase().contains(&query)
                        || g.image.to_ascii_lowercase().contains(&query)
                        || g.backend.to_ascii_lowercase().contains(&query)
                        || "gpu".contains(&query)
                        || g.id.to_ascii_lowercase().contains(&query)
                })
                .collect();

            if filtered.is_empty() && filtered_gpu.is_empty() {
                ui.add_space(28.0);
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new(app.i18n.t("containers.empty"))
                            .color(crate::theme::palette().text_muted),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(app.i18n.t("containers.empty_hint"))
                            .size(11.5)
                            .color(crate::theme::palette().text_muted),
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
                    for gctr in &filtered_gpu {
                        render_gpu_container_list_card(app, ui, gctr);
                        ui.add_space(8.0);
                    }
                });
        });
}

fn render_container_list_card(app: &mut WhpxGuiApp, ui: &mut Ui, ctr: &ContainerMeta) {
    let selected = app.selected_container_id.as_deref() == Some(ctr.id.as_str());
    let running = ctr.status == "running";
    let frame = egui::Frame::new()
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
                    .color(crate::theme::palette().text_primary),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                render_backend_badge(ui, &ctr.backend);
            });
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(&ctr.image)
                    .size(11.5)
                    .monospace()
                    .color(crate::theme::palette().text_secondary),
            );
            ui.label(
                RichText::new("·")
                    .size(11.0)
                    .color(crate::theme::palette().text_muted),
            );
            ui.label(
                RichText::new(format!("{} vCPU · {} MiB", ctr.cpus, ctr.memory_mib))
                    .size(11.5)
                    .color(crate::theme::palette().text_muted),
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

fn render_backend_badge(ui: &mut Ui, backend: &str) {
    if backend.eq_ignore_ascii_case("gpu") {
        let p = crate::theme::palette();
        icon_pill(
            ui,
            icons::LIGHTNING,
            "GPU",
            p.accent_emerald,
            p.accent_emerald_bg,
        );
    } else {
        backend_badge(ui, backend);
    }
}

fn render_gpu_container_list_card(app: &mut WhpxGuiApp, ui: &mut Ui, ctr: &GpuContainerView) {
    let selected = app.selected_container_id.as_deref() == Some(ctr.id.as_str());
    let running = ctr.status == "running";
    let frame = egui::Frame::new()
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
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::same(12));

    let resp = frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            status_dot(ui, running, false);
            ui.label(
                RichText::new(&ctr.name)
                    .size(13.5)
                    .strong()
                    .color(crate::theme::palette().text_primary),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                render_backend_badge(ui, "gpu");
            });
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(&ctr.image)
                    .size(11.5)
                    .monospace()
                    .color(crate::theme::palette().text_secondary),
            );
            if !ctr.ip.is_empty() {
                ui.label(
                    RichText::new(format!("· {}", ctr.ip))
                        .size(11.5)
                        .monospace()
                        .color(crate::theme::palette().text_muted),
                );
            }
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
