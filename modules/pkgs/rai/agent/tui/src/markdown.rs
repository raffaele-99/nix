use std::{str::FromStr, sync::OnceLock};

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use syntect::{
    easy::HighlightLines,
    highlighting::{
        Color as SynColor, ScopeSelectors, StyleModifier, Theme, ThemeItem, ThemeSettings,
    },
    parsing::{SyntaxReference, SyntaxSet},
    util::LinesWithEndings,
};

use crate::{
    text::{sanitize, spans_width, width, wrap_styled},
    theme::*,
};

const CODE_INDENT: &str = "  ";
const MAX_HR: usize = 80;

// Syntect colours are RGBA with no notion of a terminal palette. Smuggle ANSI
// indexes through as alpha 1 and anything else as alpha 0, which maps back to
// the terminal's default foreground.
fn syn(c: Color) -> SynColor {
    match c {
        Color::Indexed(i) => SynColor { r: i, g: 0, b: 0, a: 1 },
        _ => SynColor { r: 0, g: 0, b: 0, a: 0 },
    }
}

fn unsyn(c: SynColor) -> Color {
    if c.a == 1 { Color::Indexed(c.r) } else { TEXT }
}

fn highlighter() -> &'static (SyntaxSet, Theme) {
    static CELL: OnceLock<(SyntaxSet, Theme)> = OnceLock::new();
    CELL.get_or_init(|| {
        let item = |scope: &str, color: Color| ThemeItem {
            scope: ScopeSelectors::from_str(scope).expect("valid scope selector"),
            style: StyleModifier {
                foreground: Some(syn(color)),
                background: None,
                font_style: None,
            },
        };
        let theme = Theme {
            name: Some("terminal".to_string()),
            author: None,
            settings: ThemeSettings {
                foreground: Some(syn(MD_CODE_BLOCK)),
                ..ThemeSettings::default()
            },
            scopes: vec![
                item("variable", SYNTAX_VARIABLE),
                item("punctuation", SYNTAX_PUNCTUATION),
                item("keyword.operator", SYNTAX_OPERATOR),
                item("keyword, storage", SYNTAX_KEYWORD),
                item("storage.type, entity.name.type, support.type, entity.name.class", SYNTAX_TYPE),
                item("entity.name.function, support.function, meta.function-call", SYNTAX_FUNCTION),
                item("string", SYNTAX_STRING),
                item("constant.numeric, constant.language", SYNTAX_NUMBER),
                item("comment", SYNTAX_COMMENT),
            ],
        };
        (SyntaxSet::load_defaults_newlines(), theme)
    })
}

fn highlight(code: &str, lang: &str) -> Vec<Vec<Span<'static>>> {
    let (set, _) = highlighter();
    highlight_with(code, (!lang.is_empty()).then(|| set.find_syntax_by_token(lang)).flatten())
}

pub(crate) fn highlight_file(code: &str, name: &str) -> Vec<Vec<Span<'static>>> {
    let (set, _) = highlighter();
    let ext = name.rsplit_once('.').map_or(name, |(_, ext)| ext);
    let syntax = set
        .find_syntax_by_extension(ext)
        .or_else(|| set.find_syntax_by_extension(name))
        .or_else(|| set.find_syntax_by_token(ext));
    highlight_with(code, syntax)
}

fn highlight_with(code: &str, syntax: Option<&SyntaxReference>) -> Vec<Vec<Span<'static>>> {
    let (set, theme) = highlighter();
    let plain = || {
        code.split('\n')
            .map(|l| vec![Span::styled(l.to_string(), fg(MD_CODE_BLOCK))])
            .collect()
    };
    let Some(syntax) = syntax else {
        return plain();
    };
    let mut h = HighlightLines::new(syntax, theme);
    let mut out = vec![];
    for line in LinesWithEndings::from(code) {
        let Ok(ranges) = h.highlight_line(line, set) else {
            return plain();
        };
        out.push(
            ranges
                .into_iter()
                .map(|(style, text)| {
                    Span::styled(text.trim_end_matches('\n').to_string(), fg(unsyn(style.foreground)))
                })
                .collect(),
        );
    }
    if code.ends_with('\n') || out.is_empty() {
        out.push(vec![]);
    }
    out
}

