//! Container detail operational tabs: `Stats`, `Logs`, `Exec`, and `Snapshot`.

use std::path::Path;
use std::process::Command;

use eframe::egui::{self, Color32, CornerRadius, RichText, ScrollArea, Ui, Vec2};
use tinbox::container::ContainerMeta;

use crate::app::WhpxGuiApp;
use crate::icons;
use crate::model::format_bytes;
use crate::theme::{
    card_frame, code_frame, pill_badge, render_numbered_log_line, stat_progress_bar,
};

pub(super) fn render_stats_tab(app: &mut WhpxGuiApp, ui: &mut Ui, ctr: &ContainerMeta) {
    let Some(stats) = app.selected_details.stats.as_ref() else {
        ui.label(
            RichText::new(app.i18n.t("containers.stats_loading"))
                .color(crate::theme::palette().text_muted),
        );
        return;
    };

    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new(
                app.i18n
                    .tf("containers.stats_title", &[("icon", icons::CHART_BAR)]),
            )
            .size(13.5)
            .strong()
            .color(crate::theme::palette().text_primary),
        );
        ui.add_space(10.0);

        let ram_ratio = (stats.memory_percent / 100.0) as f32;
        stat_progress_bar(
            ui,
            "Host Working Set RAM",
            &format!(
                "{} / {} ({:.1}%)",
                format_bytes(stats.working_set_bytes),
                format_bytes(stats.memory_limit_bytes),
                stats.memory_percent
            ),
            ram_ratio,
            crate::theme::palette().accent_emerald,
        );
        ui.add_space(12.0);

        let cpu_ratio = ((stats.cpu_ms / 2_000.0) as f32).min(1.0);
        stat_progress_bar(
            ui,
            "Cumulative Host CPU Time",
            &format!("{:.2} ms ({} vCPU)", stats.cpu_ms, ctr.cpus),
            cpu_ratio,
            crate::theme::palette().accent_blue,
        );
    });

    ui.add_space(10.0);
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new("Process Breakdown")
                .size(13.0)
                .strong()
                .color(crate::theme::palette().text_primary),
        );
        ui.add_space(6.0);
        if let Some(sup) = stats.supervisor_metrics {
            ui.label(
                RichText::new(format!(
                    "Supervisor PID {}  |  Working Set: {}  |  Peak: {}  |  CPU: {:.2} ms",
                    sup.pid,
                    format_bytes(sup.working_set_bytes),
                    format_bytes(sup.peak_working_set_bytes),
                    sup.cpu_total_ms
                ))
                .size(12.0)
                .monospace()
                .color(crate::theme::palette().text_primary),
            );
        }
        if let Some(child) = stats.child_metrics {
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!(
                    "Child VMM PID {}  |  Working Set: {}  |  Peak: {}  |  CPU: {:.2} ms",
                    child.pid,
                    format_bytes(child.working_set_bytes),
                    format_bytes(child.peak_working_set_bytes),
                    child.cpu_total_ms
                ))
                .size(12.0)
                .monospace()
                .color(crate::theme::palette().accent_sky),
            );
        }
    });
}

pub(super) fn render_logs_tab(app: &mut WhpxGuiApp, ui: &mut Ui, ctr: &ContainerMeta) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!(
                "{}  .cache/containers/{}/console.log",
                icons::SCROLL,
                ctr.id
            ))
            .size(11.5)
            .monospace()
            .color(crate::theme::palette().text_muted),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .small_button(format!("{} Refresh", icons::ARROWS_CLOCKWISE))
                .clicked()
            {
                app.refresh_selected_details();
            }
            if ui.small_button(format!("{} Copy", icons::COPY)).clicked() {
                let text = app.selected_details.log_lines.join("\n");
                ui.ctx().copy_text(text);
                app.set_toast("Copied console logs to clipboard", false);
            }
        });
    });
    ui.add_space(6.0);

    code_frame().show(ui, |ui| {
        ui.set_min_size(Vec2::new(
            ui.available_width(),
            ui.available_height() - 12.0,
        ));
        ScrollArea::vertical()
            .id_salt("ctr_logs_scroll")
            .stick_to_bottom(true)
            .show(ui, |ui| {
                if app.selected_details.log_lines.is_empty() {
                    ui.label(
                        RichText::new("(console output empty)")
                            .monospace()
                            .color(crate::theme::palette().text_muted),
                    );
                } else {
                    for (idx, line) in app.selected_details.log_lines.iter().enumerate() {
                        render_numbered_log_line(ui, idx + 1, line);
                    }
                }
            });
    });
}

