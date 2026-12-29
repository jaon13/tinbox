//! Elevated OrbStack-grade dark theme, Korean/Latin + Phosphor vector icon font setup,
//! and reusable styled widgets (halo status indicators, pills, segmented tabs, log lines).

use std::fs;
use std::path::Path;
use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Frame, Margin, RichText,
    Sense, Stroke, Ui, Vec2, Visuals,
};

use crate::icons;

// Elevated OrbStack-grade dark palette
pub const BG_WINDOW: Color32 = Color32::from_rgb(13, 15, 20); // #0D0F14 base
pub const BG_SIDEBAR: Color32 = Color32::from_rgb(19, 22, 30); // #13161E sidebar
pub const BG_PANEL: Color32 = Color32::from_rgb(22, 26, 36); // #161A24 surface
pub const BG_CARD: Color32 = Color32::from_rgb(26, 30, 40); // #1A1E28 card
pub const BG_ELEVATED: Color32 = Color32::from_rgb(35, 40, 54); // #232836 elevated header/pill
pub const BG_CARD_HOVER: Color32 = Color32::from_rgb(38, 44, 60);
pub const BG_CARD_SELECTED: Color32 = Color32::from_rgb(30, 41, 64);
pub const BG_INPUT: Color32 = Color32::from_rgb(16, 19, 26);
pub const BG_CODE: Color32 = Color32::from_rgb(11, 14, 20);

pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(42, 49, 66); // #2A3142 hairline 1px
pub const BORDER_ACTIVE: Color32 = Color32::from_rgb(59, 130, 246); // #3B82F6 primary accent

pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(240, 244, 252);
pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(156, 168, 192);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(107, 119, 145);

pub const ACCENT_BLUE: Color32 = Color32::from_rgb(59, 130, 246); // #3B82F6
pub const ACCENT_BLUE_BG: Color32 = Color32::from_rgb(24, 42, 74);
pub const ACCENT_INDIGO: Color32 = Color32::from_rgb(99, 102, 241); // #6366F1
pub const ACCENT_INDIGO_BG: Color32 = Color32::from_rgb(38, 36, 74);
pub const ACCENT_EMERALD: Color32 = Color32::from_rgb(16, 185, 129); // #10B981
pub const ACCENT_EMERALD_BG: Color32 = Color32::from_rgb(15, 51, 41);
pub const ACCENT_AMBER: Color32 = Color32::from_rgb(245, 158, 11); // #F59E0B (WHPX amber)
pub const ACCENT_AMBER_BG: Color32 = Color32::from_rgb(59, 43, 17);
pub const ACCENT_SKY: Color32 = Color32::from_rgb(56, 189, 248); // #38BDF8 (OpenVMM sky)
pub const ACCENT_SKY_BG: Color32 = Color32::from_rgb(18, 49, 68);
pub const ACCENT_RED: Color32 = Color32::from_rgb(248, 113, 113);
pub const ACCENT_RED_BG: Color32 = Color32::from_rgb(66, 26, 33);

/// Configures OrbStack-grade dark visuals and generous spacing on the `egui::Context`.
pub fn apply_orbstack_theme(ctx: &egui::Context) {
    let mut visuals = Visuals::dark();
    visuals.window_fill = BG_PANEL;
    visuals.panel_fill = BG_WINDOW;
    visuals.faint_bg_color = BG_CARD;
    visuals.extreme_bg_color = BG_INPUT;
    visuals.code_bg_color = BG_CODE;

    visuals.window_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.window_corner_radius = CornerRadius::same(10);

    visuals.widgets.noninteractive.bg_fill = BG_PANEL;
    visuals.widgets.noninteractive.weak_bg_fill = BG_CARD;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(8);

    visuals.widgets.inactive.bg_fill = BG_ELEVATED;
    visuals.widgets.inactive.weak_bg_fill = BG_ELEVATED;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(8);

    visuals.widgets.hovered.bg_fill = BG_CARD_HOVER;
    visuals.widgets.hovered.weak_bg_fill = BG_CARD_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACCENT_BLUE);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(8);

    visuals.widgets.active.bg_fill = BG_CARD_SELECTED;
    visuals.widgets.active.weak_bg_fill = BG_CARD_SELECTED;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, BORDER_ACTIVE);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.active.corner_radius = CornerRadius::same(8);

    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(59, 130, 246, 72);
    visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT_BLUE);

    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = Vec2::new(8.0, 7.0);
    style.spacing.button_padding = Vec2::new(11.0, 6.0);
    style.spacing.window_margin = Margin::same(16);
    style.spacing.indent = 14.0;
    ctx.set_style(style);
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
    Frame::new()
        .fill(BG_CARD)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
}

