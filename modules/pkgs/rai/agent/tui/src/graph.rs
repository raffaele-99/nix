use std::collections::HashSet;

use rai_protocol::{ForkKind, one_line, NodeId, NodeKind, NodeStatus, NodeSummary, StopReason, ToolState};
use ratatui::{
    style::{Color, Style},
    text::{Line, Span},
};

use crate::{
    app::{App, Screen},
    keymap::Hint,
    text::{char_width, group, plural, truncate, width, wrap_styled},
    theme::*,
};

const BOX_W: usize = 34;
const INNER: usize = BOX_W - 4;
const GAP: usize = 3;
const EDGE_ROWS: usize = 3;
const MAX_NODES: usize = 2000;
const MAX_TOOLS: usize = 4;
const WINDOW: usize = 5;
const MAX_LEGEND_ROWS: usize = 4;
const MIN_CANVAS_ROWS: usize = 8;
const LEGEND_SEP: &str = " · ";

/// Lays out key hints in rows of up to `w` columns, never splitting a key from
/// its label. Hints that don't fit in `max_rows` are dropped.
fn legend(hints: &[Hint], w: usize, max_rows: usize) -> Vec<Line<'static>> {
    let mut rows: Vec<Vec<Span<'static>>> = vec![];
    let mut used = 0;
    for hint in hints {
        let len = width(&hint.keys) + 1 + width(hint.label);
        if !rows.is_empty() && used + width(LEGEND_SEP) + len <= w {
            rows.last_mut().unwrap().push(Span::styled(LEGEND_SEP, fg(DIM)));
            used += width(LEGEND_SEP);
        } else if rows.len() < max_rows {
            rows.push(vec![Span::raw(" ")]);
            used = 1;
        } else {
            break;
        }
        let row = rows.last_mut().unwrap();
        row.push(Span::styled(hint.keys.clone(), bold(TEXT)));
        row.push(Span::styled(format!(" {}", hint.label), fg(DIM)));
        used += len;
    }
    rows.into_iter().map(Line::from).collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum GraphSel {
    Root,
    Node(NodeId),
    Subagents(NodeId),
}

#[derive(Clone, PartialEq, Eq)]
enum GItem {
    Sel(GraphSel),
    More(usize, bool),
}

fn window(list: Vec<GraphSel>, focus: &HashSet<GraphSel>, newest: bool) -> Vec<GItem> {
    let n = list.len();
    let fallback = if newest { n.saturating_sub(1) } else { 0 };
    let f = list.iter().position(|c| focus.contains(c)).unwrap_or(fallback);
    let start = f.saturating_sub(WINDOW).min(n.saturating_sub(2 * WINDOW + 1));
    let end = (start + 2 * WINDOW + 1).min(n);
    let mut out = vec![];
    if start > 0 {
        out.push(GItem::More(start, true));
    }
    out.extend(list[start..end].iter().cloned().map(GItem::Sel));
    if end < n {
        out.push(GItem::More(n - end, false));
    }
    out
}

pub struct GraphFrame {
    pub lines: Vec<Line<'static>>,
    pub cursor: Option<(usize, usize)>,
    pub layout: Vec<Slot>,
    pub off: (isize, isize),
}

#[derive(Clone)]
pub struct Slot {
    item: GItem,
    parent: GraphSel,
    depth: usize,
    cx: usize,
}

struct GNode {
    id: GItem,
    parent: Option<usize>,
    children: Vec<usize>,
    depth: usize,
    body: Vec<Line<'static>>,
    edge: Option<String>,
    spawned: bool,
    loading: bool,
    sw: usize,
    cx: usize,
    y: usize,
}

impl GNode {
    fn height(&self) -> usize {
        self.body.len() + 2
    }
}

#[derive(Clone, Copy)]
struct Cell {
    ch: char,
    style: Style,
    skip: bool,
}

const BLANK: Cell = Cell { ch: ' ', style: Style::new(), skip: false };

struct Grid {
    w: usize,
    h: usize,
    ox: isize,
    oy: isize,
    cells: Vec<Cell>,
}

impl Grid {
    fn new(w: usize, h: usize, (ox, oy): (isize, isize)) -> Grid {
        Grid { w, h, ox, oy, cells: vec![BLANK; w * h] }
    }