pub(super) fn render_exec_tab(app: &mut WhpxGuiApp, ui: &mut Ui, ctr: &ContainerMeta) {
    if ctr.status != "running" {
        ui.label(
            RichText::new(app.i18n.t("containers.exec_requires_run"))
                .color(crate::theme::palette().text_muted),
        );
        return;
    }

    ui.horizontal(|ui| {
        let resp = ui.add(
            egui::TextEdit::singleline(&mut app.exec_tab.command_input)
                .hint_text(app.i18n.t("containers.exec_hint"))
                .desired_width((ui.available_width() - 252.0).max(120.0)),
        );
        let run_clicked = ui.button(format!("{} Run Exec", icons::PLAY)).clicked()
            || (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
        if run_clicked && !app.exec_tab.command_input.trim().is_empty() {
            let cmd = app.exec_tab.command_input.trim().to_owned();
            app.trigger_exec(&ctr.id, cmd);
        }
        if ui
            .button(format!(
                "{} {}",
                icons::TERMINAL_WINDOW,
                app.i18n.t("containers.open_terminal")
            ))
            .clicked()
        {
            let cli = crate::ops::locate_cli_binary(&app.engine_root);
            if let Err(err) = launch_container_terminal_window(&cli, &app.engine_root, &ctr.id) {
                app.set_toast(err, true);
            }
        }
    });
    ui.add_space(8.0);

    if let Some(code) = app.exec_tab.last_exit_code {
        let rtt = app.exec_tab.last_rtt_ms.unwrap_or(0.0);
        ui.horizontal(|ui| {
            let (fg, bg) = if code == 0 {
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
            pill_badge(ui, &format!("exit {code}"), fg, bg);
            ui.label(
                RichText::new(format!("RTT: {rtt:.2} ms"))
                    .size(12.0)
                    .monospace()
                    .color(crate::theme::palette().text_secondary),
            );
        });
        ui.add_space(6.0);
    }

    code_frame().show(ui, |ui| {
        ui.set_min_size(Vec2::new(
            ui.available_width(),
            ui.available_height() - 16.0,
        ));
        ScrollArea::vertical()
            .id_salt("ctr_exec_scroll")
            .show(ui, |ui| {
                let out = if app.exec_tab.last_output.is_empty() {
                    app.i18n.t("containers.exec_empty")
                } else {
                    app.exec_tab.last_output.as_str()
                };
                ui.label(
                    RichText::new(out)
                        .size(12.0)
                        .monospace()
                        .color(crate::theme::palette().text_primary),
                );
            });
    });
}

pub(super) fn render_snapshot_tab(app: &mut WhpxGuiApp, ui: &mut Ui, ctr: &ContainerMeta) {
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new(
                app.i18n
                    .tf("containers.snap_title", &[("icon", icons::CAMERA)]),
            )
            .size(14.0)
            .strong()
            .color(crate::theme::palette().text_primary),
        );
        ui.add_space(4.0);
        let cpus_s = ctr.cpus.to_string();
        let mem_s = ctr.memory_mib.to_string();
        ui.label(
            RichText::new(app.i18n.tf(
                "containers.snap_desc",
                &[("image", &ctr.image), ("cpus", &cpus_s), ("mem", &mem_s)],
            ))
            .size(12.5)
            .color(crate::theme::palette().text_secondary),
        );
        ui.add_space(10.0);
        let btn = egui::Button::new(
            RichText::new(format!("{}  Save Snapshot Now", icons::FLOPPY_DISK))
                .size(13.0)
                .strong()
                .color(Color32::WHITE),
        )
        .fill(crate::theme::palette().accent_blue)
        .corner_radius(CornerRadius::same(7));
        if ui.add(btn).clicked() {
            app.trigger_save_snapshot(ctr.image.clone(), ctr.cpus, ctr.memory_mib);
        }
    });
}

/// Launches Windows Terminal (`wt.exe`) attached to `tinbox exec -it <id> -- sh`,
/// falling back to `powershell.exe -NoExit` when `wt.exe` is unavailable on `PATH`.
fn launch_container_terminal_window(
    tinbox_exe: &Path,
    engine_root: &Path,
    container_id: &str,
) -> Result<(), String> {
    let exe_str = tinbox_exe.to_string_lossy().into_owned();
    let wt_res = Command::new("wt.exe")
        .current_dir(engine_root)
        .args([
            "-w",
            "0",
            "nt",
            "--",
            &exe_str,
            "exec",
            "-it",
            container_id,
            "--",
            "sh",
        ])
        .spawn();
    if wt_res.is_ok() {
        return Ok(());
    }
    let ps_exe = exe_str.replace('\'', "''");
    let ps_id = container_id.replace('\'', "''");
    let ps_cmd = format!("& '{ps_exe}' exec -it '{ps_id}' -- sh");
    Command::new("powershell.exe")
        .current_dir(engine_root)
        .args(["-NoExit", "-Command", &ps_cmd])
        .spawn()
        .map(|_child| ())
        .map_err(|err| format!("Failed to launch terminal (wt.exe and powershell.exe): {err}"))
}
