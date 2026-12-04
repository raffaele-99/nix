use std::{sync::OnceLock, time::Instant};

use rai_protocol::{EndpointRow, QueueKind, SandboxState};
use rai_tree::{SandboxMode, context_percent, context_used, one_line};
use ratatui::{
    style::Style,
    text::{Line, Span},
};

use crate::{
    app::{App, ModelTarget},
    complete,
    conversation::View,
    editor::ViMode,
    keymap::Mode,
    term::ansi,
    text::{truncate, width},
    theme::*,
};

const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const FRAME_MS: u128 = 80;
const TOP_PADDING: usize = 2;
const PICKER_ROWS: usize = 10;
const COMMAND_ROWS: usize = 5;
const COMMAND_COLUMN: (usize, usize) = (12, 32);
const COMMAND_GAP: usize = 2;

const USD_TO_AUD: f64 = 1.44;

pub fn cost(usd: f64) -> String {
    let cost = usd * USD_TO_AUD;
    if cost == 0.0 {
        return "A$0".to_string();
    }
    if cost < 0.01 {
        format!("A${cost:.4}")
    } else if cost < 1.0 {
        format!("A${cost:.3}")
    } else {
        format!("A${cost:.2}")
    }
}

fn tps(tps: Option<f64>) -> String {
    match tps {
        Some(tps) => format!("{tps:.0}"),
        None => "?".to_string(),
    }
}

fn zdr(zdr: Option<bool>) -> String {
    match zdr {
        Some(true) => "yes".to_string(),
        Some(false) => "no".to_string(),
        None => "?".to_string(),
    }
}

pub fn spinner() -> &'static str {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    let ms = ORIGIN.get_or_init(Instant::now).elapsed().as_millis();
    FRAMES[(ms / FRAME_MS) as usize % FRAMES.len()]
}

pub fn tokens(n: u64) -> String {
    let n = n as f64;
    let sig = |v: f64| {
        if v < 9.995 {
            format!("{v:.2}")
        } else if v < 99.95 {
            format!("{v:.1}")
        } else {
            format!("{v:.0}")
        }
    };
    if n < 1000.0 {
        format!("{n}")
    } else if n < 999_500.0 {
        format!("{}K", sig(n / 1e3))
    } else {
        format!("{}M", sig(n / 1e6))
    }
}

pub fn document(app: &mut App, width: usize) -> (Vec<String>, (usize, usize)) {
    let view = View {
        width,
        expanded: app.expanded,
        thinking: app.show_thinking,
    };
    let mut lines = vec![String::new(); TOP_PADDING];
    let tasks = app.task_progress();
    lines.extend(app.conv.lines(view, &app.tool_started, &tasks));

    let bash_running = app
        .conv
        .nodes
        .last()
        .is_some_and(|n| n.user_bash().is_some() && n.status.is_running());
    if app.busy() && !bash_running {
        lines.push(String::new());
        let line = Line::from(vec![
            Span::raw(" "),
            Span::styled(spinner(), fg(ACCENT)),
            Span::raw(" "),
            Span::styled("Working", fg(MUTED)),
        ]);
        lines.push(ansi(&line, width));
    }

    let queue = app.viewed_queue();
    if !queue.is_empty() {
        lines.push(String::new());
        for queued in queue {
            let label = match queued.kind {
                QueueKind::Steer => "Steering",
                QueueKind::FollowUp => "Follow-up",
            };
            let text = format!(" {label}: {}", one_line(&queued.text, width));
            lines.push(ansi(&Line::from(Span::styled(text, fg(MUTED))), width));
        }
        let hint = " ↳ Alt+Up to edit queued messages";
        lines.push(ansi(&Line::from(Span::styled(hint, fg(DIM))), width));
    }

    if app.mode == Mode::Models {
        let cursor = model_picker(app, width, &mut lines);
        lines.push(ansi(&footer(app, width), width));
        return (lines, cursor);
    }

    if app.mode == Mode::Endpoints {
        let cursor = endpoint_picker(app, width, &mut lines);
        lines.push(ansi(&footer(app, width), width));
        return (lines, cursor);
    }

    let border = if app.editor.text().trim_start().starts_with('!') {
        fg(BASH_MODE)
    } else {
        fg(THINKING_OFF)
    };
    let (rows, cursor) = app
        .editor
        .layout(width.saturating_sub(1), Style::default().bg(SELECTED_BG));
    lines.push(String::new());
    lines.push(ansi(&Line::from(Span::styled("─".repeat(width), border)), width));
    let editor_top = lines.len();
    for row in rows {
        lines.push(ansi(&row.style(fg(TEXT)), width));
    }

    let name = match app.mode {
        Mode::Normal => Some("NORMAL"),
        Mode::Visual if app.editor.mode() == ViMode::VLine => Some("VISUAL LINE"),
        Mode::Visual => Some("VISUAL"),
        _ => None,
    };
    let bottom = match name {
        Some(name) => {
            let pending = app.editor.pending();
            let label = if pending.is_empty() {
                format!(" {name} ")
            } else {
                format!(" {name} {pending} ")
            };
            let lw = crate::text::width(&label);
            if width > lw + 2 {
                format!("{}{label}", "─".repeat(width - lw))
            } else {
                "─".repeat(width)
            }
        }
        None => "─".repeat(width),
    };
    lines.push(ansi(&Line::from(Span::styled(bottom, border)), width));
    if let Some(menu) = app.path_menu() {
        let entries: Vec<(String, &str)> =
            menu.items.iter().map(|item| (complete::label(item), "")).collect();
        command_menu(&entries, menu.selected, width, &mut lines);
    } else if let Some(menu) = app.command_menu() {
        let entries: Vec<(String, &str)> = menu
            .matches
            .iter()
            .map(|c| (c.name.to_string(), c.description))
            .collect();
        command_menu(&entries, menu.selected, width, &mut lines);
    }
    lines.push(ansi(&footer(app, width), width));

    (lines, (editor_top + cursor.0, cursor.1))
}