    fn idx(&self, x: usize, y: usize) -> Option<usize> {
        let gx = x as isize - self.ox;
        let gy = y as isize - self.oy;
        (gx >= 0 && gy >= 0 && (gx as usize) < self.w && (gy as usize) < self.h)
            .then(|| gy as usize * self.w + gx as usize)
    }

    fn put(&mut self, x: usize, y: usize, ch: char, style: Style) {
        if let Some(i) = self.idx(x, y) {
            self.cells[i] = Cell { ch, style, skip: false };
        }
    }

    fn text(&mut self, x: usize, y: usize, spans: &[Span], max: usize, patch: Style) {
        let mut col = 0;
        for span in spans {
            for c in span.content.chars() {
                let cw = char_width(c);
                if cw == 0 {
                    continue;
                }
                if col + cw > max {
                    return;
                }
                self.put(x + col, y, c, span.style.patch(patch));
                if cw == 2
                    && let Some(i) = self.idx(x + col + 1, y)
                {
                    self.cells[i].skip = true;
                }
                col += cw;
            }
        }
    }

    fn lines(self) -> Vec<Line<'static>> {
        self.cells
            .chunks(self.w.max(1))
            .take(self.h)
            .map(|row| {
                let cells: Vec<(char, Style)> = row.iter().filter(|c| !c.skip).map(|c| (c.ch, c.style)).collect();
                group(&cells)
            })
            .collect()
    }
}

fn mark(glyph: char, color: Color) -> Span<'static> {
    Span::styled(format!("{glyph} "), fg(color))
}

fn tool_glyph(state: ToolState) -> (char, Color) {
    match state {
        ToolState::Ok => ('✓', SUCCESS),
        ToolState::Error => ('✗', ERROR),
        ToolState::Pending => ('●', WARNING),
    }
}

fn status_span(status: NodeStatus, stop: Option<StopReason>, kind: NodeKind) -> Span<'static> {
    match status {
        NodeStatus::Streaming | NodeStatus::RunningTools => mark('●', WARNING),
        NodeStatus::Error => mark('✗', ERROR),
        NodeStatus::Aborted => mark('◌', WARNING),
        NodeStatus::Complete if kind == NodeKind::User => mark('›', ACCENT),
        NodeStatus::Complete if stop == Some(StopReason::Length) => mark('…', WARNING),
        NodeStatus::Complete => mark('✓', SUCCESS),
    }
}

fn tool_state_span(state: ToolState) -> Span<'static> {
    let (g, c) = tool_glyph(state);
    mark(g, c)
}

fn tool_mark(state: ToolState) -> Span<'static> {
    let (g, c) = match state {
        ToolState::Pending => ('…', WARNING),
        s => tool_glyph(s),
    };
    Span::styled(format!(" {g}"), fg(c))
}

fn spawned(s: &NodeSummary) -> bool {
    s.parent_id.is_none() && s.spawned_by.is_some()
}

fn context_cleared() -> Line<'static> {
    Line::from(vec![
        Span::styled("⟲ ", fg(ACCENT)),
        Span::styled("subagent · context cleared", fg(MUTED)),
    ])
}

