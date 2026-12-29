//! Minimalist `Network` tab shell: host selector, filter bar, 4-layer canvas,
//! detail inspector, and searchable 5-column port table.

use eframe::egui::{
    self, Color32, CornerRadius, Margin, RichText, ScrollArea, Sense, Stroke, Ui, Vec2,
};
use tinbox::settings::RemoteHostConfig;

use crate::app::WhpxGuiApp;
use crate::icons;
use crate::model::NavView;
use crate::theme::{card_frame, pill_badge};
use crate::views::network_canvas::render_switch_canvas;
use crate::views::network_detail::{render_detail_panel, render_port_table};
use crate::views::network_model::{
    build_network_topology, ActiveNetworkHost, NetworkFilter, NetworkTopology,
};
use crate::views::network_remote::build_remote_network_topology;

fn clear_selection(app: &mut WhpxGuiApp) {
    app.network_view.selected_link_id = None;
    app.network_view.selected_blade_id = None;
    app.network_view.selected_shared_dot = None;
}

/// Renders the minimalist `Network` workspace for Local or SSH-connected remote hosts.
pub fn render_network_view(app: &mut WhpxGuiApp, ui: &mut Ui) {
    let active_remote_cfg: Option<RemoteHostConfig> = match &app.network_view.active_host {
        ActiveNetworkHost::Local => None,
        ActiveNetworkHost::Remote(name) => app
            .settings
            .remote_hosts
            .iter()
            .find(|h| &h.name == name && h.enabled)
            .cloned(),
    };
    if matches!(app.network_view.active_host, ActiveNetworkHost::Remote(_))
        && active_remote_cfg.is_none()
    {
        app.network_view.active_host = ActiveNetworkHost::Local;
        clear_selection(app);
    }

    let (topo, remote_loading, remote_err) = if let Some(cfg) = &active_remote_cfg {
        let entry = app.network_view.remote_cache.get(&cfg.name);
        let loading = entry.is_some_and(|e| e.loading);
        let err = entry.and_then(|e| e.error.clone());
        let topo = entry
            .and_then(|e| e.snapshot.as_ref())
            .map(build_remote_network_topology);
        (topo, loading, err)
    } else {
        (Some(build_network_topology(&app.snapshot)), false, None)
    };

    ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            render_toolbar(app, topo.as_ref(), active_remote_cfg.as_ref(), ui);
            ui.add_space(10.0);
            if let Some(err) = remote_err {
                render_remote_error_banner(app, active_remote_cfg.as_ref(), &err, ui);
                ui.add_space(10.0);
            }
            let Some(topo) = topo else {
                render_remote_placeholder(app, active_remote_cfg.as_ref(), remote_loading, ui);
                return;
            };
            if topo.conflict_count > 0 {
                render_conflict_banner(&app.i18n, &topo, ui);
                ui.add_space(10.0);
            }
            if topo.blades.is_empty() {
                render_empty_state(app, topo.is_remote, ui);
                return;
            }
            render_switch_canvas(app, &topo, ui);
            ui.add_space(10.0);
            render_detail_panel(app, &topo, ui);
            ui.add_space(10.0);
            render_port_table(app, &topo, ui);
        });
}

