//! Settings search bar, Theme selector card (`Dark` / `Light` / `System`), and empty state.

use eframe::egui::{self, RichText, Ui};

use crate::app::WhpxGuiApp;
use crate::icons;
use crate::model::SettingsTab;
use crate::theme::{
    card_frame, normalize_theme_setting, palette, pill_badge, resolve_theme, ResolvedTheme,
};

/// Maps each of the 9 settings card indices to its single owning [`SettingsTab`].
#[must_use]
pub const fn card_belongs_to_tab(card_index: usize, tab: SettingsTab) -> bool {
    matches!(
        (card_index, tab),
        (0 | 1 | 4, SettingsTab::General)
            | (2 | 5, SettingsTab::Engine)
            | (3, SettingsTab::Registry)
            | (6..=8, SettingsTab::Advanced)
    )
}

/// Returns `true` when every whitespace-separated token in `query` matches
/// `title`, `subtitle`, or `keywords` case-insensitively.
#[must_use]
pub fn matches_settings_query(query: &str, title: &str, subtitle: &str, keywords: &str) -> bool {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return true;
    }
    let haystack = format!("{title} {subtitle} {keywords}").to_lowercase();
    trimmed
        .split_whitespace()
        .all(|tok| haystack.contains(&tok.to_lowercase()))
}

/// Computes visibility booleans for all 9 settings cards against the active search query.
#[must_use]
pub fn compute_settings_visibility(app: &WhpxGuiApp) -> [bool; 9] {
    let q = &app.settings_search;
    let specs = [
        (
            "settings.language.title",
            "settings.language.sub",
            "language locale i18n english korean spanish chinese japanese 언어 한국어 영어 일본어 중국어 스페인어",
        ),
        (
            "settings.theme.title",
            "settings.theme.sub",
            "theme appearance dark light system color mode 테마 다크 라이트 시스템 색상 화면",
        ),
        (
            "settings.vm.title",
            "settings.vm.sub",
            "shared vm openvmm cpu memory ram idle shutdown 공유 vm 메모리 코어 유휴 자동 종료",
        ),
        (
            "settings.registry.title",
            "settings.registry.sub",
            "registry oci auth login logout credentials token docker ghcr quay 레지스트리 로그인 계정 토큰 인증",
        ),
        (
            "settings.tray.title",
            "settings.tray.sub",
            "tray startup autostart windows minimize background 트레이 시작프로그램 백그라운드 최소화",
        ),
        (
            "settings.watchdog.title",
            "settings.watchdog.sub",
            "watchdog auto restart policy crash 워치독 자동 재시작 정책",
        ),
        (
            "settings.api.title",
            "settings.api.sub",
            "docker api pipe socket named pipe npipe compat 도커 파이프 소켓 호환",
        ),
        (
            "settings.net.title",
            "settings.net.sub",
            "network tuning vsock virtio jumbo mtu fast path 네트워크 튜닝 속도 점보",
        ),
        (
            "settings.remote.title",
            "settings.remote.sub",
            "remote ssh host docker socket 원격 ssh 호스트",
        ),
    ];
    let mut out = [false; 9];
    for (idx, (title_key, sub_key, keywords)) in specs.iter().enumerate() {
        out[idx] = matches_settings_query(q, app.i18n.t(title_key), app.i18n.t(sub_key), keywords);
    }
    out
}

/// Renders the pinned settings filter search bar above the scrollable card list.
pub fn render_settings_search_bar(app: &mut WhpxGuiApp, ui: &mut Ui, matched: usize, total: usize) {
    let p = palette();
    let has_query = !app.settings_search.trim().is_empty();

    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(icons::MAGNIFYING_GLASS)
                    .size(14.5)
                    .color(p.text_muted),
            );
            let field_width =
                (ui.available_width() - if has_query { 165.0 } else { 72.0 }).max(180.0);
            ui.add(
                egui::TextEdit::singleline(&mut app.settings_search)
                    .hint_text(app.i18n.t("settings.search.hint"))
                    .desired_width(field_width),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if has_query
                    && ui
                        .small_button(app.i18n.t("settings.search.clear"))
                        .clicked()
                {
                    app.settings_search.clear();
                }
                let badge_fg = if matched == 0 {
                    p.accent_red
                } else if has_query {
                    p.accent_blue
                } else {
                    p.text_secondary
                };
                let badge_bg = if matched == 0 {
                    p.accent_red_bg
                } else if has_query {
                    p.accent_blue_bg
                } else {
                    p.bg_elevated
                };
                pill_badge(ui, &format!("{matched} / {total}"), badge_fg, badge_bg);
            });
        });

        ui.add_space(6.0);
        if has_query {
            ui.label(
                RichText::new(app.i18n.t("settings.search.all_tabs"))
                    .size(11.0)
                    .color(p.text_muted),
            );
        } else {
            ui.horizontal(|ui| {
                for tab in SettingsTab::ALL {
                    let selected = app.settings_tab == tab;
                    if ui
                        .selectable_label(selected, app.i18n.t(tab.label_key()))
                        .clicked()
                    {
                        app.settings_tab = tab;
                    }
                }
            });
        }
    });
}

