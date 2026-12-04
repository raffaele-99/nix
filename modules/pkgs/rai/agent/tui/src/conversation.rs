use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use rai_tree::{Block, Body, Node, NodeId, NodeStatus, StopReason, TurnPayload, UserBash};
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use serde_json::Value;

use crate::{
    markdown, shell,
    term::ansi,
    text::{sanitize, wrap_styled},
    theme::*,
};

const BASH_PREVIEW_LINES: usize = 20;

pub const TASK: &str = "subagent";

pub fn fork_context_len(nodes: &[Node]) -> usize {
    nodes
        .iter()
        .position(|n| n.spawned_by.as_ref().is_some_and(|s| s.fork))
        .map_or(0, |i| i + 1)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskProgress {
    pub activity: String,
}

pub type TaskKey = (NodeId, String);

pub type Tasks = HashMap<TaskKey, TaskProgress>;

#[derive(Clone)]
pub struct TaskCall {
    pub turn_id: NodeId,
    pub call_id: String,
    pub subagent: Option<NodeId>,
    pub pending: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct View {
    pub width: usize,
    pub expanded: bool,
    pub thinking: bool,
}

pub struct Notice {
    pub at: usize,
    pub text: String,
    pub error: bool,
}

struct Cached {
    node: Node,
    view: View,
    lead: bool,
    lines: Vec<String>,
}

struct Render<'a> {
    view: View,
    started: &'a HashMap<String, Instant>,
    tasks: &'a Tasks,
}

#[derive(Default)]
pub struct Conversation {
    pub nodes: Vec<Node>,
    loaded: Option<Option<NodeId>>,
    cache: HashMap<NodeId, Cached>,
    pub notices: Vec<Notice>,
}

impl Conversation {
    pub fn set(&mut self, cursor: Option<NodeId>, nodes: Vec<Node>) {
        self.nodes = nodes;
        self.loaded = Some(cursor);
        self.cache.retain(|id, _| self.nodes.iter().any(|n| &n.id == id));
    }

    pub fn loading_for(&mut self, _cursor: Option<NodeId>) {
        self.loaded = None;
    }

    pub fn is_loaded_for(&self, cursor: &Option<NodeId>) -> bool {
        self.loaded.as_ref() == Some(cursor)
    }

    pub fn update(&mut self, node: Node) {
        let frozen = fork_context_len(&self.nodes);
        if let Some(existing) = self.nodes[frozen..].iter_mut().find(|n| n.id == node.id) {
            *existing = node;
        }
    }

    pub fn spawned_by(&self) -> Option<&rai_tree::SpawnRef> {
        self.nodes.iter().find_map(|n| n.spawned_by.as_ref())
    }

    pub fn task_calls(&self) -> Vec<TaskCall> {
        let mut calls = vec![];
        for node in &self.nodes {
            let Some(t) = node.turn() else {
                continue;
            };
            for call in t.tool_calls().iter().filter(|c| c.name == TASK) {
                let result = t.tool_results.get(call.id);
                calls.push(TaskCall {
                    turn_id: node.id.clone(),
                    call_id: call.id.to_string(),
                    subagent: result.and_then(|r| r.subagent.clone()),
                    pending: result.is_none() && node.status.is_running(),
                });
            }
        }
        calls
    }

    pub fn last_message(&self) -> Option<String> {
        self.nodes.iter().rev().find_map(|n| match &n.body {
            Body::Turn(t) => Some(t.text()).filter(|s| !s.trim().is_empty()),
            Body::User(_) => None,
        })
    }

    pub fn notice(&mut self, text: String, error: bool) {
        let at = self.nodes.len();
        if !error
            && let Some(last) = self.notices.last_mut()
            && last.at == at
            && !last.error
        {
            last.text = text;
            return;
        }
        self.notices.push(Notice { at, text, error });
    }

    pub fn lines(
        &mut self,
        view: View,
        started: &HashMap<String, Instant>,
        tasks: &Tasks,
    ) -> Vec<String> {
        let mut out: Vec<String> = vec![];
        let mut notices = self.notices.iter().peekable();
        let push_notices = |out: &mut Vec<String>, at: usize, notices: &mut std::iter::Peekable<std::slice::Iter<Notice>>| {
            while let Some(n) = notices.next_if(|n| n.at <= at) {
                out.push(String::new());
                let (text, style) = if n.error {
                    (format!("Error: {}", n.text), fg(ERROR))
                } else {
                    (n.text.clone(), fg(DIM))
                };
                for row in wrap_styled(&[Span::styled(sanitize(&text), style)], view.width.saturating_sub(2)) {
                    let mut spans = vec![Span::raw(" ")];
                    spans.extend(row.spans);
                    out.push(ansi(&Line::from(spans), view.width));
                }
            }
        };
        push_notices(&mut out, 0, &mut notices);
        for (i, node) in self.nodes.iter().enumerate() {
            let lead = !out.is_empty();
            let live = has_running_tool(node)
                && (view.expanded || node.user_bash().is_some() || has_running_task(node));
            let hit = self.cache.get(&node.id).filter(|c| {
                !live
                    && c.view == view
                    && c.lead == lead
                    && c.node == *node
            });
            match hit {
                Some(c) => out.extend(c.lines.iter().cloned()),
                None => {
                    let ctx = Render {
                        view,
                        started,
                        tasks,
                    };
                    let lines: Vec<String> = render_node(node, lead, &ctx)
                        .iter()
                        .map(|l| ansi(l, view.width))
                        .collect();
                    out.extend(lines.iter().cloned());
                    self.cache.insert(
                        node.id.clone(),
                        Cached {
                            node: node.clone(),
                            view,
                            lead,
                            lines,
                        },
                    );
                }
            }
            push_notices(&mut out, i + 1, &mut notices);
        }
        push_notices(&mut out, usize::MAX, &mut notices);
        out
    }
}

fn has_running_tool(node: &Node) -> bool {
    node.status == NodeStatus::RunningTools
}

fn has_running_task(node: &Node) -> bool {
    node.turn().is_some_and(|t| {
        t.tool_calls()
            .iter()
            .any(|c| c.name == TASK && !t.tool_results.contains_key(c.id))
    })
}

pub fn running_tool(node: &Node) -> Option<String> {
    if node.status != NodeStatus::RunningTools {
        return None;
    }
    let t = node.turn()?;
    t.tool_calls()
        .iter()
        .find(|c| !t.tool_results.contains_key(c.id))
        .map(|c| c.id.to_string())
}

fn padded(spans: Vec<Span<'static>>, width: usize, bg: Option<Color>) -> Line<'static> {
    let used: usize = spans.iter().map(|s| crate::text::width(&s.content)).sum();
    let mut all = vec![Span::raw(" ")];
    all.extend(spans);
    if bg.is_some() {
        all.push(Span::raw(" ".repeat(width.saturating_sub(used + 1))));
    }
    let mut line = Line::from(all);
    if let Some(bg) = bg {
        line.style = Style::default().bg(bg);
    }
    line
}

fn block(lines: Vec<Line<'static>>, width: usize, bg: Option<Color>) -> Vec<Line<'static>> {
    lines.into_iter().map(|l| padded(l.spans, width, bg)).collect()
}

fn blank_bg(width: usize, bg: Color) -> Line<'static> {
    Line::from(Span::raw(" ".repeat(width))).style(Style::default().bg(bg))
}

fn reset_marker(width: usize) -> Line<'static> {
    let label = " Context cleared ";
    let side = width.saturating_sub(label.len()) / 2;
    let rest = width.saturating_sub(side + label.len());
    Line::from(Span::styled(
        format!("{}{label}{}", "─".repeat(side), "─".repeat(rest)),
        fg(DIM),
    ))
}

fn render_node(node: &Node, lead: bool, ctx: &Render) -> Vec<Line<'static>> {
    if !node.is_reset() {
        return render_body(node, lead, ctx);
    }
    let mut out = vec![];
    if lead {
        out.push(Line::default());
    }
    out.push(reset_marker(ctx.view.width));
    out.extend(render_body(node, true, ctx));
    out
}