fn render_toolbar(
    app: &mut WhpxGuiApp,
    topo: Option<&NetworkTopology>,
    active_remote: Option<&RemoteHostConfig>,
    ui: &mut Ui,
) {
    let mut refresh_cfg: Option<RemoteHostConfig> = None;
    let enabled_remotes: Vec<RemoteHostConfig> = app
        .settings
        .remote_hosts
        .iter()
        .filter(|h| h.enabled)
        .cloned()
        .collect();

    egui::Frame::new()
        .fill(crate::theme::palette().bg_panel)
        .stroke(Stroke::new(1.0_f32, crate::theme::palette().border_subtle))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let local_on = app.network_view.active_host == ActiveNetworkHost::Local;
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(app.i18n.t("network.local")).size(12.0).color(
                                if local_on {
                                    Color32::WHITE
                                } else {
                                    crate::theme::palette().text_secondary
                                },
                            ),
                        )
                        .fill(if local_on {
                            crate::theme::palette().accent_blue
                        } else {
                            crate::theme::palette().bg_card
                        })
                        .corner_radius(CornerRadius::same(6)),
                    )
                    .clicked()
                    && !local_on
                {
                    app.network_view.active_host = ActiveNetworkHost::Local;
                    clear_selection(app);
                }
                for cfg in &enabled_remotes {
                    let is_on =
                        app.network_view.active_host == ActiveNetworkHost::Remote(cfg.name.clone());
                    if ui
                        .add(
                            egui::Button::new(RichText::new(&cfg.name).size(12.0).color(
                                if is_on {
                                    Color32::WHITE
                                } else {
                                    crate::theme::palette().text_secondary
                                },
                            ))
                            .fill(if is_on {
                                crate::theme::palette().accent_blue
                            } else {
                                crate::theme::palette().bg_card
                            })
                            .corner_radius(CornerRadius::same(6)),
                        )
                        .clicked()
                        && !is_on
                    {
                        app.network_view.active_host = ActiveNetworkHost::Remote(cfg.name.clone());
                        clear_selection(app);
                        refresh_cfg = Some(cfg.clone());
                    }
                }
                if ui.small_button(app.i18n.t("network.add_ssh")).clicked() {
                    app.active_view = NavView::Settings;
                }
                ui.separator();

                for (val, label_key) in [
                    (NetworkFilter::All, "network.filter.all"),
                    (NetworkFilter::External, "network.filter.external"),
                    (NetworkFilter::Internal, "network.filter.internal"),
                ] {
                    let active = app.network_view.filter == val;
                    let btn =
                        egui::Button::new(RichText::new(app.i18n.t(label_key)).size(12.0).color(
                            if active {
                                Color32::WHITE
                            } else {
                                crate::theme::palette().text_secondary
                            },
                        ))
                        .fill(if active {
                            crate::theme::palette().accent_blue
                        } else {
                            crate::theme::palette().bg_card
                        })
                        .corner_radius(CornerRadius::same(6));
                    if ui.add(btn).clicked() {
                        app.network_view.filter = val;
                        app.network_view.selected_link_id = None;
                        app.network_view.selected_shared_dot = None;
                    }
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let has_sel = app.network_view.selected_link_id.is_some()
                        || app.network_view.selected_blade_id.is_some()
                        || app.network_view.selected_shared_dot.is_some();
                    if ui
                        .add_enabled(has_sel, egui::Button::new(app.i18n.t("common.clear")))
                        .clicked()
                    {
                        clear_selection(app);
                    }
                    if let Some(cfg) = active_remote {
                        let loading = app
                            .network_view
                            .remote_cache
                            .get(&cfg.name)
                            .is_some_and(|e| e.loading);
                        if ui
                            .add_enabled(!loading, egui::Button::new(app.i18n.t("common.refresh")))
                            .clicked()
                        {
                            refresh_cfg = Some(cfg.clone());
                        }
                    } else {
                        ui.checkbox(&mut app.network_view.show_exec, "Exec (19001)");
                    }
                    if let Some(t) = topo {
                        let mid = if t.int_count == 0 && !t.shared_networks.is_empty() {
                            let c = t.shared_networks.len().to_string();
                            app.i18n.tf("network.summary.shared", &[("count", &c)])
                        } else {
                            let c = t.int_count.to_string();
                            app.i18n.tf("network.summary.int", &[("count", &c)])
                        };
                        let ext_s = t.ext_count.to_string();
                        let con_s = t.conflict_count.to_string();
                        ui.label(
                            RichText::new(app.i18n.tf(
                                "network.summary",
                                &[("ext", &ext_s), ("mid", &mid), ("conflict", &con_s)],
                            ))
                            .size(11.5)
                            .monospace()
                            .color(crate::theme::palette().text_muted),
                        );
                    }
                });
            });

            ui.add_space(5.0);
            ui.horizontal_wrapped(|ui| {
                legend_dot(
                    ui,
                    crate::theme::palette().accent_blue,
                    app.i18n.t("network.legend.external"),
                );
                legend_dot(
                    ui,
                    crate::theme::palette().accent_emerald,
                    app.i18n.t("network.legend.internal"),
                );
                if active_remote.is_none() {
                    legend_dot(
                        ui,
                        crate::theme::palette().accent_amber,
                        app.i18n.t("network.legend.exec"),
                    );
                }
                legend_dot(
                    ui,
                    crate::theme::palette().accent_red,
                    app.i18n.t("network.legend.conflict"),
                );
                if topo.is_some_and(|t| !t.is_remote && t.blades.iter().any(|b| b.is_shared_vm)) {
                    ui.separator();
                    pill_badge(
                        ui,
                        &format!("{} · 172.20.0.0/16", app.i18n.t("network.br0_label")),
                        crate::theme::palette().accent_emerald,
                        crate::theme::palette().accent_emerald_bg,
                    );
                }
            });
        });

    if let Some(cfg) = refresh_cfg {
        app.trigger_refresh_remote_host(cfg);
    }
}

