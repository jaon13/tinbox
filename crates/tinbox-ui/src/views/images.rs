//! `Images` view: direct OCI Pull bar, quick picks, explicit Registry Search, and EROFS table.

use eframe::egui::{self, CornerRadius, Margin, RichText, ScrollArea, Stroke, Ui};

use crate::app::WhpxGuiApp;
use crate::icons;
use crate::model::format_bytes;
use crate::theme::icon_pill;
use crate::views::images_registry::{render_pull_and_presets_card, render_registry_search_card};

/// Renders the Images view (Direct Pull + Quick Picks + Registry Search + Local EROFS table).
pub fn render_images_view(app: &mut WhpxGuiApp, ui: &mut Ui) {
    render_pull_and_presets_card(app, ui);
    ui.add_space(10.0);
    render_registry_search_card(app, ui);
    ui.add_space(10.0);

    egui::Frame::new()
        .fill(crate::theme::palette().bg_panel)
        .stroke(Stroke::new(1.0_f32, crate::theme::palette().border_subtle))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_min_height(ui.available_height());
            let count_s = app.snapshot.images.len().to_string();
            ui.label(
                RichText::new(format!(
                    "{} {}",
                    icons::DISC,
                    app.i18n.tf("images.local.title", &[("count", &count_s)])
                ))
                .size(14.5)
                .strong()
                .color(crate::theme::palette().text_primary),
            );
            ui.add_space(8.0);

            let images = app.snapshot.images.clone();
            if images.is_empty() {
                ui.label(
                    RichText::new(app.i18n.t("images.empty"))
                        .color(crate::theme::palette().text_muted),
                );
                return;
            }

            ScrollArea::vertical()
                .id_salt("images_table_scroll")
                .show(ui, |ui| {
                    egui::Grid::new("images_erofs_grid")
                        .striped(true)
                        .spacing([18.0, 10.0])
                        .show(ui, |ui| {
                            for hdr_key in [
                                "images.col.reference",
                                "images.col.size",
                                "images.col.inodes",
                                "images.col.digest",
                                "images.col.init",
                                "images.col.actions",
                            ] {
                                ui.label(
                                    RichText::new(app.i18n.t(hdr_key))
                                        .size(12.0)
                                        .strong()
                                        .color(crate::theme::palette().text_secondary),
                                );
                            }
                            ui.end_row();

                            for img in &images {
                                ui.label(
                                    RichText::new(&img.reference)
                                        .size(12.5)
                                        .strong()
                                        .color(crate::theme::palette().text_primary),
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "{} KiB ({})",
                                        img.erofs_size_bytes / 1024,
                                        format_bytes(img.erofs_size_bytes)
                                    ))
                                    .size(12.0)
                                    .monospace()
                                    .color(crate::theme::palette().text_primary),
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "{} / {}",
                                        img.inode_count, img.block_count
                                    ))
                                    .size(12.0)
                                    .monospace()
                                    .color(crate::theme::palette().text_secondary),
                                );
                                let short_digest: String =
                                    img.erofs_sha256.chars().take(16).collect();
                                ui.label(
                                    RichText::new(format!("sha256:{short_digest}..."))
                                        .size(11.5)
                                        .monospace()
                                        .color(crate::theme::palette().text_muted),
                                );
                                if img.init_injected {
                                    icon_pill(
                                        ui,
                                        icons::CHECK_CIRCLE,
                                        app.i18n.t("images.init_ok"),
                                        crate::theme::palette().accent_emerald,
                                        crate::theme::palette().accent_emerald_bg,
                                    );
                                } else {
                                    ui.label(
                                        RichText::new("-")
                                            .color(crate::theme::palette().text_muted),
                                    );
                                }
                                ui.horizontal(|ui| {
                                    if ui
                                        .small_button(format!(
                                            "{} {}",
                                            icons::PLAY,
                                            app.i18n.t("images.action.run")
                                        ))
                                        .clicked()
                                    {
                                        app.new_container_form.image = img.reference.clone();
                                        app.new_container_form.isolate = false;
                                        app.new_container_form.cmd.clear();
                                        app.new_container_form.open = true;
                                    }
                                    let rmi_btn = egui::Button::new(
                                        RichText::new(format!(
                                            "{} {}",
                                            icons::TRASH,
                                            app.i18n.t("images.action.remove")
                                        ))
                                        .size(11.5)
                                        .color(crate::theme::palette().accent_red),
                                    )
                                    .fill(crate::theme::palette().accent_red_bg);
                                    if ui.add(rmi_btn).clicked() {
                                        app.trigger_remove_image(img.reference.clone());
                                    }
                                });
                                ui.end_row();
                            }
                        });
                });
        });
}
