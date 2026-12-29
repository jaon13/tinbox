//! `Snapshots` view: `.cache/snapshots/` OpenVMM template list + Save & Instant Restore (~33-46 ms).

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, ScrollArea, Stroke, Ui};

use crate::app::WhpxGuiApp;
use crate::icons;
use crate::model::{format_bytes, SnapshotEntry};
use crate::theme::{card_frame, icon_pill};
use crate::win_shell::open_in_explorer;

/// Renders the Snapshots view with save toolbar, immutable template cards, and restore metrics.
pub fn render_snapshots_view(app: &mut WhpxGuiApp, ui: &mut Ui) {
    render_save_bar(app, ui);
    ui.add_space(10.0);

    if let Some(rep) = app.snapshot_view.last_restore.clone() {
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                icon_pill(
                    ui,
                    icons::SHIELD_CHECK,
                    "RESTORE VERIFIED",
                    crate::theme::palette().accent_emerald,
                    crate::theme::palette().accent_emerald_bg,
                );
                ui.label(
                    RichText::new(format!(
                        "Snapshot '{}' restored in {:.1} ms (first TX {:.1} ms, total {:.1} ms, SHA-256 unchanged: {})",
                        rep.snapshot_id,
                        rep.restore_vm_ms,
                        rep.first_post_restore_tx_ms,
                        rep.total_wall_ms,
                        rep.template_memory_sha256_unchanged
                    ))
                    .size(12.0)
                    .monospace()
                    .color(crate::theme::palette().text_primary),
                );
            });
        });
        ui.add_space(10.0);
    }

    egui::Frame::new()
        .fill(crate::theme::palette().bg_panel)
        .stroke(Stroke::new(1.0_f32, crate::theme::palette().border_subtle))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_min_height(ui.available_height());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!(
                        "{} OpenVMM Snapshot Templates (.cache/snapshots/) — {}",
                        icons::CAMERA,
                        app.snapshot.snapshots.len()
                    ))
                    .size(14.5)
                    .strong()
                    .color(crate::theme::palette().text_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    icon_pill(
                        ui,
                        icons::SHIELD_CHECK,
                        "IMMUTABLE TEMPLATE CLONE",
                        crate::theme::palette().accent_indigo,
                        crate::theme::palette().accent_indigo_bg,
                    );
                });
            });
            ui.add_space(10.0);

            let items = app.snapshot.snapshots.clone();
            if items.is_empty() {
                ui.add_space(36.0);
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new(app.i18n.t("snapshots.empty"))
                            .size(13.5)
                            .color(crate::theme::palette().text_muted),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(app.i18n.t("snapshots.empty_hint"))
                            .size(12.0)
                            .color(crate::theme::palette().text_muted),
                    );
                });
                return;
            }

            ScrollArea::vertical()
                .id_salt("snapshots_list_scroll")
                .show(ui, |ui| {
                    for snap in &items {
                        render_snapshot_card(app, ui, snap);
                        ui.add_space(10.0);
                    }
                });
        });
}

fn render_save_bar(app: &mut WhpxGuiApp, ui: &mut Ui) {
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(
                    app.i18n
                        .tf("snapshots.title", &[("icon", icons::FLOPPY_DISK)]),
                )
                .size(13.5)
                .strong()
                .color(crate::theme::palette().text_primary),
            );
            ui.separator();
            ui.label(
                RichText::new("Image:")
                    .size(12.0)
                    .color(crate::theme::palette().text_secondary),
            );
            ui.add(
                egui::TextEdit::singleline(&mut app.snapshot_view.new_image_ref)
                    .desired_width(150.0),
            );
            ui.label(
                RichText::new("vCPU:")
                    .size(12.0)
                    .color(crate::theme::palette().text_secondary),
            );
            ui.add(egui::DragValue::new(&mut app.snapshot_view.new_cpus).range(1..=4));
            ui.label(
                RichText::new("RAM (MiB):")
                    .size(12.0)
                    .color(crate::theme::palette().text_secondary),
            );
            ui.add(
                egui::DragValue::new(&mut app.snapshot_view.new_memory_mib)
                    .range(128..=1024)
                    .speed(64),
            );

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let save_btn = egui::Button::new(
                    RichText::new(format!("{} Save Snapshot", icons::FLOPPY_DISK))
                        .size(12.5)
                        .strong()
                        .color(Color32::WHITE),
                )
                .fill(crate::theme::palette().accent_blue)
                .corner_radius(CornerRadius::same(7));
                if ui.add(save_btn).clicked() {
                    app.trigger_save_snapshot(
                        app.snapshot_view.new_image_ref.trim().to_owned(),
                        app.snapshot_view.new_cpus,
                        app.snapshot_view.new_memory_mib,
                    );
                }
            });
        });
    });
}

fn render_snapshot_card(app: &mut WhpxGuiApp, ui: &mut Ui, snap: &SnapshotEntry) {
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("{}  {}", icons::CAMERA, snap.name))
                    .size(14.5)
                    .strong()
                    .color(crate::theme::palette().text_primary),
            );
            if let Some(meta) = &snap.meta {
                icon_pill(
                    ui,
                    icons::CPU,
                    &format!("{} vCPU · {} MiB", meta.cpus, meta.memory_mib),
                    crate::theme::palette().accent_sky,
                    crate::theme::palette().accent_sky_bg,
                );
            }
            if snap.sha256_present {
                icon_pill(
                    ui,
                    icons::SHIELD_CHECK,
                    "SHA-256 VERIFIED",
                    crate::theme::palette().accent_emerald,
                    crate::theme::palette().accent_emerald_bg,
                );
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let restore_btn = egui::Button::new(
                    RichText::new(format!(
                        "{} Instant Restore (~33-46 ms)",
                        icons::CLOCK_COUNTER_CLOCKWISE
                    ))
                    .size(12.0)
                    .strong()
                    .color(Color32::WHITE),
                )
                .fill(crate::theme::palette().accent_emerald.linear_multiply(0.8))
                .corner_radius(CornerRadius::same(7));
                if ui.add(restore_btn).clicked() {
                    app.trigger_restore_snapshot(snap.dir.clone());
                }
                if ui
                    .small_button(format!("{} Folder", icons::FOLDER_OPEN))
                    .clicked()
                {
                    if let Err(err) = open_in_explorer(&snap.dir) {
                        app.set_toast(err, true);
                    }
                }
            });
        });

        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!(
                    "manifest.bin: {}   ·   state.bin: {}   ·   memory.bin: {}   ·   Total: {}",
                    format_bytes(snap.manifest_bytes),
                    format_bytes(snap.state_bytes),
                    format_bytes(snap.memory_bytes),
                    format_bytes(snap.total_bytes)
                ))
                .size(11.5)
                .monospace()
                .color(crate::theme::palette().text_secondary),
            );
        });

        if let Some(meta) = &snap.meta {
            ui.add_space(4.0);
            let short_sha: String = meta.memory_sha256.chars().take(24).collect();
            ui.label(
                RichText::new(format!(
                    "Image: {}  |  Created: {}  |  Save: {:.1} ms  |  memory.bin SHA-256: {}...",
                    meta.image_ref, meta.created_at_utc, meta.save_ms, short_sha
                ))
                .size(11.0)
                .monospace()
                .color(crate::theme::palette().text_muted),
            );
        }
    });
}
