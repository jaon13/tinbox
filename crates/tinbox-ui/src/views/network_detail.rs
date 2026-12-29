//! Detail inspector and searchable 5-column port table for the `Network` tab.

use eframe::egui::{self, RichText, Ui};

use crate::app::WhpxGuiApp;
use crate::icons;
use crate::theme::{card_frame, pill_badge};
use crate::views::network_canvas::link_color;
use crate::views::network_model::{LinkKind, NetworkTopology, PortLink};
use crate::win_shell::open_url;

/// Renders the compact 2-column detail inspector below the canvas.
pub fn render_detail_panel(app: &mut WhpxGuiApp, topo: &NetworkTopology, ui: &mut Ui) {
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        if let Some((bid, port)) = &app.network_view.selected_shared_dot {
            if let Some(b) = topo.blades.iter().find(|b| &b.id == bid) {
                ui.horizontal_wrapped(|ui| {
                    pill_badge(
                        ui,
                        "EXPOSED",
                        crate::theme::palette().accent_emerald,
                        crate::theme::palette().accent_emerald_bg,
                    );
                    ui.label(
                        RichText::new(format!("{}  :{port}", b.name))
                            .size(12.5)
                            .monospace()
                            .color(crate::theme::palette().text_primary),
                    );
                    ui.label(
                        RichText::new(&b.network_label)
                            .size(12.0)
                            .color(crate::theme::palette().text_muted),
                    );
                });
                return;
            }
        }
        if let Some(lid) = app.network_view.selected_link_id.as_deref() {
            if let Some(l) = topo.links.iter().find(|l| l.id == lid) {
                ui.horizontal_wrapped(|ui| {
                    let col = link_color(l.kind, &l.status);
                    pill_badge(ui, &l.slot, col, crate::theme::palette().bg_elevated);
                    ui.label(
                        RichText::new(format!("{}  →  {}", l.from_label, l.to_label))
                            .size(12.5)
                            .monospace()
                            .color(crate::theme::palette().text_primary),
                    );
                    ui.label(
                        RichText::new(&l.scope)
                            .size(12.0)
                            .color(crate::theme::palette().text_muted),
                    );
                    if let Some(url) = &l.open_url {
                        if ui
                            .button(format!("{} Open", icons::ARROW_SQUARE_OUT))
                            .clicked()
                        {
                            if let Err(err) = open_url(url) {
                                app.set_toast(err, true);
                            }
                        }
                    }
                });
                return;
            }
        }
        if let Some(bid) = app.network_view.selected_blade_id.as_deref() {
            if let Some(b) = topo.blades.iter().find(|b| b.id == bid) {
                let ext: Vec<&PortLink> = topo
                    .links
                    .iter()
                    .filter(|l| {
                        matches!(l.kind, LinkKind::External | LinkKind::Conflict)
                            && l.target_blade_id == b.id
                    })
                    .collect();
                let mesh: Vec<&PortLink> = topo
                    .links
                    .iter()
                    .filter(|l| {
                        l.kind == LinkKind::Internal && NetworkTopology::link_hits_blade(l, &b.id)
                    })
                    .collect();
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(&b.name)
                            .size(13.0)
                            .strong()
                            .color(crate::theme::palette().text_primary),
                    );
                    if b.is_shared_vm {
                        pill_badge(
                            ui,
                            app.i18n.t("network.br0_label"),
                            crate::theme::palette().accent_emerald,
                            crate::theme::palette().accent_emerald_bg,
                        );
                        ui.label(
                            RichText::new(format!("{}  (172.20.0.0/16)", b.vip))
                                .size(11.5)
                                .monospace()
                                .color(crate::theme::palette().accent_emerald),
                        );
                    } else if b.is_isolated_vm {
                        let (fg, bg) = if b.backend.eq_ignore_ascii_case("openvmm") {
                            (
                                crate::theme::palette().accent_sky,
                                crate::theme::palette().accent_sky_bg,
                            )
                        } else {
                            (
                                crate::theme::palette().accent_amber,
                                crate::theme::palette().accent_amber_bg,
                            )
                        };
                        pill_badge(ui, app.i18n.t("network.badge_isolated"), fg, bg);
                        ui.label(
                            RichText::new(&b.backend)
                                .size(11.5)
                                .monospace()
                                .color(crate::theme::palette().text_muted),
                        );
                    }
                });
                ui.add_space(4.0);
                ui.columns(2, |cols| {
                    let ext_len_s = ext.len().to_string();
                    cols[0].label(
                        RichText::new(
                            app.i18n
                                .tf("network.detail.ext_title", &[("count", &ext_len_s)]),
                        )
                        .size(12.0)
                        .strong()
                        .color(crate::theme::palette().accent_blue),
                    );
                    if ext.is_empty() {
                        cols[0].label(
                            RichText::new(app.i18n.t("network.blade.isolated"))
                                .size(12.0)
                                .color(crate::theme::palette().accent_emerald),
                        );
                    } else {
                        for e in ext {
                            cols[0].label(
                                RichText::new(format!("{} → {}", e.from_label, e.to_label))
                                    .size(11.5)
                                    .monospace()
                                    .color(crate::theme::palette().text_secondary),
                            );
                        }
                    }
                    let mesh_len_s = mesh.len().to_string();
                    cols[1].label(
                        RichText::new(
                            app.i18n
                                .tf("network.detail.int_title", &[("count", &mesh_len_s)]),
                        )
                        .size(12.0)
                        .strong()
                        .color(crate::theme::palette().accent_emerald),
                    );
                    if mesh.is_empty() {
                        if b.int_ports.is_empty() {
                            cols[1].label(
                                RichText::new(app.i18n.t("common.none"))
                                    .size(12.0)
                                    .color(crate::theme::palette().text_muted),
                            );
                        } else {
                            let list = b
                                .int_ports
                                .iter()
                                .map(|p| format!(":{p}"))
                                .collect::<Vec<_>>()
                                .join("  ");
                            cols[1].label(
                                RichText::new(format!("Exposed {list}"))
                                    .size(11.5)
                                    .monospace()
                                    .color(crate::theme::palette().text_secondary),
                            );
                        }
                    } else {
                        for m in mesh {
                            cols[1].label(
                                RichText::new(format!("{} → {}", m.from_label, m.to_label))
                                    .size(11.5)
                                    .monospace()
                                    .color(crate::theme::palette().text_secondary),
                            );
                        }
                    }
                });
                return;
            }
        }
        ui.label(
            RichText::new(app.i18n.t("network.detail.hint"))
                .size(12.0)
                .color(crate::theme::palette().text_muted),
        );
    });
}

