//! Shared-network bus, slot distribution, and hit-test helpers for `network_canvas`.

use std::collections::HashMap;

use eframe::egui::{Align2, Color32, FontId, Painter, Pos2, Rect, Stroke, Ui};

use crate::app::WhpxGuiApp;

use crate::views::network_draw::draw_dashed_line;
use crate::views::network_model::{LinkKind, NetworkFilter, NetworkTopology};

/// Target encoded inside a container-edge port dot.
pub enum DotTarget {
    Link(String),
    SharedPort(String, u16),
    Blade(String),
}

/// Deferred dot rendered in Layer 4 strictly above container blades.
pub struct PendingDot {
    pub pos: Pos2,
    pub color: Color32,
    pub selected: bool,
    pub highlighted: bool,
    pub tooltip: String,
    pub target: DotTarget,
}

/// Evenly distributes `count` X coordinates around `center_x` within `max_span`.
pub fn distribute_slots(center_x: f32, count: usize, spacing: f32, max_span: f32) -> Vec<f32> {
    if count <= 1 {
        return vec![center_x];
    }
    let step = spacing.min(max_span / (count - 1) as f32);
    let start = center_x - step * (count - 1) as f32 * 0.5;
    (0..count).map(|i| start + i as f32 * step).collect()
}

/// Precomputes non-overlapping top/bottom X attachment positions per link/blade.
pub fn compute_slot_maps(
    topo: &NetworkTopology,
    blade_rect_map: &HashMap<String, Rect>,
    filter: NetworkFilter,
    show_exec: bool,
) -> (HashMap<String, f32>, HashMap<(String, String), f32>) {
    let mut top_lists: HashMap<String, Vec<String>> = HashMap::new();
    let mut bot_lists: HashMap<String, Vec<String>> = HashMap::new();

    for link in &topo.links {
        if !topo.link_visible(link, filter, show_exec) {
            continue;
        }
        if matches!(
            link.kind,
            LinkKind::External | LinkKind::Conflict | LinkKind::Exec
        ) {
            top_lists
                .entry(link.target_blade_id.clone())
                .or_default()
                .push(link.id.clone());
        } else {
            if let Some(src_id) = &link.source_blade_id {
                bot_lists
                    .entry(src_id.clone())
                    .or_default()
                    .push(link.id.clone());
            }
            bot_lists
                .entry(link.target_blade_id.clone())
                .or_default()
                .push(link.id.clone());
        }
    }

    let mut top_x: HashMap<String, f32> = HashMap::new();
    for (bid, ids) in top_lists {
        if let Some(r) = blade_rect_map.get(&bid) {
            let xs = distribute_slots(r.center().x, ids.len(), 32.0, r.width() - 40.0);
            for (id, x) in ids.into_iter().zip(xs) {
                top_x.insert(id, x);
            }
        }
    }

    let mut bot_x: HashMap<(String, String), f32> = HashMap::new();
    for (bid, ids) in bot_lists {
        if let Some(r) = blade_rect_map.get(&bid) {
            let xs = distribute_slots(r.center().x, ids.len(), 26.0, r.width() - 36.0);
            for (id, x) in ids.into_iter().zip(xs) {
                bot_x.insert((id, bid.clone()), x);
            }
        }
    }
    (top_x, bot_x)
}

