//! Container blade cards, host metrics box, and floating tooltip drawing primitives.

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Id, LayerId, Order, Painter, Pos2, Rect, Stroke,
    StrokeKind, Vec2,
};

use crate::i18n::I18n;
use crate::views::network_model::{ContainerBladeNode, NetworkTopology};

/// Localized badge strings rendered on each container blade.
pub struct BladeLabels<'a> {
    pub internal_only: &'a str,
    pub isolated_vm: &'a str,
    pub br0: &'a str,
}

/// Draws the 3 real-data summary metrics inside the top Host box.
pub fn draw_metrics_box(painter: &Painter, rect: Rect, topo: &NetworkTopology, i18n: &I18n) {
    painter.rect(
        rect,
        CornerRadius::same(8),
        crate::theme::palette().bg_panel,
        Stroke::new(1.0_f32, crate::theme::palette().border_subtle),
        StrokeKind::Inside,
    );
    let conflict_col = if topo.conflict_count > 0 {
        crate::theme::palette().accent_red
    } else {
        crate::theme::palette().text_muted
    };
    let (mid_label, mid_val) = if topo.int_count == 0 && !topo.shared_networks.is_empty() {
        let member_count: usize = topo
            .shared_networks
            .iter()
            .map(|g| g.member_blade_ids.len())
            .sum();
        let mc_s = member_count.to_string();
        (
            i18n.t("network.metrics.shared"),
            i18n.tf("network.metrics.count_nodes", &[("count", &mc_s)]),
        )
    } else {
        let ic_s = topo.int_count.to_string();
        (
            i18n.t("network.metrics.internal"),
            i18n.tf("network.metrics.count_items", &[("count", &ic_s)]),
        )
    };
    let ec_s = topo.ext_count.to_string();
    let cc_s = topo.conflict_count.to_string();
    let items = [
        (
            i18n.t("network.metrics.external"),
            i18n.tf("network.metrics.count_items", &[("count", &ec_s)]),
            crate::theme::palette().accent_blue,
        ),
        (mid_label, mid_val, crate::theme::palette().accent_emerald),
        (
            i18n.t("network.metrics.conflict"),
            i18n.tf("network.metrics.count_conflicts", &[("count", &cc_s)]),
            conflict_col,
        ),
    ];
    let cw = rect.width() / 3.0;
    for (idx, (label, val, col)) in items.iter().enumerate() {
        let cx = rect.min.x + cw * (idx as f32 + 0.5);
        if idx > 0 {
            let lx = rect.min.x + cw * idx as f32;
            painter.line_segment(
                [
                    Pos2::new(lx, rect.min.y + 12.0),
                    Pos2::new(lx, rect.max.y - 12.0),
                ],
                Stroke::new(1.0_f32, crate::theme::palette().border_subtle),
            );
        }
        painter.text(
            Pos2::new(cx, rect.min.y + 16.0),
            Align2::CENTER_CENTER,
            *label,
            FontId::proportional(11.0),
            crate::theme::palette().text_muted,
        );
        painter.text(
            Pos2::new(cx, rect.max.y - 22.0),
            Align2::CENTER_CENTER,
            val,
            FontId::monospace(17.0),
            *col,
        );
    }
}