fn command_menu(entries: &[(String, &str)], selected_idx: usize, w: usize, lines: &mut Vec<String>) {
    let total = entries.len();
    let start = selected_idx
        .saturating_sub(COMMAND_ROWS / 2)
        .min(total.saturating_sub(COMMAND_ROWS));
    let column = entries
        .iter()
        .map(|(name, _)| width(name) + COMMAND_GAP)
        .max()
        .unwrap_or(0)
        .clamp(COMMAND_COLUMN.0, COMMAND_COLUMN.1);
    for (i, (entry_name, entry_description)) in entries.iter().enumerate().skip(start).take(COMMAND_ROWS) {
        let selected = i == selected_idx;
        let arrow = if selected { "→ " } else { "  " };
        let name = truncate(entry_name, column - COMMAND_GAP);
        let room = w.saturating_sub(width(arrow) + column + 2);
        let description = if w > 40 && room > 10 {
            format!(
                "{}{}",
                " ".repeat(column - width(&name)),
                truncate(entry_description, room)
            )
        } else {
            String::new()
        };
        let spans = if selected {
            vec![Span::styled(format!("{arrow}{name}{description}"), fg(ACCENT))]
        } else {
            vec![
                Span::raw(arrow),
                Span::styled(name, fg(TEXT)),
                Span::styled(description, fg(MUTED)),
            ]
        };
        lines.push(ansi(&Line::from(spans), w));
    }
    if total > COMMAND_ROWS {
        lines.push(ansi(
            &Line::from(Span::styled(
                format!("  ({}/{total})", selected_idx + 1),
                fg(MUTED),
            )),
            w,
        ));
    }
}

fn model_picker(app: &App, w: usize, lines: &mut Vec<String>) -> (usize, usize) {
    let border = fg(BORDER_ACCENT);
    lines.push(String::new());
    lines.push(ansi(&Line::from(Span::styled("─".repeat(w), border)), w));

    let prompt = match app.model_target {
        ModelTarget::Main => " model: ",
        ModelTarget::Subagent => " subagent model: ",
    };
    let cursor = (
        lines.len(),
        (width(prompt) + width(&app.model_filter)).min(w.saturating_sub(1)),
    );
    lines.push(ansi(
        &Line::from(vec![
            Span::styled(prompt, fg(MUTED)),
            Span::styled(app.model_filter.clone(), fg(TEXT)),
        ]),
        w,
    ));

    let matches = app.model_matches();
    if matches.is_empty() {
        lines.push(ansi(
            &Line::from(Span::styled("   No matching models", fg(MUTED))),
            w,
        ));
    }
    let start = (app.model_sel + 1).saturating_sub(PICKER_ROWS);
    let current = app.model_selected();
    for (i, m) in matches.iter().enumerate().skip(start).take(PICKER_ROWS) {
        let selected = i == app.model_sel;
        let detail = match m.info {
            Some(info) => format!("  {}", tokens(info.context_window)),
            None => format!("  same as {}", app.model),
        };
        let mut spans = vec![
            Span::styled(if selected { " → " } else { "   " }, fg(ACCENT)),
            Span::styled(
                m.choice.label().to_string(),
                if selected { bold(ACCENT) } else { fg(TEXT) },
            ),
            Span::styled(detail, fg(DIM)),
        ];
        if m.choice == current {
            spans.push(Span::styled(" ✓", fg(SUCCESS)));
        }
        lines.push(ansi(&Line::from(spans), w));
    }
    if matches.len() > PICKER_ROWS {
        lines.push(ansi(
            &Line::from(Span::styled(
                format!("   ({}/{})", app.model_sel + 1, matches.len()),
                fg(DIM),
            )),
            w,
        ));
    }

    lines.push(ansi(&Line::from(Span::styled("─".repeat(w), border)), w));
    cursor
}