fn render_body(node: &Node, lead: bool, ctx: &Render) -> Vec<Line<'static>> {
    let view = ctx.view;
    let inner = view.width.saturating_sub(2).max(1);
    match &node.body {
        Body::User(u) if u.bash.is_some() => {
            let mut out = vec![];
            if lead {
                out.push(Line::default());
            }
            out.extend(bash_box(node, u.bash.as_ref().unwrap(), view));
            out
        }
        Body::User(u) => {
            let mut out = vec![];
            if lead {
                out.push(Line::default());
            }
            out.push(blank_bg(view.width, USER_MESSAGE_BG));
            let md = markdown::render_hard_breaks(u.text.trim(), inner, fg(USER_MESSAGE_TEXT));
            out.extend(block(md, view.width, Some(USER_MESSAGE_BG)));
            out.push(blank_bg(view.width, USER_MESSAGE_BG));
            out
        }
        Body::Turn(t) => render_turn(node, t, ctx),
    }
}

fn render_turn(node: &Node, t: &TurnPayload, ctx: &Render) -> Vec<Line<'static>> {
    let view = ctx.view;
    let inner = view.width.saturating_sub(2).max(1);
    let mut out = vec![];
    let mut need_spacer = true;
    let blocks = t.message.blocks();
    let mut i = 0;
    while i < blocks.len() {
        match &blocks[i] {
            Block::Text(text) => {
                i += 1;
                let text = text.trim();
                if text.is_empty() {
                    continue;
                }
                if need_spacer {
                    out.push(Line::default());
                    need_spacer = false;
                }
                out.extend(block(markdown::render(text, inner, fg(TEXT)), view.width, None));
            }
            Block::Thinking { .. } => {
                let mut run = vec![];
                while let Some(Block::Thinking { text, redacted }) = blocks.get(i) {
                    if !text.trim().is_empty() {
                        run.push(text.trim());
                    } else if *redacted {
                        run.push("(redacted)");
                    }
                    i += 1;
                }
                if run.is_empty() {
                    continue;
                }
                if need_spacer {
                    out.push(Line::default());
                }
                let style = fg(THINKING_TEXT).add_modifier(Modifier::ITALIC);
                if view.thinking {
                    out.extend(block(markdown::render(&run.join("\n\n"), inner, style), view.width, None));
                } else {
                    out.push(padded(vec![Span::styled("Thinking...", style)], view.width, None));
                }
                need_spacer = true;
            }
            Block::ToolCall(call) => {
                i += 1;
                let streaming = node.status == NodeStatus::Streaming && i == blocks.len();
                let task = (call.name == TASK).then(|| TaskBox {
                    progress: ctx.tasks.get(&(node.id.clone(), call.id.to_string())),
                });
                out.push(Line::default());
                out.extend(tool_box(
                    node,
                    t,
                    call.id,
                    call.name,
                    call.arguments,
                    streaming,
                    task,
                    ctx,
                ));
            }
        }
    }

    let has_tools = !t.tool_calls().is_empty();
    let error_line = |out: &mut Vec<Line<'static>>, text: String| {
        out.push(Line::default());
        for row in wrap_styled(&[Span::styled(sanitize(&text), fg(ERROR))], inner) {
            out.push(padded(row.spans, view.width, None));
        }
    };
    if node.stop_reason == Some(StopReason::Length) {
        error_line(&mut out, "Response was truncated before completion.".to_string());
    } else if let Some(error) = &t.error {
        error_line(&mut out, format!("Error: {error}"));
    } else if !has_tools && node.status == NodeStatus::Aborted {
        error_line(&mut out, "Operation aborted".to_string());
    } else if !has_tools && node.status == NodeStatus::Error {
        error_line(&mut out, "Error: Unknown error".to_string());
    }
    out
}