/// Draws one middle-row container blade keeping its outer outline visibly legible even when dimmed.
pub fn draw_blade(
    painter: &Painter,
    rect: Rect,
    b: &ContainerBladeNode,
    selected: bool,
    highlighted: bool,
    labels: &BladeLabels<'_>,
) {
    let inner_alpha = if highlighted { 1.0_f32 } else { 0.42_f32 };
    let border = if selected {
        crate::theme::palette().accent_blue
    } else if b.is_shared_vm || b.internal_only {
        crate::theme::palette()
            .accent_emerald
            .linear_multiply(if highlighted { 0.85 } else { 0.45 })
    } else {
        crate::theme::palette()
            .text_muted
            .linear_multiply(if highlighted { 0.55 } else { 0.42 })
    };
    let border_w = if selected { 2.2_f32 } else { 1.4_f32 };
    painter.rect(
        rect,
        CornerRadius::same(9),
        crate::theme::palette().bg_panel,
        Stroke::new(border_w, border),
        StrokeKind::Inside,
    );

    if b.internal_only {
        let top_col = crate::theme::palette()
            .accent_emerald
            .linear_multiply(inner_alpha);
        let top_w = (labels.internal_only.chars().count() as f32 * 9.0 + 22.0).max(76.0);
        let top_rect = Rect::from_center_size(
            Pos2::new(rect.center().x, rect.min.y),
            Vec2::new(top_w, 18.0),
        );
        painter.rect(
            top_rect,
            CornerRadius::same(9),
            crate::theme::palette().bg_card,
            Stroke::new(1.0_f32, top_col),
            StrokeKind::Inside,
        );
        painter.text(
            top_rect.center(),
            Align2::CENTER_CENTER,
            labels.internal_only,
            FontId::monospace(10.5),
            top_col,
        );
    }

    let status_col = (if b.status == "running" {
        crate::theme::palette().accent_emerald
    } else {
        crate::theme::palette().text_muted
    })
    .linear_multiply(inner_alpha);
    painter.circle_filled(
        Pos2::new(rect.min.x + 15.0, rect.min.y + 30.0),
        4.0,
        status_col,
    );
    let inner_clip = painter.with_clip_rect(Rect::from_min_max(
        Pos2::new(rect.min.x + 2.0, rect.min.y + 10.0),
        Pos2::new(rect.max.x - 6.0, rect.max.y - 2.0),
    ));
    inner_clip.text(
        Pos2::new(rect.min.x + 25.0, rect.min.y + 30.0),
        Align2::LEFT_CENTER,
        &b.name,
        FontId::proportional(13.0),
        crate::theme::palette()
            .text_primary
            .linear_multiply(inner_alpha),
    );
    let ip_col = (if b.is_shared_vm {
        crate::theme::palette().accent_emerald
    } else if b.backend == "openvmm" || b.backend == "docker" {
        crate::theme::palette().accent_sky
    } else {
        crate::theme::palette().accent_amber
    })
    .linear_multiply(inner_alpha);
    inner_clip.text(
        Pos2::new(rect.min.x + 13.0, rect.min.y + 52.0),
        Align2::LEFT_CENTER,
        &b.vip,
        FontId::monospace(11.0),
        ip_col,
    );
    if b.vip != b.network_label {
        inner_clip.text(
            Pos2::new(rect.min.x + 13.0, rect.min.y + 74.0),
            Align2::LEFT_CENTER,
            &b.network_label,
            FontId::proportional(10.5),
            crate::theme::palette()
                .text_muted
                .linear_multiply(inner_alpha),
        );
    }

    let vm_badge = if b.is_shared_vm {
        Some((
            labels.br0,
            crate::theme::palette().accent_emerald,
            crate::theme::palette().accent_emerald_bg,
        ))
    } else if b.is_isolated_vm {
        let (fg, bg) = if b.backend.eq_ignore_ascii_case("openvmm") {
            (
                crate::theme::palette().accent_sky,
                crate::theme::palette().accent_sky_bg,
            )
        } else {
            (
                crate::theme::palette().accent_amber,
                crate::theme::palette().accent_amber_bg,
            )
        };
        Some((labels.isolated_vm, fg, bg))
    } else {
        None
    };
    if let Some((text, fg, bg)) = vm_badge {
        let galley = painter.layout_no_wrap(
            text.to_owned(),
            FontId::monospace(9.5),
            fg.linear_multiply(inner_alpha),
        );
        let pad = Vec2::new(5.0, 2.0);
        let size = galley.size() + pad * 2.0;
        let badge_rect = Rect::from_min_size(
            Pos2::new(rect.max.x - 10.0 - size.x, rect.min.y + 74.0 - size.y * 0.5),
            size,
        );
        painter.rect(
            badge_rect,
            CornerRadius::same(4),
            bg.linear_multiply(inner_alpha),
            Stroke::new(1.0_f32, fg.linear_multiply(0.55 * inner_alpha)),
            StrokeKind::Inside,
        );
        painter.galley(
            badge_rect.min + pad,
            galley,
            fg.linear_multiply(inner_alpha),
        );
    }
}

/// Renders a crisp floating monospace pop-tip clamped inside the current screen rect.
pub fn draw_poptip(ctx: &egui::Context, pointer_pos: Pos2, text: &str, accent: Color32) {
    let layer = LayerId::new(Order::Tooltip, Id::new("network_canvas_poptip"));
    let painter = ctx.layer_painter(layer);
    let font = FontId::monospace(11.5);
    let galley = painter.layout_no_wrap(text.to_owned(), font, accent);
    let pad = Vec2::new(10.0, 5.0);
    let size = galley.size() + pad * 2.0;
    let screen = ctx.screen_rect();
    let mut min = pointer_pos + Vec2::new(12.0, -size.y - 10.0);
    if min.x + size.x > screen.max.x - 8.0 {
        min.x = (screen.max.x - size.x - 8.0).max(screen.min.x + 8.0);
    }
    if min.y < screen.min.y + 8.0 {
        min.y = pointer_pos.y + 16.0;
    }
    let rect = Rect::from_min_size(min, size);
    painter.rect(
        rect,
        CornerRadius::same(6),
        crate::theme::palette().bg_card,
        Stroke::new(1.0_f32, crate::theme::palette().border_subtle),
        StrokeKind::Inside,
    );
    painter.galley(rect.min + pad, galley, accent);
}
