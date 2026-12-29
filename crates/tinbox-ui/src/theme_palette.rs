//! Dynamic Dark/Light semantic color palette storage for `tinbox-ui`.

use std::sync::atomic::{AtomicU8, Ordering};

use eframe::egui::{self, Color32};

/// Concrete resolved UI appearance mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedTheme {
    Dark,
    Light,
}

/// Complete semantic color palette shared by every `tinbox-ui` view.
#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub bg_window: Color32,
    pub bg_sidebar: Color32,
    pub bg_panel: Color32,
    pub bg_card: Color32,
    pub bg_elevated: Color32,
    pub bg_card_hover: Color32,
    pub bg_card_selected: Color32,
    pub bg_input: Color32,
    pub bg_code: Color32,

    pub border_subtle: Color32,
    pub border_active: Color32,

    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,

    pub accent_blue: Color32,
    pub accent_blue_bg: Color32,
    pub accent_indigo: Color32,
    pub accent_indigo_bg: Color32,
    pub accent_emerald: Color32,
    pub accent_emerald_bg: Color32,
    pub accent_amber: Color32,
    pub accent_amber_bg: Color32,
    pub accent_sky: Color32,
    pub accent_sky_bg: Color32,
    pub accent_red: Color32,
    pub accent_red_bg: Color32,
}

/// Elevated OrbStack-grade dark palette (default).
pub const DARK_PALETTE: ThemePalette = ThemePalette {
    bg_window: Color32::from_rgb(13, 15, 20),   // #0D0F14 base
    bg_sidebar: Color32::from_rgb(19, 22, 30),  // #13161E sidebar
    bg_panel: Color32::from_rgb(22, 26, 36),    // #161A24 surface
    bg_card: Color32::from_rgb(26, 30, 40),     // #1A1E28 card
    bg_elevated: Color32::from_rgb(35, 40, 54), // #232836 elevated header/pill
    bg_card_hover: Color32::from_rgb(38, 44, 60),
    bg_card_selected: Color32::from_rgb(30, 41, 64),
    bg_input: Color32::from_rgb(16, 19, 26),
    bg_code: Color32::from_rgb(11, 14, 20),

    border_subtle: Color32::from_rgb(42, 49, 66), // #2A3142 hairline 1px
    border_active: Color32::from_rgb(59, 130, 246), // #3B82F6 primary accent

    text_primary: Color32::from_rgb(240, 244, 252),
    text_secondary: Color32::from_rgb(156, 168, 192),
    text_muted: Color32::from_rgb(107, 119, 145),

    accent_blue: Color32::from_rgb(59, 130, 246), // #3B82F6
    accent_blue_bg: Color32::from_rgb(24, 42, 74),
    accent_indigo: Color32::from_rgb(99, 102, 241), // #6366F1
    accent_indigo_bg: Color32::from_rgb(38, 36, 74),
    accent_emerald: Color32::from_rgb(16, 185, 129), // #10B981
    accent_emerald_bg: Color32::from_rgb(15, 51, 41),
    accent_amber: Color32::from_rgb(245, 158, 11), // #F59E0B (WHPX amber)
    accent_amber_bg: Color32::from_rgb(59, 43, 17),
    accent_sky: Color32::from_rgb(56, 189, 248), // #38BDF8 (OpenVMM sky)
    accent_sky_bg: Color32::from_rgb(18, 49, 68),
    accent_red: Color32::from_rgb(248, 113, 113),
    accent_red_bg: Color32::from_rgb(66, 26, 33),
};

