//! Lazydocker-style 2-column `ratatui` renderer with zero clipping at `120x36` and `100x30`.

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph};
use ratatui::Frame;

use super::app::TuiApp;
use super::detail::{draw_exec_popup, draw_help_overlay, draw_right_column};
use super::types::{InputMode, KernelOrSnapshot, LeftPanel};

/// Renders the full Lazydocker-style TUI frame.
pub fn draw(frame: &mut Frame<'_>, app: &TuiApp) {
    let area = frame.area();
    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(12),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(area);

    draw_header(frame, root[0], app);

    let body = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(42), Constraint::Percentage(58)])
        .split(root[1]);

    draw_left_column(frame, body[0], app);
    draw_right_column(frame, body[1], app);
    draw_status_strip(frame, root[2], app);
    draw_hotkey_bar(frame, root[3]);

    if app.input_mode == InputMode::ExecPopup {
        draw_exec_popup(frame, area, app);
    } else if app.show_help_overlay {
        draw_help_overlay(frame, area);
    }
}

fn draw_header(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let mut spans = vec![
        Span::styled(
            " tinbox ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            " TUI ",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(
            "Stacks:{}  Run:{}/{}  Img:{}  Snap:{}",
            app.stacks.len(),
            app.running_containers_count(),
            app.containers.len(),
            app.images.len(),
            app.snapshots_count()
        )),
    ];

    if app.input_mode == InputMode::Filter || !app.filter_query.is_empty() {
        let cursor = if app.input_mode == InputMode::Filter {
            "_"
        } else {
            ""
        };
        let max_q = (area.width as usize).saturating_sub(56).max(4);
        let q = truncate_chars(&app.filter_query, max_q);
        spans.push(Span::raw("  "));
        spans.push(Span::styled(
            format!(" [Filter: {q}{cursor}] "),
            Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ));
    }

    let bar = Paragraph::new(Line::from(spans))
        .style(Style::default().bg(Color::DarkGray).fg(Color::White));
    frame.render_widget(bar, area);
}

fn draw_left_column(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage(22),
            Constraint::Percentage(32),
            Constraint::Percentage(23),
            Constraint::Percentage(23),
        ])
        .split(area);

    draw_stacks_panel(frame, chunks[0], app);
    draw_containers_panel(frame, chunks[1], app);
    draw_images_panel(frame, chunks[2], app);
    draw_ks_panel(frame, chunks[3], app);
}

fn panel_block<'a>(title: String, focused: bool) -> Block<'a> {
    let (border_style, title_style) = if focused {
        (
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        (
            Style::default().fg(Color::DarkGray),
            Style::default().fg(Color::Gray),
        )
    };
    Block::default()
        .borders(Borders::ALL)
        .border_style(border_style)
        .title(Span::styled(title, title_style))
}

fn list_highlight(focused: bool) -> (Style, &'static str) {
    if focused {
        (
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
            "▸",
        )
    } else {
        (Style::default().fg(Color::White).bg(Color::DarkGray), " ")
    }
}

fn draw_stacks_panel(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let focused = app.focused_panel == LeftPanel::Stacks;
    let stacks = app.filtered_stacks();
    let title = format!(" [1] Stacks (Compose) ({}) ", stacks.len());
    let inner_w = area.width.saturating_sub(4) as usize;

    let items: Vec<ListItem<'_>> = if stacks.is_empty() {
        vec![ListItem::new(Span::styled(
            "(no stacks in .cache/stacks/)",
            Style::default().fg(Color::DarkGray),
        ))]
    } else {
        stacks
            .iter()
            .map(|s| {
                let (run, total) = app.stack_service_counts(s);
                let (dot, dot_color) = if run > 0 {
                    ("● ", Color::Green)
                } else {
                    ("○ ", Color::DarkGray)
                };
                let suffix = format!(" ({run}/{total})");
                let name_w = inner_w.saturating_sub(suffix.len() + 2).max(4);
                let name = truncate_chars(&s.project, name_w);
                ListItem::new(Line::from(vec![
                    Span::styled(dot, Style::default().fg(dot_color)),
                    Span::raw(name),
                    Span::styled(suffix, Style::default().fg(Color::Yellow)),
                ]))
            })
            .collect()
    };

    let (hl_style, hl_sym) = list_highlight(focused);
    let list = List::new(items)
        .block(panel_block(title, focused))
        .highlight_style(hl_style)
        .highlight_symbol(hl_sym);
    let mut state = ListState::default();
    if !stacks.is_empty() {
        state.select(Some(app.stack_idx));
    }
    frame.render_stateful_widget(list, area, &mut state);
}

