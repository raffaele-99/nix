use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    style::Style,
    text::{Line, Span},
};
use unicode_width::UnicodeWidthChar;

use crate::vi::*;

const OPS: &[&str] = &["d", "c", "y", "g~", "gu", "gU"];
const MOTIONS: &[&str] = &[
    "h", "l", "j", "k", "w", "W", "b", "B", "e", "E", "0", "^", "$", "G", "gg", ";", ",", "%", " ", "_",
];
const SIMPLE: &str = "xXDCYsSpPuiaIAoOJ~.vV";
const CHANGES: &str = "xXDCsSpPiaIAoOJ~r";
const VISUAL_OPS: &[&str] = &[
    "d", "x", "X", "D", "c", "s", "C", "S", "R", "y", "Y", "~", "g~", "u", "gu", "U", "gU", "J", "p", "P", "r",
    ">", "<",
];
const VISUAL_ARG: &str = "fFtTiar";
const INDENT: &str = "  ";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ViMode {
    #[default]
    Insert,
    Normal,
    Visual,
    VLine,
}

#[derive(Clone)]
enum Rec {
    Key(KeyEvent),
    Text(String),
}

#[derive(Clone, Default)]
struct Register {
    text: Vec<char>,
    linewise: bool,
}

struct Target {
    off: usize,
    inclusive: bool,
    linewise: bool,
}

enum Kind {
    Motion { op: Option<String>, m: String, arg: Option<char> },
    Line { op: String },
    Obj { op: String, obj: (char, char) },
    Simple { c: char, arg: Option<char> },
}

struct Parsed {
    count: usize,
    has_count: bool,
    kind: Kind,
}

enum Parse {
    Pending,
    Invalid,
    Done(Parsed),
}

#[derive(Default)]
pub struct Editor {
    text: Vec<char>,
    cursor: usize,
    mode: ViMode,
    keys: Vec<char>,
    reg: Register,
    last_find: Option<(char, char)>,
    want_col: Option<usize>,
    undo: Vec<(Vec<char>, usize)>,
    redo: Vec<(Vec<char>, usize)>,
    changing: bool,
    change_text: Vec<char>,
    last_change: Option<(Vec<char>, Vec<Rec>)>,
    recording: Option<Vec<Rec>>,
    replaying: bool,
    anchor: usize,
}

const TAB_WIDTH: usize = 4;

fn cat(parts: &[&[char]]) -> Vec<char> {
    parts.concat()
}

fn chars(s: &str) -> Vec<char> {
    s.chars().collect()
}

fn printable(ev: &KeyEvent) -> Option<char> {
    match ev.code {
        KeyCode::Char(c) if !ev.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => Some(c),
        _ => None,
    }
}

fn num(s: &[char], i: &mut usize) -> Option<usize> {
    let mut d = String::new();
    while *i < s.len() && s[*i].is_ascii_digit() && !(d.is_empty() && s[*i] == '0') {
        d.push(s[*i]);
        *i += 1;
    }
    if d.is_empty() { None } else { Some(d.parse().unwrap_or(1)) }
}

fn word(s: &[char], i: &mut usize) -> Option<String> {
    let mut w = s.get(*i)?.to_string();
    *i += 1;
    if w == "g" {
        w.push(*s.get(*i)?);
        *i += 1;
    }
    Some(w)
}

fn parse(s: &[char]) -> Parse {
    let mut i = 0;
    let motion = |m: String, op: Option<String>, count: usize, has_count: bool, i: usize| {
        let arg = if matches!(m.as_str(), "f" | "F" | "t" | "T") {
            match s.get(i) {
                Some(&c) => Some(c),
                None => return Parse::Pending,
            }
        } else if MOTIONS.contains(&m.as_str()) {
            None
        } else {
            return Parse::Invalid;
        };
        Parse::Done(Parsed { count, has_count, kind: Kind::Motion { op, m, arg } })
    };

    let c1 = num(s, &mut i);
    let Some(w) = word(s, &mut i) else {
        return Parse::Pending;
    };
    if OPS.contains(&w.as_str()) {
        let c2 = num(s, &mut i);
        let Some(m) = word(s, &mut i) else {
            return Parse::Pending;
        };
        let count = c1.unwrap_or(1) * c2.unwrap_or(1);
        let has_count = c1.is_some() || c2.is_some();
        if m == w || (w.len() == 2 && m == w[1..]) {
            return Parse::Done(Parsed { count, has_count, kind: Kind::Line { op: w } });
        }
        if m == "i" || m == "a" {
            let Some(&k) = s.get(i) else {
                return Parse::Pending;
            };
            let obj = (m.chars().next().unwrap(), k);
            return Parse::Done(Parsed { count, has_count, kind: Kind::Obj { op: w, obj } });
        }
        return motion(m, Some(w), count, has_count, i);
    }
    let count = c1.unwrap_or(1);
    let has_count = c1.is_some();
    let mut it = w.chars();
    if let (Some(c), None) = (it.next(), it.next()) {
        if c == 'r' {
            let Some(&a) = s.get(i) else {
                return Parse::Pending;
            };
            return Parse::Done(Parsed { count, has_count, kind: Kind::Simple { c, arg: Some(a) } });
        }
        if SIMPLE.contains(c) {
            return Parse::Done(Parsed { count, has_count, kind: Kind::Simple { c, arg: None } });
        }
    }
    motion(w, None, count, has_count, i)
}

