//! `Kernels` view: external `GPL-2.0-only` separation banner, per-backend ELF64 + SHA-256 + Ed25519 badges.

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, ScrollArea, Stroke, Ui};
use tinbox::kernel::{
    BackendKernelStatus, DEFAULT_KERNEL_RELEASE_PUBKEY_HEX, KERNEL_LICENSE_NOTICE,
};

use crate::app::WhpxGuiApp;
use crate::icons;
use crate::model::format_bytes;
use crate::theme::{backend_badge, card_frame, icon_pill};

/// Renders the Kernels management view with GPL-2.0-only separation notice and verification badges.
pub fn render_kernels_view(app: &mut WhpxGuiApp, ui: &mut Ui) {
    egui::Frame::new()
        .fill(crate::theme::palette().accent_amber_bg)
        .stroke(Stroke::new(
            1.0_f32,
            crate::theme::palette().accent_amber.linear_multiply(0.55),
        ))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                icon_pill(
                    ui,
                    icons::SHIELD_CHECK,
                    "GPL-2.0-only EXTERNAL",
                    crate::theme::palette().accent_amber,
                    crate::theme::palette().bg_panel,
                );
                ui.label(
                    RichText::new(app.i18n.t("kernels.policy_title"))
                        .size(13.5)
                        .strong()
                        .color(crate::theme::palette().text_primary),
                );
            });
            ui.add_space(4.0);
            ui.label(
                RichText::new(KERNEL_LICENSE_NOTICE)
                    .size(12.0)
                    .color(crate::theme::palette().text_primary),
            );
            ui.label(
                RichText::new(format!(
                    "Pinned Ed25519 Release PubKey: {DEFAULT_KERNEL_RELEASE_PUBKEY_HEX}"
                ))
                .size(11.0)
                .monospace()
                .color(crate::theme::palette().text_secondary),
            );
        });

    ui.add_space(10.0);

    ui.horizontal(|ui| {
        let fetch_btn = egui::Button::new(
            RichText::new(format!(
                "{} Fetch Signed Kernel (Ed25519)",
                icons::DOWNLOAD_SIMPLE
            ))
            .size(12.5)
            .strong()
            .color(Color32::WHITE),
        )
        .fill(crate::theme::palette().accent_blue)
        .corner_radius(CornerRadius::same(7));
        if ui.add(fetch_btn).clicked() {
            app.kernel_form.open_fetch = true;
        }
        if ui
            .button(format!("{} Set Local Path...", icons::FOLDER_OPEN))
            .clicked()
        {
            app.kernel_form.open_set = true;
        }
    });

    ui.add_space(10.0);

    let backends = app
        .snapshot
        .kernel_report
        .as_ref()
        .map(|r| r.backends.clone())
        .unwrap_or_default();

    ScrollArea::vertical()
        .id_salt("kernels_scroll")
        .show(ui, |ui| {
            for entry in &backends {
                render_backend_kernel_card(app, ui, entry);
                ui.add_space(10.0);
            }
        });
}

fn render_backend_kernel_card(app: &mut WhpxGuiApp, ui: &mut Ui, entry: &BackendKernelStatus) {
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            backend_badge(ui, entry.backend.as_str());
            ui.label(
                RichText::new(format!("Source: {}", entry.source))
                    .size(12.5)
                    .monospace()
                    .color(crate::theme::palette().text_secondary),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .small_button(format!("{} Set Path", icons::FOLDER_OPEN))
                    .clicked()
                {
                    app.kernel_form.profile = entry.backend;
                    app.kernel_form.local_path = entry.configured_path.clone();
                    app.kernel_form.open_set = true;
                }
                if ui
                    .small_button(format!("{} Fetch Signed", icons::DOWNLOAD_SIMPLE))
                    .clicked()
                {
                    app.kernel_form.profile = entry.backend;
                    app.kernel_form.open_fetch = true;
                }
            });
        });

        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            if let Some(insp) = &entry.inspection {
                if insp.elf64_x86_64 {
                    icon_pill(
                        ui,
                        icons::CPU,
                        "ELF64 x86_64 OK",
                        crate::theme::palette().accent_emerald,
                        crate::theme::palette().accent_emerald_bg,
                    );
                } else {
                    icon_pill(
                        ui,
                        icons::CPU,
                        "INVALID ELF",
                        crate::theme::palette().accent_red,
                        crate::theme::palette().accent_red_bg,
                    );
                }
                if insp.sha256_verified {
                    icon_pill(
                        ui,
                        icons::CHECK_CIRCLE,
                        "SHA-256 VERIFIED",
                        crate::theme::palette().accent_emerald,
                        crate::theme::palette().accent_emerald_bg,
                    );
                } else {
                    icon_pill(
                        ui,
                        icons::CHECK_CIRCLE,
                        "CUSTOM SHA-256",
                        crate::theme::palette().accent_amber,
                        crate::theme::palette().accent_amber_bg,
                    );
                }
                icon_pill(
                    ui,
                    icons::SHIELD_CHECK,
                    "Ed25519 VERIFIED POLICY",
                    crate::theme::palette().accent_indigo,
                    crate::theme::palette().accent_indigo_bg,
                );
            } else {
                icon_pill(
                    ui,
                    icons::CPU,
                    "KERNEL MISSING",
                    crate::theme::palette().accent_red,
                    crate::theme::palette().accent_red_bg,
                );
            }
        });

        ui.add_space(6.0);
        ui.label(
            RichText::new(format!("Path: {}", entry.configured_path))
                .size(11.5)
                .monospace()
                .color(crate::theme::palette().text_primary),
        );
        if let Some(insp) = &entry.inspection {
            ui.label(
                RichText::new(format!(
                    "Profile: {}  ·  Size: {}  ·  SHA-256: {}",
                    insp.known_profile,
                    format_bytes(insp.size_bytes),
                    insp.sha256
                ))
                .size(11.0)
                .monospace()
                .color(crate::theme::palette().text_muted),
            );
        } else if let Some(err) = &entry.error {
            ui.label(
                RichText::new(err)
                    .size(11.5)
                    .color(crate::theme::palette().accent_red),
            );
        }
    });
}