fn draw_containers_panel(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let focused = app.focused_panel == LeftPanel::Containers;
    let containers = app.filtered_containers();
    let running = containers.iter().filter(|c| c.status == "running").count();
    let title = format!(" [2] Containers ({running}/{}) ", containers.len());
    let inner_w = area.width.saturating_sub(4) as usize;

    let items: Vec<ListItem<'_>> = if containers.is_empty() {
        vec![ListItem::new(Span::styled(
            "(no containers cached)",
            Style::default().fg(Color::DarkGray),
        ))]
    } else {
        containers
            .iter()
            .map(|c| {
                let (dot, dot_color) = match c.status.as_str() {
                    "running" => ("● ", Color::Green),
                    "created" => ("◐ ", Color::Yellow),
                    _ => ("○ ", Color::Red),
                };
                let (badge, badge_color) = if c.backend.eq_ignore_ascii_case("openvmm") {
                    ("OVMM", Color::Magenta)
                } else {
                    ("WHPX", Color::Cyan)
                };
                let ports = c
                    .port_forwards
                    .first()
                    .map(|p| format!(" :{}", p.host_port))
                    .unwrap_or_default();
                let fixed_len = 2 + 1 + 4 + ports.len();
                let name_w = inner_w.saturating_sub(fixed_len).max(4);
                let name = truncate_chars(&c.name, name_w);
                ListItem::new(Line::from(vec![
                    Span::styled(dot, Style::default().fg(dot_color)),
                    Span::raw(format!("{name} ")),
                    Span::styled(
                        badge,
                        Style::default()
                            .fg(badge_color)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(ports, Style::default().fg(Color::Yellow)),
                ]))
            })
            .collect()
    };

    let (hl_style, hl_sym) = list_highlight(focused);
    let list = List::new(items)
        .block(panel_block(title, focused))
        .highlight_style(hl_style)
        .highlight_symbol(hl_sym);
    let mut state = ListState::default();
    if !containers.is_empty() {
        state.select(Some(app.container_idx));
    }
    frame.render_stateful_widget(list, area, &mut state);
}

fn draw_images_panel(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let focused = app.focused_panel == LeftPanel::Images;
    let images = app.filtered_images();
    let title = format!(" [3] Images (EROFS) ({}) ", images.len());
    let inner_w = area.width.saturating_sub(4) as usize;

    let items: Vec<ListItem<'_>> = if images.is_empty() {
        vec![ListItem::new(Span::styled(
            "(no local EROFS images)",
            Style::default().fg(Color::DarkGray),
        ))]
    } else {
        images
            .iter()
            .map(|img| {
                let kib = img.erofs_size_bytes / 1024;
                let meta = format!(" {kib}KiB {}i", img.inode_count);
                let ref_w = inner_w.saturating_sub(meta.len()).max(6);
                let name = truncate_chars(&img.reference, ref_w);
                ListItem::new(Line::from(vec![
                    Span::raw(name),
                    Span::styled(meta, Style::default().fg(Color::Yellow)),
                ]))
            })
            .collect()
    };

    let (hl_style, hl_sym) = list_highlight(focused);
    let list = List::new(items)
        .block(panel_block(title, focused))
        .highlight_style(hl_style)
        .highlight_symbol(hl_sym);
    let mut state = ListState::default();
    if !images.is_empty() {
        state.select(Some(app.image_idx));
    }
    frame.render_stateful_widget(list, area, &mut state);
}