impl Editor {
    pub fn text(&self) -> String {
        self.text.iter().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn mode(&self) -> ViMode {
        self.mode
    }

    pub fn pending(&self) -> String {
        self.keys.iter().collect()
    }

    pub fn has_pending(&self) -> bool {
        !self.keys.is_empty()
    }

    fn reset_history(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.changing = false;
        self.want_col = None;
    }

    pub fn set(&mut self, text: &str) {
        self.text = chars(text);
        self.cursor = self.text.len();
        self.reset_history();
        self.clamp_normal();
    }

    pub fn take(&mut self) -> String {
        self.cursor = 0;
        self.reset_history();
        std::mem::take(&mut self.text).into_iter().collect()
    }

    pub fn clear(&mut self) {
        self.begin_change();
        self.text.clear();
        self.cursor = 0;
        self.finish_change();
    }

    pub fn insert(&mut self, s: &str) {
        if !self.changing {
            self.begin_change();
        }
        if let Some(r) = &mut self.recording {
            r.push(Rec::Text(s.to_string()));
        }
        self.insert_raw(s);
    }

    fn insert_raw(&mut self, s: &str) {
        let s = chars(s);
        let n = s.len();
        self.text.splice(self.cursor..self.cursor, s);
        self.cursor += n;
    }

    pub fn before_cursor(&self) -> String {
        self.text[..self.cursor].iter().collect()
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn replace_from(&mut self, start: usize, s: &str) {
        if !self.changing {
            self.begin_change();
        }
        self.recording = None;
        self.want_col = None;
        let s = chars(s);
        let n = s.len();
        self.text.splice(start..self.cursor, s);
        self.cursor = start + n;
    }

    pub fn replace_before_cursor(&mut self, s: &str) {
        if !self.changing {
            self.begin_change();
        }
        self.recording = None;
        self.want_col = None;
        let s = chars(s);
        let n = s.len();
        self.text.splice(..self.cursor, s);
        self.cursor = n;
    }

    pub fn enter_insert(&mut self) {
        self.keys.clear();
        self.mode = ViMode::Insert;
        self.recording = None;
    }

    pub fn escape(&mut self) {
        self.keys.clear();
        match self.mode {
            ViMode::Insert => self.to_normal(),
            ViMode::Visual | ViMode::VLine => {
                self.mode = ViMode::Normal;
                self.clamp_normal();
            }
            ViMode::Normal => {}
        }
    }

    pub fn insert_key(&mut self, ev: KeyEvent) -> bool {
        if !self.changing {
            self.begin_change();
        }
        self.want_col = None;
        let handled = self.edit(ev);
        if handled && let Some(r) = &mut self.recording {
            r.push(Rec::Key(ev));
        }
        handled
    }

    pub fn normal_key(&mut self, ev: KeyEvent) {
        let mut ch = printable(&ev);
        if ch.is_none() && self.keys.is_empty() && ev.code == KeyCode::Backspace {
            ch = Some('h');
        }
        match self.mode {
            ViMode::Visual | ViMode::VLine => self.visual_input(ev, ch),
            _ => self.normal_input(ev, ch),
        }
    }

    fn normal_input(&mut self, ev: KeyEvent, ch: Option<char>) {
        let Some(c) = ch else {
            if !self.keys.is_empty() {
                self.keys.clear();
                return;
            }
            if ev.code == KeyCode::Char('r') && ev.modifiers.contains(KeyModifiers::CONTROL) {
                self.vi_redo();
                self.clamp_normal();
                return;
            }
            self.want_col = None;
            self.begin_change();
            self.edit(ev);
            self.finish_change();
            self.clamp_normal();
            return;
        };
        self.keys.push(c);
        let cmd = self.keys.clone();
        if !self.exec(&cmd) {
            self.keys.clear();
        }
    }

    fn visual_input(&mut self, ev: KeyEvent, ch: Option<char>) {
        let Some(c) = ch else {
            if self.keys.is_empty() && ev.code == KeyCode::Esc {
                self.mode = ViMode::Normal;
                self.clamp_normal();
            }
            self.keys.clear();
            return;
        };
        self.keys.push(c);
        let cmd = self.keys.clone();
        if !self.exec_visual(&cmd) {
            self.keys.clear();
        }
    }

    fn to_insert(&mut self) {
        self.mode = ViMode::Insert;
        self.recording = if self.replaying { None } else { Some(vec![]) };
    }

    fn to_normal(&mut self) {
        self.mode = ViMode::Normal;
        self.finish_change();
        if let Some(rec) = self.recording.take()
            && let Some(lc) = &mut self.last_change
        {
            lc.1 = rec;
        }
        if self.cursor > line_start(&self.text, self.cursor) {
            self.cursor -= 1;
        }
        self.clamp_normal();
    }

    fn set_off(&mut self, off: usize) {
        self.cursor = off.min(self.text.len());
    }

    fn apply(&mut self, text: Vec<char>, off: usize) {
        self.text = text;
        self.set_off(off);
    }

    fn clamp_normal(&mut self) {
        if self.mode == ViMode::Insert {
            return;
        }
        let ls = line_start(&self.text, self.cursor);
        let le = line_end(&self.text, self.cursor);
        if self.cursor > ls && self.cursor >= le {
            self.cursor = le - 1;
        }
    }

    fn begin_change(&mut self) {
        if self.changing {
            return;
        }
        self.redo.clear();
        self.undo.push((self.text.clone(), self.cursor));
        self.changing = true;
        self.change_text = self.text.clone();
    }

    fn finish_change(&mut self) {
        if !self.changing {
            return;
        }
        if self.text == self.change_text {
            self.undo.pop();
        }
        self.changing = false;
    }

    fn vi_undo(&mut self) {
        if let Some((text, cursor)) = self.undo.pop() {
            self.redo.push((std::mem::replace(&mut self.text, text), self.cursor));
            self.set_off(cursor);
        }
    }

    fn vi_redo(&mut self) {
        if let Some((text, cursor)) = self.redo.pop() {
            self.undo.push((std::mem::replace(&mut self.text, text), self.cursor));
            self.set_off(cursor);
        }
    }

    fn vertical(&mut self, d: isize) {
        let t = &self.text;
        let ls = line_start(t, self.cursor);
        let col = self.cursor - ls;
        let want = *self.want_col.get_or_insert(col);
        let start = if d < 0 {
            line_start(t, ls - 1)
        } else {
            line_end(t, self.cursor) + 1
        };
        let len = line_end(t, start) - start;
        self.cursor = start + want.min(len);
    }

    fn vertical_n(&mut self, up: bool, count: usize) {
        for _ in 0..count {
            let cur = line_index(&self.text, self.cursor);
            let last = line_index(&self.text, self.text.len());
            if up && cur > 0 {
                self.vertical(-1);
            } else if !up && cur < last {
                self.vertical(1);
            }
        }
    }

    fn exec(&mut self, cmd: &[char]) -> bool {
        let p = match parse(cmd) {
            Parse::Pending => return true,
            Parse::Invalid => return false,
            Parse::Done(p) => p,
        };
        let t = self.text.clone();
        let off = self.cursor;
        if !matches!(&p.kind, Kind::Motion { op: None, m, .. } if m == "j" || m == "k") {
            self.want_col = None;
        }
        let change = match &p.kind {
            Kind::Simple { c, .. } => CHANGES.contains(*c),
            Kind::Motion { op, .. } => op.as_deref().is_some_and(|o| o != "y"),
            Kind::Line { op } | Kind::Obj { op, .. } => op != "y",
        };
        if change && !self.replaying {
            self.last_change = Some((cmd.to_vec(), vec![]));
        }
        match &p.kind {
            Kind::Motion { op, m, arg } => self.motion(op.as_deref(), m, *arg, p.count, p.has_count, &t, off),
            Kind::Line { op } => {
                let last = line_index(&t, t.len());
                let end = line_end(&t, line_offset(&t, (line_index(&t, off) + p.count - 1).min(last)));
                self.operate(op, Range { start: line_start(&t, off), end, linewise: true });
            }
            Kind::Obj { op, obj } => {
                if let Some(r) = self.text_object(&t, off, *obj, op) {
                    self.operate(op, r);
                }
            }
            Kind::Simple { c, arg } => self.simple(*c, *arg, p.count, p.has_count, &t, off),
        }
        if self.mode == ViMode::Normal {
            self.finish_change();
            self.clamp_normal();
        }
        false
    }

    #[allow(clippy::too_many_arguments)]
    fn motion(&mut self, op: Option<&str>, m: &str, arg: Option<char>, n: usize, has_count: bool, t: &[char], off: usize) {
        if op.is_none() && (m == "j" || m == "k") {
            self.vertical_n(m == "k", n);
            return;
        }
        let Some(tg) = self.target(t, off, m, arg, n, has_count, op) else {
            return;
        };
        let Some(op) = op else {
            self.set_off(tg.off);
            if m == "$" {
                self.want_col = Some(usize::MAX);
            }
            return;
        };
        let (a, b) = if tg.off < off { (tg.off, off) } else { (off, tg.off) };
        let r = if tg.linewise {
            Range { start: line_start(t, a), end: line_end(t, b), linewise: true }
        } else {
            Range { start: a, end: if tg.inclusive { (b + 1).min(t.len()) } else { b }, linewise: false }
        };
        self.operate(op, r);
    }

    #[allow(clippy::too_many_arguments)]
    fn target(
        &mut self,
        t: &[char],
        off: usize,
        m: &str,
        arg: Option<char>,
        n: usize,
        has_count: bool,
        op: Option<&str>,
    ) -> Option<Target> {
        let ls = line_start(t, off);
        let le = line_end(t, off);
        let big = matches!(m, "W" | "B" | "E");
        let cur = line_index(t, off);
        let last = line_index(t, t.len());
        let mk = |off: usize, inclusive: bool, linewise: bool| Some(Target { off, inclusive, linewise });
        match m {
            "h" => mk(off.saturating_sub(n).max(ls), false, false),
            "l" | " " => mk((if op.is_some() { le } else { ls.max(le.saturating_sub(1)) }).min(off + n), false, false),
            "0" => mk(ls, false, false),
            "^" => mk(first_non_blank(t, ls), false, false),
            "$" => {
                let e = line_end(t, line_offset(t, (cur + n - 1).min(last)));
                mk(if op.is_some() { e } else { line_start(t, e).max(e.saturating_sub(1)) }, false, false)
            }
            "w" | "W" => {
                if op == Some("c") && cls(t.get(off).copied(), big) > 0 {
                    let c = cls(Some(t[off]), big);
                    let mut p = off;
                    while p + 1 < t.len() && cls(Some(t[p + 1]), big) == c {
                        p += 1;
                    }
                    for _ in 1..n {
                        p = word_end(t, p, big);
                    }
                    return mk(p, true, false);
                }
                let mut p = off;
                for _ in 0..n {
                    p = word_forward(t, p, big);
                }
                if op.is_some()
                    && p > off
                    && let Some(nl) = (off..p).rev().find(|&i| t[i] == '\n')
                {
                    p = nl;
                }
                mk(p, false, false)
            }
            "b" | "B" => {
                let mut p = off;
                for _ in 0..n {
                    p = word_back(t, p, big);
                }
                mk(p, false, false)
            }
            "e" | "E" => {
                let mut p = off;
                for _ in 0..n {
                    p = word_end(t, p, big);
                }
                mk(p, true, false)
            }
            "f" | "F" | "t" | "T" => {
                let m = m.chars().next().unwrap();
                let ch = arg?;
                self.last_find = Some((m, ch));
                let p = find_char(t, off, m, ch, n, false)?;
                mk(p, m == 'f' || m == 't', false)
            }
            ";" | "," => {
                let (lm, ch) = self.last_find?;
                let lm = if m == ";" {
                    lm
                } else {
                    match lm {
                        'f' => 'F',
                        'F' => 'f',
                        't' => 'T',
                        _ => 't',
                    }
                };
                let p = find_char(t, off, lm, ch, n, true)?;
                mk(p, lm == 'f' || lm == 't', false)
            }
            "%" => mk(match_pair(t, off)?, true, false),
            "j" | "k" => {
                let l = if m == "j" { cur + n } else { cur.checked_sub(n)? };
                if l > last {
                    return None;
                }
                mk(line_offset(t, l), false, true)
            }
            "G" | "gg" => {
                let l = if has_count {
                    (n - 1).min(last)
                } else if m == "G" {
                    last
                } else {
                    0
                };
                mk(first_non_blank(t, line_offset(t, l)), false, true)
            }
            "_" => mk(first_non_blank(t, line_offset(t, (cur + n - 1).min(last))), false, true),
            _ => None,
        }
    }

    fn text_object(&self, t: &[char], off: usize, (kind, k): (char, char), op: &str) -> Option<Range> {
        let inner = kind == 'i';
        match k {
            'w' | 'W' => word_object(t, off, inner, k == 'W'),
            '"' | '\'' | '`' => quote_object(t, off, inner, k),
            _ => bracket_object(t, off, inner, brackets(k)?, op),
        }
    }

    fn operate(&mut self, op: &str, r: Range) {
        let t = self.text.clone();
        let off = self.cursor;
        let len = t.len();
        let mut s = r.start.min(len);
        let mut e = r.end.min(len).max(s);
        let lw = r.linewise;
        let sel = t[s..e].to_vec();
        if op == "y" {
            self.reg = Register { text: sel, linewise: lw };
            let ls = line_start(&t, off);
            if !lw {
                self.set_off(s);
            } else if s < ls {
                self.set_off(s + (off - ls).min(line_end(&t, s) - s));
            }
            return;
        }
        self.begin_change();
        if op == "d" || op == "c" {
            self.reg = Register { text: sel.clone(), linewise: lw };
        }
        if op == "c" {
            self.apply(cat(&[&t[..s], &t[e..]]), s);
            self.to_insert();
            return;
        }
        if op == "d" {
            if !lw {
                self.apply(cat(&[&t[..s], &t[e..]]), s);
                return;
            }
            let mut above = false;
            if e < len {
                e += 1;
            } else if s > 0 {
                s -= 1;
                above = true;
            }
            let nt = cat(&[&t[..s], &t[e..]]);
            let p = first_non_blank(&nt, if above { line_start(&nt, s) } else { s });
            self.apply(nt, p);
            return;
        }
        let f = match op {
            "gu" => lower(&sel),
            "gU" => upper(&sel),
            _ => swap_case(&sel),
        };
        self.apply(cat(&[&t[..s], &f[..], &t[e..]]), s);
    }

    fn simple(&mut self, c: char, arg: Option<char>, n: usize, has_count: bool, t: &[char], off: usize) {
        let ls = line_start(t, off);
        let le = line_end(t, off);
        let to_eol = || line_end(t, line_offset(t, (line_index(t, off) + n - 1).min(line_index(t, t.len()))));
        let range = |start, end, linewise| Range { start, end, linewise };
        match c {
            'x' => {
                if le > off {
                    self.operate("d", range(off, (off + n).min(le), false));
                }
            }
            'X' => {
                if off > ls {
                    self.operate("d", range(off.saturating_sub(n).max(ls), off, false));
                }
            }
            'D' => self.operate("d", range(off, to_eol(), false)),
            'C' => self.operate("c", range(off, to_eol(), false)),
            's' => self.operate("c", range(off, (off + n).min(le), false)),
            'S' => self.operate("c", range(ls, to_eol(), true)),
            'Y' => self.operate("y", range(ls, to_eol(), true)),
            'p' | 'P' => self.paste(c == 'P', n),
            'u' => {
                for _ in 0..n {
                    self.vi_undo();
                }
            }
            'i' | 'a' | 'I' | 'A' => {
                self.begin_change();
                match c {
                    'a' => self.set_off((off + 1).min(le)),
                    'I' => self.set_off(first_non_blank(t, ls)),
                    'A' => self.set_off(le),
                    _ => {}
                }
                self.to_insert();
            }
            'o' => {
                self.begin_change();
                self.apply(cat(&[&t[..le], &['\n'][..], &t[le..]]), le + 1);
                self.to_insert();
            }
            'O' => {
                self.begin_change();
                self.apply(cat(&[&t[..ls], &['\n'][..], &t[ls..]]), ls);
                self.to_insert();
            }
            'J' => self.join(t, off, n),
            '~' => {
                let end = (off + n).min(le);
                if end > off {
                    self.begin_change();
                    self.apply(cat(&[&t[..off], &swap_case(&t[off..end])[..], &t[end..]]), end);
                }
            }
            'r' => {
                if off + n <= le
                    && let Some(a) = arg
                {
                    self.begin_change();
                    self.apply(cat(&[&t[..off], &vec![a; n][..], &t[off + n..]]), off + n - 1);
                }
            }
            '.' => self.repeat(n, has_count),
            'v' | 'V' => {
                self.anchor = off;
                self.mode = if c == 'v' { ViMode::Visual } else { ViMode::VLine };
            }
            _ => {}
        }
    }

    fn exec_visual(&mut self, k: &[char]) -> bool {
        let mut i = 0;
        while i < k.len() && k[i].is_ascii_digit() && !(i == 0 && k[i] == '0') {
            i += 1;
        }
        let has_count = i > 0;
        let count = if has_count {
            k[..i].iter().collect::<String>().parse().unwrap_or(1)
        } else {
            1
        };
        let Some(w) = word(k, &mut i) else {
            return true;
        };
        let mut arg = None;
        if w.len() == 1 && VISUAL_ARG.contains(w.as_str()) {
            let Some(&a) = k.get(i) else {
                return true;
            };
            arg = Some(a);
        }
        let t = self.text.clone();
        let off = self.cursor;
        if w != "j" && w != "k" {
            self.want_col = None;
        }
        if w == "i" || w == "a" {
            let kind = w.chars().next().unwrap();
            let Some(r) = self.text_object(&t, off, (kind, arg.unwrap()), "") else {
                return false;
            };
            if r.end <= r.start {
                return false;
            }
            self.mode = ViMode::Visual;
            self.anchor = self.anchor.min(off).min(r.start);
            self.set_off(self.anchor.max(off).max(r.end - 1));
            self.clamp_normal();
            return false;
        }
        if w == "j" || w == "k" {
            self.vertical_n(w == "k", count);
            self.clamp_normal();
            return false;
        }
        if MOTIONS.contains(&w.as_str()) || matches!(w.as_str(), "f" | "F" | "t" | "T") {
            if let Some(tg) = self.target(&t, off, &w, arg, count, has_count, None) {
                self.set_off(tg.off);
                if w == "$" {
                    self.want_col = Some(usize::MAX);
                }
            }
            self.clamp_normal();
            return false;
        }
        if w == "o" || w == "O" {
            let a = self.anchor;
            self.anchor = off;
            self.set_off(a);
            self.clamp_normal();
            return false;
        }
        if w == "v" || w == "V" {
            let m = if w == "v" { ViMode::Visual } else { ViMode::VLine };
            self.mode = if self.mode == m { ViMode::Normal } else { m };
            self.clamp_normal();
            return false;
        }
        if !VISUAL_OPS.contains(&w.as_str()) {
            return false;
        }
        let sel = self.selection(&t, off, self.mode == ViMode::VLine);
        let lines = self.selection(&t, off, true);
        self.mode = ViMode::Normal;
        if w != "y" && w != "Y" {
            self.last_change = None;
        }
        match w.as_str() {
            "d" | "x" => self.operate("d", sel),
            "X" | "D" => self.operate("d", lines),
            "c" | "s" => self.operate("c", sel),
            "C" | "S" | "R" => self.operate("c", lines),
            "y" => self.operate("y", sel),
            "Y" => self.operate("y", lines),
            "~" | "g~" => self.operate("g~", sel),
            "u" | "gu" => self.operate("gu", sel),
            "U" | "gU" => self.operate("gU", sel),
            "J" => {
                let n = line_index(&t, lines.end) - line_index(&t, lines.start) + 1;
                self.join(&t, lines.start, n);
            }
            "p" | "P" => self.replace_selection(&t, sel, count, w == "p"),
            "r" => {
                let e = sel.end.min(t.len());
                let a = arg.unwrap();
                let mid: Vec<char> = t[sel.start..e].iter().map(|&c| if c == '\n' { c } else { a }).collect();
                self.begin_change();
                self.apply(cat(&[&t[..sel.start], &mid[..], &t[e..]]), sel.start);
            }
            ">" => self.shift(&t, lines, count as isize),
            "<" => self.shift(&t, lines, -(count as isize)),
            _ => {}
        }
        if self.mode == ViMode::Normal {
            self.finish_change();
            self.clamp_normal();
        }
        false
    }

    fn selection(&self, t: &[char], off: usize, linewise: bool) -> Range {
        let a = self.anchor.min(off);
        let b = self.anchor.max(off);
        if linewise {
            Range { start: line_start(t, a), end: line_end(t, b), linewise: true }
        } else {
            Range { start: a, end: b + 1, linewise: false }
        }
    }

    fn replace_selection(&mut self, t: &[char], sel: Range, n: usize, swap: bool) {
        let r = self.reg.clone();
        if r.text.is_empty() && !r.linewise {
            return;
        }
        self.begin_change();
        let e = sel.end.min(t.len());
        let wrap = r.linewise && !sel.linewise;
        let mut block = if r.linewise {
            vec![r.text.clone(); n].join(&'\n')
        } else {
            r.text.repeat(n)
        };
        if wrap {
            block = cat(&[&['\n'][..], &block[..], &['\n'][..]]);
        }
        let nt = cat(&[&t[..sel.start], &block[..], &t[e..]]);
        if swap {
            self.reg = Register { text: t[sel.start..e].to_vec(), linewise: sel.linewise };
        }
        let p = if r.linewise {
            first_non_blank(&nt, sel.start + wrap as usize)
        } else {
            sel.start + block.len().saturating_sub(1)
        };
        self.apply(nt, p);
    }

    fn shift(&mut self, t: &[char], r: Range, n: isize) {
        let body: String = t[r.start..r.end].iter().collect();
        let out = body
            .split('\n')
            .map(|l| {
                if n > 0 {
                    return if l.is_empty() { l.to_string() } else { INDENT.repeat(n as usize) + l };
                }
                let mut s = l;
                for _ in 0..-n {
                    s = match s.strip_prefix('\t') {
                        Some(rest) => rest,
                        None => s.strip_prefix("  ").or_else(|| s.strip_prefix(' ')).unwrap_or(s),
                    };
                }
                s.to_string()
            })
            .collect::<Vec<_>>()
            .join("\n");
        self.begin_change();
        let nt = cat(&[&t[..r.start], &chars(&out)[..], &t[r.end..]]);
        let p = first_non_blank(&nt, r.start);
        self.apply(nt, p);
    }

    fn paste(&mut self, before: bool, n: usize) {
        let r = self.reg.clone();
        if r.text.is_empty() && !r.linewise {
            return;
        }
        self.begin_change();
        let t = self.text.clone();
        let off = self.cursor;
        let ls = line_start(&t, off);
        let le = line_end(&t, off);
        if r.linewise {
            let block = vec![r.text.clone(); n].join(&'\n');
            let nt = if before {
                cat(&[&t[..ls], &block[..], &['\n'][..], &t[ls..]])
            } else {
                cat(&[&t[..le], &['\n'][..], &block[..], &t[le..]])
            };
            let p = first_non_blank(&nt, if before { ls } else { le + 1 });
            self.apply(nt, p);
            return;
        }
        let block = r.text.repeat(n);
        let at = if before || le == ls { off } else { (off + 1).min(le) };
        self.apply(cat(&[&t[..at], &block[..], &t[at..]]), at + block.len() - 1);
    }

    fn join(&mut self, t: &[char], off: usize, count: usize) {
        let mut text = t.to_vec();
        let mut pos = off;
        let mut changed = false;
        for _ in 0..count.max(2) - 1 {
            let le = line_end(&text, pos);
            if le >= text.len() {
                break;
            }
            let mut q = le + 1;
            while q < text.len() && (text[q] == ' ' || text[q] == '\t') {
                q += 1;
            }
            let left = &text[..le];
            let empty = line_start(&text, le) == le;
            let bare = empty
                || q >= text.len()
                || text[q] == '\n'
                || text[q] == ')'
                || left.last().is_some_and(|&c| c == ' ' || c == '\t');
            let sep: &[char] = if bare { &[] } else { &[' '] };
            text = cat(&[left, sep, &text[q..]]);
            pos = le;
            changed = true;
        }
        if !changed {
            return;
        }
        self.begin_change();
        self.apply(text, pos);
    }

    fn repeat(&mut self, count: usize, has_count: bool) {
        let Some((cmd, inserted)) = self.last_change.clone() else {
            return;
        };
        let cmd = if has_count {
            let rest: Vec<char> = if cmd.first().is_some_and(|c| ('1'..='9').contains(c)) {
                cmd.iter().copied().skip_while(char::is_ascii_digit).collect()
            } else {
                cmd
            };
            cat(&[&chars(&count.to_string())[..], &rest[..]])
        } else {
            cmd
        };
        self.replaying = true;
        self.exec(&cmd);
        if self.mode == ViMode::Insert {
            for rec in inserted {
                match rec {
                    Rec::Key(ev) => {
                        self.edit(ev);
                    }
                    Rec::Text(s) => self.insert_raw(&s),
                }
            }
            self.to_normal();
        }
        self.replaying = false;
    }

    fn remove(&mut self, start: usize, end: usize) {
        self.text.drain(start..end);
        self.cursor = start;
    }

    fn edit(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let t = &self.text;
        let c = self.cursor;
        match key.code {
            KeyCode::Char('w') if ctrl => {
                let mut i = c;
                while i > 0 && t[i - 1].is_whitespace() {
                    i -= 1;
                }
                while i > 0 && !t[i - 1].is_whitespace() {
                    i -= 1;
                }
                self.remove(i, c);
            }
            KeyCode::Char('u') if ctrl => self.remove(line_start(t, c), c),
            KeyCode::Char('a') if ctrl => self.cursor = line_start(t, c),
            KeyCode::Char('e') if ctrl => self.cursor = line_end(t, c),
            KeyCode::Char(ch) if !ctrl => {
                self.text.insert(c, ch);
                self.cursor += 1;
            }
            KeyCode::Tab => self.insert_raw("    "),
            KeyCode::Backspace => {
                if c > 0 {
                    self.remove(c - 1, c);
                }
            }
            KeyCode::Delete => {
                if c < t.len() {
                    self.text.remove(c);
                }
            }
            KeyCode::Left => self.cursor = c.saturating_sub(1),
            KeyCode::Right => self.cursor = (c + 1).min(t.len()),
            KeyCode::Home => self.cursor = line_start(t, c),
            KeyCode::End => self.cursor = line_end(t, c),
            KeyCode::Up => {
                if line_start(t, c) > 0 {
                    self.vertical(-1);
                }
            }
            KeyCode::Down => {
                if line_end(t, c) < t.len() {
                    self.vertical(1);
                }
            }
            _ => return false,
        }
        if !matches!(key.code, KeyCode::Up | KeyCode::Down) {
            self.want_col = None;
        }
        true
    }

    pub fn layout(&self, width: usize, select: Style) -> (Vec<Line<'static>>, (usize, usize)) {
        let width = width.max(1);
        let sel = match self.mode {
            ViMode::Visual | ViMode::VLine => Some(self.selection(&self.text, self.cursor, self.mode == ViMode::VLine)),
            _ => None,
        };
        let selected = |o: usize| sel.is_some_and(|r| r.start <= o && o < r.end);
        let mut rows: Vec<Line<'static>> = vec![];
        let mut cursor = (0, 0);
        let mut row: Vec<(String, bool)> = vec![];
        let mut row_width = 0;
        let push = |row: &mut Vec<(String, bool)>, c: char, s: bool| match row.last_mut() {
            Some((text, prev)) if *prev == s => text.push(c),
            _ => row.push((c.to_string(), s)),
        };
        let flush = |row: &mut Vec<(String, bool)>, rows: &mut Vec<Line<'static>>| {
            let spans: Vec<Span<'static>> = std::mem::take(row)
                .into_iter()
                .map(|(text, s)| if s { Span::styled(text, select) } else { Span::raw(text) })
                .collect();
            rows.push(Line::from(spans));
        };

        let mut offset = 0;
        for line in self.text.split(|&c| c == '\n') {
            if line.is_empty()
                && let Some(r) = sel
                && r.start <= offset
                && (offset < r.end || (r.linewise && offset == r.end))
            {
                push(&mut row, ' ', true);
            }
            for (i, &c) in line.iter().enumerate() {
                let o = offset + i;
                if o == self.cursor {
                    cursor = (rows.len(), row_width);
                }
                let (shown, n) = if c == '\t' { (' ', TAB_WIDTH) } else { (c, 1) };
                let w = shown.width().unwrap_or(0) * n;
                if row_width + w > width {
                    flush(&mut row, &mut rows);
                    row_width = 0;
                    if o == self.cursor {
                        cursor = (rows.len(), 0);
                    }
                }
                for _ in 0..n {
                    push(&mut row, shown, selected(o));
                }
                row_width += w;
            }
            if offset + line.len() == self.cursor {
                if row_width >= width {
                    flush(&mut row, &mut rows);
                    row_width = 0;
                }
                cursor = (rows.len(), row_width);
            }
            flush(&mut row, &mut rows);
            row_width = 0;
            offset += line.len() + 1;
        }

        (rows, cursor)
    }
}