/// High-contrast OrbStack-grade light palette.
pub const LIGHT_PALETTE: ThemePalette = ThemePalette {
    bg_window: Color32::from_rgb(245, 247, 250), // #F5F7FA base
    bg_sidebar: Color32::from_rgb(236, 239, 244), // #ECEFF4 sidebar
    bg_panel: Color32::from_rgb(255, 255, 255),  // #FFFFFF surface
    bg_card: Color32::from_rgb(255, 255, 255),   // #FFFFFF card
    bg_elevated: Color32::from_rgb(229, 234, 241), // #E5EAF1 elevated header/pill
    bg_card_hover: Color32::from_rgb(233, 238, 246), // #E9EEF6
    bg_card_selected: Color32::from_rgb(219, 234, 254), // #DBEAFE
    bg_input: Color32::from_rgb(248, 250, 252),  // #F8FAFC
    bg_code: Color32::from_rgb(241, 245, 249),   // #F1F5F9

    border_subtle: Color32::from_rgb(203, 213, 225), // #CBD5E1
    border_active: Color32::from_rgb(37, 99, 235),   // #2563EB

    text_primary: Color32::from_rgb(15, 23, 42), // #0F172A
    text_secondary: Color32::from_rgb(51, 65, 85), // #334155
    text_muted: Color32::from_rgb(100, 116, 139), // #64748B

    accent_blue: Color32::from_rgb(37, 99, 235), // #2563EB
    accent_blue_bg: Color32::from_rgb(219, 234, 254),
    accent_indigo: Color32::from_rgb(79, 70, 229), // #4F46E5
    accent_indigo_bg: Color32::from_rgb(224, 231, 255),
    accent_emerald: Color32::from_rgb(4, 120, 87), // #047857
    accent_emerald_bg: Color32::from_rgb(209, 250, 229),
    accent_amber: Color32::from_rgb(180, 83, 9), // #B45309
    accent_amber_bg: Color32::from_rgb(254, 243, 199),
    accent_sky: Color32::from_rgb(3, 105, 161), // #0369A1
    accent_sky_bg: Color32::from_rgb(224, 242, 254),
    accent_red: Color32::from_rgb(185, 28, 28), // #B91C1C
    accent_red_bg: Color32::from_rgb(254, 226, 226),
};

static ACTIVE_THEME: AtomicU8 = AtomicU8::new(0);

/// Sets the globally active resolved theme palette (`Dark = 0`, `Light = 1`).
pub fn set_active_theme(theme: ResolvedTheme) {
    let val = match theme {
        ResolvedTheme::Dark => 0,
        ResolvedTheme::Light => 1,
    };
    ACTIVE_THEME.store(val, Ordering::Release);
}

/// Returns the currently active resolved theme mode.
#[must_use]
pub fn active_theme() -> ResolvedTheme {
    if ACTIVE_THEME.load(Ordering::Acquire) == 1 {
        ResolvedTheme::Light
    } else {
        ResolvedTheme::Dark
    }
}

/// Returns the active semantic color palette for the current frame.
#[must_use]
pub fn palette() -> &'static ThemePalette {
    match active_theme() {
        ResolvedTheme::Dark => &DARK_PALETTE,
        ResolvedTheme::Light => &LIGHT_PALETTE,
    }
}

/// Normalizes a raw persisted/CLI theme string into `"dark"`, `"light"`, or `"system"`.
#[must_use]
pub fn normalize_theme_setting(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "light" => "light",
        "system" | "auto" => "system",
        _ => "dark",
    }
}

/// Resolves a theme setting string against the optional OS system theme.
#[must_use]
pub fn resolve_theme(setting: &str, system_theme: Option<egui::Theme>) -> ResolvedTheme {
    match normalize_theme_setting(setting) {
        "light" => ResolvedTheme::Light,
        "system" => match system_theme {
            Some(egui::Theme::Light) => ResolvedTheme::Light,
            _ => ResolvedTheme::Dark,
        },
        _ => ResolvedTheme::Dark,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_theme_settings() {
        assert_eq!(normalize_theme_setting("light"), "light");
        assert_eq!(normalize_theme_setting("  LIGHT "), "light");
        assert_eq!(normalize_theme_setting("system"), "system");
        assert_eq!(normalize_theme_setting("auto"), "system");
        assert_eq!(normalize_theme_setting("dark"), "dark");
        assert_eq!(normalize_theme_setting("unknown"), "dark");
        assert_eq!(normalize_theme_setting(""), "dark");
    }

    #[test]
    fn resolves_theme_with_system_fallback() {
        assert_eq!(
            resolve_theme("light", Some(egui::Theme::Dark)),
            ResolvedTheme::Light
        );
        assert_eq!(
            resolve_theme("dark", Some(egui::Theme::Light)),
            ResolvedTheme::Dark
        );
        assert_eq!(
            resolve_theme("system", Some(egui::Theme::Light)),
            ResolvedTheme::Light
        );
        assert_eq!(
            resolve_theme("system", Some(egui::Theme::Dark)),
            ResolvedTheme::Dark
        );
        assert_eq!(resolve_theme("system", None), ResolvedTheme::Dark);
    }

    #[test]
    fn set_active_theme_switches_palette() {
        set_active_theme(ResolvedTheme::Light);
        assert_eq!(active_theme(), ResolvedTheme::Light);
        assert_eq!(palette().bg_window, LIGHT_PALETTE.bg_window);

        set_active_theme(ResolvedTheme::Dark);
        assert_eq!(active_theme(), ResolvedTheme::Dark);
        assert_eq!(palette().bg_window, DARK_PALETTE.bg_window);
    }
}
