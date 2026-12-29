//! OrbStack-style `Settings` view: Language, System Tray & Startup, Auto-Restart Watchdog,
//! Docker Pipe API, and Remote SSH Docker Hosts.

use eframe::egui::{self, CornerRadius, Frame, Margin, RichText, ScrollArea, Stroke, Ui};
use tinbox::win_pipe::{DEFAULT_TINBOX_PIPE, DOCKER_COMPAT_PIPE};

use crate::app::WhpxGuiApp;
use crate::autostart::{is_autostart_enabled, RUN_SUBKEY, RUN_VALUE_NAME};
use crate::background::BackgroundStatus;
use crate::icons;
use crate::theme::{card_frame, code_frame, icon_pill, pill_badge};
use crate::views::settings_appearance::{
    card_belongs_to_tab, compute_settings_visibility, render_language_card,
    render_settings_empty_state, render_settings_search_bar, render_theme_card,
};
use crate::views::settings_net::render_net_tuning_card;
use crate::views::settings_registry::render_registry_credentials_card;
use crate::views::settings_remote::render_remote_hosts_card;
use crate::views::settings_vm::render_shared_vm_card;

/// Renders the searchable OrbStack Settings workspace.
pub fn render_settings_view(app: &mut WhpxGuiApp, ui: &mut Ui) {
    let status = app.background.status_snapshot();
    let is_searching = !app.settings_search.trim().is_empty();
    let query_match = compute_settings_visibility(app);
    let total = query_match.len();
    let matched = query_match.iter().filter(|&&v| v).count();
    let mut show = query_match;
    if !is_searching {
        for (idx, slot) in show.iter_mut().enumerate() {
            *slot = card_belongs_to_tab(idx, app.settings_tab);
        }
    }

    render_settings_search_bar(app, ui, matched, total);
    ui.add_space(10.0);

    ScrollArea::vertical()
        .id_salt("settings_view_scroll")
        .show(ui, |ui| {
            if matched == 0 {
                render_settings_empty_state(app, ui);
                return;
            }
            let mut rendered = false;
            for (idx, visible) in show.into_iter().enumerate() {
                if !visible {
                    continue;
                }
                if rendered {
                    ui.add_space(10.0);
                }
                rendered = true;
                match idx {
                    0 => render_language_card(app, ui),
                    1 => render_theme_card(app, ui),
                    2 => render_shared_vm_card(app, ui),
                    3 => render_registry_credentials_card(app, ui),
                    4 => render_tray_startup_card(app, ui),
                    5 => render_watchdog_card(app, ui, &status),
                    6 => render_docker_api_card(app, ui, &status),
                    7 => render_net_tuning_card(app, ui),
                    8 => render_remote_hosts_card(app, ui),
                    _ => {}
                }
            }
        });
}

fn render_card_header(
    ui: &mut Ui,
    icon: &str,
    title: &str,
    sub: &str,
    right: impl FnOnce(&mut Ui),
) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("{icon} {title}"))
                .size(14.5)
                .strong()
                .color(crate::theme::palette().text_primary),
        );
        ui.label(
            RichText::new(format!("· {sub}"))
                .size(12.0)
                .color(crate::theme::palette().text_muted),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), right);
    });
}

fn render_tray_startup_card(app: &mut WhpxGuiApp, ui: &mut Ui) {
    let mut settings_changed = false;
    let mut autostart_changed = false;

    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        render_card_header(
            ui,
            icons::ROCKET_LAUNCH,
            app.i18n.t("settings.tray.title"),
            app.i18n.t("settings.tray.sub"),
            |ui| {
                if app.tray.is_some() {
                    icon_pill(
                        ui,
                        icons::CHECK_CIRCLE,
                        app.i18n.t("settings.tray.active"),
                        crate::theme::palette().accent_emerald,
                        crate::theme::palette().accent_emerald_bg,
                    );
                } else {
                    pill_badge(
                        ui,
                        app.i18n.t("settings.tray.disabled"),
                        crate::theme::palette().text_muted,
                        crate::theme::palette().bg_elevated,
                    );
                }
            },
        );

        ui.add_space(6.0);
        if ui
            .checkbox(
                &mut app.settings.minimize_to_tray,
                app.i18n.t("settings.tray.minimize"),
            )
            .changed()
        {
            settings_changed = true;
        }
        if ui
            .checkbox(
                &mut app.settings.start_with_windows,
                app.i18n.t("settings.tray.autostart"),
            )
            .changed()
        {
            settings_changed = true;
            autostart_changed = true;
        }
        if ui
            .checkbox(
                &mut app.settings.start_minimized,
                app.i18n.t("settings.tray.start_min"),
            )
            .changed()
        {
            settings_changed = true;
            if app.settings.start_with_windows {
                autostart_changed = true;
            }
        }

        ui.add_space(4.0);
        egui::CollapsingHeader::new(app.i18n.t("settings.tech_details"))
            .id_salt("settings_tray_tech")
            .default_open(false)
            .show(ui, |ui| {
                let reg_state = if is_autostart_enabled() {
                    app.i18n.t("settings.tray.registered")
                } else {
                    app.i18n.t("settings.tray.not_registered")
                };
                ui.label(
                    RichText::new(format!(
                        "Registry: HKCU\\{RUN_SUBKEY}\\{RUN_VALUE_NAME}  ({reg_state})"
                    ))
                    .size(11.0)
                    .monospace()
                    .color(crate::theme::palette().text_muted),
                );
            });
    });

    if settings_changed {
        app.apply_and_save_settings(autostart_changed);
    }
}