/// Elevated code/log viewer frame.
pub fn code_frame() -> Frame {
    Frame::new()
        .fill(BG_CODE)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(12))
}

/// Renders an emerald running indicator with a subtle translucent halo ring,
/// or a crisp muted/red dot when stopped or errored.
pub fn status_dot(ui: &mut Ui, running: bool, has_error: bool) {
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
        ui.painter().circle_filled(center, 3.6, ACCENT_EMERALD);
    } else if has_error {
        ui.painter().circle_filled(
            center,
            6.0,
            Color32::from_rgba_unmultiplied(248, 113, 113, 45),
        );
        ui.painter().circle_filled(center, 3.6, ACCENT_RED);
    } else {
        ui.painter().circle_filled(center, 3.6, TEXT_MUTED);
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

/// Renders a backend badge (`WHPX` in `#F59E0B` amber + lightning, `OpenVMM` in `#38BDF8` sky + stack).
pub fn backend_badge(ui: &mut Ui, backend: &str) {
    if backend.eq_ignore_ascii_case("openvmm") {
        icon_pill(ui, icons::STACK, "OpenVMM", ACCENT_SKY, ACCENT_SKY_BG);
    } else {
        icon_pill(ui, icons::LIGHTNING, "WHPX", ACCENT_AMBER, ACCENT_AMBER_BG);
    }
}

/// Renders a clickable port chip (`:18085  [arrow-square-out]`) that returns `true` when clicked.
pub fn port_chip(ui: &mut Ui, host_port: u16, guest_port: u16) -> bool {
    let btn = egui::Button::new(
        RichText::new(format!(":{host_port}  {}", icons::ARROW_SQUARE_OUT))
            .size(11.5)
            .monospace()
            .color(ACCENT_EMERALD),
    )
    .fill(ACCENT_EMERALD_BG)
    .stroke(Stroke::new(1.0_f32, ACCENT_EMERALD.linear_multiply(0.5)))
    .corner_radius(CornerRadius::same(6));
    ui.add(btn)
        .on_hover_text(format!("http://127.0.0.1:{host_port} → :{guest_port}"))
        .clicked()
}

/// Renders a labeled progress bar for Stats telemetry.
pub fn stat_progress_bar(ui: &mut Ui, label: &str, value_text: &str, ratio: f32, fill: Color32) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(12.5).color(TEXT_SECONDARY));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                RichText::new(value_text)
                    .size(12.5)
                    .monospace()
                    .color(TEXT_PRIMARY),
            );
        });
    });
    let clamped = ratio.clamp(0.0, 1.0);
    let desired = Vec2::new(ui.available_width(), 9.0);
    let (rect, _) = ui.allocate_exact_size(desired, Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(4), BG_INPUT);
    let mut fill_rect = rect;
    fill_rect.set_width((rect.width() * clamped).max(if clamped > 0.0 { 4.0 } else { 0.0 }));
    ui.painter()
        .rect_filled(fill_rect, CornerRadius::same(4), fill);
}

/// Renders a single numbered monospace log line with subtle semantic coloring.
pub fn render_numbered_log_line(ui: &mut Ui, line_no: usize, line: &str) {
    let color = if line.contains("ERR") || line.contains("error") || line.contains("FAIL") {
        ACCENT_RED
    } else if line.contains("READY]") || line.contains("OK") {
        ACCENT_EMERALD
    } else if line.contains("[WHPX-CTR-INIT]") || line.contains("fwd ") {
        ACCENT_SKY
    } else {
        TEXT_PRIMARY
    };
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("{line_no:>3}"))
                .size(11.0)
                .monospace()
                .color(TEXT_MUTED),
        );
        ui.label(RichText::new(line).size(11.5).monospace().color(color));
    });
}
