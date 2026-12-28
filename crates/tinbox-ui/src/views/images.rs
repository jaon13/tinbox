//! `Images` view: OCI Pull bar, Build Dockerfile dialog trigger, and EROFS image table.

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, ScrollArea, Stroke, Ui};

use crate::app::WhpxGuiApp;
use crate::icons;
use crate::model::format_bytes;
use crate::theme::{
    card_frame, icon_pill, ACCENT_BLUE, ACCENT_EMERALD, ACCENT_EMERALD_BG, ACCENT_RED,
    ACCENT_RED_BG, BG_PANEL, BORDER_SUBTLE, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY,
};

/// Renders the Images view (Pull bar + Build button + EROFS table).
pub fn render_images_view(app: &mut WhpxGuiApp, ui: &mut Ui) {
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("{} OCI Image Pull", icons::DOWNLOAD_SIMPLE))
                    .size(13.5)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            ui.add(
                egui::TextEdit::singleline(&mut app.pull_image_input)
                    .hint_text("alpine:latest, busybox:latest, ghcr.io/...")
                    .desired_width(280.0),
            );
            let pull_btn = egui::Button::new(
                RichText::new(format!("{} Pull & Build EROFS", icons::DOWNLOAD_SIMPLE))
                    .size(12.5)
                    .strong()
                    .color(Color32::WHITE),
            )
            .fill(ACCENT_BLUE)
            .corner_radius(CornerRadius::same(7));
            if ui.add(pull_btn).clicked() && !app.pull_image_input.trim().is_empty() {
                let reference = app.pull_image_input.trim().to_owned();
                app.trigger_pull_image(reference);
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button(format!("{} Build Dockerfile...", icons::HAMMER))
                    .clicked()
                {
                    app.build_image_form.open = true;
                }
            });
        });
    });

    ui.add_space(10.0);

    egui::Frame::new()
        .fill(BG_PANEL)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_min_height(ui.available_height());
            ui.label(
                RichText::new(format!(
                    "{} Local EROFS Images (.cache/images/) — {}",
                    icons::DISC,
                    app.snapshot.images.len()
                ))
                .size(14.5)
                .strong()
                .color(TEXT_PRIMARY),
            );
            ui.add_space(8.0);

            let images = app.snapshot.images.clone();
            if images.is_empty() {
                ui.label(
                    RichText::new(
                        "로컬 EROFS 이미지가 없습니다. 위에서 alpine:latest 등을 Pull 하세요.",
                    )
                    .color(TEXT_MUTED),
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
                            for hdr in [
                                "Reference",
                                "EROFS Size",
                                "Inodes / Blocks",
                                "SHA-256 Digest",
                                "Init",
                                "Actions",
                            ] {
                                ui.label(
                                    RichText::new(hdr).size(12.0).strong().color(TEXT_SECONDARY),
                                );
                            }
                            ui.end_row();

                            for img in &images {
                                ui.label(
                                    RichText::new(&img.reference)
                                        .size(12.5)
                                        .strong()
                                        .color(TEXT_PRIMARY),
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "{} KiB ({})",
                                        img.erofs_size_bytes / 1024,
                                        format_bytes(img.erofs_size_bytes)
                                    ))
                                    .size(12.0)
                                    .monospace()
                                    .color(TEXT_PRIMARY),
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "{} inodes / {} blks",
                                        img.inode_count, img.block_count
                                    ))
                                    .size(12.0)
                                    .monospace()
                                    .color(TEXT_SECONDARY),
                                );
                                let short_digest: String =
                                    img.erofs_sha256.chars().take(16).collect();
                                ui.label(
                                    RichText::new(format!("sha256:{short_digest}..."))
                                        .size(11.5)
                                        .monospace()
                                        .color(TEXT_MUTED),
                                );
                                if img.init_injected {
                                    icon_pill(
                                        ui,
                                        icons::CHECK_CIRCLE,
                                        "init OK",
                                        ACCENT_EMERALD,
                                        ACCENT_EMERALD_BG,
                                    );
                                } else {
                                    ui.label(RichText::new("-").color(TEXT_MUTED));
                                }
                                ui.horizontal(|ui| {
                                    if ui.small_button(format!("{} Run", icons::PLAY)).clicked() {
                                        app.new_container_form.image = img.reference.clone();
                                        app.new_container_form.open = true;
                                    }
                                    let rmi_btn = egui::Button::new(
                                        RichText::new(format!("{} rmi", icons::TRASH))
                                            .size(11.5)
                                            .color(ACCENT_RED),
                                    )
                                    .fill(ACCENT_RED_BG);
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
