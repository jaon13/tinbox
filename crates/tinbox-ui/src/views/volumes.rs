//! `Volumes & Storage` view: disk usage cards, create volume form, prune controls, and volume table.

use std::path::Path;

use eframe::egui::{self, Color32, CornerRadius, RichText, ScrollArea, Ui};

use crate::app::WhpxGuiApp;
use crate::icons;
use crate::model::format_bytes;
use crate::ops_storage::{lock_storage_ui, StorageSummaryView, VolumeItemView};
use crate::theme::{card_frame, palette, pill_badge};
use crate::win_shell::open_in_explorer;

/// Renders the `Volumes & Storage` view.
pub fn render_volumes_view(app: &mut WhpxGuiApp, ui: &mut Ui) {
    let (summary, volumes, loaded, busy) = {
        let ctrl = lock_storage_ui();
        (
            ctrl.summary.clone(),
            ctrl.volumes.clone(),
            ctrl.loaded,
            ctrl.busy,
        )
    };
    if !loaded {
        app.trigger_poll_storage();
    }

    ScrollArea::vertical()
        .id_salt("volumes_view_scroll")
        .show(ui, |ui| {
            render_header_bar(app, ui, &summary, busy);
            ui.add_space(10.0);
            render_summary_cards(app, ui, &summary);
            ui.add_space(10.0);
            render_actions_row(app, ui, busy);
            ui.add_space(10.0);
            render_volumes_table(app, ui, &volumes, busy);
        });
}

fn render_header_bar(app: &mut WhpxGuiApp, ui: &mut Ui, summary: &StorageSummaryView, busy: bool) {
    let p = palette();
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("{} {}", icons::DISC, app.i18n.t("volumes.title")))
                .size(15.5)
                .strong()
                .color(p.text_primary),
        );
        let source_key = if summary.from_cli {
            "volumes.source.cli"
        } else {
            "volumes.source.local"
        };
        pill_badge(
            ui,
            app.i18n.t(source_key),
            if summary.from_cli {
                p.accent_emerald
            } else {
                p.accent_sky
            },
            if summary.from_cli {
                p.accent_emerald_bg
            } else {
                p.accent_sky_bg
            },
        );
        if busy {
            pill_badge(
                ui,
                app.i18n.t("volumes.busy"),
                p.accent_amber,
                p.accent_amber_bg,
            );
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .button(format!(
                    "{} {}",
                    icons::ARROWS_CLOCKWISE,
                    app.i18n.t("common.refresh")
                ))
                .clicked()
            {
                app.trigger_poll_storage();
            }
            let reclaim_s = format_bytes(summary.reclaimable_bytes);
            ui.label(
                RichText::new(app.i18n.tf("volumes.reclaimable", &[("bytes", &reclaim_s)]))
                    .size(12.0)
                    .monospace()
                    .color(p.accent_amber),
            );
            let total_s = format_bytes(summary.total_bytes);
            ui.label(
                RichText::new(app.i18n.tf("volumes.total", &[("bytes", &total_s)]))
                    .size(12.0)
                    .monospace()
                    .color(p.text_secondary),
            );
        });
    });
}

fn render_summary_cards(app: &WhpxGuiApp, ui: &mut Ui, summary: &StorageSummaryView) {
    let p = palette();
    let specs = [
        (
            "volumes.card.images",
            summary.images.bytes,
            summary.images.count,
            icons::HARD_DRIVES,
            p.accent_blue,
            p.accent_blue_bg,
        ),
        (
            "volumes.card.volumes",
            summary.volumes.bytes,
            summary.volumes.count,
            icons::DISC,
            p.accent_emerald,
            p.accent_emerald_bg,
        ),
        (
            "volumes.card.gpu_vhdx",
            summary.gpu_volumes.bytes,
            summary.gpu_volumes.count,
            icons::CPU,
            p.accent_sky,
            p.accent_sky_bg,
        ),
        (
            "volumes.card.stopped",
            summary.containers_stopped.bytes,
            summary.containers_stopped.count,
            icons::CUBE,
            p.accent_amber,
            p.accent_amber_bg,
        ),
    ];

    ui.columns(4, |cols| {
        for (idx, (label_key, bytes, count, icon, fg, bg)) in specs.into_iter().enumerate() {
            card_frame().show(&mut cols[idx], |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    pill_badge(ui, icon, fg, bg);
                    ui.label(
                        RichText::new(app.i18n.t(label_key))
                            .size(12.0)
                            .strong()
                            .color(p.text_secondary),
                    );
                });
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format_bytes(bytes))
                        .size(18.0)
                        .strong()
                        .monospace()
                        .color(p.text_primary),
                );
                let count_s = count.to_string();
                ui.label(
                    RichText::new(app.i18n.tf("volumes.card.items", &[("count", &count_s)]))
                        .size(11.0)
                        .color(p.text_muted),
                );
            });
        }
    });
}