fn label_rows(mark: Span<'static>, label: &str, style: Style, rows: usize) -> Vec<Line<'static>> {
    let avail = INNER.saturating_sub(width(&mark.content));
    let first = label.lines().next().unwrap_or("").to_string();
    let wrapped: Vec<String> = wrap_styled(&[Span::raw(first)], avail).iter().map(Line::to_string).collect();
    let mut out = vec![];
    for (i, row) in wrapped.iter().take(rows).enumerate() {
        let last = i + 1 == rows && wrapped.len() > rows;
        let text = if last { truncate(&format!("{row} …"), avail) } else { row.clone() };
        let lead = if i == 0 {
            mark.clone()
        } else {
            Span::raw(" ".repeat(width(&mark.content)))
        };
        out.push(Line::from(vec![lead, Span::styled(text, style)]));
    }
    if out.is_empty() {
        out.push(Line::from(vec![mark, Span::styled("(no text)", fg(MUTED))]));
    }
    out
}

impl App {
    fn compact_body(&self, s: &NodeSummary, marker: bool) -> Vec<Line<'static>> {
        let exchange = self.cache.exchange(&s.id);
        let running = self.server.gens.values().any(|g| g.root_user_id == s.id);
        let last = exchange
            .as_ref()
            .and_then(|e| e.chain.last())
            .and_then(|id| self.cache.nodes.get(id))
            .cloned();
        let mark = match &last {
            _ if running => status_span(NodeStatus::Streaming, None, NodeKind::Turn),
            Some(l) if l.kind == NodeKind::Turn => status_span(l.status, l.stop_reason, l.kind),
            Some(l) if l.status != NodeStatus::Complete => {
                status_span(l.status, l.stop_reason, l.kind)
            }
            Some(l) if !l.tools.is_empty() => tool_state_span(l.tools[0].state),
            _ => mark('·', DIM),
        };
        let mut body = label_rows(mark, &s.label, fg(TEXT), 2);
        let mut info = vec![];
        if let Some(ex) = &exchange {
            let turns = ex.chain.len().saturating_sub(1);
            let tools: usize = ex
                .chain
                .iter()
                .filter_map(|id| self.cache.nodes.get(id))
                .map(|n| n.tools.len())
                .sum();
            if turns > 0 {
                info.push(plural(turns, "turn"));
            }
            if tools > 0 {
                info.push(plural(tools, "tool"));
            }
        }
        let mut spans = vec![Span::styled(info.join(" · "), fg(MUTED))];
        if marker {
            spans.push(Span::styled(" ◆", fg(WARNING)));
        }
        body.push(Line::from(spans));
        body
    }

    fn detailed_body(&self, s: &NodeSummary, marker: bool) -> Vec<Line<'static>> {
        let mark = status_span(s.status, s.stop_reason, s.kind);
        let mut body = label_rows(mark, &s.label, fg(TEXT), 2);
        for tool in s.tools.iter().take(MAX_TOOLS) {
            body.push(Line::from(vec![
                Span::styled(truncate(&tool.label, INNER - 2), fg(TOOL_OUTPUT)),
                tool_mark(tool.state),
            ]));
        }
        if s.tools.len() > MAX_TOOLS {
            body.push(Line::from(Span::styled(
                format!("+{} more", s.tools.len() - MAX_TOOLS),
                fg(MUTED),
            )));
        }
        if let Some(error) = &s.error {
            body.push(Line::from(Span::styled(truncate(error, INNER), fg(ERROR))));
        }
        if marker {
            body.push(Line::from(Span::styled("◆", fg(WARNING))));
        }
        body
    }

    fn edge_label(&self, s: &NodeSummary, parent: &NodeId) -> Option<String> {
        let spawn = s.spawned_by.as_ref().filter(|_| spawned(s));
        if self.graph.detailed || (spawn.is_none() && s.fork_kind != Some(ForkKind::Interior)) {
            return None;
        }
        let pex = self.cache.cached_exchange(parent)?;
        let fork_point = s.parent_id.as_ref().or(spawn.map(|sp| &sp.turn_id))?;
        let pos = pex.chain.iter().position(|id| id == fork_point)?;
        if spawn.is_some() {
            return Some(format!("from turn {pos}"));
        }
        if pos == 0 {
            return Some("after prompt".to_string());
        }
        let tool = self
            .cache
            .nodes
            .get(fork_point)
            .and_then(|n| n.tools.last())
            .map(|t| format!(" ({})", one_line(&t.label, 60)))
            .unwrap_or_default();
        Some(format!("after turn {pos}{tool}"))
    }

    fn root_body(&self, running: bool) -> Vec<Line<'static>> {
        let mark = if running { mark('●', WARNING) } else { mark('◇', ACCENT) };
        let name = if self.server.workspace.is_empty() { "workspace".to_string() } else { self.server.workspace.clone() };
        let info = match self.cache.children(None).map(<[_]>::len) {
            None => "loading…".to_string(),
            Some(n) => plural(n, "conversation"),
        };
        vec![
            Line::from(vec![mark, Span::styled(truncate(&name, INNER - 2), bold(TEXT))]),
            Line::from(Span::styled(info, fg(MUTED))),
        ]
    }

    fn group_body(&self, owner: &NodeId) -> Vec<Line<'static>> {
        let ids = self.graph_subagents(owner).unwrap_or_default();
        let (mut running, mut done, mut failed) = (0, 0, 0);
        for id in &ids {
            let last = self
                .cache
                .exchange(id)
                .and_then(|e| e.chain.last().cloned())
                .and_then(|l| self.cache.nodes.get(&l).cloned());
            match last {
                None => {}
                Some(l) if l.status.is_running() => running += 1,
                Some(l) if matches!(l.status, NodeStatus::Error | NodeStatus::Aborted) => failed += 1,
                Some(l) if l.kind == NodeKind::Turn => done += 1,
                Some(_) => running += 1,
            }
        }
        let n = ids.len();
        let mut counts = vec![];
        for (count, mark, color) in [(running, "●", WARNING), (done, "✓", SUCCESS), (failed, "✗", ERROR)] {
            if count > 0 {
                if !counts.is_empty() {
                    counts.push(Span::raw("  "));
                }
                counts.push(Span::styled(format!("{mark} {count}"), fg(color)));
            }
        }
        vec![
            Line::from(vec![
                mark('⟲', ACCENT),
                Span::styled(plural(n, "subagent"), fg(TEXT)),
            ]),
            Line::from(counts),
        ]
    }

    fn graph_path(&self, sel: &GraphSel) -> HashSet<GraphSel> {
        let mut set = HashSet::from([sel.clone()]);
        if let GraphSel::Node(id) | GraphSel::Subagents(id) = sel {
            set.extend(self.cache.ancestors(id).unwrap_or_default().iter().cloned().map(GraphSel::Node));
        }
        let mut cur = sel.clone();
        while let Some(parent) = self.tree_parent(&cur) {
            set.insert(parent.clone());
            cur = parent;
        }
        set
    }

    fn collapsed_body(&self, s: &NodeSummary, running: bool) -> Vec<Line<'static>> {
        let mark = if running {
            status_span(NodeStatus::Streaming, None, NodeKind::Turn)
        } else {
            mark('·', DIM)
        };
        label_rows(mark, &s.label, fg(TEXT), 2)
    }

    fn build(&self, focus: &HashSet<GraphSel>, markers: &HashSet<NodeId>) -> Vec<GNode> {
        let mut nodes: Vec<GNode> = vec![];
        let mut stack = vec![(GItem::Sel(GraphSel::Root), None::<usize>, 0usize)];
        while let Some((item, parent, depth)) = stack.pop() {
            if nodes.len() >= MAX_NODES {
                break;
            }
            let (body, edge, children, spawned) = match &item {
                GItem::Sel(GraphSel::Root) => {
                    let running = !self.server.gens.is_empty();
                    let children = self.tree_children(&GraphSel::Root).map(|c| window(c, focus, true));
                    (self.root_body(running), None, children, false)
                }
                GItem::Sel(sel @ GraphSel::Subagents(owner)) => {
                    let children = match focus.contains(sel) {
                        true => self.tree_children(sel).map(|c| window(c, focus, false)),
                        false => Some(vec![]),
                    };
                    (self.group_body(owner), None, children, true)
                }
                GItem::More(n, left) => {
                    let text = if *left { format!("‹ {n} more") } else { format!("{n} more ›") };
                    (vec![Line::from(Span::styled(text, fg(MUTED)))], None, Some(vec![]), false)
                }
                GItem::Sel(sel @ GraphSel::Node(id)) => {
                    let summary = self.cache.nodes.get(id).cloned();
                    let running = markers.contains(id);
                    let collapsed = depth == 1 && !focus.contains(sel);
                    let marker = running && !summary.as_ref().is_some_and(|s| s.status.is_running());
                    let mut body = match &summary {
                        None => vec![Line::from(Span::styled("…", fg(MUTED)))],
                        Some(s) if collapsed => self.collapsed_body(s, running),
                        Some(s) if self.graph.detailed => self.detailed_body(s, marker),
                        Some(s) => self.compact_body(s, marker),
                    };
                    let is_spawned = summary.as_ref().is_some_and(spawned);
                    if is_spawned {
                        body.insert(0, context_cleared());
                    }
                    let edge = match (&summary, parent.map(|p| nodes[p].id.clone())) {
                        (Some(s), Some(GItem::Sel(GraphSel::Node(pid) | GraphSel::Subagents(pid)))) => {
                            self.edge_label(s, &pid)
                        }
                        _ => None,
                    };
                    let children = if collapsed {
                        Some(vec![])
                    } else {
                        self.tree_children(sel).map(|c| window(c, focus, false))
                    };
                    (body, edge, children, is_spawned)
                }
            };
            let idx = nodes.len();
            nodes.push(GNode {
                id: item,
                parent,
                children: vec![],
                depth,
                body,
                edge,
                spawned,
                loading: children.is_none(),
                sw: 0,
                cx: 0,
                y: 0,
            });
            if let Some(p) = parent {
                nodes[p].children.push(idx);
            }
            for child in children.unwrap_or_default().into_iter().rev() {
                stack.push((child, Some(idx), depth + 1));
            }
        }
        nodes
    }

    pub fn graph_frame(&self, w: usize, h: usize) -> GraphFrame {
        // The legend gives way before the canvas does on short terminals.
        let max_rows = MAX_LEGEND_ROWS.min(h.saturating_sub(1 + MIN_CANVAS_ROWS));
        let legend = legend(self.key_hints(), w, max_rows);
        let canvas_h = h.saturating_sub(1 + legend.len());
        let (mut out, layout, off) = self.graph_canvas(&self.graph.sel, w, canvas_h);
        out.truncate(canvas_h);
        out.resize(canvas_h, Line::default());

        let mode = if self.graph.detailed { "detailed" } else { "compact" };
        let (bar, cursor) = if matches!(self.screen, Screen::Search) {
            let text = format!("/{}", self.graph.search);
            let col = width(&text).min(w.saturating_sub(1));
            (Line::from(Span::styled(text, fg(TEXT))), Some((canvas_h, col)))
        } else {
            let mut spans = vec![Span::styled(format!(" {mode} "), bold(ACCENT))];
            if let Some((msg, error)) = &self.graph.msg {
                spans.push(Span::styled(
                    msg.clone(),
                    fg(if *error { ERROR } else { MUTED }),
                ));
            }
            (Line::from(spans), None)
        };
        out.push(bar);
        out.extend(legend);
        GraphFrame {
            lines: out,
            cursor,
            layout,
            off,
        }
    }

    fn graph_canvas(
        &self,
        sel: &GraphSel,
        w: usize,
        h: usize,
    ) -> (Vec<Line<'static>>, Vec<Slot>, (isize, isize)) {
        let anchor = match sel {
            GraphSel::Root => self.cursor_tree_item().map(GraphSel::Node),
            sel => Some(sel.clone()),
        };
        let focus = anchor.map(|a| self.graph_path(&a)).unwrap_or_default();
        let sel = &GItem::Sel(sel.clone());

        let markers = self.active_markers();
        let path = match self.chat.cursor.clone() {
            Some(c) => self.graph_path(&GraphSel::Node(c)),
            None => HashSet::new(),
        };

        let mut nodes = self.build(&focus, &markers);
        if nodes.is_empty() {
            return (vec![], vec![], self.graph.off);
        }

        let level_y = layout(&mut nodes);
        let slots = nodes
            .iter()
            .filter(|n| n.id != GItem::Sel(GraphSel::Root))
            .map(|n| Slot {
                item: n.id.clone(),
                parent: n
                    .parent
                    .and_then(|p| match &nodes[p].id {
                        GItem::Sel(s) => Some(s.clone()),
                        GItem::More(..) => None,
                    })
                    .unwrap_or(GraphSel::Root),
                depth: n.depth,
                cx: n.cx,
            })
            .collect();

        let selected = nodes.iter().position(|n| &n.id == sel);
        let (ox, oy) = match selected {
            Some(s) => (
                nodes[s].cx as isize - (w / 2) as isize,
                (nodes[s].y + nodes[s].height() / 2) as isize - (h / 2) as isize,
            ),
            None => self.graph.off,
        };

        let mut grid = Grid::new(w, h, (ox, oy));
        draw_edges(&mut grid, &nodes, &level_y);
        for n in &nodes {
            let is_sel = &n.id == sel;
            let on_path = match &n.id {
                GItem::Sel(GraphSel::Root) => self.chat.cursor.is_some(),
                GItem::Sel(s) => path.contains(s),
                GItem::More(..) => false,
            };
            let style = if is_sel {
                bold(ACCENT)
            } else if on_path {
                fg(BORDER_ACCENT)
            } else {
                fg(BORDER)
            };
            draw_box(&mut grid, n, style, is_sel);
        }
        (grid.lines(), slots, (ox, oy))
    }

    pub fn graph_child(&mut self) {
        let sel = self.graph.sel.clone();
        let Some(children) = self.tree_children(&sel) else {
            return;
        };
        let path = match self.chat.cursor.clone() {
            Some(c) => self.graph_path(&GraphSel::Node(c)),
            None => HashSet::new(),
        };
        let remembered = self.graph.memory.get(&sel).filter(|m| children.contains(m)).cloned();
        let on_path = children.iter().find(|c| path.contains(*c)).cloned();
        let below = self.slot(&sel).and_then(|cur| {
            self.graph.layout
                .iter()
                .filter(|c| c.parent == sel)
                .filter_map(|c| match &c.item {
                    GItem::Sel(s) if children.contains(s) => Some((s, c.cx)),
                    _ => None,
                })
                .min_by_key(|(_, cx)| cx.abs_diff(cur.cx))
                .map(|(s, _)| s.clone())
        });
        let fallback = if sel == GraphSel::Root { children.last() } else { children.first() }.cloned();
        if let Some(next) = remembered.or(on_path).or(below).or(fallback) {
            self.graph.sel = next;
        }
    }

    pub fn graph_bottom(&mut self) {
        if let Some(c) = self.chat.cursor.clone()
            && self.cache.ancestors(&c).is_none()
        {
            return;
        }
        loop {
            let sel = self.graph.sel.clone();
            let Some(children) = self.tree_children(&sel) else {
                return;
            };
            self.graph_child();
            if children.is_empty() || self.graph.sel == sel {
                self.graph.descend = false;
                return;
            }
        }
    }

    fn slot(&self, sel: &GraphSel) -> Option<Slot> {
        self.graph.layout
            .iter()
            .find(|s| matches!(&s.item, GItem::Sel(x) if x == sel))
            .cloned()
    }

    pub fn move_spatial(&mut self, delta: isize) {
        let sel = self.graph.sel.clone();
        if sel == GraphSel::Root {
            return;
        }
        let Some(cur) = self.slot(&sel) else {
            self.move_sibling(delta);
            return;
        };
        let mut lineage = HashSet::new();
        let mut up = Some(cur.parent.clone());
        while let Some(p) = up {
            up = self.slot(&p).map(|s| s.parent);
            lineage.insert(p);
        }
        let target = (1..=cur.depth).rev().find_map(|d| {
            self.graph.layout
                .iter()
                .filter(|s| s.depth == d)
                .filter(|s| if delta > 0 { s.cx > cur.cx } else { s.cx < cur.cx })
                .filter(|s| !matches!(&s.item, GItem::Sel(x) if lineage.contains(x)))
                .min_by_key(|s| s.cx.abs_diff(cur.cx))
                .cloned()
        });
        let Some(target) = target else {
            return;
        };
        match &target.item {
            GItem::Sel(s) => self.graph.sel = s.clone(),
            GItem::More(_, left) => self.reveal(&target, *left),
        }
    }

    fn reveal(&mut self, more: &Slot, left: bool) {
        let mut visible: Vec<(GraphSel, usize)> = self
            .graph
            .layout
            .iter()
            .filter(|s| s.depth == more.depth && s.parent == more.parent)
            .filter_map(|s| match &s.item {
                GItem::Sel(x) => Some((x.clone(), s.cx)),
                GItem::More(..) => None,
            })
            .collect();
        visible.sort_by_key(|(_, cx)| *cx);
        let edge = if left { visible.first() } else { visible.last() };
        let Some((edge, _)) = edge.cloned() else {
            return;
        };
        let Some(children) = self.tree_children(&more.parent) else {
            return;
        };
        let Some(pos) = children.iter().position(|c| *c == edge) else {
            return;
        };
        let next = if left { pos.checked_sub(1) } else { Some(pos + 1) };
        if let Some(next) = next.and_then(|i| children.get(i)) {
            self.graph.sel = next.clone();
        }
    }
}

