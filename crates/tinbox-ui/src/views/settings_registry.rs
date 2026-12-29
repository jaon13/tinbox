//! Settings card for managing local OCI registry credentials without exposing secrets.

use eframe::egui::{self, Color32, CornerRadius, Frame, Margin, RichText, Stroke, Ui};

use crate::app::WhpxGuiApp;
use crate::icons;
use crate::theme::{card_frame, icon_pill, pill_badge, registry_badge, registry_select_chip};
use crate::win_shell::open_url;

const QUICK_REGISTRIES: [&str; 3] = ["docker.io", "ghcr.io", "quay.io"];
const AUTH_SOURCE_URL: &str = "https://github.com/jaon13/tinbox/blob/main/src/oci/auth.rs";

/// Renders the OCI Registry Credentials Settings card.
/// Passwords/tokens are masked via `.password(true)` and never displayed or logged.
pub fn render_registry_credentials_card(app: &mut WhpxGuiApp, ui: &mut Ui) {
    let mut logout_target: Option<String> = None;
    let mut login_submit: Option<(String, String, String)> = None;

    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!(
                    "{} {}",
                    icons::SHIELD_CHECK,
                    app.i18n.t("settings.registry.title")
                ))
                .size(14.5)
                .strong()
                .color(crate::theme::palette().text_primary),
            );
            ui.label(
                RichText::new(format!("· {}", app.i18n.t("settings.registry.sub")))
                    .size(12.0)
                    .color(crate::theme::palette().text_muted),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let count_s = app.registry_login.accounts.len().to_string();
                pill_badge(
                    ui,
                    &app.i18n
                        .tf("settings.registry.count_badge", &[("count", &count_s)]),
                    crate::theme::palette().accent_blue,
                    crate::theme::palette().accent_blue_bg,
                );
            });
        });

        ui.add_space(6.0);
        if app.registry_login.accounts.is_empty() {
            ui.label(
                RichText::new(app.i18n.t("settings.registry.empty"))
                    .size(11.5)
                    .color(crate::theme::palette().text_muted),
            );
        } else {
            for entry in &app.registry_login.accounts {
                ui.horizontal_wrapped(|ui| {
                    registry_badge(ui, &entry.registry);
                    ui.label(
                        RichText::new(&entry.username)
                            .size(11.5)
                            .monospace()
                            .color(crate::theme::palette().text_secondary),
                    );
                    if entry.source == "tinbox" {
                        icon_pill(
                            ui,
                            icons::CHECK_CIRCLE,
                            app.i18n.t("settings.registry.source_tinbox"),
                            crate::theme::palette().accent_emerald,
                            crate::theme::palette().accent_emerald_bg,
                        );
                        let busy = app.registry_login.busy;
                        if ui
                            .add_enabled(
                                !busy,
                                egui::Button::new(
                                    RichText::new(app.i18n.t("settings.registry.logout"))
                                        .color(crate::theme::palette().accent_red),
                                )
                                .small(),
                            )
                            .clicked()
                        {
                            logout_target = Some(entry.registry.clone());
                        }
                    } else {
                        pill_badge(
                            ui,
                            app.i18n.t("settings.registry.source_docker"),
                            crate::theme::palette().text_muted,
                            crate::theme::palette().bg_elevated,
                        );
                    }
                });
                ui.add_space(4.0);
            }
        }

        ui.add_space(8.0);
        ui.separator();
        ui.add_space(6.0);
        ui.label(
            RichText::new(app.i18n.t("settings.registry.signin_heading"))
                .size(12.0)
                .strong()
                .color(crate::theme::palette().text_secondary),
        );
        ui.add_space(4.0);

        egui::Grid::new("registry_login_grid")
            .num_columns(2)
            .spacing([12.0, 8.0])
            .show(ui, |ui| {
                ui.label(
                    RichText::new(app.i18n.t("settings.registry.registry"))
                        .size(11.5)
                        .color(crate::theme::palette().text_muted),
                );
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut app.registry_login.registry)
                            .hint_text("docker.io")
                            .desired_width(180.0),
                    );
                    for preset in QUICK_REGISTRIES {
                        let sel = app
                            .registry_login
                            .registry
                            .trim()
                            .eq_ignore_ascii_case(preset);
                        if registry_select_chip(ui, preset, sel) {
                            app.registry_login.registry = preset.to_owned();
                        }
                    }
                });
                ui.end_row();

                ui.label(
                    RichText::new(app.i18n.t("settings.registry.username"))
                        .size(11.5)
                        .color(crate::theme::palette().text_muted),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut app.registry_login.username)
                        .hint_text(app.i18n.t("settings.registry.username_hint"))
                        .desired_width(280.0),
                );
                ui.end_row();

                ui.label(
                    RichText::new(app.i18n.t("settings.registry.password"))
                        .size(11.5)
                        .color(crate::theme::palette().text_muted),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut app.registry_login.password)
                        .password(true)
                        .hint_text(app.i18n.t("settings.registry.password_hint"))
                        .desired_width(280.0),
                );
                ui.end_row();
            });

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let busy = app.registry_login.busy;
            let can_submit = !busy
                && !app.registry_login.registry.trim().is_empty()
                && !app.registry_login.username.trim().is_empty()
                && !app.registry_login.password.is_empty();
            let btn_text = if busy {
                app.i18n.t("settings.registry.verifying")
            } else {
                app.i18n.t("settings.registry.signin_button")
            };
            let btn = egui::Button::new(
                RichText::new(format!("{} {btn_text}", icons::SHIELD_CHECK))
                    .size(12.0)
                    .strong()
                    .color(Color32::WHITE),
            )
            .fill(crate::theme::palette().accent_blue)
            .corner_radius(CornerRadius::same(7));
            if ui.add_enabled(can_submit, btn).clicked() {
                login_submit = Some((
                    app.registry_login.registry.trim().to_owned(),
                    app.registry_login.username.trim().to_owned(),
                    app.registry_login.password.clone(),
                ));
            }
            ui.label(
                RichText::new(app.i18n.t("settings.registry.secret_hint"))
                    .size(11.0)
                    .color(crate::theme::palette().text_muted),
            );
        });

        ui.add_space(10.0);
        render_registry_trust_panel(app, ui);
    });

    if let Some(reg) = logout_target {
        app.trigger_registry_logout(reg);
    }
    if let Some((reg, user, pass)) = login_submit {
        app.trigger_registry_login(reg, user, pass);
    }
}

fn render_registry_trust_panel(app: &mut WhpxGuiApp, ui: &mut Ui) {
    let p = crate::theme::palette();
    let mut open_src = false;
    Frame::new()
        .fill(p.bg_code)
        .stroke(Stroke::new(1.0_f32, p.border_subtle))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!(
                        "{} {}",
                        icons::SHIELD_CHECK,
                        app.i18n.t("settings.registry.trust_title")
                    ))
                    .size(12.0)
                    .strong()
                    .color(p.accent_emerald),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button(format!(
                            "{} {}",
                            icons::ARROW_SQUARE_OUT,
                            app.i18n.t("settings.registry.view_source")
                        ))
                        .clicked()
                    {
                        open_src = true;
                    }
                });
            });
            ui.add_space(4.0);
            for key in [
                "settings.registry.trust_direct",
                "settings.registry.trust_pat",
                "settings.registry.trust_docker_reuse",
            ] {
                ui.label(
                    RichText::new(format!("• {}", app.i18n.t(key)))
                        .size(11.0)
                        .color(p.text_secondary),
                );
            }
        });
    if open_src {
        if let Err(err) = open_url(AUTH_SOURCE_URL) {
            app.set_toast(format!("Failed opening source URL: {err}"), true);
        }
    }
}