fn render_actions_row(app: &mut WhpxGuiApp, ui: &mut Ui, busy: bool) {
    let p = palette();
    let mut create_req: Option<(String, u64)> = None;
    let mut prune_req: Option<bool> = None;

    ui.columns(2, |cols| {
        card_frame().show(&mut cols[0], |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(format!(
                    "{} {}",
                    icons::PLUS,
                    app.i18n.t("volumes.create.title")
                ))
                .size(13.0)
                .strong()
                .color(p.text_primary),
            );
            ui.add_space(6.0);
            let mut ctrl = lock_storage_ui();
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut ctrl.create_name)
                        .hint_text(app.i18n.t("volumes.create.name_hint"))
                        .desired_width((ui.available_width() - 180.0).max(110.0)),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut ctrl.create_size_mib)
                        .hint_text("128")
                        .desired_width(64.0),
                );
                ui.label(RichText::new("MiB").size(11.5).color(p.text_muted));
                let btn = egui::Button::new(
                    RichText::new(app.i18n.t("volumes.create.button"))
                        .size(12.0)
                        .strong()
                        .color(Color32::WHITE),
                )
                .fill(p.accent_blue)
                .corner_radius(CornerRadius::same(7));
                if ui.add_enabled(!busy, btn).clicked() {
                    let name = ctrl.create_name.trim().to_owned();
                    let size_res = ctrl.create_size_mib.trim().parse::<u64>();
                    drop(ctrl);
                    match size_res {
                        Ok(sz) if sz > 0 && !name.is_empty() => create_req = Some((name, sz)),
                        Ok(_) => {
                            let msg = app.i18n.t("volumes.create.invalid").to_owned();
                            app.set_toast(msg, true);
                        }
                        Err(_) => {
                            let msg = app.i18n.t("volumes.create.invalid").to_owned();
                            app.set_toast(msg, true);
                        }
                    }
                }
            });
        });

        card_frame().show(&mut cols[1], |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(format!(
                    "{} {}",
                    icons::TRASH,
                    app.i18n.t("volumes.prune.title")
                ))
                .size(13.0)
                .strong()
                .color(p.text_primary),
            );
            ui.add_space(6.0);
            let mut ctrl = lock_storage_ui();
            ui.horizontal(|ui| {
                ui.checkbox(
                    &mut ctrl.prune_include_volumes,
                    app.i18n.t("volumes.prune.include_volumes"),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let btn = egui::Button::new(
                        RichText::new(format!(
                            "{} {}",
                            icons::TRASH,
                            app.i18n.t("volumes.prune.button")
                        ))
                        .size(12.0)
                        .strong()
                        .color(Color32::WHITE),
                    )
                    .fill(p.accent_red)
                    .corner_radius(CornerRadius::same(7));
                    if ui.add_enabled(!busy, btn).clicked() {
                        prune_req = Some(ctrl.prune_include_volumes);
                    }
                });
            });
        });
    });

    if let Some((name, size_mib)) = create_req {
        app.trigger_create_volume(name, size_mib);
    }
    if let Some(include_vols) = prune_req {
        app.trigger_prune_system(include_vols);
    }
}

