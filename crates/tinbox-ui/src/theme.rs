//! Elevated OrbStack-grade dark/light theme, Korean/Latin + Phosphor vector icon font setup,
//! and reusable styled widgets (halo status indicators, pills, segmented tabs, log lines).

use std::fs;
use std::path::Path;
use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Frame, Margin, RichText,
    Sense, Stroke, Ui, Vec2, Visuals,
};

use crate::icons;
pub use crate::theme_palette::*;

/// Configures OrbStack-grade dark/light visuals and generous spacing on the `egui::Context`.
pub fn apply_orbstack_theme(ctx: &egui::Context, setting: &str) -> ResolvedTheme {
    let resolved = resolve_theme(setting, ctx.system_theme());
    set_active_theme(resolved);
    let p = palette();

    let mut visuals = match resolved {
        ResolvedTheme::Dark => Visuals::dark(),
        ResolvedTheme::Light => Visuals::light(),
    };
    visuals.window_fill = p.bg_panel;
    visuals.panel_fill = p.bg_window;
    visuals.faint_bg_color = p.bg_card;
    visuals.extreme_bg_color = p.bg_input;
    visuals.code_bg_color = p.bg_code;

    visuals.window_stroke = Stroke::new(1.0_f32, p.border_subtle);
    visuals.window_corner_radius = CornerRadius::same(10);

    visuals.widgets.noninteractive.bg_fill = p.bg_panel;
    visuals.widgets.noninteractive.weak_bg_fill = p.bg_card;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.border_subtle);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.text_primary);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(8);

    visuals.widgets.inactive.bg_fill = p.bg_elevated;
    visuals.widgets.inactive.weak_bg_fill = p.bg_elevated;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.border_subtle);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, p.text_primary);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(8);

    visuals.widgets.hovered.bg_fill = p.bg_card_hover;
    visuals.widgets.hovered.weak_bg_fill = p.bg_card_hover;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.accent_blue);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, p.text_primary);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(8);

    visuals.widgets.active.bg_fill = p.bg_card_selected;
    visuals.widgets.active.weak_bg_fill = p.bg_card_selected;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, p.border_active);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, p.text_primary);
    visuals.widgets.active.corner_radius = CornerRadius::same(8);

    visuals.selection.bg_fill = match resolved {
        ResolvedTheme::Dark => Color32::from_rgba_unmultiplied(59, 130, 246, 72),
        ResolvedTheme::Light => Color32::from_rgba_unmultiplied(37, 99, 235, 52),
    };
    visuals.selection.stroke = Stroke::new(1.0_f32, p.accent_blue);

    ctx.set_theme(match resolved {
        ResolvedTheme::Dark => egui::ThemePreference::Dark,
        ResolvedTheme::Light => egui::ThemePreference::Light,
    });
    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = Vec2::new(8.0, 7.0);
    style.spacing.button_padding = Vec2::new(11.0, 6.0);
    style.spacing.window_margin = Margin::same(16);
    style.spacing.indent = 14.0;
    ctx.set_style(style);

    resolved
}

/// Loads Windows system Latin + active-language CJK fonts (`C:\Windows\Fonts\`) dynamically
/// with zero binary bloat, plus embedded Phosphor Icons Regular (`MIT`).
pub fn install_fonts(ctx: &egui::Context, lang_code: &str) -> bool {
    let mut fonts = FontDefinitions::default();
    let mut push_font = |name: &str, path_str: &str| -> bool {
        if let Ok(bytes) = fs::read(Path::new(path_str)) {
            fonts
                .font_data
                .insert(name.to_owned(), Arc::new(FontData::from_owned(bytes)));
            if let Some(fam) = fonts.families.get_mut(&FontFamily::Proportional) {
                fam.push(name.to_owned());
            }
            if let Some(fam) = fonts.families.get_mut(&FontFamily::Monospace) {
                fam.push(name.to_owned());
            }
            true
        } else {
            false
        }
    };

    // Load Segoe UI first for crisp Latin + Spanish diacritics (á é í ó ú ñ ¿ ¡).
    let latin_ok = push_font("latin_sys", r"C:\Windows\Fonts\segoeui.ttf");

    let cjk_groups: [&[&str]; 3] = match lang_code {
        "ja" => [
            &[
                r"C:\Windows\Fonts\YuGothM.ttc",
                r"C:\Windows\Fonts\YuGothR.ttc",
                r"C:\Windows\Fonts\meiryo.ttc",
                r"C:\Windows\Fonts\msgothic.ttc",
            ],
            &[
                r"C:\Windows\Fonts\malgun.ttf",
                r"C:\Windows\Fonts\gulim.ttc",
            ],
            &[r"C:\Windows\Fonts\msyh.ttc", r"C:\Windows\Fonts\simsun.ttc"],
        ],
        code if code.starts_with("zh") => [
            &[
                r"C:\Windows\Fonts\msyh.ttc",
                r"C:\Windows\Fonts\simhei.ttf",
                r"C:\Windows\Fonts\simsun.ttc",
            ],
            &[
                r"C:\Windows\Fonts\malgun.ttf",
                r"C:\Windows\Fonts\gulim.ttc",
            ],
            &[
                r"C:\Windows\Fonts\YuGothM.ttc",
                r"C:\Windows\Fonts\msgothic.ttc",
            ],
        ],
        _ => [
            &[
                r"C:\Windows\Fonts\malgun.ttf",
                r"C:\Windows\Fonts\NanumGothic.ttf",
                r"C:\Windows\Fonts\gulim.ttc",
            ],
            &[
                r"C:\Windows\Fonts\YuGothM.ttc",
                r"C:\Windows\Fonts\msgothic.ttc",
            ],
            &[r"C:\Windows\Fonts\msyh.ttc", r"C:\Windows\Fonts\simsun.ttc"],
        ],
    };

    let mut primary_cjk_ok = false;
    for (gidx, group) in cjk_groups.iter().enumerate() {
        for candidate in *group {
            if push_font(&format!("cjk_sys_{gidx}"), candidate) {
                if gidx == 0 {
                    primary_cjk_ok = true;
                }
                break;
            }
        }
    }

    fonts.font_data.insert(
        "phosphor".to_owned(),
        Arc::new(FontData::from_static(icons::PHOSPHOR_REGULAR_TTF)),
    );
    if let Some(fam) = fonts.families.get_mut(&FontFamily::Proportional) {
        fam.push("phosphor".to_owned());
    }
    if let Some(fam) = fonts.families.get_mut(&FontFamily::Monospace) {
        fam.push("phosphor".to_owned());
    }

    ctx.set_fonts(fonts);
    if lang_code == "en" || lang_code == "es" {
        latin_ok || primary_cjk_ok
    } else {
        primary_cjk_ok
    }
}

