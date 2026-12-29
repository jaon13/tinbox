//! Low-level `egui::Painter` primitives for the 4-layer `Network` switch canvas.

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Id, LayerId, Order, Painter, Pos2, Rect, Stroke,
    StrokeKind, Vec2,
};

use crate::i18n::I18n;
use crate::theme::{
    ACCENT_AMBER, ACCENT_BLUE, ACCENT_EMERALD, ACCENT_RED, ACCENT_SKY, BG_CARD, BG_PANEL,
    BORDER_SUBTLE, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY,
};
use crate::views::network_model::{ContainerBladeNode, NetworkTopology};

/// Draws one compact RJ45 port socket (no line-side dot) and returns its clickable rect.
pub fn draw_rj45_socket(
    painter: &Painter,
    center: Pos2,
    color: Color32,
    slot: &str,
    port: &str,
    selected: bool,
    highlighted: bool,
) -> Rect {
    let alpha = if highlighted { 1.0_f32 } else { 0.16_f32 };
    let col = color.linear_multiply(alpha);
    let rect = Rect::from_center_size(center, Vec2::new(42.0, 30.0));
    painter.text(
        Pos2::new(center.x, rect.min.y - 6.0),
        Align2::CENTER_BOTTOM,
        slot,
        FontId::monospace(11.0),
        TEXT_PRIMARY.linear_multiply(alpha),
    );
    painter.rect(
        rect,
        CornerRadius::same(5),
        BG_PANEL.linear_multiply(if highlighted { 1.0 } else { 0.45 }),
        Stroke::new(if selected { 2.0_f32 } else { 1.2_f32 }, col),
        StrokeKind::Inside,
    );
    let inner = Rect::from_center_size(center + Vec2::new(0.0, 1.0), Vec2::new(22.0, 15.0));
    painter.rect(
        inner,
        CornerRadius::same(2),
        BG_CARD.linear_multiply(if highlighted { 1.0 } else { 0.45 }),
        Stroke::new(1.0_f32, BORDER_SUBTLE.linear_multiply(alpha)),
        StrokeKind::Inside,
    );
    let pin_col = ACCENT_AMBER.linear_multiply(alpha);
    for i in [-6.0_f32, -2.0, 2.0, 6.0] {
        painter.line_segment(
            [
                Pos2::new(center.x + i, inner.max.y - 5.0),
                Pos2::new(center.x + i, inner.max.y - 1.0),
            ],
            Stroke::new(1.3_f32, pin_col),
        );
    }
    painter.text(
        Pos2::new(center.x, rect.max.y + 4.0),
        Align2::CENTER_TOP,
        port,
        FontId::monospace(11.0),
        TEXT_SECONDARY.linear_multiply(alpha),
    );
    Rect::from_min_max(
        Pos2::new(rect.min.x - 4.0, rect.min.y - 22.0),
        Pos2::new(rect.max.x + 4.0, rect.max.y + 18.0),
    )
}