fn layout(nodes: &mut [GNode]) -> Vec<usize> {
    for i in (0..nodes.len()).rev() {
        let kids: usize = nodes[i].children.iter().map(|&c| nodes[c].sw).sum::<usize>()
            + GAP * nodes[i].children.len().saturating_sub(1);
        nodes[i].sw = kids.max(BOX_W);
    }

    let depth = nodes.iter().map(|n| n.depth).max().unwrap_or(0);
    let mut levels = vec![0usize; depth + 1];
    for n in nodes.iter() {
        levels[n.depth] = levels[n.depth].max(n.height());
    }
    let mut level_y = vec![0usize; levels.len()];
    for d in 1..levels.len() {
        level_y[d] = level_y[d - 1] + levels[d - 1] + EDGE_ROWS;
    }

    let mut stack = vec![(0usize, 0usize)];
    while let Some((i, left)) = stack.pop() {
        nodes[i].y = level_y[nodes[i].depth];
        let children = nodes[i].children.clone();
        if children.is_empty() {
            nodes[i].cx = left + nodes[i].sw / 2;
            continue;
        }
        let total: usize = children.iter().map(|&c| nodes[c].sw).sum::<usize>() + GAP * (children.len() - 1);
        let mut x = left + (nodes[i].sw - total) / 2;
        for &c in &children {
            stack.push((c, x));
            x += nodes[c].sw + GAP;
        }
    }
    for i in (0..nodes.len()).rev() {
        let children = &nodes[i].children;
        if let (Some(&first), Some(&last)) = (children.first(), children.last()) {
            nodes[i].cx = (nodes[first].cx + nodes[last].cx) / 2;
        }
    }
    level_y
}