/// Standard rounded card container frame with generous 14px padding and hairline stroke.
pub fn card_frame() -> Frame {
    let p = palette();
    Frame::new()
        .fill(p.bg_card)
        .stroke(Stroke::new(1.0_f32, p.border_subtle))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
}

/// Elevated code/log viewer frame.
pub fn code_frame() -> Frame {
    let p = palette();
    Frame::new()
        .fill(p.bg_code)
        .stroke(Stroke::new(1.0_f32, p.border_subtle))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(12))
}

/// Renders an emerald running indicator with a subtle translucent halo ring,
/// or a crisp muted/red dot when stopped or errored.
pub fn status_dot(ui: &mut Ui, running: bool, has_error: bool) {
    let p = palette();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(14.0, 14.0), Sense::hover());
    let center = rect.center();
    if running {
        ui.painter().circle_filled(
            center,
            6.5,
            Color32::from_rgba_unmultiplied(16, 185, 129, 52),
        );
        ui.painter().circle_stroke(
            center,
            6.5,
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(16, 185, 129, 95)),
        );
        ui.painter().circle_filled(center, 3.6, p.accent_emerald);
    } else if has_error {
        ui.painter().circle_filled(
            center,
            6.0,
            Color32::from_rgba_unmultiplied(248, 113, 113, 45),
        );
        ui.painter().circle_filled(center, 3.6, p.accent_red);
    } else {
        ui.painter().circle_filled(center, 3.6, p.text_muted);
    }
}

/// Renders a compact rounded pill badge with optional leading Phosphor vector icon.
pub fn pill_badge(ui: &mut Ui, label: &str, fg: Color32, bg: Color32) {
    Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, fg.linear_multiply(0.45)))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(7, 3))
        .show(ui, |ui| {
            ui.add(
                egui::Label::new(RichText::new(label).size(11.0).strong().color(fg))
                    .wrap_mode(egui::TextWrapMode::Extend),
            );
        });
}

/// Renders a pill badge with a leading Phosphor vector icon.
pub fn icon_pill(ui: &mut Ui, icon: &str, label: &str, fg: Color32, bg: Color32) {
    pill_badge(ui, &format!("{icon} {label}"), fg, bg);
}

/// Renders a backend badge (`WHPX` in amber + lightning, `OpenVMM` in sky + stack).
pub fn backend_badge(ui: &mut Ui, backend: &str) {
    let p = palette();
    if backend.eq_ignore_ascii_case("openvmm") {
        icon_pill(ui, icons::STACK, "OpenVMM", p.accent_sky, p.accent_sky_bg);
    } else {
        icon_pill(
            ui,
            icons::LIGHTNING,
            "WHPX",
            p.accent_amber,
            p.accent_amber_bg,
        );
    }
}