pub fn duration(ms: u64) -> String {
    let seconds = ms as f64 / 1000.0;
    if seconds < 60.0 {
        return format!("{seconds:.1}s");
    }
    let total = ms / 1000;
    let (m, s) = (total / 60, total % 60);
    if m < 60 {
        return format!("{m}m {s}s");
    }
    format!("{}h {}m {s}s", m / 60, m % 60)
}

struct TaskBox<'a> {
    progress: Option<&'a TaskProgress>,
}

fn tool_title(
    name: &str,
    arguments: &Value,
    streaming: bool,
    task: Option<&TaskBox>,
) -> Vec<Span<'static>> {
    let title = bold(TOOL_TITLE);
    if task.is_some() {
        let mut spans = vec![Span::styled("subagent ", title)];
        if let Some(prompt) = arguments.get("prompt").and_then(Value::as_str) {
            spans.push(Span::styled(
                sanitize(prompt.trim()),
                fg(ACCENT),
            ));
        }
        return spans;
    }
    if name == "bash"
        && let Some(command) = arguments.get("command").and_then(Value::as_str)
    {
        let mut spans = vec![Span::styled("$ ", title)];
        spans.extend(shell::highlight(&sanitize(command)));
        if let Some(timeout) = arguments.get("timeout").and_then(Value::as_f64) {
            spans.push(Span::styled(format!(" (timeout {timeout}s)"), fg(MUTED)));
        }
        return spans;
    }
    if name == "web_search"
        && let Some(query) = arguments.get("query").and_then(Value::as_str)
    {
        return vec![
            Span::styled("web_search ", title),
            Span::styled(format!("\"{}\"", sanitize(query)), fg(ACCENT)),
        ];
    }
    if streaming {
        return vec![];
    }
    let args = match arguments {
        Value::Null => String::new(),
        Value::Object(map) if map.is_empty() => String::new(),
        Value::String(raw) if raw.trim().is_empty() || raw.trim() == "{}" => String::new(),
        Value::String(raw) => raw.clone(),
        other => other.to_string(),
    };
    let text = match args.is_empty() {
        true => name.to_string(),
        false => format!("{name} {args}"),
    };
    vec![Span::styled(sanitize(&text), title)]
}

