//! Right-column tabbed views (`Logs`, `Stats`, `Inspect`, `Help`) and modal popups.

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Gauge, Paragraph, Tabs, Wrap};
use ratatui::Frame;

use super::app::TuiApp;
use super::types::RightTab;
use super::ui::{centered_rect, truncate_chars};
use crate::container::ContainerStatsSnapshot;

/// Complete keyboard shortcut table shown in both the `Help` tab and `?` modal overlay.
pub const HELP_SHORTCUTS: &[(&str, &str)] = &[
    (
        "1 / 2 / 3 / 4",
        "Focus Stacks / Containers / Images / Kernels & Snaps",
    ),
    ("Tab / Shift+Tab", "Cycle left column panel focus"),
    ("j / k or Up/Down", "Move selection in focused panel"),
    ("[ / ]", "Switch right tab (Logs / Stats / Inspect / Help)"),
    ("PgUp / PgDn", "Scroll right detail view (or K / J)"),
    ("s", "Start or stop selected container / Compose stack"),
    ("c", "Save OpenVMM snapshot to .cache/snapshots/"),
    ("r", "Restore selected OpenVMM snapshot (immutable clone)"),
    ("e", "Open exec command popup for running container"),
    ("d", "Remove selected stack / container / image / snapshot"),
    ("/", "Live filter all 4 panels (Enter lock, Esc clear)"),
    ("R", "Force immediate refresh from .cache/ stores"),
    ("?", "Toggle centered help overlay"),
    ("q / Esc / Ctrl+C", "Close popup or quit TUI cleanly"),
];

pub(super) fn draw_right_column(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(6)])
        .split(area);

    let tab_titles: Vec<Line<'_>> = RightTab::ALL
        .iter()
        .map(|t| Line::from(format!(" {} ", t.label())))
        .collect();
    let tabs = Tabs::new(tab_titles)
        .select(app.active_tab.index())
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Gray))
                .title(Span::styled(
                    format!(" {}  ([ / ] tab) ", app.focused_panel.label()),
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                )),
        )
        .highlight_style(
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )
        .divider(Span::raw("│"));
    frame.render_widget(tabs, chunks[0]);

    match app.active_tab {
        RightTab::Logs => draw_logs_tab(frame, chunks[1], app),
        RightTab::Stats => draw_stats_tab(frame, chunks[1], app),
        RightTab::Inspect => draw_inspect_tab(frame, chunks[1], app),
        RightTab::Help => draw_help_tab(frame, chunks[1]),
    }
}

fn draw_logs_tab(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let mut lines = Vec::with_capacity(app.log_tail_lines.len() + 2);
    lines.push(Line::from(Span::styled(
        truncate_chars(&app.log_header, area.width.saturating_sub(3) as usize),
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    )));
    for line in &app.log_tail_lines {
        lines.push(Line::from(line.as_str()));
    }
    let widget = Paragraph::new(lines)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Gray))
                .title(" Logs (console.log tail) "),
        )
        .wrap(Wrap { trim: false })
        .scroll((app.right_scroll, 0));
    frame.render_widget(widget, area);
}

fn draw_stats_tab(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Gray))
        .title(" Stats (Live Win32 RAM / CPU) ");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if app.selected_stats.is_empty() {
        let empty = Paragraph::new(
            "No container telemetry available.\nStart a container or select one in Panel [2].",
        )
        .style(Style::default().fg(Color::DarkGray));
        frame.render_widget(empty, inner);
        return;
    }

    draw_primary_stats_gauges(frame, inner, &app.selected_stats[0], &app.selected_stats);
}

