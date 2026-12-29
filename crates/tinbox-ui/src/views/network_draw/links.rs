//! Port socket, orthogonal cable, dashed guide, label, and dot drawing primitives.

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Stroke, StrokeKind, Vec2,
};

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
        crate::theme::palette().text_primary.linear_multiply(alpha),
    );
    painter.rect(
        rect,
        CornerRadius::same(5),
        crate::theme::palette()
            .bg_panel
            .linear_multiply(if highlighted { 1.0 } else { 0.45 }),
        Stroke::new(if selected { 2.0_f32 } else { 1.2_f32 }, col),
        StrokeKind::Inside,
    );
    let inner = Rect::from_center_size(center + Vec2::new(0.0, 1.0), Vec2::new(22.0, 15.0));
    painter.rect(
        inner,
        CornerRadius::same(2),
        crate::theme::palette()
            .bg_card
            .linear_multiply(if highlighted { 1.0 } else { 0.45 }),
        Stroke::new(
            1.0_f32,
            crate::theme::palette().border_subtle.linear_multiply(alpha),
        ),
        StrokeKind::Inside,
    );
    let pin_col = crate::theme::palette().accent_amber.linear_multiply(alpha);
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
        crate::theme::palette()
            .text_secondary
            .linear_multiply(alpha),
    );
    Rect::from_min_max(
        Pos2::new(rect.min.x - 4.0, rect.min.y - 22.0),
        Pos2::new(rect.max.x + 4.0, rect.max.y + 18.0),
    )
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
        crate::theme::palette()
            .text_muted
            .linear_multiply(if highlighted { 0.95 } else { 0.14 })
    };
    let pos = Pos2::new(mid_x, line_y + 12.0);
    let galley = painter.layout_no_wrap(text.to_owned(), FontId::monospace(11.0), text_col);
    let pad = Vec2::new(4.0, 1.0);
    let text_rect = Rect::from_center_size(pos, galley.size() + pad * 2.0);
    painter.rect_filled(
        text_rect,
        CornerRadius::same(2),
        crate::theme::palette().bg_code,
    );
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
        Stroke::new(1.8_f32, crate::theme::palette().bg_card),
    );
    Rect::from_center_size(center, Vec2::splat(16.0))
}
