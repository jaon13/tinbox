//! `Ctrl+K` Command Palette overlay with dimmed backdrop and keyboard navigation.

use eframe::egui::{
    self, Align2, Color32, CornerRadius, Margin, RichText, ScrollArea, Stroke, Vec2,
};

use crate::app::WhpxGuiApp;
use crate::icons;
use crate::model::{build_palette_items, PaletteCommand};
use crate::theme::icon_pill;

pub(super) fn render_command_palette(app: &mut WhpxGuiApp, ctx: &egui::Context) {
    // Dim backdrop over underlying view
    let screen = ctx.screen_rect();
    egui::Area::new(egui::Id::new("palette_backdrop"))
        .order(egui::Order::Middle)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            let (_rect, resp) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
            let backdrop = match crate::theme::active_theme() {
                crate::theme::ResolvedTheme::Dark => {
                    Color32::from_rgba_unmultiplied(8, 10, 15, 115)
                }
                crate::theme::ResolvedTheme::Light => {
                    Color32::from_rgba_unmultiplied(15, 23, 42, 75)
                }
            };
            ui.painter().rect_filled(screen, 0.0, backdrop);
            if resp.clicked() {
                app.palette.open = false;
            }
        });

    let items = build_palette_items(&app.snapshot, &app.palette.query);
    if !items.is_empty() {
        app.palette.selected_idx = app.palette.selected_idx.min(items.len() - 1);
    } else {
        app.palette.selected_idx = 0;
    }

    let mut chosen: Option<PaletteCommand> = None;
    let key_down = ctx.input(|i| i.key_pressed(egui::Key::ArrowDown));
    let key_up = ctx.input(|i| i.key_pressed(egui::Key::ArrowUp));
    let key_enter = ctx.input(|i| i.key_pressed(egui::Key::Enter));
    let key_esc = ctx.input(|i| i.key_pressed(egui::Key::Escape));

    if key_esc {
        app.palette.open = false;
        return;
    }
    if key_down && !items.is_empty() {
        app.palette.selected_idx = (app.palette.selected_idx + 1) % items.len();
    }
    if key_up && !items.is_empty() {
        app.palette.selected_idx = (app.palette.selected_idx + items.len() - 1) % items.len();
    }
    if key_enter {
        if let Some(item) = items.get(app.palette.selected_idx) {
            chosen = Some(item.command.clone());
        }
    }

    egui::Window::new("Command Palette")
        .title_bar(false)
        .collapsible(false)
        .resizable(false)
        .order(egui::Order::Foreground)
        .anchor(Align2::CENTER_TOP, Vec2::new(0.0, 290.0))
        .fixed_size(Vec2::new(580.0, 412.0))
        .frame(
            egui::Frame::new()
                .fill(crate::theme::palette().bg_panel)
                .stroke(Stroke::new(1.5_f32, crate::theme::palette().border_active))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(Margin::same(14)),
        )
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                icon_pill(
                    ui,
                    icons::COMMAND,
                    "Ctrl+K",
                    crate::theme::palette().accent_blue,
                    crate::theme::palette().accent_blue_bg,
                );
                ui.label(
                    RichText::new(app.i18n.t("palette.title"))
                        .size(13.5)
                        .strong()
                        .color(crate::theme::palette().text_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(app.i18n.t("palette.hints"))
                            .size(11.0)
                            .color(crate::theme::palette().text_muted),
                    );
                });
            });
            ui.add_space(8.0);

            let input_resp = ui.add(
                egui::TextEdit::singleline(&mut app.palette.query)
                    .hint_text(
                        app.i18n
                            .tf("palette.search_hint", &[("icon", icons::MAGNIFYING_GLASS)]),
                    )
                    .desired_width(f32::INFINITY),
            );
            if app.palette.just_opened {
                input_resp.request_focus();
                app.palette.just_opened = false;
            }
            ui.add_space(8.0);
            ui.separator();
            ui.add_space(6.0);

            ScrollArea::vertical()
                .id_salt("palette_items_scroll")
                .max_height(312.0)
                .show(ui, |ui| {
                    if items.is_empty() {
                        ui.label(
                            RichText::new(app.i18n.t("palette.empty"))
                                .color(crate::theme::palette().text_muted),
                        );
                        return;
                    }
                    for (idx, item) in items.iter().enumerate() {
                        let is_sel = idx == app.palette.selected_idx;
                        let frame = egui::Frame::new()
                            .fill(if is_sel {
                                crate::theme::palette().bg_card_selected
                            } else {
                                crate::theme::palette().bg_card
                            })
                            .stroke(Stroke::new(
                                1.0_f32,
                                if is_sel {
                                    crate::theme::palette().border_active
                                } else {
                                    crate::theme::palette().border_subtle
                                },
                            ))
                            .corner_radius(CornerRadius::same(7))
                            .inner_margin(Margin::symmetric(10, 7));
                        let resp = frame.show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let cat_icon = match item.category {
                                    "Navigate" => icons::CUBE,
                                    "Container" => icons::TERMINAL_WINDOW,
                                    "Snapshot" => icons::CAMERA,
                                    "Image" => icons::DISC,
                                    "System" => icons::ARROWS_CLOCKWISE,
                                    _ => icons::LIGHTNING,
                                };
                                icon_pill(
                                    ui,
                                    cat_icon,
                                    item.category,
                                    crate::theme::palette().accent_indigo,
                                    crate::theme::palette().accent_indigo_bg,
                                );
                                ui.vertical(|ui| {
                                    ui.label(
                                        RichText::new(&item.title)
                                            .size(13.0)
                                            .strong()
                                            .color(crate::theme::palette().text_primary),
                                    );
                                    ui.label(
                                        RichText::new(&item.subtitle)
                                            .size(11.0)
                                            .color(crate::theme::palette().text_secondary),
                                    );
                                });
                                if !item.shortcut.is_empty() {
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            egui::Frame::new()
                                                .fill(crate::theme::palette().bg_elevated)
                                                .corner_radius(CornerRadius::same(5))
                                                .inner_margin(Margin::symmetric(6, 2))
                                                .show(ui, |ui| {
                                                    ui.label(
                                                        RichText::new(item.shortcut)
                                                            .size(11.0)
                                                            .monospace()
                                                            .color(
                                                                crate::theme::palette()
                                                                    .text_secondary,
                                                            ),
                                                    );
                                                });
                                        },
                                    );
                                }
                            });
                        });
                        if resp.response.interact(egui::Sense::click()).clicked() {
                            chosen = Some(item.command.clone());
                        }
                        ui.add_space(4.0);
                    }
                });
        });

    if let Some(cmd) = chosen {
        app.palette.open = false;
        app.execute_palette_command(cmd);
    }
}