/// Draws shared Docker bridge buses (zero dots on the bus line; dots queued onto container edges).
pub fn draw_shared_networks(
    app: &WhpxGuiApp,
    topo: &NetworkTopology,
    painter: &Painter,
    blade_rect_map: &HashMap<String, Rect>,
    blade_bottom_y: f32,
    has_sel: bool,
    pending_dots: &mut Vec<PendingDot>,
) {
    if app.network_view.filter == NetworkFilter::External {
        return;
    }
    for (gidx, group) in topo.shared_networks.iter().enumerate() {
        let bar_y = blade_bottom_y + 44.0 + gidx as f32 * 76.0;
        let mut slot_xs: Vec<f32> = Vec::new();
        let mut member_slots = Vec::new();
        for bid in &group.member_blade_ids {
            let (Some(blade), Some(&rect)) = (
                topo.blades.iter().find(|b| &b.id == bid),
                blade_rect_map.get(bid),
            ) else {
                continue;
            };
            let slots: Vec<(f32, Option<u16>)> = if blade.int_ports.is_empty() {
                vec![(rect.center().x, None)]
            } else {
                let xs = distribute_slots(
                    rect.center().x,
                    blade.int_ports.len(),
                    24.0,
                    rect.width() - 36.0,
                );
                xs.into_iter()
                    .zip(blade.int_ports.iter().copied())
                    .map(|(x, p)| (x, Some(p)))
                    .collect()
            };
            for (x, _) in &slots {
                slot_xs.push(*x);
            }
            member_slots.push((blade, rect, slots));
        }
        if slot_xs.len() < 2 {
            continue;
        }
        let min_x = slot_xs.iter().copied().fold(f32::INFINITY, f32::min);
        let max_x = slot_xs.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let bar_active = !has_sel
            || app.network_view.selected_shared_dot.is_some()
            || app
                .network_view
                .selected_blade_id
                .as_deref()
                .is_some_and(|bid| group.member_blade_ids.iter().any(|m| m == bid));
        draw_dashed_line(
            painter,
            Pos2::new(min_x, bar_y),
            Pos2::new(max_x, bar_y),
            Stroke::new(
                if bar_active && has_sel {
                    3.0_f32
                } else {
                    2.0_f32
                },
                crate::theme::palette()
                    .accent_emerald
                    .linear_multiply(if bar_active { 0.9 } else { 0.14 }),
            ),
            7.0,
            5.0,
        );
        if group.name.starts_with("br0") {
            painter.text(
                Pos2::new((min_x + max_x) * 0.5, bar_y + 18.0),
                Align2::CENTER_CENTER,
                &group.name,
                FontId::monospace(10.5),
                crate::theme::palette()
                    .accent_emerald
                    .linear_multiply(if bar_active { 0.95 } else { 0.25 }),
            );
        }
        for (blade, rect, slots) in member_slots {
            let is_blade_sel = app.network_view.selected_blade_id.as_deref() == Some(&blade.id);
            let in_focus_net = app
                .network_view
                .selected_blade_id
                .as_deref()
                .is_some_and(|bid| group.member_blade_ids.iter().any(|m| m == bid));
            for (sx, port_opt) in slots {
                let is_dot_sel = port_opt.is_some_and(|p| {
                    app.network_view.selected_shared_dot.as_ref() == Some(&(blade.id.clone(), p))
                });
                let dot_hi = !has_sel || is_dot_sel || is_blade_sel || in_focus_net;
                painter.line_segment(
                    [Pos2::new(sx, rect.max.y), Pos2::new(sx, bar_y)],
                    Stroke::new(
                        if is_dot_sel || is_blade_sel {
                            2.8_f32
                        } else {
                            1.8_f32
                        },
                        crate::theme::palette()
                            .accent_emerald
                            .linear_multiply(if dot_hi { 1.0 } else { 0.14 }),
                    ),
                );
                let (tooltip, target) = if let Some(p) = port_opt {
                    (
                        format!("{}  :{p} ({})", blade.name, group.name),
                        DotTarget::SharedPort(blade.id.clone(), p),
                    )
                } else {
                    (
                        format!("{} ({})", blade.name, group.name),
                        DotTarget::Blade(blade.id.clone()),
                    )
                };
                pending_dots.push(PendingDot {
                    pos: Pos2::new(sx, rect.max.y),
                    color: crate::theme::palette().accent_emerald,
                    selected: is_dot_sel,
                    highlighted: dot_hi,
                    tooltip,
                    target,
                });
            }
            if !blade.int_ports.is_empty() {
                let sel_port = app
                    .network_view
                    .selected_shared_dot
                    .as_ref()
                    .filter(|(bid, _)| bid == &blade.id)
                    .map(|(_, p)| *p);
                let text = if let Some(p) = sel_port {
                    format!(":{p}")
                } else {
                    blade
                        .int_ports
                        .iter()
                        .map(|p| format!(":{p}"))
                        .collect::<Vec<_>>()
                        .join(" ")
                };
                let label_hi = !has_sel || sel_port.is_some() || in_focus_net;
                let label_col = if sel_port.is_some() || is_blade_sel {
                    crate::theme::palette().accent_emerald
                } else {
                    crate::theme::palette()
                        .text_muted
                        .linear_multiply(if label_hi { 0.95 } else { 0.14 })
                };
                painter.text(
                    Pos2::new(rect.center().x, bar_y + 18.0),
                    Align2::CENTER_CENTER,
                    text,
                    FontId::monospace(11.0),
                    label_col,
                );
            }
        }
    }
}

