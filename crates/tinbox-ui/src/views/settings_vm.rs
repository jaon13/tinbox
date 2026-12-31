//! Settings card for controlling the persistent Shared OpenVMM Linux VM.

use eframe::egui::{self, RichText, Ui};

use tinbox::gpu::{DEFAULT_GPU_BROKER_PIPE, GPU_SERVICE_NAME};

use crate::app::WhpxGuiApp;
use crate::icons;
use crate::ops_gpu::gpu_status_snapshot;
use crate::theme::{card_frame, icon_pill, palette, pill_badge};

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

fn muted_mono(ui: &mut Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .size(11.0)
            .monospace()
            .color(palette().text_muted),
    );
}

fn row_label(ui: &mut Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .size(12.0)
            .color(palette().text_secondary),
    );
}

fn card_title(ui: &mut Ui, icon: &str, title: &str, sub: &str) {
    let p = palette();
    ui.label(
        RichText::new(format!("{icon} {title}"))
            .size(14.5)
            .strong()
            .color(p.text_primary),
    );
    ui.label(
        RichText::new(format!("· {sub}"))
            .size(12.0)
            .color(p.text_muted),
    );
}

/// Renders the Shared VM lifecycle and resource card inside Settings.
pub fn render_shared_vm_card(app: &mut WhpxGuiApp, ui: &mut Ui) {
    let p = palette();
    let status = app.shared_vm_status.clone();
    let busy = app.shared_vm_busy;
    let mut changed = false;
    let mut req_start = false;
    let mut req_stop = false;
    let mut req_restart = false;

    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            card_title(
                ui,
                icons::CPU,
                app.i18n.t("settings.vm.title"),
                app.i18n.t("settings.vm.sub"),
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
                        p.accent_emerald,
                        p.accent_emerald_bg,
                    );
                } else {
                    pill_badge(
                        ui,
                        app.i18n.t("settings.vm.status_sleeping"),
                        p.text_muted,
                        p.bg_elevated,
                    );
                }
            });
        });

        if status.running {
            ui.add_space(4.0);
            let kernel_s = if status.kernel_release.is_empty() {
                "-"
            } else {
                &status.kernel_release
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
                    ("kernel", kernel_s),
                    ("uptime", &uptime_s),
                    ("idle", &idle_s),
                    ("idle_max", &idle_max_s),
                ],
            );
            muted_mono(ui, &meta);
        }

        ui.add_space(6.0);
        changed |= ui
            .checkbox(
                &mut app.settings.shared_vm.enabled,
                app.i18n.t("settings.vm.enabled"),
            )
            .changed();

        ui.add_space(6.0);
        egui::Grid::new("settings_shared_vm_grid")
            .num_columns(3)
            .spacing([14.0, 8.0])
            .show(ui, |ui| {
                row_label(ui, app.i18n.t("settings.vm.cpus"));
                let mut cpu_val: u32 = app.settings.shared_vm.cpus.unwrap_or(0).min(16);
                if ui
                    .add(
                        egui::Slider::new(&mut cpu_val, 0..=16)
                            .clamping(egui::SliderClamping::Always),
                    )
                    .changed()
                {
                    app.settings.shared_vm.cpus = (cpu_val != 0).then_some(cpu_val);
                    changed = true;
                }
                let cpu_note = if cpu_val == 0 {
                    let resolved = app.settings.shared_vm.resolved_cpus().to_string();
                    app.i18n
                        .tf("settings.vm.cpus_auto", &[("resolved", &resolved)])
                } else {
                    format!("{cpu_val} vCPU")
                };
                muted_mono(ui, &cpu_note);
                ui.end_row();

                row_label(ui, app.i18n.t("settings.vm.memory"));
                let mut mem_val = snap_memory_mib(app.settings.shared_vm.memory_mib);
                let mem_slider = egui::Slider::new(&mut mem_val, 512..=16_384)
                    .step_by(256.0)
                    .clamping(egui::SliderClamping::Always)
                    .suffix(" MiB");
                if ui.add(mem_slider).changed() {
                    app.settings.shared_vm.memory_mib = snap_memory_mib(mem_val);
                    changed = true;
                }
                muted_mono(
                    ui,
                    &format!(
                        "{:.2} GiB",
                        app.settings.shared_vm.memory_mib as f64 / 1024.0
                    ),
                );
                ui.end_row();

                row_label(ui, app.i18n.t("settings.vm.idle"));
                let prev_idle = app.settings.shared_vm.idle_shutdown_secs;
                let mut idle_val = prev_idle.min(3600);
                if ui
                    .add(
                        egui::DragValue::new(&mut idle_val)
                            .range(0..=3600)
                            .speed(30)
                            .suffix(" s"),
                    )
                    .changed()
                {
                    app.settings.shared_vm.idle_shutdown_secs =
                        normalize_idle_secs(prev_idle, idle_val);
                    changed = true;
                }
                let idle_note = if app.settings.shared_vm.idle_shutdown_secs == 0 {
                    app.i18n.t("settings.vm.idle_disabled").to_owned()
                } else {
                    format!("{} min", app.settings.shared_vm.idle_shutdown_secs / 60)
                };
                muted_mono(ui, &idle_note);
                ui.end_row();
            });

        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            let start_label = format!("{} {}", icons::PLAY, app.i18n.t("settings.vm.start"));
            req_start = ui
                .add_enabled(!status.running && !busy, egui::Button::new(start_label))
                .clicked();
            let stop_label = format!("{} {}", icons::STOP, app.i18n.t("settings.vm.stop"));
            req_stop = ui
                .add_enabled(status.running && !busy, egui::Button::new(stop_label))
                .clicked();
            let restart_label = format!(
                "{} {}",
                icons::ARROWS_CLOCKWISE,
                app.i18n.t("settings.vm.restart")
            );
            req_restart = ui
                .add_enabled(!busy, egui::Button::new(restart_label))
                .clicked();
            if busy {
                ui.spinner();
                ui.label(
                    RichText::new(app.i18n.t("settings.vm.busy"))
                        .size(11.5)
                        .color(p.text_muted),
                );
            } else if status.running {
                muted_mono(ui, app.i18n.t("settings.vm.restart_hint"));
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

    ui.add_space(10.0);
    render_gpu_vm_card(app, ui);
}