/// Draws the 3 real-data summary metrics inside the top Host box.
pub fn draw_metrics_box(painter: &Painter, rect: Rect, topo: &NetworkTopology, i18n: &I18n) {
    painter.rect(
        rect,
        CornerRadius::same(8),
        BG_PANEL,
        Stroke::new(1.0_f32, BORDER_SUBTLE),
        StrokeKind::Inside,
    );
    let conflict_col = if topo.conflict_count > 0 {
        ACCENT_RED
    } else {
        TEXT_MUTED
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
            ACCENT_BLUE,
        ),
        (mid_label, mid_val, ACCENT_EMERALD),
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
                Stroke::new(1.0_f32, BORDER_SUBTLE),
            );
        }
        painter.text(
            Pos2::new(cx, rect.min.y + 16.0),
            Align2::CENTER_CENTER,
            *label,
            FontId::proportional(11.0),
            TEXT_MUTED,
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

/// Draws an orthogonal cable path with a directional arrowhead at `end`.
pub fn draw_orthogonal_arrow(
    painter: &Painter,
    start: Pos2,
    end: Pos2,
    mid_y: f32,
    col: Color32,
    dashed: bool,
    width: f32,
) {
    let pts = [
        start,
        Pos2::new(start.x, mid_y),
        Pos2::new(end.x, mid_y),
        end,
    ];
    let stroke = Stroke::new(width, col);
    for seg in pts.windows(2) {
        if dashed {
            draw_dashed_line(painter, seg[0], seg[1], stroke, 6.0, 4.0);
        } else {
            painter.line_segment([seg[0], seg[1]], stroke);
        }
    }
    let dir = if end.y >= mid_y { 1.0_f32 } else { -1.0_f32 };
    let tri = vec![
        end,
        Pos2::new(end.x - 4.5, end.y - 6.8 * dir),
        Pos2::new(end.x + 4.5, end.y - 6.8 * dir),
    ];
    painter.add(egui::Shape::convex_polygon(tri, col, Stroke::NONE));
}

/// Draws a dashed line segment between `a` and `b`.
pub fn draw_dashed_line(painter: &Painter, a: Pos2, b: Pos2, stroke: Stroke, dash: f32, gap: f32) {
    let delta = b - a;
    let len = delta.length();
    if len <= 0.1 {
        return;
    }
    let dir = delta / len;
    let mut dist = 0.0;
    while dist < len {
        let seg_end = (dist + dash).min(len);
        painter.line_segment([a + dir * dist, a + dir * seg_end], stroke);
        dist += dash + gap;
    }
}

/// Draws a dashed rectangle outline.
pub fn draw_dashed_rect(painter: &Painter, rect: Rect, color: Color32, width: f32) {
    let stroke = Stroke::new(width, color);
    draw_dashed_line(painter, rect.left_top(), rect.right_top(), stroke, 7.0, 5.0);
    draw_dashed_line(
        painter,
        rect.right_top(),
        rect.right_bottom(),
        stroke,
        7.0,
        5.0,
    );
    draw_dashed_line(
        painter,
        rect.right_bottom(),
        rect.left_bottom(),
        stroke,
        7.0,
        5.0,
    );
    draw_dashed_line(
        painter,
        rect.left_bottom(),
        rect.left_top(),
        stroke,
        7.0,
        5.0,
    );
}

/// Draws clean port text strictly BELOW `line_y` (no pill box crossing the stroke)
/// and returns its clickable bounding rect covering the text and horizontal segment.
pub fn draw_below_line_label(
    painter: &Painter,
    mid_x: f32,
    line_y: f32,
    text: &str,
    accent: Color32,
    selected: bool,
    highlighted: bool,
) -> Rect {
    let text_col = if selected {
        accent
    } else {
        TEXT_MUTED.linear_multiply(if highlighted { 0.95 } else { 0.14 })
    };
    let pos = Pos2::new(mid_x, line_y + 12.0);
    let galley = painter.layout_no_wrap(text.to_owned(), FontId::monospace(11.0), text_col);
    let pad = Vec2::new(4.0, 1.0);
    let text_rect = Rect::from_center_size(pos, galley.size() + pad * 2.0);
    painter.rect_filled(text_rect, CornerRadius::same(2), crate::theme::BG_CODE);
    painter.galley(text_rect.min + pad, galley, text_col);
    let half_w = (text_rect.width() * 0.5).max(24.0);
    Rect::from_min_max(
        Pos2::new(mid_x - half_w, line_y - 6.0),
        Pos2::new(mid_x + half_w, line_y + 21.0),
    )
}

/// Draws a container-edge port dot with subtle white-ring separation and soft focus halo.
pub fn draw_port_dot(
    painter: &Painter,
    center: Pos2,
    color: Color32,
    selected: bool,
    highlighted: bool,
    hovered: bool,
) -> Rect {
    let alpha = if highlighted || hovered {
        1.0_f32
    } else {
        0.45_f32
    };
    if selected || hovered {
        painter.circle_filled(center, 9.0, color.linear_multiply(0.25));
    }
    let radius = if hovered {
        6.2_f32
    } else if selected {
        5.2_f32
    } else {
        4.2_f32
    };
    painter.circle(
        center,
        radius,
        color.linear_multiply(alpha),
        Stroke::new(1.8_f32, BG_CARD),
    );
    Rect::from_center_size(center, Vec2::splat(16.0))
}

/// Draws one middle-row container blade keeping its outer outline visibly legible even when dimmed.
pub fn draw_blade(
    painter: &Painter,
    rect: Rect,
    b: &ContainerBladeNode,
    selected: bool,
    highlighted: bool,
    isolated_label: &str,
) {
    let inner_alpha = if highlighted { 1.0_f32 } else { 0.42_f32 };
    let border = if selected {
        ACCENT_BLUE
    } else if b.internal_only {
        ACCENT_EMERALD.linear_multiply(if highlighted { 0.85 } else { 0.45 })
    } else {
        TEXT_MUTED.linear_multiply(if highlighted { 0.55 } else { 0.42 })
    };
    let border_w = if selected { 2.2_f32 } else { 1.4_f32 };
    painter.rect(
        rect,
        CornerRadius::same(9),
        BG_PANEL,
        Stroke::new(border_w, border),
        StrokeKind::Inside,
    );

    if b.internal_only {
        let top_col = ACCENT_EMERALD.linear_multiply(inner_alpha);
        let top_w = (isolated_label.chars().count() as f32 * 9.0 + 22.0).max(76.0);
        let top_rect = Rect::from_center_size(
            Pos2::new(rect.center().x, rect.min.y),
            Vec2::new(top_w, 18.0),
        );
        painter.rect(
            top_rect,
            CornerRadius::same(9),
            BG_CARD,
            Stroke::new(1.0_f32, top_col),
            StrokeKind::Inside,
        );
        painter.text(
            top_rect.center(),
            Align2::CENTER_CENTER,
            isolated_label,
            FontId::monospace(10.5),
            top_col,
        );
    }

    let status_col = (if b.status == "running" {
        ACCENT_EMERALD
    } else {
        TEXT_MUTED
    })
    .linear_multiply(inner_alpha);
    painter.circle_filled(
        Pos2::new(rect.min.x + 15.0, rect.min.y + 32.0),
        4.0,
        status_col,
    );
    painter.text(
        Pos2::new(rect.min.x + 25.0, rect.min.y + 32.0),
        Align2::LEFT_CENTER,
        &b.name,
        FontId::proportional(13.0),
        TEXT_PRIMARY.linear_multiply(inner_alpha),
    );
    let ip_col = (if b.backend == "openvmm" || b.backend == "docker" {
        ACCENT_SKY
    } else {
        ACCENT_AMBER
    })
    .linear_multiply(inner_alpha);
    painter.text(
        Pos2::new(rect.min.x + 13.0, rect.min.y + 54.0),
        Align2::LEFT_CENTER,
        &b.vip,
        FontId::monospace(11.0),
        ip_col,
    );
    if b.vip != b.network_label {
        painter.text(
            Pos2::new(rect.min.x + 13.0, rect.min.y + 74.0),
            Align2::LEFT_CENTER,
            &b.network_label,
            FontId::proportional(11.0),
            TEXT_MUTED.linear_multiply(inner_alpha),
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
        BG_CARD,
        Stroke::new(1.0_f32, BORDER_SUBTLE),
        StrokeKind::Inside,
    );
    painter.galley(rect.min + pad, galley, accent);
}
