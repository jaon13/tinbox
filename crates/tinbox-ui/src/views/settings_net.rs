//! Settings card for optional network fast-path toggles.

use eframe::egui::{self, RichText, Ui};

use crate::app::WhpxGuiApp;
use crate::icons;
use crate::theme::{card_frame, pill_badge};

/// Renders the Network Performance & Fast-Path Tuning card inside Settings.
pub fn render_net_tuning_card(app: &mut WhpxGuiApp, ui: &mut Ui) {
    let mut changed = false;

    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!(
                    "{} {}",
                    icons::LIGHTNING,
                    app.i18n.t("settings.net.title")
                ))
                .size(14.5)
                .strong()
                .color(crate::theme::palette().text_primary),
            );
            ui.label(
                RichText::new(format!("· {}", app.i18n.t("settings.net.sub")))
                    .size(12.0)
                    .color(crate::theme::palette().text_muted),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                pill_badge(
                    ui,
                    app.i18n.t("settings.net.badge"),
                    crate::theme::palette().accent_sky,
                    crate::theme::palette().accent_sky_bg,
                );
            });
        });

        ui.add_space(6.0);
        if ui
            .checkbox(
                &mut app.settings.net_tuning.openvmm_vsock_fwd,
                app.i18n.t("settings.net.openvmm_vsock_fwd"),
            )
            .changed()
        {
            changed = true;
        }
        if ui
            .checkbox(
                &mut app.settings.net_tuning.virtio_net_fast_path,
                app.i18n.t("settings.net.virtio_net_fast"),
            )
            .changed()
        {
            changed = true;
        }
        if ui
            .checkbox(
                &mut app.settings.net_tuning.virtio_net_jumbo_mtu,
                app.i18n.t("settings.net.virtio_net_jumbo"),
            )
            .changed()
        {
            changed = true;
        }
        if ui
            .checkbox(
                &mut app.settings.net_tuning.virtio_vsock_fast_path,
                app.i18n.t("settings.net.virtio_vsock_fast"),
            )
            .changed()
        {
            changed = true;
        }
    });

    if changed {
        app.apply_and_save_settings(false);
    }
}