fn endpoint_picker(app: &App, w: usize, lines: &mut Vec<String>) -> (usize, usize) {
    let border = fg(BORDER_ACCENT);
    lines.push(String::new());
    lines.push(ansi(&Line::from(Span::styled("─".repeat(w), border)), w));

    let view_only = if app.endpoint_view_only {
        " (view only)"
    } else {
        ""
    };
    lines.push(ansi(
        &Line::from(Span::styled(
            format!(" openrouter endpoints — {}{view_only}", app.endpoint_model),
            bold(ACCENT),
        )),
        w,
    ));
    let note = if app.endpoint_view_only {
        "all quants · tool-capable · cheapest first · routing ignored by this transport"
    } else {
        "all quants · tool-capable · cheapest first"
    };
    lines.push(ansi(&Line::from(Span::styled(note, fg(MUTED))), w));

    let prompt = " filter: ";
    let cursor = (
        lines.len(),
        (width(prompt) + width(&app.endpoint_filter)).min(w.saturating_sub(1)),
    );
    lines.push(ansi(
        &Line::from(vec![
            Span::styled(prompt, fg(MUTED)),
            Span::styled(app.endpoint_filter.clone(), fg(TEXT)),
        ]),
        w,
    ));
    lines.push(String::new());

    let matches = app.endpoint_matches();
    if matches.is_empty() {
        lines.push(ansi(
            &Line::from(Span::styled("   no matching endpoints", fg(MUTED))),
            w,
        ));
    } else {
        let levels = EndpointRow::levels(&app.endpoints);
        let mut header = vec![
            "provider".to_string(),
            "quant".to_string(),
            "zdr".to_string(),
            "ctx".to_string(),
            "cost".to_string(),
        ];
        header.extend(levels.iter().map(|level| format!("{level} tok/s")));
        let cells: Vec<Vec<String>> = matches
            .iter()
            .map(|row| {
                let mut cells = vec![
                    row.provider.clone(),
                    row.quant.clone(),
                    zdr(row.zdr),
                    row.context.map(tokens).unwrap_or_else(|| "?".to_string()),
                    cost(row.cost()),
                ];
                cells.extend(levels.iter().map(|level| tps(row.tps(level))));
                cells
            })
            .collect();
        let widths: Vec<usize> = header
            .iter()
            .enumerate()
            .map(|(index, title)| {
                cells
                    .iter()
                    .map(|row| width(&row[index]))
                    .chain([width(title)])
                    .max()
                    .unwrap_or(0)
            })
            .collect();
        let line = |row: &[String]| -> String {
            row.iter()
                .enumerate()
                .map(|(index, cell)| match row.len() - index {
                    1 => cell.clone(),
                    _ => format!("{cell}{}", " ".repeat(widths[index].saturating_sub(width(cell)))),
                })
                .collect::<Vec<_>>()
                .join("  ")
        };

        lines.push(ansi(
            &Line::from(Span::styled(format!("  {}", line(&header)), fg(MUTED))),
            w,
        ));
        let total = matches.len();
        let start = (app.endpoint_sel + 1).saturating_sub(PICKER_ROWS);
        for index in start..(start + PICKER_ROWS).min(total) {
            let row = matches[index];
            let selected = index == app.endpoint_sel;
            let pinned = app
                .pins
                .get(&app.endpoint_model)
                .is_some_and(|pin| pin.tag == row.tag);
            let cursor = if selected { " → " } else { "   " };
            let marker = if pinned { "✓ " } else { "  " };
            let text = line(&cells[index]);
            let spans = vec![
                Span::styled(cursor, fg(ACCENT)),
                Span::styled(marker, fg(SUCCESS)),
                Span::styled(
                    text,
                    if selected { bold(ACCENT) } else { fg(TEXT) },
                ),
            ];
            lines.push(ansi(&Line::from(spans), w));
        }
        if total > PICKER_ROWS {
            lines.push(ansi(
                &Line::from(Span::styled(
                    format!("   ({}/{total})", app.endpoint_sel + 1),
                    fg(DIM),
                )),
                w,
            ));
        }
    }

    lines.push(String::new());
    let help = if app.endpoint_view_only {
        "type to filter · ↑↓ move · enter/esc close"
    } else {
        "type to filter · ↑↓ move · enter pin · esc cancel"
    };
    lines.push(ansi(&Line::from(Span::styled(help, fg(DIM))), w));
    lines.push(ansi(&Line::from(Span::styled("─".repeat(w), border)), w));
    cursor
}