#[allow(clippy::too_many_arguments)]
fn tool_box(
    node: &Node,
    t: &TurnPayload,
    id: &str,
    name: &str,
    arguments: &Value,
    streaming: bool,
    task: Option<TaskBox>,
    ctx: &Render,
) -> Vec<Line<'static>> {
    let (view, started) = (ctx.view, ctx.started);
    let result = t.tool_results.get(id);
    let bg = match result {
        None => TOOL_PENDING_BG,
        Some(r) if r.is_error => TOOL_ERROR_BG,
        Some(_) => TOOL_SUCCESS_BG,
    };
    let inner = view.width.saturating_sub(2).max(1);
    let mut rows: Vec<Line<'static>> =
        wrap_styled(&tool_title(name, arguments, streaming, task.as_ref()), inner);

    if let Some(task) = &task {
        let running = result.is_none() && node.status == NodeStatus::RunningTools;
        if running {
            let status = match task.progress {
                Some(p) if !p.activity.is_empty() => format!(" {}", sanitize(&p.activity)),
                _ => " starting…".to_string(),
            };
            rows.push(Line::default());
            rows.extend(wrap_styled(
                &[
                    Span::styled(crate::ui::spinner(), fg(ACCENT)),
                    Span::styled(status, fg(MUTED)),
                ],
                inner,
            ));
        }
    }

    if view.expanded {
        if let Some(r) = result {
            let output = sanitize(r.content.trim());
            if !output.is_empty() {
                rows.push(Line::default());
                rows.extend(wrap_styled(&[Span::styled(output, fg(TOOL_OUTPUT))], inner));
            }
        }
        let timer = match result {
            Some(r) => r.duration_ms.map(|ms| format!("Took {}", duration(ms))),
            None if node.status == NodeStatus::RunningTools => started
                .get(id)
                .map(|s| format!("Elapsed {}", duration(elapsed_ms(*s)))),
            None => None,
        };
        if let Some(timer) = timer {
            rows.push(Line::default());
            rows.push(Line::from(Span::styled(timer, fg(MUTED))));
        }
    }

    let mut out = vec![blank_bg(view.width, bg)];
    out.extend(block(rows, view.width, Some(bg)));
    out.push(blank_bg(view.width, bg));
    out
}