/// Renders the searchable 5-column port inventory table.
pub fn render_port_table(app: &mut WhpxGuiApp, topo: &NetworkTopology, ui: &mut Ui) {
    let show_exec = !topo.is_remote && app.network_view.show_exec;
    let query = app.network_view.table_search.trim().to_ascii_lowercase();
    let rows: Vec<&PortLink> = topo
        .links
        .iter()
        .filter(|l| topo.link_visible(l, app.network_view.filter, show_exec))
        .filter(|l| {
            query.is_empty()
                || format!(
                    "{} {} {} {} {}",
                    l.slot, l.from_label, l.to_label, l.scope, l.status
                )
                .to_ascii_lowercase()
                .contains(&query)
        })
        .collect();

    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            let rows_len_s = rows.len().to_string();
            ui.label(
                RichText::new(
                    app.i18n
                        .tf("network.table.title", &[("count", &rows_len_s)]),
                )
                .size(13.0)
                .strong()
                .color(crate::theme::palette().text_primary),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut app.network_view.table_search)
                        .hint_text(app.i18n.t("common.search"))
                        .desired_width(180.0),
                );
            });
        });
        ui.add_space(6.0);
        if rows.is_empty() {
            ui.label(
                RichText::new(app.i18n.t("network.table.empty"))
                    .size(12.0)
                    .color(crate::theme::palette().text_muted),
            );
            return;
        }
        egui::Grid::new("network_port_table")
            .num_columns(5)
            .striped(true)
            .spacing([18.0, 6.0])
            .show(ui, |ui| {
                for hk in [
                    "network.table.col.kind",
                    "network.table.col.port",
                    "network.table.col.link",
                    "network.table.col.scope",
                    "network.table.col.status",
                ] {
                    ui.label(
                        RichText::new(app.i18n.t(hk))
                            .size(11.5)
                            .strong()
                            .color(crate::theme::palette().text_muted),
                    );
                }
                ui.end_row();
                for l in rows {
                    let (badge_key, badge_fg, badge_bg) = match l.kind {
                        LinkKind::External => (
                            "network.badge.external",
                            crate::theme::palette().accent_blue,
                            crate::theme::palette().accent_blue_bg,
                        ),
                        LinkKind::Internal => (
                            "network.badge.internal",
                            crate::theme::palette().accent_emerald,
                            crate::theme::palette().accent_emerald_bg,
                        ),
                        LinkKind::Conflict => (
                            "network.badge.conflict",
                            crate::theme::palette().accent_red,
                            crate::theme::palette().accent_red_bg,
                        ),
                        LinkKind::Exec => (
                            "network.badge.exec",
                            crate::theme::palette().accent_amber,
                            crate::theme::palette().accent_amber_bg,
                        ),
                    };
                    let badge_txt = app.i18n.t(badge_key);
                    pill_badge(ui, badge_txt, badge_fg, badge_bg);
                    ui.label(
                        RichText::new(&l.slot)
                            .size(11.5)
                            .monospace()
                            .color(crate::theme::palette().text_primary),
                    );
                    if ui
                        .selectable_label(
                            app.network_view.selected_link_id.as_deref() == Some(l.id.as_str()),
                            format!("{} → {}", l.from_label, l.to_label),
                        )
                        .clicked()
                    {
                        app.network_view.selected_link_id = Some(l.id.clone());
                        app.network_view.selected_blade_id = None;
                        app.network_view.selected_shared_dot = None;
                    }
                    ui.label(
                        RichText::new(badge_txt)
                            .size(11.5)
                            .color(crate::theme::palette().text_secondary),
                    );
                    ui.label(
                        RichText::new(&l.status)
                            .size(11.5)
                            .monospace()
                            .color(link_color(l.kind, &l.status)),
                    );
                    ui.end_row();
                }
            });
    });
}
