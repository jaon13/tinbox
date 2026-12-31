//! Shell chrome rendering: left navigation sidebar, engine status card, top bar, and toast footer.

use eframe::egui::{self, Color32, CornerRadius, Frame, Margin, RichText, Stroke, Ui};

use crate::icons;
use crate::model::NavView;
use crate::theme::{icon_pill, status_dot};

use super::WhpxGuiApp;

impl WhpxGuiApp {
    pub(super) fn render_sidebar(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("orb_sidebar")
            .exact_width(226.0)
            .resizable(false)
            .frame(
                Frame::new()
                    .fill(crate::theme::palette().bg_sidebar)
                    .inner_margin(Margin::same(14)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    icon_pill(
                        ui,
                        icons::LIGHTNING,
                        "WHPX",
                        crate::theme::palette().accent_amber,
                        crate::theme::palette().accent_amber_bg,
                    );
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("tinbox")
                                .size(15.5)
                                .strong()
                                .color(crate::theme::palette().text_primary),
                        );
                        ui.label(
                            RichText::new("Native MicroVM GUI")
                                .size(10.5)
                                .color(crate::theme::palette().text_muted),
                        );
                    });
                });
                ui.add_space(12.0);
                ui.separator();
                ui.add_space(8.0);

                for view in NavView::ALL {
                    self.render_sidebar_button(ui, view);
                    ui.add_space(4.0);
                }

                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    self.render_engine_status_card(ui);
                });
            });
    }

    fn render_sidebar_button(&mut self, ui: &mut Ui, view: NavView) {
        let active = self.active_view == view;
        let count_text = match view {
            NavView::Containers => format!(
                "{}/{}",
                self.snapshot.running_count(),
                self.snapshot.total_count()
            ),
            NavView::Stacks => self.snapshot.stacks.len().to_string(),
            NavView::Network => {
                let topo = crate::views::network_model::build_network_topology(&self.snapshot);
                (topo.ext_count + topo.int_count).to_string()
            }
            NavView::Snapshots => self.snapshot.snapshots.len().to_string(),
            NavView::Images => self.snapshot.images.len().to_string(),
            NavView::Volumes => crate::ops_storage::cached_volume_count().to_string(),
            NavView::Kernels => self
                .snapshot
                .kernel_report
                .as_ref()
                .map_or_else(|| "0".to_owned(), |r| r.backends.len().to_string()),
            NavView::Settings => {
                let bg = self.background.status_snapshot();
                if bg.primary_active || bg.compat_active {
                    "API".to_owned()
                } else {
                    "Off".to_owned()
                }
            }
        };

        let frame = Frame::new()
            .fill(if active {
                crate::theme::palette().bg_card_selected
            } else {
                Color32::TRANSPARENT
            })
            .stroke(Stroke::new(
                1.0_f32,
                if active {
                    crate::theme::palette().border_active
                } else {
                    Color32::TRANSPARENT
                },
            ))
            .corner_radius(CornerRadius::same(7))
            .inner_margin(Margin::symmetric(10, 7));

        let resp = frame.show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(view.icon()).size(16.0).color(if active {
                    crate::theme::palette().accent_blue
                } else {
                    crate::theme::palette().text_secondary
                }));
                ui.add_space(2.0);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(self.i18n.t(view.title_key()))
                            .size(13.0)
                            .strong()
                            .color(if active {
                                crate::theme::palette().text_primary
                            } else {
                                crate::theme::palette().text_secondary
                            }),
                    );
                    ui.label(
                        RichText::new(self.i18n.t(view.subtitle_key()))
                            .size(10.5)
                            .color(crate::theme::palette().text_muted),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    Frame::new()
                        .fill(if active {
                            crate::theme::palette().bg_elevated
                        } else {
                            crate::theme::palette().bg_card
                        })
                        .corner_radius(CornerRadius::same(5))
                        .inner_margin(Margin::symmetric(6, 2))
                        .show(ui, |ui| {
                            ui.label(RichText::new(count_text).size(11.0).monospace().color(
                                if active {
                                    crate::theme::palette().accent_blue
                                } else {
                                    crate::theme::palette().text_muted
                                },
                            ));
                        });
                });
            });
        });

        if resp.response.interact(egui::Sense::click()).clicked() {
            self.active_view = view;
        }
    }

    fn render_engine_status_card(&self, ui: &mut Ui) {
        let card_w = ui.available_width();
        Frame::new()
            .fill(crate::theme::palette().bg_card)
            .stroke(Stroke::new(1.0_f32, crate::theme::palette().border_subtle))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                let inner_w = (card_w - 20.0).max(120.0);
                ui.set_width(inner_w);
                ui.set_max_width(inner_w);
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        status_dot(ui, true, false);
                        ui.label(
                            RichText::new(self.i18n.t("sidebar.engine_ready"))
                                .size(12.0)
                                .strong()
                                .color(crate::theme::palette().text_primary),
                        );
                    });
                    ui.add_space(5.0);
                    ui.horizontal(|ui| {
                        icon_pill(
                            ui,
                            icons::LIGHTNING,
                            "WHPX",
                            crate::theme::palette().accent_amber,
                            crate::theme::palette().accent_amber_bg,
                        );
                        if self.snapshot.openvmm_available {
                            icon_pill(
                                ui,
                                icons::STACK,
                                "OpenVMM",
                                crate::theme::palette().accent_sky,
                                crate::theme::palette().accent_sky_bg,
                            );
                        } else {
                            icon_pill(
                                ui,
                                icons::STACK,
                                self.i18n.t("sidebar.no_vmm"),
                                crate::theme::palette().text_muted,
                                crate::theme::palette().bg_panel,
                            );
                        }
                    });
                    let bg = self.background.status_snapshot();
                    let api_up = bg.primary_active || bg.compat_active;
                    if api_up || self.tray.is_some() {
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if api_up {
                                icon_pill(
                                    ui,
                                    icons::CHECK_CIRCLE,
                                    self.i18n.t("sidebar.api"),
                                    crate::theme::palette().accent_emerald,
                                    crate::theme::palette().accent_emerald_bg,
                                );
                            }
                            if self.tray.is_some() {
                                icon_pill(
                                    ui,
                                    icons::SLIDERS,
                                    self.i18n.t("sidebar.tray"),
                                    crate::theme::palette().accent_sky,
                                    crate::theme::palette().accent_sky_bg,
                                );
                            }
                        });
                    }
                    ui.add_space(6.0);
                    let run_s = self.snapshot.running_count().to_string();
                    let stk_s = self.snapshot.stacks.len().to_string();
                    let snap_s = self.snapshot.snapshots.len().to_string();
                    let lang_tag = self.i18n.active_code().to_ascii_uppercase();
                    ui.label(
                        RichText::new(format!(
                            "{} · {lang_tag}",
                            self.i18n.tf(
                                "sidebar.summary",
                                &[("run", &run_s), ("stk", &stk_s), ("snap", &snap_s)],
                            )
                        ))
                        .size(10.0)
                        .monospace()
                        .color(crate::theme::palette().text_secondary),
                    );
                });
            });
    }

    pub(super) fn render_top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("orb_topbar")
            .exact_height(46.0)
            .resizable(false)
            .frame(
                Frame::new()
                    .fill(crate::theme::palette().bg_panel)
                    .inner_margin(Margin::symmetric(14, 8)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(self.active_view.icon())
                            .size(16.5)
                            .color(crate::theme::palette().accent_blue),
                    );
                    ui.label(
                        RichText::new(self.i18n.t(self.active_view.title_key()))
                            .size(15.5)
                            .strong()
                            .color(crate::theme::palette().text_primary),
                    );
                    ui.label(
                        RichText::new(format!(
                            "· {}",
                            self.i18n.t(self.active_view.subtitle_key())
                        ))
                        .size(12.5)
                        .color(crate::theme::palette().text_muted),
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let cmd_btn = egui::Button::new(
                            RichText::new(format!(
                                "{}  Ctrl+K  {}",
                                icons::COMMAND,
                                self.i18n.t("topbar.palette")
                            ))
                            .size(12.0)
                            .color(crate::theme::palette().text_primary),
                        )
                        .fill(crate::theme::palette().bg_elevated)
                        .stroke(Stroke::new(1.0_f32, crate::theme::palette().border_subtle))
                        .corner_radius(CornerRadius::same(7));
                        if ui.add(cmd_btn).clicked() {
                            self.palette.open = true;
                            self.palette.query.clear();
                            self.palette.selected_idx = 0;
                            self.palette.just_opened = true;
                        }

                        if ui
                            .button(format!(
                                "{}  {}",
                                icons::ARROWS_CLOCKWISE,
                                self.i18n.t("topbar.refresh")
                            ))
                            .clicked()
                        {
                            self.refresh_all();
                            let msg = self.i18n.t("topbar.refreshed").to_owned();
                            self.set_toast(msg, false);
                        }
                    });
                });
            });
    }

    pub(super) fn render_toast_footer(&mut self, ctx: &egui::Context) {
        let Some(toast) = self.toast.clone() else {
            return;
        };
        let (bg, border, fg) = if toast.is_error {
            (
                crate::theme::palette().accent_red_bg,
                crate::theme::palette().accent_red,
                crate::theme::palette().accent_red,
            )
        } else {
            (
                crate::theme::palette().accent_emerald_bg,
                crate::theme::palette().accent_emerald,
                crate::theme::palette().accent_emerald,
            )
        };
        egui::TopBottomPanel::bottom("orb_toast_bar")
            .frame(
                Frame::new()
                    .fill(bg)
                    .stroke(Stroke::new(1.0_f32, border.linear_multiply(0.5)))
                    .inner_margin(Margin::symmetric(14, 6)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&toast.text).size(12.0).color(fg));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button(self.i18n.t("common.dismiss")).clicked() {
                            self.toast = None;
                        }
                    });
                });
            });
    }
}