fn draw_primary_stats_gauges(
    frame: &mut Frame<'_>,
    area: Rect,
    primary: &ContainerStatsSnapshot,
    all: &[ContainerStatsSnapshot],
) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Min(3),
        ])
        .split(area);

    let header = Paragraph::new(vec![Line::from(vec![
        Span::styled(
            format!("{} ", primary.name),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(
            "({})  backend={}  status={}",
            primary.id, primary.backend, primary.status
        )),
    ])]);
    frame.render_widget(header, rows[0]);

    let mem_ratio = (primary.memory_percent / 100.0).clamp(0.0, 1.0);
    let mem_mib = (primary.working_set_bytes as f64) / (1024.0 * 1024.0);
    let limit_mib = (primary.memory_limit_bytes as f64) / (1024.0 * 1024.0);
    let mem_color = if primary.memory_percent >= 85.0 {
        Color::Red
    } else if primary.memory_percent >= 60.0 {
        Color::Yellow
    } else {
        Color::Green
    };
    let mem_gauge = Gauge::default()
        .block(Block::default().borders(Borders::ALL).title(" Memory "))
        .gauge_style(Style::default().fg(mem_color))
        .ratio(mem_ratio)
        .label(format!(
            "{mem_mib:.1} / {limit_mib:.0} MiB ({:.1}%)",
            primary.memory_percent
        ));
    frame.render_widget(mem_gauge, rows[1]);

    let cpu_ratio = (primary.cpu_ms / 1000.0).clamp(0.0, 1.0);
    let cpu_gauge = Gauge::default()
        .block(Block::default().borders(Borders::ALL).title(" CPU Time "))
        .gauge_style(Style::default().fg(Color::Cyan))
        .ratio(cpu_ratio)
        .label(format!("{:.1} ms total", primary.cpu_ms));
    frame.render_widget(cpu_gauge, rows[2]);

    let mut details = Vec::new();
    if let Some(sup) = primary.supervisor_metrics {
        details.push(Line::from(format!(
            "Supervisor PID {}: WS {:.1} MiB | Peak {:.1} MiB | CPU {:.1} ms (K:{:.1} U:{:.1})",
            sup.pid,
            sup.working_set_bytes as f64 / (1024.0 * 1024.0),
            sup.peak_working_set_bytes as f64 / (1024.0 * 1024.0),
            sup.cpu_total_ms,
            sup.cpu_kernel_ms,
            sup.cpu_user_ms
        )));
    } else {
        details.push(Line::from(format!(
            "Supervisor PID: {:?} (no active Win32 process metrics)",
            primary.pid
        )));
    }
    if let Some(child) = primary.child_metrics {
        details.push(Line::from(format!(
            "Child VMM  PID {}: WS {:.1} MiB | Peak {:.1} MiB | CPU {:.1} ms",
            child.pid,
            child.working_set_bytes as f64 / (1024.0 * 1024.0),
            child.peak_working_set_bytes as f64 / (1024.0 * 1024.0),
            child.cpu_total_ms
        )));
    }
    if all.len() > 1 {
        details.push(Line::from(""));
        details.push(Line::from(Span::styled(
            format!("All tracked containers ({}):", all.len()),
            Style::default().add_modifier(Modifier::BOLD),
        )));
        for s in all {
            details.push(Line::from(format!(
                "  {:<14} {:<7} {:>6.1} MiB ({:>4.1}%)  {:>6.1} ms",
                truncate_chars(&s.name, 14),
                s.backend,
                s.working_set_bytes as f64 / (1024.0 * 1024.0),
                s.memory_percent,
                s.cpu_ms
            )));
        }
    }
    frame.render_widget(Paragraph::new(details).wrap(Wrap { trim: false }), rows[3]);
}

fn draw_inspect_tab(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let widget = Paragraph::new(app.inspect_text.as_str())
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Gray))
                .title(" Inspect (JSON / compose.yaml) "),
        )
        .wrap(Wrap { trim: false })
        .scroll((app.right_scroll, 0));
    frame.render_widget(widget, area);
}

fn draw_help_tab(frame: &mut Frame<'_>, area: Rect) {
    let widget = Paragraph::new(build_help_lines())
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Gray))
                .title(" Help (Shortcuts) "),
        )
        .wrap(Wrap { trim: false });
    frame.render_widget(widget, area);
}

fn build_help_lines() -> Vec<Line<'static>> {
    HELP_SHORTCUTS
        .iter()
        .map(|(k, desc)| {
            Line::from(vec![
                Span::styled(
                    format!(" {:<18}", k),
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(*desc),
            ])
        })
        .collect()
}

pub(super) fn draw_help_overlay(frame: &mut Frame<'_>, area: Rect) {
    let popup = centered_rect(area, 80, 20);
    frame.render_widget(Clear, popup);
    let mut lines = build_help_lines();
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        " Press ? or Esc to close help overlay ",
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    )));
    let widget = Paragraph::new(lines)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                )
                .title(" tinbox TUI Help "),
        )
        .wrap(Wrap { trim: false });
    frame.render_widget(widget, popup);
}

pub(super) fn draw_exec_popup(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let popup = centered_rect(area, 76, 15);
    frame.render_widget(Clear, popup);

    let outer = Block::default()
        .borders(Borders::ALL)
        .border_style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )
        .title(format!(
            " Exec in {} ({}) ",
            app.exec_popup.container_name, app.exec_popup.container_id
        ));
    let inner = outer.inner(popup);
    frame.render_widget(outer, popup);

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(4),
            Constraint::Length(1),
        ])
        .split(inner);

    let input_box = Paragraph::new(format!("$ {}_", app.exec_popup.input)).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Yellow))
            .title(" Command (/bin/sh -c) "),
    );
    frame.render_widget(input_box, rows[0]);

    let output_text = match &app.exec_popup.last_output {
        Some(out) => format!(
            "[exit={:?} | rtt={:.1} ms]\n{out}",
            app.exec_popup.last_exit_code,
            app.exec_popup.last_rtt_ms.unwrap_or(0.0)
        ),
        None => "Type a shell command (e.g. `uname -a`) and press Enter.".to_owned(),
    };
    let output_box = Paragraph::new(output_text)
        .block(Block::default().borders(Borders::ALL).title(" Output "))
        .wrap(Wrap { trim: false });
    frame.render_widget(output_box, rows[1]);

    let footer = Paragraph::new(" Enter: Run via WHPX-EXEC/1  |  Esc: Close ")
        .style(Style::default().fg(Color::Yellow));
    frame.render_widget(footer, rows[2]);
}