fn draw_ks_panel(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let focused = app.focused_panel == LeftPanel::KernelsAndSnapshots;
    let items_data = app.filtered_ks();
    let title = format!(" [4] Kernels & Snapshots ({}) ", items_data.len());
    let inner_w = area.width.saturating_sub(4) as usize;

    let items: Vec<ListItem<'_>> = if items_data.is_empty() {
        vec![ListItem::new(Span::styled(
            "(no kernels or snapshots)",
            Style::default().fg(Color::DarkGray),
        ))]
    } else {
        items_data
            .iter()
            .map(|item| match item {
                KernelOrSnapshot::Kernel(k) => {
                    let (sha_badge, sha_color) = match &k.inspection {
                        Some(info) if info.sha256_verified => ("SHA256✓", Color::Green),
                        Some(_) => ("SHA256?", Color::Yellow),
                        None => ("MISSING", Color::Red),
                    };
                    let ed_badge = if k.exists { " Ed25519" } else { "" };
                    let label = format!("[K] {} ", k.backend.as_str());
                    ListItem::new(Line::from(vec![
                        Span::styled(label, Style::default().fg(Color::Cyan)),
                        Span::styled(sha_badge, Style::default().fg(sha_color)),
                        Span::styled(ed_badge, Style::default().fg(Color::Green)),
                    ]))
                }
                KernelOrSnapshot::Snapshot(s) => {
                    let suffix = match &s.meta {
                        Some(m) => format!(" {}c/{}M", m.cpus, m.memory_mib),
                        None => format!(" {}M", s.total_bytes / (1024 * 1024)),
                    };
                    let name_w = inner_w.saturating_sub(suffix.len() + 4).max(4);
                    let name = truncate_chars(&s.name, name_w);
                    ListItem::new(Line::from(vec![
                        Span::styled("[S] ", Style::default().fg(Color::Magenta)),
                        Span::raw(name),
                        Span::styled(suffix, Style::default().fg(Color::Yellow)),
                    ]))
                }
            })
            .collect()
    };

    let (hl_style, hl_sym) = list_highlight(focused);
    let list = List::new(items)
        .block(panel_block(title, focused))
        .highlight_style(hl_style)
        .highlight_symbol(hl_sym);
    let mut state = ListState::default();
    if !items_data.is_empty() {
        state.select(Some(app.ks_idx));
    }
    frame.render_stateful_widget(list, area, &mut state);
}

fn draw_status_strip(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let max_w = area.width.saturating_sub(2) as usize;
    let line = if app.input_mode == InputMode::Filter {
        Line::from(vec![
            Span::styled(
                " Filter> ",
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" {}_  (Enter: lock, Esc: clear)", app.filter_query),
                Style::default().fg(Color::Yellow),
            ),
        ])
    } else if let Some(toast) = &app.toast {
        let (tag, color) = if toast.is_error {
            (" [ERR] ", Color::Red)
        } else {
            (" [OK] ", Color::Green)
        };
        let msg = truncate_chars(&toast.message, max_w.saturating_sub(tag.len()));
        Line::from(vec![
            Span::styled(
                tag,
                Style::default()
                    .fg(Color::Black)
                    .bg(color)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" {msg}"), Style::default().fg(color)),
        ])
    } else {
        let hint = format!(
            " Focus: {} | Tab: {} | Press ? for shortcuts",
            app.focused_panel.label(),
            app.active_tab.label()
        );
        Line::from(Span::styled(
            truncate_chars(&hint, max_w),
            Style::default().fg(Color::Gray),
        ))
    };
    frame.render_widget(Paragraph::new(line), area);
}

fn draw_hotkey_bar(frame: &mut Frame<'_>, area: Rect) {
    let text = if area.width >= 114 {
        " 1-4/Tab:Panel j/k:Move [/]:Tab s:Start/Stop c:Snap r:Restore e:Exec d:Del /:Filter R:Refresh ?:Help q:Quit"
    } else {
        " 1-4/Tab:Pane j/k:Move [/]:Tab s:Start/Stop c:Snap r:Rest e:Exec d:Rm /:Find R:Ref ?:Help q:Quit"
    };
    let bar = Paragraph::new(truncate_chars(text, area.width as usize))
        .style(Style::default().bg(Color::DarkGray).fg(Color::White));
    frame.render_widget(bar, area);
}

pub(super) fn centered_rect(area: Rect, max_w: u16, max_h: u16) -> Rect {
    let w = max_w.min(area.width.saturating_sub(4)).max(20);
    let h = max_h.min(area.height.saturating_sub(4)).max(8);
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    Rect::new(x, y, w, h)
}

pub(super) fn truncate_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_owned();
    }
    if max_chars == 1 {
        return "…".to_owned();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}