/// Returns whether a container blade should remain highlighted under the active focus.
pub fn blade_highlighted(
    app: &WhpxGuiApp,
    topo: &NetworkTopology,
    blade_id: &str,
    has_sel: bool,
) -> bool {
    if !has_sel {
        return true;
    }
    if let Some((dot_bid, _)) = &app.network_view.selected_shared_dot {
        return dot_bid == blade_id;
    }
    if let Some(sel_bid) = app.network_view.selected_blade_id.as_deref() {
        if sel_bid == blade_id {
            return true;
        }
        if topo.links.iter().any(|l| {
            NetworkTopology::link_hits_blade(l, sel_bid)
                && NetworkTopology::link_hits_blade(l, blade_id)
        }) {
            return true;
        }
        return topo.shared_networks.iter().any(|g| {
            g.member_blade_ids.iter().any(|m| m == sel_bid)
                && g.member_blade_ids.iter().any(|m| m == blade_id)
        });
    }
    if let Some(lid) = app.network_view.selected_link_id.as_deref() {
        return topo
            .links
            .iter()
            .any(|l| l.id == lid && NetworkTopology::link_hits_blade(l, blade_id));
    }
    false
}

#[allow(clippy::too_many_arguments)]
pub fn handle_canvas_click(
    app: &mut WhpxGuiApp,
    ui: &Ui,
    canvas_rect: Rect,
    bg_clicked: bool,
    dot_hits: Vec<(Rect, DotTarget)>,
    link_hits: &[(Rect, String)],
    host_hits: &[(Rect, String)],
    blade_hits: &[(Rect, String)],
) {
    let click_pos = ui.input(|i| {
        if i.pointer.primary_clicked() {
            i.pointer.interact_pos()
        } else {
            None
        }
    });
    let Some(pos) = click_pos.filter(|p| canvas_rect.contains(*p)) else {
        return;
    };
    if let Some((_, target)) = dot_hits.into_iter().find(|(r, _)| r.contains(pos)) {
        match target {
            DotTarget::Link(lid) => toggle_link(app, &lid),
            DotTarget::SharedPort(bid, port) => {
                let same =
                    app.network_view.selected_shared_dot.as_ref() == Some(&(bid.clone(), port));
                app.network_view.selected_shared_dot = if same { None } else { Some((bid, port)) };
                app.network_view.selected_link_id = None;
                app.network_view.selected_blade_id = None;
            }
            DotTarget::Blade(bid) => toggle_blade(app, &bid),
        }
    } else if let Some((_, lid)) = link_hits
        .iter()
        .chain(host_hits.iter())
        .find(|(r, _)| r.contains(pos))
    {
        toggle_link(app, lid);
    } else if let Some((_, bid)) = blade_hits.iter().find(|(r, _)| r.contains(pos)) {
        toggle_blade(app, bid);
    } else if bg_clicked {
        app.network_view.selected_link_id = None;
        app.network_view.selected_blade_id = None;
        app.network_view.selected_shared_dot = None;
    }
}

fn toggle_link(app: &mut WhpxGuiApp, lid: &str) {
    let same = app.network_view.selected_link_id.as_deref() == Some(lid);
    app.network_view.selected_link_id = if same { None } else { Some(lid.to_owned()) };
    app.network_view.selected_blade_id = None;
    app.network_view.selected_shared_dot = None;
}

fn toggle_blade(app: &mut WhpxGuiApp, bid: &str) {
    let same = app.network_view.selected_blade_id.as_deref() == Some(bid);
    app.network_view.selected_blade_id = if same { None } else { Some(bid.to_owned()) };
    app.network_view.selected_link_id = None;
    app.network_view.selected_shared_dot = None;
}
