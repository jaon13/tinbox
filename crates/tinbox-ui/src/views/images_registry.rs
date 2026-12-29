//! OCI Registry quick-picks, direct pull bar, and explicit user-initiated search panel.

use eframe::egui::{self, Color32, CornerRadius, Frame, Margin, RichText, ScrollArea, Stroke, Ui};
use tinbox::oci::search::{RegistrySearchHit, QUICK_IMAGE_PRESETS};

use crate::app::WhpxGuiApp;
use crate::icons;
use crate::theme::{card_frame, icon_pill, pill_badge};

const SEARCH_REGISTRIES: [&str; 2] = ["docker.io", "quay.io"];

/// Builds a unique map key for a registry search hit across registries.
#[must_use]
pub fn hit_repo_key(hit: &RegistrySearchHit) -> String {
    format!("{}/{}", hit.registry, hit.name)
}

/// Builds a pullable OCI image reference for a search hit and tag.
#[must_use]
pub fn hit_image_ref(hit: &RegistrySearchHit, tag: &str) -> String {
    let t = tag.trim();
    let clean_tag = if t.is_empty() { "latest" } else { t };
    if hit.registry.eq_ignore_ascii_case("docker.io") {
        format!("{}:{clean_tag}", hit.name)
    } else {
        format!("{}/{}:{clean_tag}", hit.registry, hit.name)
    }
}

/// Renders the Direct OCI Pull bar and Quick Picks preset pills (independent of search APIs).
pub fn render_pull_and_presets_card(app: &mut WhpxGuiApp, ui: &mut Ui) {
    let mut pull_target: Option<String> = None;

    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            let title = format!(
                "{} {}",
                icons::DOWNLOAD_SIMPLE,
                app.i18n.t("images.pull.title")
            );
            ui.label(
                RichText::new(title)
                    .size(13.5)
                    .strong()
                    .color(crate::theme::palette().text_primary),
            );
            let resp = ui.add(
                egui::TextEdit::singleline(&mut app.pull_image_input)
                    .hint_text(app.i18n.t("images.pull.hint"))
                    .desired_width(280.0),
            );
            let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let pull_lbl = format!(
                "{} {}",
                icons::DOWNLOAD_SIMPLE,
                app.i18n.t("images.pull.button")
            );
            let pull_btn = egui::Button::new(
                RichText::new(pull_lbl)
                    .size(12.5)
                    .strong()
                    .color(Color32::WHITE),
            )
            .fill(crate::theme::palette().accent_blue)
            .corner_radius(CornerRadius::same(7));
            if (ui.add(pull_btn).clicked() || enter) && !app.pull_image_input.trim().is_empty() {
                pull_target = Some(app.pull_image_input.trim().to_owned());
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let b_lbl = format!(
                    "{} {}",
                    icons::HAMMER,
                    app.i18n.t("images.build_dockerfile")
                );
                if ui.button(b_lbl).clicked() {
                    app.build_image_form.open = true;
                }
            });
        });

        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(app.i18n.t("images.quick_picks"))
                    .size(11.5)
                    .color(crate::theme::palette().text_muted),
            );
            for preset in QUICK_IMAGE_PRESETS {
                let chip = egui::Button::new(
                    RichText::new(preset.reference)
                        .size(11.0)
                        .monospace()
                        .color(crate::theme::palette().text_primary),
                )
                .fill(crate::theme::palette().bg_elevated)
                .stroke(Stroke::new(1.0_f32, crate::theme::palette().border_subtle))
                .corner_radius(CornerRadius::same(6));
                let tip = format!(
                    "{} ({}) — {}",
                    preset.label, preset.category, preset.reference
                );
                if ui.add(chip).on_hover_text(tip).clicked() {
                    app.pull_image_input = preset.reference.to_owned();
                    pull_target = Some(preset.reference.to_owned());
                }
            }
        });
    });

    if let Some(reference) = pull_target {
        app.trigger_pull_image(reference);
    }
}

