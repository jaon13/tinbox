//! Settings card for controlling the persistent Shared OpenVMM Linux VM.

use eframe::egui::{self, RichText, Ui};

use crate::app::WhpxGuiApp;
use crate::icons;
use crate::theme::{card_frame, icon_pill, pill_badge};

/// Normalizes idle auto-stop seconds so `0` means disabled and active values stay in `60..=3600`.
fn normalize_idle_secs(prev: u64, next: u64) -> u64 {
    if next == 0 {
        0
    } else if prev == 0 && next < 60 {
        60
    } else if prev >= 60 && next < 60 {
        0
    } else {
        next.clamp(60, 3600)
    }
}

/// Snaps memory MiB to `256` MiB increments clamped inside `512..=16384`.
fn snap_memory_mib(raw: u64) -> u64 {
    let clamped = raw.clamp(512, 16_384);
    let offset = clamped - 512;
    let rounded = ((offset + 128) / 256) * 256;
    (512 + rounded).clamp(512, 16_384)
}

/// Renders the Shared VM lifecycle and resource card inside Settings.
pub fn render_shared_vm_card(app: &mut WhpxGuiApp, ui: &mut Ui) {
    let status = app.shared_vm_status.clone();
    let busy = app.shared_vm_busy;
    let mut changed = false;
    let mut req_start = false;
    let mut req_stop = false;
    let mut req_restart = false;

    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!(
                    "{} {}",
                    icons::CPU,
                    app.i18n.t("settings.vm.title")
                ))
                .size(14.5)
                .strong()
                .color(crate::theme::palette().text_primary),
            );
            ui.label(
                RichText::new(format!("· {}", app.i18n.t("settings.vm.sub")))
                    .size(12.0)
                    .color(crate::theme::palette().text_muted),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if status.running {
                    let mem_s = status.memory_used_mb.to_string();
                    let count_s = status.running_count.to_string();
                    let label = app.i18n.tf(
                        "settings.vm.status_running",
                        &[("mem", &mem_s), ("count", &count_s)],
                    );
                    icon_pill(
                        ui,
                        icons::CHECK_CIRCLE,
                        &label,
                        crate::theme::palette().accent_emerald,
                        crate::theme::palette().accent_emerald_bg,
                    );
                } else {
                    pill_badge(
                        ui,
                        app.i18n.t("settings.vm.status_sleeping"),
                        crate::theme::palette().text_muted,
                        crate::theme::palette().bg_elevated,
                    );
                }
            });
        });

        if status.running {
            ui.add_space(4.0);
            let kernel_s = if status.kernel_release.is_empty() {
                "-".to_owned()
            } else {
                status.kernel_release.clone()
            };
            let uptime_s = status.uptime_secs.to_string();
            let idle_s = status.idle_secs.to_string();
            let idle_max_s = if status.idle_shutdown_secs == 0 {
                app.i18n.t("settings.vm.idle_disabled").to_owned()
            } else {
                let max_s = status.idle_shutdown_secs.to_string();
                app.i18n.tf("settings.vm.duration_secs", &[("sec", &max_s)])
            };
            let meta = app.i18n.tf(
                "settings.vm.meta",
                &[
                    ("kernel", &kernel_s),
                    ("uptime", &uptime_s),
                    ("idle", &idle_s),
                    ("idle_max", &idle_max_s),
                ],
            );
            ui.label(
                RichText::new(meta)
                    .size(11.0)
                    .monospace()
                    .color(crate::theme::palette().text_muted),
            );
        }

        ui.add_space(6.0);
        if ui
            .checkbox(
                &mut app.settings.shared_vm.enabled,
                app.i18n.t("settings.vm.enabled"),
            )
            .changed()
        {
            changed = true;
        }

        ui.add_space(6.0);
        egui::Grid::new("settings_shared_vm_grid")
            .num_columns(3)
            .spacing([14.0, 8.0])
            .show(ui, |ui| {
                // CPU Cores (0 = Auto 50% / 1..=16)
                ui.label(
                    RichText::new(app.i18n.t("settings.vm.cpus"))
                        .size(12.0)
                        .color(crate::theme::palette().text_secondary),
                );
                let mut cpu_val: u32 = app.settings.shared_vm.cpus.unwrap_or(0).min(16);
                let cpu_resp = ui.add(
                    egui::Slider::new(&mut cpu_val, 0..=16).clamping(egui::SliderClamping::Always),
                );
                if cpu_resp.changed() {
                    app.settings.shared_vm.cpus = if cpu_val == 0 { None } else { Some(cpu_val) };
                    changed = true;
                }
                let cpu_note = if cpu_val == 0 {
                    let resolved = app.settings.shared_vm.resolved_cpus().to_string();
                    app.i18n
                        .tf("settings.vm.cpus_auto", &[("resolved", &resolved)])
                } else {
                    format!("{cpu_val} vCPU")
                };
                ui.label(
                    RichText::new(cpu_note)
                        .size(11.0)
                        .monospace()
                        .color(crate::theme::palette().text_muted),
                );
                ui.end_row();

                // Memory (MiB): 512..=16384, step 256
                ui.label(
                    RichText::new(app.i18n.t("settings.vm.memory"))
                        .size(12.0)
                        .color(crate::theme::palette().text_secondary),
                );
                let mut mem_val = snap_memory_mib(app.settings.shared_vm.memory_mib);
                let mem_resp = ui.add(
                    egui::Slider::new(&mut mem_val, 512..=16_384)
                        .step_by(256.0)
                        .clamping(egui::SliderClamping::Always)
                        .suffix(" MiB"),
                );
                if mem_resp.changed() {
                    app.settings.shared_vm.memory_mib = snap_memory_mib(mem_val);
                    changed = true;
                }
                let gib_text = format!(
                    "{:.2} GiB",
                    app.settings.shared_vm.memory_mib as f64 / 1024.0
                );
                ui.label(
                    RichText::new(gib_text)
                        .size(11.0)
                        .monospace()
                        .color(crate::theme::palette().text_muted),
                );
                ui.end_row();

                // Idle Auto-Stop (s): 0 = disabled / 60..=3600
                ui.label(
                    RichText::new(app.i18n.t("settings.vm.idle"))
                        .size(12.0)
                        .color(crate::theme::palette().text_secondary),
                );
                let prev_idle = app.settings.shared_vm.idle_shutdown_secs;
                let mut idle_val = prev_idle.min(3600);
                let idle_resp = ui.add(
                    egui::DragValue::new(&mut idle_val)
                        .range(0..=3600)
                        .speed(30)
                        .suffix(" s"),
                );
                if idle_resp.changed() {
                    app.settings.shared_vm.idle_shutdown_secs =
                        normalize_idle_secs(prev_idle, idle_val);
                    changed = true;
                }
                let idle_note = if app.settings.shared_vm.idle_shutdown_secs == 0 {
                    app.i18n.t("settings.vm.idle_disabled").to_owned()
                } else {
                    format!("{} min", app.settings.shared_vm.idle_shutdown_secs / 60)
                };
                ui.label(
                    RichText::new(idle_note)
                        .size(11.0)
                        .monospace()
                        .color(crate::theme::palette().text_muted),
                );
                ui.end_row();
            });

        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            let start_label = format!("{} {}", icons::PLAY, app.i18n.t("settings.vm.start"));
            if ui
                .add_enabled(!status.running && !busy, egui::Button::new(start_label))
                .clicked()
            {
                req_start = true;
            }
            let stop_label = format!("{} {}", icons::STOP, app.i18n.t("settings.vm.stop"));
            if ui
                .add_enabled(status.running && !busy, egui::Button::new(stop_label))
                .clicked()
            {
                req_stop = true;
            }
            let restart_label = format!(
                "{} {}",
                icons::ARROWS_CLOCKWISE,
                app.i18n.t("settings.vm.restart")
            );
            if ui
                .add_enabled(!busy, egui::Button::new(restart_label))
                .clicked()
            {
                req_restart = true;
            }
            if busy {
                ui.spinner();
                ui.label(
                    RichText::new(app.i18n.t("settings.vm.busy"))
                        .size(11.5)
                        .color(crate::theme::palette().text_muted),
                );
            } else if status.running {
                ui.label(
                    RichText::new(app.i18n.t("settings.vm.restart_hint"))
                        .size(11.0)
                        .color(crate::theme::palette().text_muted),
                );
            }
        });
    });

    if changed {
        app.apply_and_save_settings(false);
    }
    if req_start {
        app.trigger_vm_start();
    } else if req_stop {
        app.trigger_vm_stop();
    } else if req_restart {
        app.trigger_vm_restart();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_idle_timeout_boundaries() {
        assert_eq!(normalize_idle_secs(300, 0), 0);
        assert_eq!(normalize_idle_secs(0, 15), 60);
        assert_eq!(normalize_idle_secs(60, 59), 0);
        assert_eq!(normalize_idle_secs(300, 600), 600);
        assert_eq!(normalize_idle_secs(300, 9999), 3600);
    }

    #[test]
    fn snaps_memory_to_256_mib_steps() {
        assert_eq!(snap_memory_mib(128), 512);
        assert_eq!(snap_memory_mib(512), 512);
        assert_eq!(snap_memory_mib(600), 512);
        assert_eq!(snap_memory_mib(700), 768);
        assert_eq!(snap_memory_mib(2048), 2048);
        assert_eq!(snap_memory_mib(32_000), 16_384);
    }
}
