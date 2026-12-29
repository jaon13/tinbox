//! Interactive 4-layer `Network` switch canvas: bg -> lines -> blades -> container-edge dots -> pop-tip.

use std::collections::HashMap;

use eframe::egui::{
    self, Align2, Color32, CornerRadius, CursorIcon, FontId, Margin, Pos2, Rect, ScrollArea, Sense,
    Stroke, StrokeKind, Ui, Vec2,
};

use crate::app::WhpxGuiApp;

use crate::views::network_draw::{
    draw_below_line_label, draw_blade, draw_dashed_rect, draw_metrics_box, draw_orthogonal_arrow,
    draw_poptip, draw_port_dot, draw_rj45_socket, BladeLabels,
};
use crate::views::network_model::{LinkKind, NetworkTopology, PortLink};
use crate::views::network_shared::{
    blade_highlighted, compute_slot_maps, draw_shared_networks, handle_canvas_click, DotTarget,
    PendingDot,
};

/// Semantic color for a link category and status.
#[must_use]
pub fn link_color(kind: LinkKind, status: &str) -> Color32 {
    match kind {
        LinkKind::Conflict => crate::theme::palette().accent_red,
        LinkKind::External => crate::theme::palette().accent_blue,
        LinkKind::Exec => crate::theme::palette().accent_amber,
        LinkKind::Internal => {
            if status == "running" {
                crate::theme::palette().accent_emerald
            } else {
                crate::theme::palette().text_muted
            }
        }
    }
}

fn has_active_selection(app: &WhpxGuiApp) -> bool {
    app.network_view.selected_link_id.is_some()
        || app.network_view.selected_blade_id.is_some()
        || app.network_view.selected_shared_dot.is_some()
}

fn link_highlighted(app: &WhpxGuiApp, link: &PortLink, has_sel: bool) -> bool {
    !has_sel
        || app.network_view.selected_link_id.as_deref() == Some(link.id.as_str())
        || app
            .network_view
            .selected_blade_id
            .as_deref()
            .is_some_and(|bid| NetworkTopology::link_hits_blade(link, bid))
}