/// Renders the explicit, user-initiated OCI Registry Search card (`docker.io` / `quay.io`).
/// Never fires network requests while typing.
pub fn render_registry_search_card(app: &mut WhpxGuiApp, ui: &mut Ui) {
    let mut run_search: Option<(String, String)> = None;
    let mut load_tags: Option<(String, String)> = None;
    let mut pull_ref: Option<String> = None;
    let mut run_ref: Option<String> = None;

    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            let title = format!(
                "{} {}",
                icons::MAGNIFYING_GLASS,
                app.i18n.t("images.search.title")
            );
            ui.label(
                RichText::new(title)
                    .size(14.0)
                    .strong()
                    .color(crate::theme::palette().text_primary),
            );
            let sub = format!("· {}", app.i18n.t("images.search.sub"));
            ui.label(
                RichText::new(sub)
                    .size(11.5)
                    .color(crate::theme::palette().text_muted),
            );
        });

        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            for reg in SEARCH_REGISTRIES {
                let selected = app.registry_search.registry == reg;
                if crate::theme::registry_select_chip(ui, reg, selected) {
                    app.registry_search.registry = reg.to_owned();
                }
            }

            let query_resp = ui.add(
                egui::TextEdit::singleline(&mut app.registry_search.query)
                    .hint_text(app.i18n.t("images.search.hint"))
                    .desired_width(300.0),
            );
            let enter = query_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let busy = app.registry_search.searching;
            let btn_key = if busy {
                "images.search.searching"
            } else {
                "images.search.button"
            };
            let btn_lbl = format!("{} {}", icons::MAGNIFYING_GLASS, app.i18n.t(btn_key));
            let search_btn = egui::Button::new(
                RichText::new(btn_lbl)
                    .size(12.0)
                    .strong()
                    .color(Color32::WHITE),
            )
            .fill(crate::theme::palette().accent_blue)
            .corner_radius(CornerRadius::same(7));

            let can_search = !busy && !app.registry_search.query.trim().is_empty();
            if ui.add_enabled(can_search, search_btn).clicked() || (enter && can_search) {
                run_search = Some((
                    app.registry_search.registry.clone(),
                    app.registry_search.query.trim().to_owned(),
                ));
            }
        });

        if let Some(err) = app.registry_search.error.clone() {
            ui.add_space(6.0);
            Frame::new()
                .fill(crate::theme::palette().accent_red_bg)
                .stroke(Stroke::new(
                    1.0_f32,
                    crate::theme::palette().accent_red.linear_multiply(0.5),
                ))
                .corner_radius(CornerRadius::same(7))
                .inner_margin(Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new(err)
                            .size(11.5)
                            .color(crate::theme::palette().accent_red),
                    );
                    let fb = app.i18n.t("images.search.fallback_hint");
                    ui.label(
                        RichText::new(fb)
                            .size(11.0)
                            .color(crate::theme::palette().accent_amber),
                    );
                });
        }

        if app.registry_search.results.is_empty() {
            if !app.registry_search.searching && app.registry_search.error.is_none() {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(app.i18n.t("images.search.empty"))
                        .size(11.5)
                        .color(crate::theme::palette().text_muted),
                );
            }
            return;
        }

        ui.add_space(8.0);
        let hits = app.registry_search.results.clone();
        let loading_repo = app.registry_search.tags_loading_repo.clone();
        ScrollArea::vertical()
            .id_salt("oci_search_results_scroll")
            .max_height(240.0)
            .show(ui, |ui| {
                for hit in &hits {
                    let repo_key = hit_repo_key(hit);
                    let selected_tag = app
                        .registry_search
                        .selected_tag
                        .entry(repo_key.clone())
                        .or_insert_with(|| "latest".to_owned());
                    let cached_tags = app.registry_search.tags_cache.get(&repo_key);
                    let image_ref = hit_image_ref(hit, selected_tag);

                    Frame::new()
                        .fill(crate::theme::palette().bg_panel)
                        .stroke(Stroke::new(1.0_f32, crate::theme::palette().border_subtle))
                        .corner_radius(CornerRadius::same(7))
                        .inner_margin(Margin::symmetric(10, 7))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(&hit.name)
                                        .size(12.5)
                                        .strong()
                                        .color(crate::theme::palette().text_primary),
                                );
                                if hit.is_official {
                                    icon_pill(
                                        ui,
                                        icons::CHECK_CIRCLE,
                                        app.i18n.t("images.search.official"),
                                        crate::theme::palette().accent_emerald,
                                        crate::theme::palette().accent_emerald_bg,
                                    );
                                }
                                let stars_s = hit.star_count.to_string();
                                let stars_lbl =
                                    app.i18n.tf("images.search.stars", &[("count", &stars_s)]);
                                pill_badge(
                                    ui,
                                    &stars_lbl,
                                    crate::theme::palette().accent_amber,
                                    crate::theme::palette().accent_amber_bg,
                                );

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let run_lbl = format!(
                                            "{} {}",
                                            icons::PLAY,
                                            app.i18n.t("images.action.run")
                                        );
                                        if ui.small_button(run_lbl).clicked() {
                                            run_ref = Some(image_ref.clone());
                                        }
                                        let pull_lbl = format!(
                                            "{} {}",
                                            icons::DOWNLOAD_SIMPLE,
                                            app.i18n.t("images.action.pull")
                                        );
                                        if ui.small_button(pull_lbl).clicked() {
                                            pull_ref = Some(image_ref.clone());
                                        }
                                        if let Some(tags) = cached_tags {
                                            egui::ComboBox::from_id_salt((
                                                "oci_tag_combo",
                                                &repo_key,
                                            ))
                                            .width(105.0)
                                            .selected_text(selected_tag.as_str())
                                            .show_ui(
                                                ui,
                                                |ui| {
                                                    for tag in tags {
                                                        ui.selectable_value(
                                                            selected_tag,
                                                            tag.clone(),
                                                            tag,
                                                        );
                                                    }
                                                },
                                            );
                                        } else {
                                            let is_loading =
                                                loading_repo.as_deref() == Some(repo_key.as_str());
                                            let t_key = if is_loading {
                                                "images.search.tags_loading"
                                            } else {
                                                "images.search.tags"
                                            };
                                            if ui
                                                .add_enabled(
                                                    !is_loading,
                                                    egui::Button::new(app.i18n.t(t_key)).small(),
                                                )
                                                .clicked()
                                            {
                                                load_tags = Some((
                                                    repo_key.clone(),
                                                    hit_image_ref(hit, "latest"),
                                                ));
                                            }
                                        }
                                    },
                                );
                            });

                            let desc = hit.description.trim();
                            if !desc.is_empty() {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(desc)
                                            .size(11.0)
                                            .color(crate::theme::palette().text_secondary),
                                    )
                                    .truncate(),
                                );
                            }
                        });
                    ui.add_space(4.0);
                }
            });
    });

    if let Some((registry, query)) = run_search {
        app.trigger_registry_search(registry, query);
    }
    if let Some((repo_key, base_ref)) = load_tags {
        app.trigger_registry_tags(repo_key, base_ref);
    }
    if let Some(reference) = pull_ref {
        app.pull_image_input = reference.clone();
        app.trigger_pull_image(reference);
    }
    if let Some(reference) = run_ref {
        app.new_container_form.image = reference;
        app.new_container_form.isolate = false;
        app.new_container_form.cmd.clear();
        app.new_container_form.open = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_hit(registry: &str, name: &str) -> RegistrySearchHit {
        RegistrySearchHit {
            registry: registry.to_owned(),
            name: name.to_owned(),
            description: String::new(),
            star_count: 10,
            is_official: false,
            is_automated: false,
        }
    }

    #[test]
    fn builds_correct_repo_key_and_pull_ref() {
        let hub = sample_hit("docker.io", "alpine");
        assert_eq!(hit_repo_key(&hub), "docker.io/alpine");
        assert_eq!(hit_image_ref(&hub, "3.20"), "alpine:3.20");
        assert_eq!(hit_image_ref(&hub, ""), "alpine:latest");

        let quay = sample_hit("quay.io", "coreos/etcd");
        assert_eq!(hit_repo_key(&quay), "quay.io/coreos/etcd");
        assert_eq!(hit_image_ref(&quay, "v3.5"), "quay.io/coreos/etcd:v3.5");
    }
}