fn render_remote_error_banner(
    app: &mut WhpxGuiApp,
    cfg: Option<&RemoteHostConfig>,
    err: &str,
    ui: &mut Ui,
) {
    let mut retry_cfg = None;
    egui::Frame::new()
        .fill(crate::theme::palette().accent_red_bg)
        .stroke(Stroke::new(
            1.0_f32,
            crate::theme::palette().accent_red.linear_multiply(0.6),
        ))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(err)
                        .size(12.0)
                        .color(crate::theme::palette().accent_red),
                );
                if let Some(c) = cfg {
                    if ui.small_button(app.i18n.t("common.retry")).clicked() {
                        retry_cfg = Some(c.clone());
                    }
                }
            });
        });
    if let Some(c) = retry_cfg {
        app.trigger_refresh_remote_host(c);
    }
}

fn render_remote_placeholder(
    app: &mut WhpxGuiApp,
    cfg: Option<&RemoteHostConfig>,
    loading: bool,
    ui: &mut Ui,
) {
    let mut load_cfg = None;
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.add_space(28.0);
        ui.vertical_centered(|ui| {
            let msg = app.i18n.t(if loading {
                "network.remote.loading"
            } else {
                "network.remote.not_loaded"
            });
            ui.label(
                RichText::new(msg)
                    .size(13.0)
                    .color(crate::theme::palette().text_secondary),
            );
            if let Some(c) = cfg {
                ui.add_space(8.0);
                if ui
                    .add_enabled(!loading, egui::Button::new(app.i18n.t("common.refresh")))
                    .clicked()
                {
                    load_cfg = Some(c.clone());
                }
            }
        });
        ui.add_space(28.0);
    });
    if let Some(c) = load_cfg {
        app.trigger_refresh_remote_host(c);
    }
}

fn legend_dot(ui: &mut Ui, color: Color32, text: &str) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
        ui.painter().circle_filled(rect.center(), 3.5, color);
        ui.label(
            RichText::new(text)
                .size(11.5)
                .color(crate::theme::palette().text_muted),
        );
    });
}

fn render_conflict_banner(i18n: &crate::i18n::I18n, topo: &NetworkTopology, ui: &mut Ui) {
    let ports: Vec<String> = topo
        .host_ports
        .iter()
        .filter(|h| h.conflict)
        .map(|h| format!(":{}", h.host_port))
        .collect();
    let ports_s = ports.join(", ");
    egui::Frame::new()
        .fill(crate::theme::palette().accent_red_bg)
        .stroke(Stroke::new(
            1.0_f32,
            crate::theme::palette().accent_red.linear_multiply(0.6),
        ))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.label(
                RichText::new(i18n.tf("network.conflict_banner", &[("ports", &ports_s)]))
                    .size(12.0)
                    .strong()
                    .color(crate::theme::palette().accent_red),
            );
        });
}

fn render_empty_state(app: &mut WhpxGuiApp, is_remote: bool, ui: &mut Ui) {
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.add_space(28.0);
        ui.vertical_centered(|ui| {
            ui.label(
                RichText::new(app.i18n.t("network.empty"))
                    .size(13.5)
                    .color(crate::theme::palette().text_secondary),
            );
            if !is_remote {
                ui.add_space(8.0);
                if ui
                    .button(format!("{} New Container", icons::PLUS))
                    .clicked()
                {
                    app.new_container_form.open = true;
                }
            }
        });
        ui.add_space(28.0);
    });
}
