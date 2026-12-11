use ratatui::{
    style::Style,
    text::{Line, Span},
};
use unicode_width::UnicodeWidthChar;

pub fn sanitize(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.peek() {
                Some('[') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {
                    chars.next();
                }
            },
            '\t' => out.push_str(TAB),
            '\n' => out.push('\n'),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

pub const TAB: &str = "    ";

pub fn char_width(c: char) -> usize {
    c.width().unwrap_or(0)
}

pub fn width(s: &str) -> usize {
    s.chars().map(char_width).sum()
}

pub fn spans_width(spans: &[Span]) -> usize {
    spans.iter().map(|s| width(&s.content)).sum()
}

pub fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

pub fn truncate(s: &str, max: usize) -> String {
    if width(s) <= max {
        return s.to_string();
    }
    let mut out = String::new();
    let mut w = 0;
    for c in s.chars() {
        let cw = char_width(c);
        if w + cw + 1 > max {
            break;
        }
        out.push(c);
        w += cw;
    }
    out.push('…');
    out
}

pub fn wrap_styled(spans: &[Span<'static>], width: usize) -> Vec<Line<'static>> {
    let width = width.max(1);
    let mut rows = vec![];
    let mut cur: Vec<(char, Style)> = vec![];
    for span in spans {
        for c in span.content.chars() {
            if c == '\n' {
                wrap_chars(&cur, width, &mut rows);
                cur.clear();
            } else {
                cur.push((c, span.style));
            }
        }
    }
    wrap_chars(&cur, width, &mut rows);
    rows
}

pub fn group(chars: &[(char, Style)]) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = vec![];
    let mut text = String::new();
    let mut style = None;
    for &(c, s) in chars {
        if style != Some(s) {
            if let Some(prev) = style {
                spans.push(Span::styled(std::mem::take(&mut text), prev));
            }
            style = Some(s);
        }
        text.push(c);
    }
    if let Some(prev) = style {
        spans.push(Span::styled(text, prev));
    }
    Line::from(spans)
}

fn wrap_chars(chars: &[(char, Style)], width: usize, rows: &mut Vec<Line<'static>>) {
    if chars.is_empty() {
        rows.push(Line::default());
        return;
    }
    let mut start = 0;
    while start < chars.len() {
        let mut w = 0;
        let mut end = start;
        let mut last_space = None;
        while end < chars.len() {
            let cw = char_width(chars[end].0);
            if w + cw > width {
                break;
            }
            if chars[end].0 == ' ' {
                last_space = Some(end);
            }
            w += cw;
            end += 1;
        }
        if end >= chars.len() {
            rows.push(group(&chars[start..]));
            return;
        }
        let split = match last_space {
            Some(s) if s > start => s + 1,
            _ if end == start => start + 1,
            _ => end,
        };
        let mut row_end = split;
        while row_end > start && chars[row_end - 1].0 == ' ' {
            row_end -= 1;
        }
        rows.push(group(&chars[start..row_end]));
        start = split;
        while start < chars.len() && chars[start].0 == ' ' && split != end {
            start += 1;
        }
    }
}