/// Renders the interactive 4-layer `Network` switch canvas inside a horizontal `ScrollArea`.
pub fn render_switch_canvas(app: &mut WhpxGuiApp, topo: &NetworkTopology, ui: &mut Ui) {
    let blade_w = 200.0_f32;
    let blade_gap = 16.0_f32;
    let pad_x = 24.0_f32;
    let mesh_count = topo.blades.iter().filter(|b| b.in_mesh).count();
    let show_exec = !topo.is_remote && app.network_view.show_exec;
    let int_links_count = topo
        .links
        .iter()
        .filter(|l| {
            l.kind == LinkKind::Internal && topo.link_visible(l, app.network_view.filter, show_exec)
        })
        .count();
    let extra_exec = usize::from(show_exec);
    let min_host_w = (topo.host_ports.len() + extra_exec).max(3) as f32 * 74.0 + 280.0;
    let blades_w = topo.blades.len() as f32 * blade_w
        + (topo.blades.len().saturating_sub(1)) as f32 * blade_gap;
    let canvas_w = blades_w
        .max(min_host_w)
        .max(ui.available_width() - 28.0)
        .max(760.0);
    let shared_rows = topo.shared_networks.len();
    let canvas_h = if int_links_count > 0 {
        388.0 + (int_links_count as f32 * 36.0).min(240.0)
    } else if shared_rows > 0 {
        372.0 + shared_rows as f32 * 78.0
    } else if mesh_count > 0 {
        404.0
    } else {
        366.0
    };

    let bg_frame = egui::Frame::new()
        .fill(crate::theme::palette().bg_code)
        .stroke(Stroke::new(1.0_f32, crate::theme::palette().border_subtle))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(12));

    bg_frame.show(ui, |ui| {
        ScrollArea::horizontal()
            .id_salt("network_canvas_scroll")
            .auto_shrink([false, true])
            .show(ui, |ui| {
                let (canvas_rect, bg_resp) =
                    ui.allocate_exact_size(Vec2::new(canvas_w, canvas_h), Sense::click());
                let painter = ui.painter_at(canvas_rect);
                let origin = canvas_rect.min;
                let has_sel = has_active_selection(app);
                let hover_pos = ui
                    .ctx()
                    .pointer_hover_pos()
                    .filter(|p| canvas_rect.contains(*p));
                let mut hovered_tip: Option<(String, Color32)> = None;

                // Layer 1: Background frames
                let host_rect = Rect::from_min_size(
                    origin + Vec2::new(pad_x, 8.0),
                    Vec2::new(canvas_w - pad_x * 2.0, 128.0),
                );
                painter.rect(
                    host_rect,
                    CornerRadius::same(10),
                    crate::theme::palette().bg_card,
                    Stroke::new(
                        1.2_f32,
                        crate::theme::palette().accent_blue.linear_multiply(0.5),
                    ),
                    StrokeKind::Inside,
                );
                painter.text(
                    host_rect.min + Vec2::new(16.0, 11.0),
                    Align2::LEFT_TOP,
                    &topo.host_title,
                    FontId::proportional(13.0),
                    crate::theme::palette().accent_blue,
                );

                let blade_y = origin.y + 248.0;
                let blade_h = 96.0;
                let mut blade_rect_map: HashMap<String, Rect> = HashMap::new();
                for (i, b) in topo.blades.iter().enumerate() {
                    let bx = origin.x + pad_x + i as f32 * (blade_w + blade_gap);
                    blade_rect_map.insert(
                        b.id.clone(),
                        Rect::from_min_size(Pos2::new(bx, blade_y), Vec2::new(blade_w, blade_h)),
                    );
                }
                if mesh_count > 0 {
                    let mesh_max_x = origin.x
                        + pad_x
                        + mesh_count as f32 * blade_w
                        + (mesh_count - 1) as f32 * blade_gap
                        + 12.0;
                    let mesh_box = Rect::from_min_max(
                        Pos2::new(origin.x + pad_x - 12.0, blade_y + blade_h + 14.0),
                        Pos2::new(mesh_max_x, origin.y + canvas_h - 10.0),
                    );
                    draw_dashed_rect(
                        &painter,
                        mesh_box,
                        crate::theme::palette()
                            .accent_emerald
                            .linear_multiply(if has_sel { 0.22 } else { 0.50 }),
                        1.2,
                    );
                }

                let metrics_w = if extra_exec > 0 { 260.0 } else { 320.0 };
                let exec_reserve = if extra_exec > 0 { 92.0 } else { 0.0 };
                let metrics_rect = Rect::from_min_max(
                    Pos2::new(
                        host_rect.max.x - 16.0 - exec_reserve - metrics_w,
                        host_rect.min.y + 40.0,
                    ),
                    Pos2::new(
                        host_rect.max.x - 16.0 - exec_reserve,
                        host_rect.max.y - 16.0,
                    ),
                );
                if metrics_rect.width() >= 200.0
                    && metrics_rect.min.x
                        > host_rect.min.x + topo.host_ports.len() as f32 * 70.0 + 18.0
                {
                    draw_metrics_box(&painter, metrics_rect, topo, &app.i18n);
                }

                // Layer 2: Sockets, cables, stems & below-line labels
                let (top_slot_x, bot_slot_x) =
                    compute_slot_maps(topo, &blade_rect_map, app.network_view.filter, show_exec);
                let mut host_hits: Vec<(Rect, String)> = Vec::new();
                let mut link_hits: Vec<(Rect, String)> = Vec::new();
                let mut pending_dots: Vec<PendingDot> = Vec::new();

                let mut host_port_x: HashMap<u16, f32> = HashMap::new();
                let socket_y = host_rect.min.y + 76.0;
                for (i, hp) in topo.host_ports.iter().enumerate() {
                    let sx = host_rect.min.x + 50.0 + i as f32 * 70.0;
                    host_port_x.insert(hp.host_port, sx);
                    let base_col = if hp.conflict {
                        crate::theme::palette().accent_red
                    } else {
                        crate::theme::palette().accent_blue
                    };
                    let linked_hi = topo
                        .links
                        .iter()
                        .filter(|l| l.host_port == Some(hp.host_port) && l.kind != LinkKind::Exec)
                        .any(|l| link_highlighted(app, l, has_sel));
                    let socket_sel = topo
                        .links
                        .iter()
                        .filter(|l| l.host_port == Some(hp.host_port) && l.kind != LinkKind::Exec)
                        .any(|l| {
                            app.network_view.selected_link_id.as_deref() == Some(l.id.as_str())
                        });
                    let rect = draw_rj45_socket(
                        &painter,
                        Pos2::new(sx, socket_y),
                        base_col,
                        &hp.slot,
                        &hp.host_port.to_string(),
                        socket_sel,
                        linked_hi,
                    );
                    if hover_pos.is_some_and(|p| rect.contains(p)) {
                        hovered_tip = Some((format!("{}  :{}", hp.slot, hp.host_port), base_col));
                    }
                    host_hits.push((rect, hp.primary_link_id.clone()));
                }

                let con_x = host_rect.max.x - 54.0;
                if show_exec {
                    draw_rj45_socket(
                        &painter,
                        Pos2::new(con_x, socket_y),
                        crate::theme::palette().accent_amber,
                        "CON",
                        "19001",
                        false,
                        !has_sel,
                    );
                }

                let mut ext_idx = 0usize;
                for link in &topo.links {
                    if !topo.link_visible(link, app.network_view.filter, show_exec)
                        || !matches!(
                            link.kind,
                            LinkKind::External | LinkKind::Conflict | LinkKind::Exec
                        )
                    {
                        continue;
                    }
                    let Some(&target_r) = blade_rect_map.get(&link.target_blade_id) else {
                        continue;
                    };
                    let sx = if link.kind == LinkKind::Exec {
                        con_x
                    } else {
                        link.host_port
                            .and_then(|p| host_port_x.get(&p).copied())
                            .unwrap_or(host_rect.min.x + 50.0)
                    };
                    let tx = top_slot_x
                        .get(&link.id)
                        .copied()
                        .unwrap_or(target_r.center().x);
                    let bend_y = host_rect.max.y + 18.0 + (ext_idx % 4) as f32 * 24.0;
                    ext_idx += 1;
                    let is_hi = link_highlighted(app, link, has_sel);
                    let selected = app.network_view.selected_link_id.as_deref()
                        == Some(link.id.as_str())
                        || app.network_view.selected_blade_id.as_deref()
                            == Some(link.target_blade_id.as_str());
                    let base_col = link_color(link.kind, &link.status);
                    let line_col = base_col.linear_multiply(if is_hi { 1.0 } else { 0.14 });
                    draw_orthogonal_arrow(
                        &painter,
                        Pos2::new(sx, host_rect.max.y),
                        Pos2::new(tx, target_r.min.y - 6.0),
                        bend_y,
                        line_col,
                        link.kind == LinkKind::Exec,
                        if selected { 3.0 } else { 2.0 },
                    );
                    let hit_r = draw_below_line_label(
                        &painter,
                        (sx + tx) * 0.5,
                        bend_y,
                        &link.port_badge,
                        base_col,
                        selected,
                        is_hi,
                    );
                    if hover_pos.is_some_and(|p| hit_r.contains(p)) {
                        hovered_tip =
                            Some((format!("{} → {}", link.from_label, link.to_label), base_col));
                    }
                    link_hits.push((hit_r, link.id.clone()));
                    pending_dots.push(PendingDot {
                        pos: Pos2::new(tx, target_r.min.y),
                        color: base_col,
                        selected,
                        highlighted: is_hi,
                        tooltip: format!("{} ({})", link.to_label, link.slot),
                        target: DotTarget::Link(link.id.clone()),
                    });
                }

                let mut lane_idx = 0usize;
                for link in &topo.links {
                    if link.kind != LinkKind::Internal
                        || !topo.link_visible(link, app.network_view.filter, show_exec)
                    {
                        continue;
                    }
                    let (Some(src_id), Some(&target_r)) = (
                        &link.source_blade_id,
                        blade_rect_map.get(&link.target_blade_id),
                    ) else {
                        continue;
                    };
                    let Some(&src_r) = blade_rect_map.get(src_id) else {
                        continue;
                    };
                    let lane_y = blade_y + blade_h + 28.0 + lane_idx as f32 * 36.0;
                    lane_idx += 1;
                    let is_hi = link_highlighted(app, link, has_sel);
                    let selected = app.network_view.selected_link_id.as_deref()
                        == Some(link.id.as_str())
                        || app
                            .network_view
                            .selected_blade_id
                            .as_deref()
                            .is_some_and(|bid| NetworkTopology::link_hits_blade(link, bid));
                    let base_col = link_color(link.kind, &link.status);
                    let line_col = base_col.linear_multiply(if is_hi { 1.0 } else { 0.14 });
                    let sx = bot_slot_x
                        .get(&(link.id.clone(), src_id.clone()))
                        .copied()
                        .unwrap_or(src_r.center().x);
                    let tx = bot_slot_x
                        .get(&(link.id.clone(), link.target_blade_id.clone()))
                        .copied()
                        .unwrap_or(target_r.center().x);
                    draw_orthogonal_arrow(
                        &painter,
                        Pos2::new(sx, src_r.max.y),
                        Pos2::new(tx, target_r.max.y + 6.0),
                        lane_y,
                        line_col,
                        true,
                        if selected { 3.0 } else { 2.0 },
                    );
                    let hit_r = draw_below_line_label(
                        &painter,
                        (sx + tx) * 0.5,
                        lane_y,
                        &link.port_badge,
                        base_col,
                        selected,
                        is_hi,
                    );
                    if hover_pos.is_some_and(|p| hit_r.contains(p)) {
                        hovered_tip =
                            Some((format!("{} → {}", link.from_label, link.to_label), base_col));
                    }
                    link_hits.push((hit_r, link.id.clone()));
                    pending_dots.push(PendingDot {
                        pos: Pos2::new(sx, src_r.max.y),
                        color: base_col,
                        selected,
                        highlighted: is_hi,
                        tooltip: format!("{} → {}", link.from_label, link.to_label),
                        target: DotTarget::Link(link.id.clone()),
                    });
                    pending_dots.push(PendingDot {
                        pos: Pos2::new(tx, target_r.max.y),
                        color: base_col,
                        selected,
                        highlighted: is_hi,
                        tooltip: link.to_label.clone(),
                        target: DotTarget::Link(link.id.clone()),
                    });
                }

                draw_shared_networks(
                    app,
                    topo,
                    &painter,
                    &blade_rect_map,
                    blade_y + blade_h,
                    has_sel,
                    &mut pending_dots,
                );

                // Layer 3: Container blades (outer outline visibly preserved when dimmed)
                let blade_labels = BladeLabels {
                    internal_only: app.i18n.t("network.blade.isolated"),
                    isolated_vm: app.i18n.t("network.badge_isolated"),
                    br0: app.i18n.t("network.br0_label"),
                };
                let mut blade_hits: Vec<(Rect, String)> = Vec::new();
                for b in &topo.blades {
                    let Some(&rect) = blade_rect_map.get(&b.id) else {
                        continue;
                    };
                    let is_sel =
                        app.network_view.selected_blade_id.as_deref() == Some(b.id.as_str());
                    let is_hi = blade_highlighted(app, topo, &b.id, has_sel);
                    draw_blade(&painter, rect, b, is_sel, is_hi, &blade_labels);
                    blade_hits.push((rect, b.id.clone()));
                }

                // Layer 4: Container-edge port dots strictly above blades
                let mut dot_hits: Vec<(Rect, DotTarget)> = Vec::new();
                for dot in pending_dots {
                    let dot_rect = Rect::from_center_size(dot.pos, Vec2::splat(16.0));
                    let hovered = hover_pos.is_some_and(|p| dot_rect.contains(p));
                    if hovered {
                        hovered_tip = Some((dot.tooltip, dot.color));
                    }
                    let hit = draw_port_dot(
                        &painter,
                        dot.pos,
                        dot.color,
                        dot.selected,
                        dot.highlighted,
                        hovered,
                    );
                    dot_hits.push((hit, dot.target));
                }

                // Layer 5: Floating pop-tip
                if let (Some(pos), Some((tip, col))) = (hover_pos, hovered_tip) {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    draw_poptip(ui.ctx(), pos, &tip, col);
                }

                handle_canvas_click(
                    app,
                    ui,
                    canvas_rect,
                    bg_resp.clicked(),
                    dot_hits,
                    &link_hits,
                    &host_hits,
                    &blade_hits,
                );
            });
    });
}
