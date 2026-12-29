//! Settings card for optional network fast-path toggles and OpenVMM external NIC mode.

use eframe::egui::{self, RichText, Ui};
use tinbox::settings::OpenVmmNetMode;

use crate::app::WhpxGuiApp;
use crate::icons;
use crate::theme::{
    card_frame, pill_badge, ACCENT_SKY, ACCENT_SKY_BG, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY,
};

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
                .color(TEXT_PRIMARY),
            );
            ui.label(
                RichText::new(format!("· {}", app.i18n.t("settings.net.sub")))
                    .size(12.0)
                    .color(TEXT_MUTED),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                pill_badge(
                    ui,
                    app.i18n.t("settings.net.badge"),
                    ACCENT_SKY,
                    ACCENT_SKY_BG,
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

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(app.i18n.t("settings.net.openvmm_mode"))
                    .size(12.0)
                    .color(TEXT_SECONDARY),
            );
            let mode_label = match app.settings.net_tuning.openvmm_net_mode {
                OpenVmmNetMode::Consomme => "consomme",
                OpenVmmNetMode::KernelVmnic => "kernel-vmnic",
                OpenVmmNetMode::Dio => "dio",
            };
            egui::ComboBox::from_id_salt("tinbox_openvmm_net_mode")
                .width(170.0)
                .selected_text(mode_label)
                .show_ui(ui, |ui| {
                    for (val, label) in [
                        (OpenVmmNetMode::Consomme, "consomme (no admin)"),
                        (OpenVmmNetMode::KernelVmnic, "kernel-vmnic (Hyper-V)"),
                        (OpenVmmNetMode::Dio, "dio"),
                    ] {
                        if ui
                            .selectable_value(
                                &mut app.settings.net_tuning.openvmm_net_mode,
                                val,
                                label,
                            )
                            .changed()
                        {
                            changed = true;
                        }
                    }
                });
        });
    });

    if changed {
        app.apply_and_save_settings(false);
    }
}
