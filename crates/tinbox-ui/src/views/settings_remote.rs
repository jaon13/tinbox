//! Settings card for managing read-only remote SSH Docker hosts.

use eframe::egui::{self, RichText, Ui};
use tinbox::settings::RemoteHostConfig;

use crate::app::WhpxGuiApp;
use crate::icons;
use crate::theme::{card_frame, icon_pill, pill_badge};
use crate::views::network_model::ActiveNetworkHost;

/// Inline form draft for adding a remote SSH Docker host.
#[derive(Debug, Clone)]
pub struct RemoteHostDraft {
    pub name: String,
    pub ssh_target: String,
    pub ssh_port: String,
    pub identity_file: String,
    pub docker_socket: String,
    pub read_only: bool,
    pub error: Option<String>,
}

impl Default for RemoteHostDraft {
    fn default() -> Self {
        Self {
            name: String::new(),
            ssh_target: String::new(),
            ssh_port: String::new(),
            identity_file: String::new(),
            docker_socket: "/var/run/docker.sock".to_owned(),
            read_only: true,
            error: None,
        }
    }
}

impl RemoteHostDraft {
    fn build_config(&self) -> Result<RemoteHostConfig, String> {
        let port_trimmed = self.ssh_port.trim();
        let ssh_port = if port_trimmed.is_empty() {
            None
        } else {
            let p: u16 = port_trimmed
                .parse()
                .map_err(|_| format!("Invalid SSH port '{port_trimmed}'"))?;
            Some(p)
        };
        let id_trimmed = self.identity_file.trim();
        let identity_file = if id_trimmed.is_empty() {
            None
        } else {
            Some(id_trimmed.to_owned())
        };
        let cfg = RemoteHostConfig {
            name: self.name.trim().to_owned(),
            ssh_target: self.ssh_target.trim().to_owned(),
            ssh_port,
            identity_file,
            docker_socket: self.docker_socket.trim().to_owned(),
            read_only: self.read_only,
            enabled: true,
        };
        cfg.validate()?;
        Ok(cfg)
    }
}