/// Renders the optional GPU-PV (CUDA / HCS) readiness and broker control card.
pub fn render_gpu_vm_card(app: &mut WhpxGuiApp, ui: &mut Ui) {
    let (status, busy) = gpu_status_snapshot();
    let p = palette();
    let t = |key| app.i18n.t(key);
    let mut action: Option<u8> = None;

    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            card_title(
                ui,
                icons::LIGHTNING,
                t("settings.gpu.title"),
                t("settings.gpu.sub"),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (icon, key, fg, bg) = if status.ready_for_probe {
                    (
                        Some(icons::CHECK_CIRCLE),
                        "settings.gpu.status_ready",
                        p.accent_emerald,
                        p.accent_emerald_bg,
                    )
                } else if status.broker_pipe_live {
                    (
                        Some(icons::CHECK_CIRCLE),
                        "settings.gpu.status_live",
                        p.accent_sky,
                        p.accent_sky_bg,
                    )
                } else if !status.computecore_available {
                    (
                        None,
                        "settings.gpu.status_unavailable",
                        p.accent_red,
                        p.accent_red_bg,
                    )
                } else {
                    (
                        None,
                        "settings.gpu.status_stopped",
                        p.text_muted,
                        p.bg_elevated,
                    )
                };
                match icon {
                    Some(ic) => icon_pill(ui, ic, t(key), fg, bg),
                    None => pill_badge(ui, t(key), fg, bg),
                }
            });
        });

        let ok_fg = (p.accent_emerald, p.accent_emerald_bg);
        let warn_fg = (p.accent_amber, p.accent_amber_bg);
        let muted_fg = (p.text_muted, p.bg_elevated);
        let cc_detail = status
            .computecore_error
            .as_deref()
            .map_or_else(String::new, |err| {
                app.i18n.tf("settings.gpu.error_prefix", &[("err", err)])
            });
        let lxss_ok = status.lxss_lib_exists && status.missing_nvidia_libs.is_empty();
        let lxss_detail = if lxss_ok {
            let count_s = status.nvidia_lib_count.to_string();
            app.i18n.tf("settings.gpu.lxss_ok", &[("count", &count_s)])
        } else {
            let libs = status.missing_nvidia_libs.join(", ");
            app.i18n.tf("settings.gpu.lxss_missing", &[("libs", &libs)])
        };
        let k_ok = status.kernel_path.is_some();
        let k_label = if status.kernel_source.is_empty() {
            t("settings.gpu.kernel_missing")
        } else {
            &status.kernel_source
        };
        let broker_key = if status.broker_pipe_live {
            "settings.gpu.broker_live"
        } else {
            "settings.gpu.broker_stopped"
        };
        let broker_label = app.i18n.tf(broker_key, &[("name", GPU_SERVICE_NAME)]);
        let pipe_note = if !status.broker_pipe_live && status.process_elevated {
            format!(
                "{DEFAULT_GPU_BROKER_PIPE} · {}",
                t("settings.gpu.elevated_hint")
            )
        } else {
            DEFAULT_GPU_BROKER_PIPE.to_owned()
        };
        let ok_txt = |ok: bool| {
            t(if ok {
                "settings.gpu.ok"
            } else {
                "settings.gpu.missing"
            })
        };
        let rows = [
            (
                t("settings.gpu.computecore"),
                ok_txt(status.computecore_available),
                if status.computecore_available {
                    ok_fg
                } else {
                    warn_fg
                },
                cc_detail.as_str(),
            ),
            (
                t("settings.gpu.lxss"),
                ok_txt(lxss_ok),
                if lxss_ok { ok_fg } else { warn_fg },
                lxss_detail.as_str(),
            ),
            (
                t("settings.gpu.kernel"),
                k_label,
                if k_ok { ok_fg } else { warn_fg },
                status.kernel_path.as_deref().unwrap_or("-"),
            ),
            (
                t("settings.gpu.broker"),
                broker_label.as_str(),
                if status.broker_pipe_live {
                    ok_fg
                } else {
                    muted_fg
                },
                pipe_note.as_str(),
            ),
        ];

        ui.add_space(6.0);
        egui::Grid::new("settings_gpu_vm_grid")
            .num_columns(3)
            .spacing([14.0, 6.0])
            .show(ui, |ui| {
                for (label, pill, (fg, bg), detail) in rows {
                    row_label(ui, label);
                    pill_badge(ui, pill, fg, bg);
                    muted_mono(ui, detail);
                    ui.end_row();
                }
            });

        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            let (b_key, b_id) = if status.broker_pipe_live {
                ("settings.gpu.uninstall_broker", 2u8)
            } else {
                ("settings.gpu.install_broker", 1u8)
            };
            let buttons = [
                (b_key, b_id, !busy),
                ("settings.gpu.fetch_kernel", 3, !busy),
                ("settings.gpu.probe", 4, status.ready_for_probe && !busy),
                ("settings.gpu.stop_vm", 5, status.broker_pipe_live && !busy),
            ];
            for (key, id, enabled) in buttons {
                if ui.add_enabled(enabled, egui::Button::new(t(key))).clicked() {
                    action = Some(id);
                }
            }
            if busy {
                ui.spinner();
                ui.label(
                    RichText::new(t("settings.gpu.busy"))
                        .size(11.5)
                        .color(p.text_muted),
                );
            }
        });
    });

    match action {
        Some(1) => app.trigger_gpu_install_service(),
        Some(2) => app.trigger_gpu_uninstall_service(),
        Some(3) => app.trigger_gpu_fetch_kernel(),
        Some(4) => app.trigger_gpu_probe(),
        Some(5) => app.trigger_gpu_stop_vm(),
        _ => {}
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
