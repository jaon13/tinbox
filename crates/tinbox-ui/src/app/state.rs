//! Snapshot refresh, selection state, stack drafts, theme/language, and tray synchronization.

use std::fs;
use std::time::Instant;

use eframe::egui;
use tinbox::container::ContainerMeta;
use tinbox::settings::save_settings;

use crate::autostart::set_autostart;
use crate::model::SelectedContainerDetails;
use crate::ops::{load_container_details, load_engine_snapshot, load_stack_logs};
use crate::theme::{apply_orbstack_theme, install_fonts};
use crate::tray::{TrayStatus, TrayStrings};

use super::WhpxGuiApp;

const SAMPLE_COMPOSE_YAML: &str = r#"services:
  web:
    image: alpine:latest
    x-backend: openvmm
    cpus: 1
    mem_limit: 256m
    ports:
      - "18086:8080"
    command: "/bin/sh -c 'mkdir -p /srv/www && echo OK > /srv/www/index.html && busybox httpd -f -p 8080 -h /srv/www'"
"#;

impl WhpxGuiApp {
    pub fn refresh_all(&mut self) {
        let prev_shared = std::mem::take(&mut self.snapshot.shared_containers);
        self.snapshot = load_engine_snapshot(&self.engine_root);
        self.snapshot.shared_containers = prev_shared;
        self.trigger_poll_shared_vm();
        self.trigger_poll_gpu();
        self.trigger_poll_storage();
        if self
            .selected_container_id
            .as_deref()
            .is_none_or(|id| !self.snapshot.containers.iter().any(|c| c.id == id))
        {
            self.selected_container_id = self
                .snapshot
                .containers
                .iter()
                .find(|c| c.status == "running" && !c.port_forwards.is_empty())
                .or_else(|| {
                    self.snapshot
                        .containers
                        .iter()
                        .find(|c| c.status == "running")
                })
                .or_else(|| self.snapshot.containers.first())
                .map(|c| c.id.clone());
        }
        self.refresh_selected_details();

        if self.stack_editor.selected_project.is_none() {
            if let Some(first_stack) = self.snapshot.stacks.first().cloned() {
                self.select_stack(&first_stack.project);
            } else if self.stack_editor.yaml_text.is_empty() {
                self.init_new_stack_draft();
            }
        } else {
            self.refresh_stack_logs();
        }
        self.last_refresh = Instant::now();
        self.sync_tray_status();
    }

    pub fn set_language(&mut self, ctx: &egui::Context, setting: String) {
        self.settings.language = setting.clone();
        self.i18n.set_language(&setting);
        self.korean_font_loaded = install_fonts(ctx, self.i18n.active_code());
        self.sync_tray_status();
        if let Err(err) = save_settings(&self.engine_root, &self.settings) {
            self.set_toast(format!("Failed saving settings: {err}"), true);
        }
    }

    pub fn set_theme(&mut self, ctx: &egui::Context, setting: String) {
        self.settings.theme = setting.clone();
        self.active_theme_mode = apply_orbstack_theme(ctx, &setting);
        ctx.request_repaint();
        let mode_label = self.i18n.t(match setting.as_str() {
            "light" => "settings.theme.light",
            "system" => "settings.theme.system",
            _ => "settings.theme.dark",
        });
        if let Err(err) = save_settings(&self.engine_root, &self.settings) {
            self.set_toast(format!("Failed saving settings: {err}"), true);
        } else {
            self.set_toast(
                self.i18n
                    .tf("settings.theme.switched", &[("mode", mode_label)]),
                false,
            );
        }
    }

    pub fn sync_tray_status(&self) {
        if let Some(tray) = &self.tray {
            let bg = self.background.status_snapshot();
            let running = self.snapshot.running_count();
            let running_s = running.to_string();
            let api_up = bg.primary_active || bg.compat_active;
            let api_label = self.i18n.t(if api_up {
                "tray.api_on"
            } else {
                "tray.api_off"
            });
            tray.update_status(TrayStatus {
                running_count: running,
                api_active: bg.primary_active,
                compat_active: bg.compat_active,
                strings: TrayStrings {
                    open: self.i18n.t("tray.open").to_owned(),
                    stop_all: self.i18n.t("tray.stop_all").to_owned(),
                    quit: self.i18n.t("tray.quit").to_owned(),
                    status_line: self
                        .i18n
                        .tf("tray.status", &[("count", &running_s), ("api", api_label)]),
                    tooltip: self.i18n.tf("tray.tooltip", &[("count", &running_s)]),
                },
            });
        }
    }

    pub fn apply_and_save_settings(&mut self, sync_autostart: bool) {
        self.background.apply_settings(&self.settings);
        self.sync_tray_status();
        if sync_autostart {
            if let Err(err) = set_autostart(
                self.settings.start_with_windows,
                self.settings.start_minimized,
            ) {
                self.set_toast(format!("Autostart registry error: {err}"), true);
            }
        }
        if let Err(err) = save_settings(&self.engine_root, &self.settings) {
            self.set_toast(format!("Failed saving settings: {err}"), true);
        }
    }

    pub fn select_container(&mut self, id: String) {
        self.selected_container_id = Some(id);
        self.refresh_selected_details();
    }

    #[must_use]
    pub fn selected_container(&self) -> Option<&ContainerMeta> {
        let id = self.selected_container_id.as_deref()?;
        self.snapshot.containers.iter().find(|c| c.id == id)
    }

    pub fn refresh_selected_details(&mut self) {
        if let Some(id) = self.selected_container_id.clone() {
            self.selected_details = load_container_details(&self.engine_root, &id);
        } else {
            self.selected_details = SelectedContainerDetails::default();
        }
    }

    pub fn select_stack(&mut self, project: &str) {
        let Some(stack) = self
            .snapshot
            .stacks
            .iter()
            .find(|s| s.project == project)
            .cloned()
        else {
            return;
        };
        self.stack_editor.selected_project = Some(stack.project.clone());
        self.stack_editor.draft_project = stack.project.clone();
        self.stack_editor.compose_path = stack.compose_file.clone();
        self.stack_editor.yaml_text = fs::read_to_string(&stack.compose_file)
            .unwrap_or_else(|_| SAMPLE_COMPOSE_YAML.to_owned());
        self.stack_editor.dirty = false;
        self.refresh_stack_logs();
    }

    pub fn init_new_stack_draft(&mut self) {
        self.stack_editor.selected_project = None;
        self.stack_editor.draft_project = "demo-stack".to_owned();
        self.stack_editor.compose_path = self
            .engine_root
            .join(".cache")
            .join("stacks")
            .join("demo-stack.compose.yaml")
            .to_string_lossy()
            .into_owned();
        self.stack_editor.yaml_text = SAMPLE_COMPOSE_YAML.to_owned();
        self.stack_editor.dirty = true;
        self.stack_editor.logs_text.clear();
    }

    pub fn refresh_stack_logs(&mut self) {
        if let Some(proj) = self.stack_editor.selected_project.clone() {
            self.stack_editor.logs_text = load_stack_logs(&self.engine_root, &proj);
        }
    }
}