fn render_volumes_table(app: &mut WhpxGuiApp, ui: &mut Ui, volumes: &[VolumeItemView], busy: bool) {
    let p = palette();
    let mut remove_name: Option<String> = None;
    let mut open_dir: Option<String> = None;

    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        let count_s = volumes.len().to_string();
        ui.label(
            RichText::new(app.i18n.tf("volumes.table.title", &[("count", &count_s)]))
                .size(14.0)
                .strong()
                .color(p.text_primary),
        );
        ui.add_space(8.0);

        if volumes.is_empty() {
            ui.label(
                RichText::new(app.i18n.t("volumes.empty"))
                    .size(12.5)
                    .color(p.text_muted),
            );
            return;
        }

        ScrollArea::horizontal()
            .id_salt("volumes_grid_hscroll")
            .show(ui, |ui| {
                egui::Grid::new("volumes_list_grid")
                    .striped(true)
                    .spacing([18.0, 9.0])
                    .show(ui, |ui| {
                        for key in [
                            "volumes.col.name",
                            "volumes.col.type",
                            "volumes.col.size",
                            "volumes.col.status",
                            "volumes.col.path",
                            "volumes.col.actions",
                        ] {
                            ui.label(
                                RichText::new(app.i18n.t(key))
                                    .size(12.0)
                                    .strong()
                                    .color(p.text_secondary),
                            );
                        }
                        ui.end_row();

                        for vol in volumes {
                            ui.label(
                                RichText::new(&vol.name)
                                    .size(12.5)
                                    .strong()
                                    .color(p.text_primary),
                            );
                            let (type_fg, type_bg) = if vol.kind.eq_ignore_ascii_case("vhdx") {
                                (p.accent_amber, p.accent_amber_bg)
                            } else {
                                (p.accent_sky, p.accent_sky_bg)
                            };
                            pill_badge(ui, &vol.kind, type_fg, type_bg);
                            ui.label(
                                RichText::new(format_bytes(vol.size_bytes))
                                    .size(12.0)
                                    .monospace()
                                    .color(p.text_primary),
                            );
                            if let Some(ctr) = &vol.in_use_by {
                                pill_badge(
                                    ui,
                                    &app.i18n.tf("volumes.status.in_use", &[("ctr", ctr)]),
                                    p.accent_emerald,
                                    p.accent_emerald_bg,
                                );
                            } else {
                                let st_key = if vol.kind.eq_ignore_ascii_case("vhdx") {
                                    "volumes.status.vhdx"
                                } else {
                                    "volumes.status.ready"
                                };
                                pill_badge(ui, app.i18n.t(st_key), p.text_secondary, p.bg_elevated);
                            }
                            ui.label(
                                RichText::new(&vol.path)
                                    .size(11.0)
                                    .monospace()
                                    .color(p.text_muted),
                            );
                            ui.horizontal(|ui| {
                                if ui
                                    .small_button(icons::FOLDER_OPEN)
                                    .on_hover_text(app.i18n.t("volumes.action.open_dir"))
                                    .clicked()
                                {
                                    open_dir = Some(vol.path.clone());
                                }
                                if vol.removable
                                    && ui
                                        .add_enabled(
                                            !busy && vol.in_use_by.is_none(),
                                            egui::Button::new(
                                                RichText::new(format!(
                                                    "{} {}",
                                                    icons::TRASH,
                                                    app.i18n.t("common.delete")
                                                ))
                                                .size(11.5)
                                                .color(p.accent_red),
                                            ),
                                        )
                                        .clicked()
                                {
                                    remove_name = Some(vol.name.clone());
                                }
                            });
                            ui.end_row();
                        }
                    });
            });
    });

    if let Some(path_str) = open_dir {
        let dir = Path::new(&path_str)
            .parent()
            .unwrap_or_else(|| Path::new(&path_str));
        if let Err(err) = open_in_explorer(dir) {
            app.set_toast(err, true);
        }
    }
    if let Some(name) = remove_name {
        app.trigger_remove_volume(name, false);
    }
}