fn render_watchdog_card(app: &mut WhpxGuiApp, ui: &mut Ui, status: &BackgroundStatus) {
    let mut changed = false;

    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        render_card_header(
            ui,
            icons::CLOCK_COUNTER_CLOCKWISE,
            app.i18n.t("settings.watchdog.title"),
            app.i18n.t("settings.watchdog.sub"),
            |ui| {
                if status.watchdog_stats.active {
                    icon_pill(
                        ui,
                        icons::CHECK_CIRCLE,
                        app.i18n.t("settings.watchdog.active"),
                        crate::theme::palette().accent_emerald,
                        crate::theme::palette().accent_emerald_bg,
                    );
                } else {
                    pill_badge(
                        ui,
                        app.i18n.t("settings.watchdog.stopped"),
                        crate::theme::palette().text_muted,
                        crate::theme::palette().bg_elevated,
                    );
                }
            },
        );

        ui.add_space(6.0);
        if ui
            .checkbox(
                &mut app.settings.auto_restart_enabled,
                app.i18n.t("settings.watchdog.enable"),
            )
            .changed()
        {
            changed = true;
        }

        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            let total_s = status.watchdog_stats.total_restarts.to_string();
            pill_badge(
                ui,
                &app.i18n
                    .tf("settings.watchdog.total", &[("count", &total_s)]),
                crate::theme::palette().accent_sky,
                crate::theme::palette().accent_sky_bg,
            );
            if let Some(ev) = &status.watchdog_stats.last_event {
                let outcome = if ev.succeeded { "OK" } else { "FAILED" };
                let (fg, bg) = if ev.succeeded {
                    (
                        crate::theme::palette().accent_emerald,
                        crate::theme::palette().accent_emerald_bg,
                    )
                } else {
                    (
                        crate::theme::palette().accent_red,
                        crate::theme::palette().accent_red_bg,
                    )
                };
                pill_badge(
                    ui,
                    &format!(
                        "Last: {} ({}, #{} {outcome})",
                        ev.container_name, ev.policy, ev.attempt
                    ),
                    fg,
                    bg,
                );
            } else {
                ui.label(
                    RichText::new(app.i18n.t("settings.watchdog.last_none"))
                        .size(11.5)
                        .color(crate::theme::palette().text_muted),
                );
            }
        });

        ui.add_space(4.0);
        egui::CollapsingHeader::new(app.i18n.t("settings.tech_details"))
            .id_salt("settings_watchdog_tech")
            .default_open(false)
            .show(ui, |ui| {
                ui.label(
                    RichText::new(
                        "no · always · unless-stopped · on-failure[:max]  (1s → 2s → 4s → 8s → 16s → 30s)",
                    )
                    .size(11.5)
                    .monospace()
                    .color(crate::theme::palette().text_secondary),
                );
            });
    });

    if changed {
        app.apply_and_save_settings(false);
    }
}