enum Frame {
    Quote,
    Item { marker: String, used: bool },
}

#[derive(PartialEq, Clone, Copy)]
enum Block {
    None,
    Paragraph,
    Other,
}

struct Renderer {
    width: usize,
    base: Style,
    out: Vec<Line<'static>>,
    inline: Vec<Span<'static>>,
    styles: Vec<Style>,
    frames: Vec<Frame>,
    lists: Vec<Option<u64>>,
    need_blank: bool,
    last: Block,
    code: Option<(String, String)>,
    link: Option<(String, usize)>,
    table: Option<Vec<Vec<Vec<Span<'static>>>>>,
    cell: Option<Vec<Span<'static>>>,
    hard_breaks: bool,
}

impl Renderer {
    fn style(&self) -> Style {
        let quote = self.frames.iter().any(|f| matches!(f, Frame::Quote));
        let mut s = self.base;
        if quote {
            s = s.fg(MD_QUOTE).add_modifier(Modifier::ITALIC);
        }
        for p in &self.styles {
            s = s.patch(*p);
        }
        s
    }

    fn prefix(&mut self, consume: bool) -> Vec<Span<'static>> {
        let mut spans = vec![];
        for frame in &mut self.frames {
            match frame {
                Frame::Quote => spans.push(Span::styled("│ ", fg(MD_QUOTE_BORDER))),
                Frame::Item { marker, used } => {
                    if consume && !*used {
                        *used = true;
                        spans.push(Span::styled(marker.clone(), fg(MD_LIST_BULLET)));
                    } else {
                        spans.push(Span::raw(" ".repeat(width(marker))));
                    }
                }
            }
        }
        spans
    }

    fn prefix_width(&self) -> usize {
        self.frames
            .iter()
            .map(|f| match f {
                Frame::Quote => 2,
                Frame::Item { marker, .. } => width(marker),
            })
            .sum()
    }

    fn avail(&self) -> usize {
        self.width.saturating_sub(self.prefix_width()).max(1)
    }

    fn emit(&mut self, content: Vec<Span<'static>>) {
        let mut spans = self.prefix(true);
        spans.extend(content);
        self.out.push(Line::from(spans));
    }

    fn blank(&mut self) {
        let spans = self.prefix(false);
        self.out.push(Line::from(spans));
    }

    fn start_block(&mut self) {
        self.flush();
        if self.need_blank {
            self.blank();
        }
        self.need_blank = false;
    }

    fn end_block(&mut self, kind: Block) {
        self.flush();
        self.need_blank = true;
        self.last = kind;
    }

    fn flush(&mut self) {
        if self.inline.is_empty() {
            return;
        }
        let spans = std::mem::take(&mut self.inline);
        for row in wrap_styled(&spans, self.avail()) {
            self.emit(row.spans);
        }
    }

    fn push_text(&mut self, text: &str, style: Style) {
        let span = Span::styled(sanitize(text), style);
        match &mut self.cell {
            Some(cell) => cell.push(span),
            None => self.inline.push(span),
        }
    }

    fn code_block(&mut self, lang: String, code: String) {
        let border = fg(MD_CODE_BLOCK_BORDER);
        self.emit(vec![Span::styled(format!("```{lang}"), border)]);
        let avail = self.avail().saturating_sub(CODE_INDENT.len()).max(1);
        let code = sanitize(code.strip_suffix('\n').unwrap_or(&code));
        for line in highlight(&code, &lang) {
            for row in wrap_styled(&line, avail) {
                let mut spans = vec![Span::raw(CODE_INDENT)];
                spans.extend(row.spans);
                self.emit(spans);
            }
        }
        self.emit(vec![Span::styled("```", border)]);
    }

    fn render_table(&mut self, rows: Vec<Vec<Vec<Span<'static>>>>) {
        let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
        if cols == 0 {
            return;
        }
        let mut widths: Vec<usize> = (0..cols)
            .map(|i| {
                rows.iter()
                    .filter_map(|r| r.get(i))
                    .map(|c| spans_width(c))
                    .max()
                    .unwrap_or(0)
                    .max(1)
            })
            .collect();
        let budget = self.avail().saturating_sub(3 * cols + 1).max(cols);
        while widths.iter().sum::<usize>() > budget {
            let (i, _) = widths.iter().enumerate().max_by_key(|(_, w)| **w).unwrap();
            if widths[i] <= 1 {
                break;
            }
            widths[i] -= 1;
        }
        let border = fg(BORDER);
        let rule = |l: &str, m: &str, r: &str| {
            let cells: Vec<String> = widths.iter().map(|w| "─".repeat(*w)).collect();
            vec![Span::styled(format!("{l}─{}─{r}", cells.join(&format!("─{m}─"))), border)]
        };
        self.emit(rule("┌", "┬", "┐"));
        for (ri, row) in rows.iter().enumerate() {
            let cells: Vec<Vec<Line<'static>>> = widths
                .iter()
                .enumerate()
                .map(|(ci, w)| {
                    let cell = row.get(ci).map(Vec::as_slice).unwrap_or(&[]);
                    let mut lines = wrap_styled(cell, *w);
                    if ri == 0 {
                        for span in lines.iter_mut().flat_map(|l| l.spans.iter_mut()) {
                            span.style = span.style.add_modifier(Modifier::BOLD);
                        }
                    }
                    lines
                })
                .collect();
            let height = cells.iter().map(Vec::len).max().unwrap_or(1);
            for li in 0..height {
                let mut spans = vec![Span::styled("│ ", border)];
                for (ci, w) in widths.iter().enumerate() {
                    let line = cells[ci].get(li);
                    let used = line.map_or(0, |l| spans_width(&l.spans));
                    if let Some(line) = line {
                        spans.extend(line.spans.iter().cloned());
                    }
                    spans.push(Span::raw(" ".repeat(w.saturating_sub(used))));
                    spans.push(Span::styled(if ci + 1 == cols { " │" } else { " │ " }, border));
                }
                self.emit(spans);
            }
            if ri + 1 < rows.len() {
                self.emit(rule("├", "┼", "┤"));
            }
        }
        self.emit(rule("└", "┴", "┘"));
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(t) => {
                if let Some((_, code)) = &mut self.code {
                    code.push_str(&t);
                } else {
                    let s = self.style();
                    self.push_text(&t, s);
                }
            }
            Event::Code(t) => {
                let s = self.style().fg(MD_CODE);
                self.push_text(&t, s);
            }
            Event::InlineMath(t) | Event::DisplayMath(t) => {
                let s = self.style();
                self.push_text(&t, s);
            }
            Event::Html(t) | Event::InlineHtml(t) => {
                if self.code.is_none() {
                    let s = self.style();
                    self.push_text(t.trim_end_matches('\n'), s);
                }
            }
            Event::SoftBreak => {
                let s = self.style();
                self.push_text(if self.hard_breaks { "\n" } else { " " }, s);
            }
            Event::HardBreak => {
                let s = self.style();
                self.push_text("\n", s);
            }
            Event::Rule => {
                self.start_block();
                let w = self.avail().min(MAX_HR);
                self.emit(vec![Span::styled("─".repeat(w), fg(MD_HR))]);
                self.end_block(Block::Other);
            }
            Event::TaskListMarker(done) => {
                let s = self.style();
                self.push_text(if done { "[x] " } else { "[ ] " }, s);
            }
            Event::FootnoteReference(t) => {
                let s = self.style();
                self.push_text(&format!("[^{t}]"), s);
            }
        }
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            Tag::Paragraph => {
                if self.table.is_none() {
                    self.start_block();
                }
            }
            Tag::Heading { level, .. } => {
                self.start_block();
                let mut s = fg(MD_HEADING).add_modifier(Modifier::BOLD);
                if level == HeadingLevel::H1 {
                    s = s.add_modifier(Modifier::UNDERLINED);
                }
                self.styles.push(s);
                let n = level as usize;
                if n >= 3 {
                    let st = self.style();
                    self.push_text(&format!("{} ", "#".repeat(n)), st);
                }
            }
            Tag::BlockQuote(_) => {
                self.start_block();
                self.frames.push(Frame::Quote);
            }
            Tag::CodeBlock(kind) => {
                self.start_block();
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => {
                        info.split_whitespace().next().unwrap_or("").to_string()
                    }
                    CodeBlockKind::Indented => String::new(),
                };
                self.code = Some((lang, String::new()));
            }
            Tag::List(start) => {
                if self.lists.is_empty() {
                    let paragraph = self.last == Block::Paragraph && self.need_blank;
                    self.flush();
                    if self.need_blank && !paragraph {
                        self.blank();
                    }
                    self.need_blank = false;
                } else {
                    self.flush();
                }
                self.lists.push(start);
            }
            Tag::Item => {
                self.flush();
                self.need_blank = false;
                let marker = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        let m = format!("{n}. ");
                        *n += 1;
                        m
                    }
                    _ => "- ".to_string(),
                };
                self.frames.push(Frame::Item {
                    marker,
                    used: false,
                });
            }
            Tag::Emphasis => self.styles.push(Style::default().add_modifier(Modifier::ITALIC)),
            Tag::Strong => self.styles.push(Style::default().add_modifier(Modifier::BOLD)),
            Tag::Strikethrough => self
                .styles
                .push(Style::default().add_modifier(Modifier::CROSSED_OUT)),
            Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                self.styles
                    .push(fg(MD_LINK).add_modifier(Modifier::UNDERLINED));
                let at = self.cell.as_ref().map_or(self.inline.len(), Vec::len);
                self.link = Some((dest_url.to_string(), at));
            }
            Tag::Table(_) => {
                self.start_block();
                self.table = Some(vec![]);
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(t) = &mut self.table {
                    t.push(vec![]);
                }
            }
            Tag::TableCell => self.cell = Some(vec![]),
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                if self.table.is_none() {
                    self.end_block(Block::Paragraph);
                }
            }
            TagEnd::Heading(_) => {
                self.styles.pop();
                self.end_block(Block::Other);
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.frames.pop();
                self.end_block(Block::Other);
            }
            TagEnd::CodeBlock => {
                if let Some((lang, code)) = self.code.take() {
                    self.code_block(lang, code);
                }
                self.end_block(Block::Other);
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
                if self.lists.is_empty() {
                    self.end_block(Block::Other);
                }
            }
            TagEnd::Item => {
                self.flush();
                self.frames.pop();
                self.need_blank = false;
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.styles.pop();
            }
            TagEnd::Link | TagEnd::Image => {
                self.styles.pop();
                if let Some((url, at)) = self.link.take() {
                    let spans = self.cell.as_ref().unwrap_or(&self.inline);
                    let text: String = spans[at.min(spans.len())..]
                        .iter()
                        .map(|s| s.content.as_ref())
                        .collect();
                    let bare = url.strip_prefix("mailto:").unwrap_or(&url);
                    if !url.is_empty() && text != url && text != bare {
                        let s = self.style().fg(MD_LINK_URL);
                        self.push_text(&format!(" ({url})"), s);
                    }
                }
            }
            TagEnd::TableCell => {
                if let (Some(cell), Some(t)) = (self.cell.take(), &mut self.table)
                    && let Some(row) = t.last_mut()
                {
                    row.push(cell);
                }
            }
            TagEnd::Table => {
                if let Some(rows) = self.table.take() {
                    self.render_table(rows);
                }
                self.end_block(Block::Other);
            }
            _ => {}
        }
    }
}

pub fn render(text: &str, width: usize, base: Style) -> Vec<Line<'static>> {
    render_with(text, width, base, false)
}

pub fn render_hard_breaks(text: &str, width: usize, base: Style) -> Vec<Line<'static>> {
    render_with(text, width, base, true)
}

fn render_with(text: &str, width: usize, base: Style, hard_breaks: bool) -> Vec<Line<'static>> {
    let mut r = Renderer {
        width: width.max(1),
        base,
        out: vec![],
        inline: vec![],
        styles: vec![],
        frames: vec![],
        lists: vec![],
        need_blank: false,
        last: Block::None,
        code: None,
        link: None,
        table: None,
        cell: None,
        hard_breaks,
    };
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    for event in Parser::new_ext(text, options) {
        r.event(event);
    }
    if let Some((lang, code)) = r.code.take() {
        r.code_block(lang, code);
    }
    r.flush();
    r.out
}