/// Renders the Language selector card (`Auto` + all embedded locales).
pub fn render_language_card(app: &mut WhpxGuiApp, ui: &mut Ui) {
    let p = palette();
    let locales = app.i18n.available_locales();
    let current_setting = app.i18n.setting_code().to_owned();
    let active_code = app.i18n.active_code().to_owned();
    let mut next_setting: Option<String> = None;

    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!(
                    "{} {}",
                    icons::GLOBE,
                    app.i18n.t("settings.language.title")
                ))
                .size(14.5)
                .strong()
                .color(p.text_primary),
            );
            ui.label(
                RichText::new(format!("· {}", app.i18n.t("settings.language.sub")))
                    .size(12.0)
                    .color(p.text_muted),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let selected_label = if current_setting.eq_ignore_ascii_case("auto") {
                    format!(
                        "{} ({})",
                        app.i18n.t("settings.language.auto"),
                        active_code.to_ascii_uppercase()
                    )
                } else {
                    locales
                        .iter()
                        .find(|l| l.code == current_setting)
                        .map_or_else(
                            || current_setting.clone(),
                            |l| format!("{} ({})", l.name, l.code),
                        )
                };
                egui::ComboBox::from_id_salt("tinbox_language_selector")
                    .width(230.0)
                    .selected_text(selected_label)
                    .show_ui(ui, |ui| {
                        let auto_selected = current_setting.eq_ignore_ascii_case("auto");
                        if ui
                            .selectable_label(auto_selected, app.i18n.t("settings.language.auto"))
                            .clicked()
                            && !auto_selected
                        {
                            next_setting = Some("auto".to_owned());
                        }
                        for loc in &locales {
                            let is_sel = current_setting == loc.code;
                            if ui
                                .selectable_label(is_sel, format!("{} ({})", loc.name, loc.code))
                                .clicked()
                                && !is_sel
                            {
                                next_setting = Some(loc.code.clone());
                            }
                        }
                    });
            });
        });
        ui.add_space(4.0);
        ui.label(
            RichText::new(app.i18n.t("settings.language.hint"))
                .size(11.0)
                .color(p.text_muted),
        );
    });

    if let Some(setting) = next_setting {
        app.set_language(ui.ctx(), setting);
    }
}

/// Renders the Appearance / Theme card (`Dark` / `Light` / `System`).
pub fn render_theme_card(app: &mut WhpxGuiApp, ui: &mut Ui) {
    let p = palette();
    let current = normalize_theme_setting(&app.settings.theme);
    let mut next_theme: Option<&'static str> = None;

    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!(
                    "{} {}",
                    icons::SLIDERS,
                    app.i18n.t("settings.theme.title")
                ))
                .size(14.5)
                .strong()
                .color(p.text_primary),
            );
            ui.label(
                RichText::new(format!("· {}", app.i18n.t("settings.theme.sub")))
                    .size(12.0)
                    .color(p.text_muted),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                for (code, key) in [
                    ("system", "settings.theme.system"),
                    ("light", "settings.theme.light"),
                    ("dark", "settings.theme.dark"),
                ] {
                    let selected = current == code;
                    if ui.selectable_label(selected, app.i18n.t(key)).clicked() && !selected {
                        next_theme = Some(code);
                    }
                }
            });
        });

        ui.add_space(4.0);
        let hint_text = if current == "system" {
            let resolved = resolve_theme("system", ui.ctx().system_theme());
            let mode_key = match resolved {
                ResolvedTheme::Dark => "settings.theme.dark",
                ResolvedTheme::Light => "settings.theme.light",
            };
            format!(
                "{} ({})",
                app.i18n.t("settings.theme.hint"),
                app.i18n.t(mode_key)
            )
        } else {
            app.i18n.t("settings.theme.hint").to_owned()
        };
        ui.label(RichText::new(hint_text).size(11.0).color(p.text_muted));
    });

    if let Some(mode) = next_theme {
        app.set_theme(ui.ctx(), mode.to_owned());
    }
}

/// Renders an empty state card when no settings card matches the active search query.
pub fn render_settings_empty_state(app: &mut WhpxGuiApp, ui: &mut Ui) {
    let p = palette();
    let query = app.settings_search.trim().to_owned();
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.vertical_centered(|ui| {
            ui.add_space(16.0);
            ui.label(
                RichText::new(app.i18n.tf("settings.search.empty", &[("query", &query)]))
                    .size(13.0)
                    .color(p.text_secondary),
            );
            ui.add_space(8.0);
            if ui.button(app.i18n.t("settings.search.clear")).clicked() {
                app.settings_search.clear();
            }
            ui.add_space(16.0);
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_empty_and_multitoken_queries() {
        assert!(matches_settings_query("", "Theme", "Dark or light", "테마"));
        assert!(matches_settings_query(
            "   ",
            "Theme",
            "Dark or light",
            "테마"
        ));
        assert!(matches_settings_query(
            "dark theme",
            "Theme",
            "Dark or light",
            "테마"
        ));
        assert!(matches_settings_query(
            "LIGHT",
            "Theme",
            "Dark or light",
            "테마"
        ));
        assert!(matches_settings_query(
            "테마 라이트",
            "Theme",
            "Dark or light",
            "테마 라이트 다크"
        ));
        assert!(!matches_settings_query(
            "ssh theme",
            "Theme",
            "Dark or light",
            "테마"
        ));
    }

    #[test]
    fn every_settings_card_maps_to_exactly_one_tab() {
        for idx in 0..9 {
            let count = SettingsTab::ALL
                .iter()
                .filter(|&&tab| card_belongs_to_tab(idx, tab))
                .count();
            assert_eq!(count, 1, "card {idx} must belong to exactly one tab");
        }
    }
}