/// Renders the 4th Settings card: Remote SSH Docker Hosts (read-only inspection).
pub fn render_remote_hosts_card(app: &mut WhpxGuiApp, ui: &mut Ui) {
    let mut changed = false;
    let mut delete_idx: Option<usize> = None;
    let mut test_cfg: Option<RemoteHostConfig> = None;
    let mut open_net_cfg: Option<RemoteHostConfig> = None;

    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!(
                    "{} {}",
                    icons::GLOBE,
                    app.i18n.t("settings.remote.title")
                ))
                .size(14.5)
                .strong()
                .color(crate::theme::palette().text_primary),
            );
            ui.label(
                RichText::new(format!("· {}", app.i18n.t("settings.remote.sub")))
                    .size(12.0)
                    .color(crate::theme::palette().text_muted),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let count_s = app.settings.remote_hosts.len().to_string();
                pill_badge(
                    ui,
                    &app.i18n
                        .tf("settings.remote.hosts_badge", &[("count", &count_s)]),
                    crate::theme::palette().accent_blue,
                    crate::theme::palette().accent_blue_bg,
                );
            });
        });

        ui.add_space(6.0);
        if app.settings.remote_hosts.is_empty() {
            ui.label(
                RichText::new(app.i18n.t("settings.remote.empty"))
                    .size(11.5)
                    .color(crate::theme::palette().text_muted),
            );
        } else {
            for (idx, host) in app.settings.remote_hosts.iter_mut().enumerate() {
                let cache = app.network_view.remote_cache.get(&host.name).cloned();
                ui.horizontal_wrapped(|ui| {
                    if ui.checkbox(&mut host.enabled, "").changed() {
                        changed = true;
                    }
                    ui.label(
                        RichText::new(&host.name)
                            .size(12.5)
                            .strong()
                            .color(crate::theme::palette().text_primary),
                    );
                    ui.label(
                        RichText::new(&host.ssh_target)
                            .size(11.5)
                            .monospace()
                            .color(crate::theme::palette().text_secondary),
                    );
                    if host.read_only {
                        icon_pill(
                            ui,
                            icons::SHIELD_CHECK,
                            app.i18n.t("settings.remote.readonly"),
                            crate::theme::palette().accent_emerald,
                            crate::theme::palette().accent_emerald_bg,
                        );
                    }
                    if let Some(entry) = &cache {
                        if entry.loading {
                            pill_badge(
                                ui,
                                app.i18n.t("settings.remote.connecting"),
                                crate::theme::palette().text_muted,
                                crate::theme::palette().bg_elevated,
                            );
                        } else if let Some(summary) = &entry.probe_summary {
                            pill_badge(
                                ui,
                                summary,
                                crate::theme::palette().accent_emerald,
                                crate::theme::palette().accent_emerald_bg,
                            );
                        } else if let Some(err) = &entry.error {
                            ui.scope(|ui| {
                                pill_badge(
                                    ui,
                                    app.i18n.t("settings.remote.error"),
                                    crate::theme::palette().accent_red,
                                    crate::theme::palette().accent_red_bg,
                                );
                            })
                            .response
                            .on_hover_text(err);
                        }
                    }
                    if ui
                        .small_button(app.i18n.t("settings.remote.test"))
                        .clicked()
                    {
                        test_cfg = Some(host.clone());
                    }
                    if ui
                        .add_enabled(
                            host.enabled,
                            egui::Button::new(app.i18n.t("settings.remote.network")).small(),
                        )
                        .clicked()
                    {
                        open_net_cfg = Some(host.clone());
                    }
                    if ui
                        .small_button(
                            RichText::new(app.i18n.t("common.delete"))
                                .color(crate::theme::palette().accent_red),
                        )
                        .clicked()
                    {
                        delete_idx = Some(idx);
                    }
                });
                ui.add_space(4.0);
            }
        }

        ui.add_space(8.0);
        ui.separator();
        ui.add_space(6.0);
        ui.label(
            RichText::new(app.i18n.t("settings.remote.add_heading"))
                .size(12.0)
                .strong()
                .color(crate::theme::palette().text_secondary),
        );
        ui.add_space(4.0);

        egui::Grid::new("remote_host_add_grid")
            .num_columns(4)
            .spacing([12.0, 8.0])
            .min_col_width(64.0)
            .show(ui, |ui| {
                ui.label(
                    RichText::new(app.i18n.t("settings.remote.name"))
                        .size(11.5)
                        .color(crate::theme::palette().text_muted),
                );
                ui.add_sized(
                    [190.0, 24.0],
                    egui::TextEdit::singleline(&mut app.remote_host_draft.name)
                        .hint_text(app.i18n.t("settings.remote.name_hint")),
                );
                ui.label(
                    RichText::new(app.i18n.t("settings.remote.target"))
                        .size(11.5)
                        .color(crate::theme::palette().text_muted),
                );
                ui.add_sized(
                    [230.0, 24.0],
                    egui::TextEdit::singleline(&mut app.remote_host_draft.ssh_target)
                        .hint_text(app.i18n.t("settings.remote.target_hint")),
                );
                ui.end_row();

                ui.label(
                    RichText::new(app.i18n.t("settings.remote.port"))
                        .size(11.5)
                        .color(crate::theme::palette().text_muted),
                );
                ui.add_sized(
                    [190.0, 24.0],
                    egui::TextEdit::singleline(&mut app.remote_host_draft.ssh_port)
                        .hint_text(app.i18n.t("settings.remote.port_hint")),
                );
                ui.label(
                    RichText::new(app.i18n.t("settings.remote.socket"))
                        .size(11.5)
                        .color(crate::theme::palette().text_muted),
                );
                ui.add_sized(
                    [230.0, 24.0],
                    egui::TextEdit::singleline(&mut app.remote_host_draft.docker_socket)
                        .hint_text("/var/run/docker.sock"),
                );
                ui.end_row();

                ui.label(
                    RichText::new(app.i18n.t("settings.remote.key"))
                        .size(11.5)
                        .color(crate::theme::palette().text_muted),
                );
                ui.add_sized(
                    [190.0, 24.0],
                    egui::TextEdit::singleline(&mut app.remote_host_draft.identity_file)
                        .hint_text(app.i18n.t("settings.remote.key_hint")),
                );
                ui.checkbox(
                    &mut app.remote_host_draft.read_only,
                    app.i18n.t("settings.remote.readonly"),
                );
                if ui
                    .button(format!("{} {}", icons::PLUS, app.i18n.t("common.add")))
                    .clicked()
                {
                    match app.remote_host_draft.build_config() {
                        Ok(cfg) => {
                            if app
                                .settings
                                .remote_hosts
                                .iter()
                                .any(|h| h.name.eq_ignore_ascii_case(&cfg.name))
                            {
                                app.remote_host_draft.error =
                                    Some(format!("Host '{}' already exists", cfg.name));
                            } else {
                                let name = cfg.name.clone();
                                app.settings.remote_hosts.push(cfg);
                                app.remote_host_draft = RemoteHostDraft::default();
                                changed = true;
                                app.set_toast(format!("Added remote host '{name}'"), false);
                            }
                        }
                        Err(err) => {
                            app.remote_host_draft.error = Some(err);
                        }
                    }
                }
                ui.end_row();
            });

        if let Some(err) = &app.remote_host_draft.error {
            ui.add_space(4.0);
            ui.label(
                RichText::new(err)
                    .size(11.5)
                    .color(crate::theme::palette().accent_red),
            );
        }
    });

    if let Some(idx) = delete_idx {
        let removed = app.settings.remote_hosts.remove(idx);
        app.network_view.remote_cache.remove(&removed.name);
        if app.network_view.active_host == ActiveNetworkHost::Remote(removed.name.clone()) {
            app.network_view.active_host = ActiveNetworkHost::Local;
            app.network_view.selected_link_id = None;
            app.network_view.selected_blade_id = None;
            app.network_view.selected_shared_dot = None;
        }
        changed = true;
        app.set_toast(format!("Removed remote host '{}'", removed.name), false);
    }
    if changed {
        app.apply_and_save_settings(false);
    }
    if let Some(cfg) = test_cfg {
        app.trigger_test_remote_host(cfg);
    }
    if let Some(cfg) = open_net_cfg {
        app.network_view.active_host = ActiveNetworkHost::Remote(cfg.name.clone());
        app.network_view.selected_link_id = None;
        app.network_view.selected_blade_id = None;
        app.network_view.selected_shared_dot = None;
        app.active_view = crate::model::NavView::Network;
        app.trigger_refresh_remote_host(cfg);
    }
}