fn render_docker_api_card(app: &mut WhpxGuiApp, ui: &mut Ui, status: &BackgroundStatus) {
    let mut changed = false;
    let docker_host_val = format!("npipe://{}", status.primary_pipe.replace('\\', "/"));
    let env_line = format!("DOCKER_HOST={docker_host_val}");

    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        render_card_header(
            ui,
            icons::TERMINAL_WINDOW,
            app.i18n.t("settings.api.title"),
            app.i18n.t("settings.api.sub"),
            |ui| {
                if status.primary_active || status.compat_active {
                    icon_pill(
                        ui,
                        icons::CHECK_CIRCLE,
                        app.i18n.t("settings.api.listening"),
                        crate::theme::palette().accent_emerald,
                        crate::theme::palette().accent_emerald_bg,
                    );
                } else {
                    pill_badge(
                        ui,
                        app.i18n.t("settings.api.off"),
                        crate::theme::palette().text_muted,
                        crate::theme::palette().bg_elevated,
                    );
                }
            },
        );

        ui.add_space(6.0);
        if ui
            .checkbox(
                &mut app.settings.docker_api_enabled,
                app.i18n.tf(
                    "settings.api.enable_primary",
                    &[("pipe", DEFAULT_TINBOX_PIPE)],
                ),
            )
            .changed()
        {
            changed = true;
        }
        if ui
            .checkbox(
                &mut app.settings.docker_compat_pipe,
                app.i18n.tf(
                    "settings.api.enable_compat",
                    &[("pipe", DOCKER_COMPAT_PIPE)],
                ),
            )
            .changed()
        {
            changed = true;
        }

        if let Some(err) = &status.primary_error_msg {
            ui.add_space(6.0);
            render_warning_banner(
                ui,
                err,
                crate::theme::palette().accent_red,
                crate::theme::palette().accent_red_bg,
            );
        }
        if let Some(conflict) = &status.compat_conflict_msg {
            ui.add_space(6.0);
            render_warning_banner(
                ui,
                conflict,
                crate::theme::palette().accent_amber,
                crate::theme::palette().accent_amber_bg,
            );
        }

        ui.add_space(6.0);
        egui::CollapsingHeader::new(app.i18n.t("settings.tech_details"))
            .id_salt("settings_api_tech")
            .default_open(false)
            .show(ui, |ui| {
                let sid_toggle_id = egui::Id::new("tinbox_settings_show_full_sddl");
                let mut show_full_sid =
                    ui.data_mut(|d| d.get_temp::<bool>(sid_toggle_id).unwrap_or(false));
                let displayed_sddl = if show_full_sid {
                    status.user_sddl.clone()
                } else {
                    mask_user_sddl(&status.user_sddl)
                };
                ui.horizontal_wrapped(|ui| {
                    icon_pill(
                        ui,
                        icons::SHIELD_CHECK,
                        app.i18n.t("settings.api.dacl"),
                        crate::theme::palette().accent_emerald,
                        crate::theme::palette().accent_emerald_bg,
                    );
                    ui.label(
                        RichText::new(&displayed_sddl)
                            .size(11.0)
                            .monospace()
                            .color(crate::theme::palette().text_secondary),
                    )
                    .on_hover_text(&status.user_sddl);
                    let toggle_label = app.i18n.t(if show_full_sid {
                        "settings.api.hide_sid"
                    } else {
                        "settings.api.show_sid"
                    });
                    if ui.small_button(toggle_label).clicked() {
                        show_full_sid = !show_full_sid;
                        ui.data_mut(|d| d.insert_temp(sid_toggle_id, show_full_sid));
                    }
                });

                ui.add_space(6.0);
                code_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(&env_line)
                                .size(12.0)
                                .monospace()
                                .color(crate::theme::palette().accent_blue),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .small_button(format!(
                                    "{} {}",
                                    icons::COPY,
                                    app.i18n.t("settings.api.copy")
                                ))
                                .clicked()
                            {
                                ui.ctx().copy_text(env_line.clone());
                                app.set_toast(format!("Copied '{env_line}' to clipboard"), false);
                            }
                        });
                    });
                });
            });
    });

    if changed {
        app.apply_and_save_settings(false);
    }
}

fn render_warning_banner(ui: &mut Ui, message: &str, fg: egui::Color32, bg: egui::Color32) {
    Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, fg.linear_multiply(0.55)))
        .corner_radius(CornerRadius::same(7))
        .inner_margin(Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(RichText::new(message).size(11.5).color(fg)).wrap());
        });
}

/// Masks the machine-identifying middle sub-authorities of a Windows SID inside an SDDL string.
#[must_use]
pub fn mask_user_sddl(sddl: &str) -> String {
    const PREFIX: &str = "D:(A;;GA;;;S-1-5-21-";
    if let Some(rest) = sddl.strip_prefix(PREFIX) {
        if let Some(body) = rest.strip_suffix(')') {
            if let Some(rid) = body.rsplit('-').next() {
                return format!("{PREFIX}****-{rid})");
            }
        }
    }
    if sddl.starts_with("D:(A;;GA;;;S-1-") && sddl.ends_with(')') {
        return "D:(A;;GA;;;S-1-****)".to_owned();
    }
    sddl.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_middle_sub_authorities_of_windows_sid() {
        let raw = "D:(A;;GA;;;S-1-5-21-123456789-987654321-111222333-1001)";
        assert_eq!(mask_user_sddl(raw), "D:(A;;GA;;;S-1-5-21-****-1001)");
        assert_eq!(mask_user_sddl("Unavailable"), "Unavailable");
    }
}