fn junction(up: bool, down: bool, left: bool, right: bool) -> char {
    match (up, down, left, right) {
        (true, true, true, true) => '┼',
        (true, false, true, true) => '┴',
        (false, true, true, true) => '┬',
        (true, true, false, true) => '├',
        (true, true, true, false) => '┤',
        (false, true, false, true) => '┌',
        (false, true, true, false) => '┐',
        (true, false, false, true) => '└',
        (true, false, true, false) => '┘',
        (true, true, false, false) => '│',
        _ => '─',
    }
}

fn draw_edges(grid: &mut Grid, nodes: &[GNode], level_y: &[usize]) {
    let edge = fg(BORDER);
    for n in nodes {
        if n.children.is_empty() {
            if n.loading {
                grid.put(n.cx, n.y + n.height(), '┆', fg(DIM));
            }
            continue;
        }
        let bus = level_y[n.depth + 1] - 2;
        for y in n.y + n.height()..bus {
            grid.put(n.cx, y, '│', edge);
        }
        let xs: Vec<usize> = n.children.iter().map(|&c| nodes[c].cx).collect();
        let min = xs.iter().copied().min().unwrap_or(n.cx).min(n.cx);
        let max = xs.iter().copied().max().unwrap_or(n.cx).max(n.cx);
        for x in min..=max {
            grid.put(x, bus, junction(x == n.cx, xs.contains(&x), x > min, x < max), edge);
        }
        for &c in &n.children {
            let child = &nodes[c];
            grid.put(child.cx, bus + 1, if child.spawned { '┆' } else { '│' }, edge);
            if let Some(label) = &child.edge {
                let max = (child.sw / 2).saturating_sub(1);
                grid.text(child.cx + 2, bus + 1, &[Span::styled(truncate(label, max), fg(MUTED))], max, Style::new());
            }
        }
    }
}