fn fixed(x: f64, digits: usize) -> String {
    let scale = 10f64.powi(digits as i32);
    format!("{:.digits$}", (x * scale).round() / scale)
}

fn context_tokens(n: u64) -> String {
    let n = n as f64;
    if n < 1e3 {
        format!("{n}")
    } else if n < 1e4 {
        format!("{}k", fixed(n / 1e3, 1))
    } else if n < 1e6 {
        format!("{}k", (n / 1e3).round())
    } else if n < 1e7 {
        format!("{}M", fixed(n / 1e6, 1))
    } else {
        format!("{}M", (n / 1e6).round())
    }
}

fn context(app: &App) -> Span<'static> {
    let window = app.current_model().map_or(0, |m| m.context_window);
    let used = context_used(&app.conv.nodes);
    let (text, percent) = match context_percent(used, window) {
        Some(percent) => (
            format!("{used}/{} ({}%)", context_tokens(window), fixed(percent, 1)),
            percent,
        ),
        None => (format!("?/{} (?)", context_tokens(window)), 0.0),
    };
    let color = if percent > 90.0 {
        ERROR
    } else if percent > 70.0 {
        WARNING
    } else {
        DIM
    };
    Span::styled(text, fg(color))
}

fn truncate_spans(spans: Vec<Span<'static>>, max: usize) -> Vec<Span<'static>> {
    let total: usize = spans.iter().map(|s| width(&s.content)).sum();
    if total <= max {
        return spans;
    }
    let mut out = vec![];
    let mut used = 0;
    for span in spans {
        let w = width(&span.content);
        if used + w < max {
            used += w;
            out.push(span);
            continue;
        }
        let keep = truncate(&span.content, max - used);
        out.push(Span::styled(keep.trim_end_matches('…').to_string(), span.style));
        break;
    }
    out.push(Span::styled("…", fg(DIM)));
    out
}

fn footer(app: &App, w: usize) -> Line<'static> {
    let dim = fg(DIM);
    let mut parts: Vec<Span<'static>> = vec![];
    let usage = app
        .conv
        .nodes
        .iter()
        .rev()
        .find_map(|n| n.turn().and_then(|t| t.message.usage()));
    if let Some(u) = &usage {
        let prompt = u.input + u.cache_read + u.cache_write;
        if prompt > 0 {
            parts.push(Span::styled(
                format!("CH{:.1}%", u.cache_read as f64 * 100.0 / prompt as f64),
                dim,
            ));
        }
    }
    parts.push(context(app));
    if let Some(tps) = &app.tps {
        parts.push(Span::styled(tps.clone(), dim));
    }
    if !app.gens.is_empty() {
        parts.push(Span::styled(format!("{} running", app.gens.len()), dim));
    }
    let mut left: Vec<Span<'static>> = vec![];
    for (i, part) in parts.into_iter().enumerate() {
        if i > 0 {
            left.push(Span::styled(" ", dim));
        }
        left.push(part);
    }

    let sandbox = match app.selected_sandbox() {
        Some(s) if s.mode == SandboxMode::None => None,
        Some(s) => Some(match s.state {
            SandboxState::Ready => s.mode.label().to_string(),
            SandboxState::Starting => format!("{} (starting)", s.mode.label()),
            SandboxState::Gone => format!("{} (gone)", s.mode.label()),
        }),
        None => Some("no sandbox".to_string()),
    };
    let model = match app.pin_label() {
        Some(pin) => format!("({pin}) {}", app.model),
        None => app.model.clone(),
    };
    let thinking = app
        .current_model()
        .filter(|m| m.reasoning())
        .map(|_| app.effective_thinking());
    let subagent = app
        .subagent_model
        .key()
        .map(|key| format!("sub:{key}"));
    let viewing = app.conv.spawned_by().map(|_| "subagent (ctrl+g to return)".to_string());
    let right = [
        viewing,
        app.goal_label(),
        app.clear_next.then(|| "clear next".to_string()),
        app.daybreak_label(),
        sandbox,
        Some(model),
        subagent,
        thinking,
    ]
        .into_iter()
        .flatten()
        .collect::<Vec<String>>()
        .join(" · ");

    let lw: usize = left.iter().map(|s| width(&s.content)).sum();
    let rw = width(&right);
    if lw + 2 + rw <= w {
        left.push(Span::raw(" ".repeat(w - lw - rw)));
        left.push(Span::styled(right, dim));
        return Line::from(left);
    }
    let avail = w.saturating_sub(lw + 2);
    if avail > 0 {
        let right = truncate(&right, avail);
        let pad = w.saturating_sub(lw + width(&right));
        left.push(Span::raw(" ".repeat(pad)));
        left.push(Span::styled(right, dim));
        return Line::from(left);
    }
    Line::from(truncate_spans(left, w))
}