/// Renders a clickable port chip (`:18085  [arrow-square-out]`) that returns `true` when clicked.
pub fn port_chip(ui: &mut Ui, host_port: u16, guest_port: u16) -> bool {
    let p = palette();
    let btn = egui::Button::new(
        RichText::new(format!(":{host_port}  {}", icons::ARROW_SQUARE_OUT))
            .size(11.5)
            .monospace()
            .color(p.accent_emerald),
    )
    .fill(p.accent_emerald_bg)
    .stroke(Stroke::new(1.0_f32, p.accent_emerald.linear_multiply(0.5)))
    .corner_radius(CornerRadius::same(6));
    ui.add(btn)
        .on_hover_text(format!("http://127.0.0.1:{host_port} → :{guest_port}"))
        .clicked()
}

/// Renders a labeled progress bar for Stats telemetry.
pub fn stat_progress_bar(ui: &mut Ui, label: &str, value_text: &str, ratio: f32, fill: Color32) {
    let p = palette();
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(12.5).color(p.text_secondary));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                RichText::new(value_text)
                    .size(12.5)
                    .monospace()
                    .color(p.text_primary),
            );
        });
    });
    let clamped = ratio.clamp(0.0, 1.0);
    let desired = Vec2::new(ui.available_width(), 9.0);
    let (rect, _) = ui.allocate_exact_size(desired, Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(4), p.bg_input);
    let mut fill_rect = rect;
    fill_rect.set_width((rect.width() * clamped).max(if clamped > 0.0 { 4.0 } else { 0.0 }));
    ui.painter()
        .rect_filled(fill_rect, CornerRadius::same(4), fill);
}

/// Maps an OCI registry host to a neutral monogram letter and semantic colors (zero brand logos).
#[must_use]
pub fn registry_monogram_spec(registry: &str) -> (&'static str, Color32, Color32) {
    let p = palette();
    let lower = registry.trim().to_ascii_lowercase();
    if lower == "docker.io"
        || lower == "registry-1.docker.io"
        || lower == "index.docker.io"
        || lower.ends_with(".docker.io")
    {
        ("D", p.accent_blue, p.accent_blue_bg)
    } else if lower == "ghcr.io" {
        ("G", p.accent_indigo, p.accent_indigo_bg)
    } else if lower == "quay.io" {
        ("Q", p.accent_amber, p.accent_amber_bg)
    } else {
        ("R", p.text_secondary, p.bg_elevated)
    }
}

/// Renders a neutral colored monogram chip (`D`/`G`/`Q`/`R`) followed by the registry host name.
pub fn registry_badge(ui: &mut Ui, registry: &str) {
    let p = palette();
    let (letter, fg, bg) = registry_monogram_spec(registry);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        Frame::new()
            .fill(bg)
            .stroke(Stroke::new(1.0_f32, fg.linear_multiply(0.5)))
            .corner_radius(CornerRadius::same(5))
            .inner_margin(Margin::symmetric(5, 1))
            .show(ui, |ui| {
                ui.label(RichText::new(letter).size(10.5).strong().color(fg));
            });
        ui.label(
            RichText::new(registry)
                .size(12.0)
                .strong()
                .color(p.text_primary),
        );
    });
}

/// Renders a clickable neutral monogram selector chip (`[D] docker.io`) returning `true` on click.
pub fn registry_select_chip(ui: &mut Ui, registry: &str, selected: bool) -> bool {
    let p = palette();
    let (letter, fg, bg) = registry_monogram_spec(registry);
    let frame_bg = if selected { bg } else { p.bg_elevated };
    let border = if selected { fg } else { p.border_subtle };
    let text_color = if selected { fg } else { p.text_secondary };
    let resp = Frame::new()
        .fill(frame_bg)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(7, 3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                ui.label(RichText::new(letter).size(10.5).strong().color(fg));
                ui.label(RichText::new(registry).size(11.0).color(text_color));
            });
        })
        .response;
    resp.interact(Sense::click()).clicked()
}

/// Renders a single numbered monospace log line with subtle semantic coloring.
pub fn render_numbered_log_line(ui: &mut Ui, line_no: usize, line: &str) {
    let p = palette();
    let color = if line.contains("ERR") || line.contains("error") || line.contains("FAIL") {
        p.accent_red
    } else if line.contains("READY]") || line.contains("OK") {
        p.accent_emerald
    } else if line.contains("[WHPX-CTR-INIT]") || line.contains("fwd ") {
        p.accent_sky
    } else {
        p.text_primary
    };
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("{line_no:>3}"))
                .size(11.0)
                .monospace()
                .color(p.text_muted),
        );
        ui.label(RichText::new(line).size(11.5).monospace().color(color));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_registries_to_neutral_monograms() {
        let p = palette();
        assert_eq!(registry_monogram_spec("docker.io").0, "D");
        assert_eq!(registry_monogram_spec("registry-1.docker.io").0, "D");
        assert_eq!(registry_monogram_spec("ghcr.io").0, "G");
        assert_eq!(registry_monogram_spec("quay.io").0, "Q");
        let (custom, fg, _) = registry_monogram_spec("registry.example.internal");
        assert_eq!(custom, "R");
        assert_eq!(fg, p.text_secondary);
    }
}