fn draw_box(grid: &mut Grid, n: &GNode, style: Style, bold: bool) {
    let left = n.cx - BOX_W / 2;
    let right = left + BOX_W - 1;
    let bottom = n.y + n.height() - 1;
    grid.put(left, n.y, '┌', style);
    grid.put(right, n.y, '┐', style);
    grid.put(left, bottom, '└', style);
    grid.put(right, bottom, '┘', style);
    for x in left + 1..right {
        grid.put(x, n.y, '─', style);
        grid.put(x, bottom, '─', style);
    }
    let patch = if bold { Style::new().bold() } else { Style::new() };
    for (r, line) in n.body.iter().enumerate() {
        let y = n.y + 1 + r;
        grid.put(left, y, '│', style);
        grid.put(right, y, '│', style);
        for x in left + 1..right {
            grid.put(x, y, ' ', Style::default());
        }
        grid.text(left + 2, y, &line.spans, INNER, patch);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hint(keys: &str, label: &'static str) -> Hint {
        Hint { keys: keys.to_string(), label }
    }

    fn text(line: &Line) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn legend_wraps_between_hints() {
        let hints = [hint("↑", "parent"), hint("↓", "child"), hint("q/Esc", "close")];
        let rows = legend(&hints, 20, 4);
        let rows: Vec<_> = rows.iter().map(text).collect();
        assert_eq!(rows, [" ↑ parent · ↓ child", " q/Esc close"]);
    }

    #[test]
    fn legend_drops_hints_past_the_row_limit() {
        let hints = [hint("a", "one"), hint("b", "two"), hint("c", "three")];
        assert_eq!(legend(&hints, 8, 2).len(), 2);
        assert!(legend(&hints, 80, 0).is_empty());
    }
}