fn key_hint(key: &str, description: &str) -> Vec<Span<'static>> {
    vec![
        Span::styled(key.to_string(), fg(DIM)),
        Span::styled(format!(" {description}"), fg(MUTED)),
    ]
}

fn bash_box(node: &Node, bash: &UserBash, view: View) -> Vec<Line<'static>> {
    let color = if bash.exclude { DIM } else { BASH_MODE };
    let inner = view.width.saturating_sub(2).max(1);
    let border = || Line::from(Span::styled("─".repeat(view.width.max(1)), fg(color)));

    let mut rows: Vec<Line<'static>> = wrap_styled(
        &[Span::styled(format!("$ {}", sanitize(&bash.command)), bold(color))],
        inner,
    );

    let output = bash
        .result
        .as_ref()
        .map(|r| sanitize(&r.output.replace("\r\n", "\n").replace('\r', "\n")))
        .unwrap_or_default();
    let lines: Vec<&str> = if output.is_empty() {
        vec![]
    } else {
        output.split('\n').collect()
    };
    let hidden = lines.len().saturating_sub(BASH_PREVIEW_LINES);
    if !lines.is_empty() {
        let shown = if view.expanded { &lines[..] } else { &lines[hidden..] };
        let mut visual = vec![Line::default()];
        for line in shown {
            visual.extend(wrap_styled(&[Span::styled(line.to_string(), fg(MUTED))], inner));
        }
        if !view.expanded && visual.len() > BASH_PREVIEW_LINES {
            visual.drain(..visual.len() - BASH_PREVIEW_LINES);
        }
        rows.extend(visual);
    }

    if bash.result.is_none() && node.status.is_running() {
        rows.push(Line::default());
        rows.push(Line::from(vec![
            Span::styled(crate::ui::spinner(), fg(color)),
            Span::styled(" Running... (ctrl+c to cancel)", fg(MUTED)),
        ]));
    } else {
        let mut status: Vec<Line<'static>> = vec![];
        if hidden > 0 {
            let mut spans = vec![];
            if view.expanded {
                spans.push(Span::styled("(", fg(MUTED)));
                spans.extend(key_hint("ctrl+o", "to collapse"));
            } else {
                spans.push(Span::styled(format!("... {hidden} more lines ("), fg(MUTED)));
                spans.extend(key_hint("ctrl+o", "to expand"));
            }
            spans.push(Span::styled(")", fg(MUTED)));
            status.push(Line::from(spans));
        }
        match &bash.result {
            Some(r) if !r.cancelled => {
                if let Some(error) = &r.error {
                    status.push(Line::from(Span::styled(
                        format!("({})", sanitize(error)),
                        fg(ERROR),
                    )));
                } else if let Some(code) = r.exit_code.filter(|c| *c != 0) {
                    status.push(Line::from(Span::styled(format!("(exit {code})"), fg(ERROR))));
                }
                if r.truncated {
                    status.push(Line::from(Span::styled("Output truncated", fg(WARNING))));
                }
            }
            _ => status.push(Line::from(Span::styled("(cancelled)", fg(WARNING)))),
        }
        if !status.is_empty() {
            rows.push(Line::default());
            for line in status {
                rows.extend(wrap_styled(&line.spans, inner));
            }
        }
    }

    let mut out = vec![border()];
    out.extend(block(rows, view.width, None));
    out.push(border());
    out
}

fn elapsed_ms(since: Instant) -> u64 {
    Instant::now()
        .checked_duration_since(since)
        .unwrap_or(Duration::ZERO)
        .as_millis() as u64
}
