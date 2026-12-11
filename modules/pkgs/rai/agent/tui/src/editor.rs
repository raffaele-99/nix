use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    style::Style,
    text::Line,
};

use crate::{
    text::{TAB, char_width, group},
    vi::*,
};

const INDENT: &str = "  ";
const MAX_COUNT: usize = 9999;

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

#[derive(Clone, Copy, PartialEq, Eq)]
enum CaseOp {
    Lower,
    Upper,
    Toggle,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Delete,
    Change,
    Yank,
    Case(CaseOp),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Motion {
    Left,
    Right,
    Down,
    Up,
    Word { big: bool },
    Back { big: bool },
    End { big: bool },
    Find(Find),
    RepeatFind { rev: bool },
    LineStart,
    FirstNonBlank,
    LineEnd,
    Goto { top: bool },
    Match,
    Line,
}

enum Kind {
    Motion { op: Option<Op>, m: Motion },
    Line(Op),
    Obj { op: Op, inner: bool, k: char },
    Simple { c: char, arg: Option<char> },
}

struct Parsed {
    count: Option<usize>,
    kind: Kind,
}

enum Parse<T> {
    Pending,
    Invalid,
    Done(T),
}

#[derive(Default)]
pub struct Editor {
    text: Vec<char>,
    cursor: usize,
    mode: ViMode,
    keys: Vec<char>,
    reg: Register,
    last_find: Option<Find>,
    want_col: Option<usize>,
    undo: Vec<(Vec<char>, usize)>,
    redo: Vec<(Vec<char>, usize)>,
    snapshot: Option<(Vec<char>, usize)>,
    last_change: Option<(Vec<char>, Vec<Rec>)>,
    recording: Option<Vec<Rec>>,
    replaying: bool,
    anchor: usize,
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
    let start = *i;
    let mut n = 0usize;
    while let Some(d) = s.get(*i).and_then(|c| c.to_digit(10)) {
        if *i == start && d == 0 {
            break;
        }
        n = n.saturating_mul(10).saturating_add(d as usize);
        *i += 1;
    }
    (*i > start).then_some(n.min(MAX_COUNT))
}

fn word<'a>(s: &'a [char], i: &mut usize) -> Option<&'a [char]> {
    let len = if *s.get(*i)? == 'g' { 2 } else { 1 };
    let w = s.get(*i..*i + len)?;
    *i += len;
    Some(w)
}

fn op_of(w: &[char]) -> Option<Op> {
    Some(match w {
        ['d'] => Op::Delete,
        ['c'] => Op::Change,
        ['y'] => Op::Yank,
        ['g', '~'] => Op::Case(CaseOp::Toggle),
        ['g', 'u'] => Op::Case(CaseOp::Lower),
        ['g', 'U'] => Op::Case(CaseOp::Upper),
        _ => return None,
    })
}

fn motion_of(w: &[char], arg: Option<&char>) -> Parse<Motion> {
    let find = |fwd, till| match arg {
        Some(&ch) => Parse::Done(Motion::Find(Find { fwd, till, ch })),
        None => Parse::Pending,
    };
    Parse::Done(match w {
        ['h'] => Motion::Left,
        ['l'] | [' '] => Motion::Right,
        ['j'] => Motion::Down,
        ['k'] => Motion::Up,
        ['w'] => Motion::Word { big: false },
        ['W'] => Motion::Word { big: true },
        ['b'] => Motion::Back { big: false },
        ['B'] => Motion::Back { big: true },
        ['e'] => Motion::End { big: false },
        ['E'] => Motion::End { big: true },
        ['0'] => Motion::LineStart,
        ['^'] => Motion::FirstNonBlank,
        ['$'] => Motion::LineEnd,
        ['G'] => Motion::Goto { top: false },
        ['g', 'g'] => Motion::Goto { top: true },
        [';'] => Motion::RepeatFind { rev: false },
        [','] => Motion::RepeatFind { rev: true },
        ['%'] => Motion::Match,
        ['_'] => Motion::Line,
        ['f'] => return find(true, false),
        ['F'] => return find(false, false),
        ['t'] => return find(true, true),
        ['T'] => return find(false, true),
        _ => return Parse::Invalid,
    })
}

fn is_simple(c: char) -> bool {
    "xXDCYsSpPuiaIAoOJ~.vV".contains(c)
}

fn is_change(c: char) -> bool {
    "xXDCsSpPiaIAoOJ~r".contains(c)
}

fn parse(s: &[char]) -> Parse<Parsed> {
    let mut i = 0;
    let c1 = num(s, &mut i);
    let Some(w) = word(s, &mut i) else {
        return Parse::Pending;
    };
    if let Some(op) = op_of(w) {
        let c2 = num(s, &mut i);
        let Some(m) = word(s, &mut i) else {
            return Parse::Pending;
        };
        let count = (c1.is_some() || c2.is_some())
            .then(|| c1.unwrap_or(1).saturating_mul(c2.unwrap_or(1)).min(MAX_COUNT));
        if m == w || (w.len() == 2 && m == &w[1..]) {
            return Parse::Done(Parsed { count, kind: Kind::Line(op) });
        }
        if let ['i' | 'a'] = m {
            let Some(&k) = s.get(i) else {
                return Parse::Pending;
            };
            return Parse::Done(Parsed { count, kind: Kind::Obj { op, inner: m == ['i'], k } });
        }
        return match motion_of(m, s.get(i)) {
            Parse::Done(m) => Parse::Done(Parsed { count, kind: Kind::Motion { op: Some(op), m } }),
            Parse::Pending => Parse::Pending,
            Parse::Invalid => Parse::Invalid,
        };
    }
    let count = c1;
    if let &[c] = w {
        if c == 'r' {
            let Some(&a) = s.get(i) else {
                return Parse::Pending;
            };
            return Parse::Done(Parsed { count, kind: Kind::Simple { c, arg: Some(a) } });
        }
        if is_simple(c) {
            return Parse::Done(Parsed { count, kind: Kind::Simple { c, arg: None } });
        }
    }
    match motion_of(w, s.get(i)) {
        Parse::Done(m) => Parse::Done(Parsed { count, kind: Kind::Motion { op: None, m } }),
        Parse::Pending => Parse::Pending,
        Parse::Invalid => Parse::Invalid,
    }
}

fn last_line(t: &[char]) -> usize {
    line_index(t, t.len())
}

fn eol_after(t: &[char], off: usize, n: usize) -> usize {
    line_end(t, line_offset(t, (line_index(t, off) + n - 1).min(last_line(t))))
}

fn target(
    t: &[char],
    off: usize,
    m: Motion,
    count: Option<usize>,
    op: Option<Op>,
    last_find: Option<Find>,
) -> Option<Target> {
    let n = count.unwrap_or(1);
    let ls = line_start(t, off);
    let le = line_end(t, off);
    let cur = line_index(t, off);
    let last = last_line(t);
    let mk = |off: usize, inclusive: bool, linewise: bool| Some(Target { off, inclusive, linewise });
    let line_last = |e: usize| line_start(t, e).max(prev_grapheme(t, e));
    match m {
        Motion::Left => mk(graphemes_back(t, off, n, ls), false, false),
        Motion::Right => {
            let limit = if op.is_some() { le } else { line_last(le) };
            mk(graphemes_forward(t, off, n, limit).min(limit), false, false)
        }
        Motion::LineStart => mk(ls, false, false),
        Motion::FirstNonBlank => mk(first_non_blank(t, ls), false, false),
        Motion::LineEnd => {
            let e = eol_after(t, off, n);
            mk(if op.is_some() { e } else { line_last(e) }, false, false)
        }
        Motion::Word { big } => {
            if op == Some(Op::Change) && cls(t.get(off).copied(), big).solid() {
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
        Motion::Back { big } => mk((0..n).fold(off, |p, _| word_back(t, p, big)), false, false),
        Motion::End { big } => mk((0..n).fold(off, |p, _| word_end(t, p, big)), true, false),
        Motion::Find(f) => mk(find_char(t, off, f, n, false)?, f.fwd, false),
        Motion::RepeatFind { rev } => {
            let f = last_find?;
            let f = if rev { f.reversed() } else { f };
            mk(find_char(t, off, f, n, true)?, f.fwd, false)
        }
        Motion::Match => mk(match_pair(t, off)?, true, false),
        Motion::Down | Motion::Up => {
            let l = if m == Motion::Down { cur + n } else { cur.checked_sub(n)? };
            if l > last {
                return None;
            }
            mk(line_offset(t, l), false, true)
        }
        Motion::Goto { top } => {
            let l = match count {
                Some(n) => (n - 1).min(last),
                None if top => 0,
                None => last,
            };
            mk(first_non_blank(t, line_offset(t, l)), false, true)
        }
        Motion::Line => mk(first_non_blank(t, line_offset(t, (cur + n - 1).min(last))), false, true),
    }
}

fn text_object(t: &[char], off: usize, inner: bool, k: char, change: bool) -> Option<Range> {
    match k {
        'w' | 'W' => word_object(t, off, inner, k == 'W'),
        '"' | '\'' | '`' => quote_object(t, off, inner, k),
        _ => bracket_object(t, off, inner, brackets(k)?, change),
    }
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
        self.snapshot = None;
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
        self.begin_change();
        if let Some(r) = &mut self.recording {
            r.push(Rec::Text(s.to_string()));
        }
        self.insert_raw(s);
    }

    fn insert_raw(&mut self, s: &str) {
        self.splice(self.cursor, self.cursor, chars(s));
    }

    fn splice(&mut self, start: usize, end: usize, with: Vec<char>) {
        let n = with.len();
        self.text.splice(start..end, with);
        self.cursor = start + n;
    }

    pub fn chars(&self) -> &[char] {
        &self.text
    }

    pub fn before_cursor(&self) -> &[char] {
        &self.text[..self.cursor]
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn replace_from(&mut self, start: usize, s: &str) {
        self.begin_change();
        self.recording = None;
        self.want_col = None;
        self.splice(start, self.cursor, chars(s));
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
        self.begin_change();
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
            self.cursor = prev_grapheme(&self.text, self.cursor);
        }
        self.clamp_normal();
    }

    fn set_off(&mut self, off: usize) {
        self.cursor = off.min(self.text.len());
    }

    fn clamp_normal(&mut self) {
        if self.mode == ViMode::Insert {
            return;
        }
        let ls = line_start(&self.text, self.cursor);
        let le = line_end(&self.text, self.cursor);
        if self.cursor > ls && self.cursor >= le {
            self.cursor = prev_grapheme(&self.text, le).max(ls);
        }
    }

    fn begin_change(&mut self) {
        if self.snapshot.is_none() {
            self.snapshot = Some((self.text.clone(), self.cursor));
        }
    }

    fn finish_change(&mut self) {
        if let Some(s) = self.snapshot.take()
            && s.0 != self.text
        {
            self.undo.push(s);
            self.redo.clear();
        }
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
            if up && cur > 0 {
                self.vertical(-1);
            } else if !up && cur < last_line(&self.text) {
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
        let off = self.cursor;
        if !matches!(p.kind, Kind::Motion { op: None, m: Motion::Down | Motion::Up }) {
            self.want_col = None;
        }
        let change = match p.kind {
            Kind::Simple { c, .. } => is_change(c),
            Kind::Motion { op, .. } => op.is_some_and(|o| o != Op::Yank),
            Kind::Line(op) | Kind::Obj { op, .. } => op != Op::Yank,
        };
        if change && !self.replaying {
            self.last_change = Some((cmd.to_vec(), vec![]));
        }
        match p.kind {
            Kind::Motion { op, m } => self.motion(op, m, p.count),
            Kind::Line(op) => {
                let t = &self.text;
                let r = Range { start: line_start(t, off), end: eol_after(t, off, p.count.unwrap_or(1)), linewise: true };
                self.operate(op, r);
            }
            Kind::Obj { op, inner, k } => {
                if let Some(r) = text_object(&self.text, off, inner, k, op == Op::Change) {
                    self.operate(op, r);
                }
            }
            Kind::Simple { c, arg } => self.simple(c, arg, p.count),
        }
        if self.mode == ViMode::Normal {
            self.finish_change();
            self.clamp_normal();
        }
        false
    }

    fn motion(&mut self, op: Option<Op>, m: Motion, count: Option<usize>) {
        if op.is_none() && matches!(m, Motion::Down | Motion::Up) {
            self.vertical_n(m == Motion::Up, count.unwrap_or(1));
            return;
        }
        if let Motion::Find(f) = m {
            self.last_find = Some(f);
        }
        let off = self.cursor;
        let t = &self.text;
        let Some(tg) = target(t, off, m, count, op, self.last_find) else {
            return;
        };
        let Some(op) = op else {
            self.set_off(tg.off);
            if m == Motion::LineEnd {
                self.want_col = Some(usize::MAX);
            }
            return;
        };
        let (a, b) = if tg.off < off { (tg.off, off) } else { (off, tg.off) };
        let r = if tg.linewise {
            Range { start: line_start(t, a), end: line_end(t, b), linewise: true }
        } else {
            Range { start: a, end: if tg.inclusive { next_grapheme(t, b).min(t.len()) } else { b }, linewise: false }
        };
        self.operate(op, r);
    }

    fn operate(&mut self, op: Op, r: Range) {
        let off = self.cursor;
        let len = self.text.len();
        let mut s = r.start.min(len);
        let mut e = r.end.min(len).max(s);
        let lw = r.linewise;
        let sel = self.text[s..e].to_vec();
        let case = match op {
            Op::Yank => {
                let t = &self.text;
                let ls = line_start(t, off);
                let cursor = if !lw {
                    Some(s)
                } else if s < ls {
                    Some(s + (off - ls).min(line_end(t, s) - s))
                } else {
                    None
                };
                self.reg = Register { text: sel, linewise: lw };
                if let Some(c) = cursor {
                    self.set_off(c);
                }
                return;
            }
            Op::Delete | Op::Change => {
                self.begin_change();
                self.reg = Register { text: sel, linewise: lw };
                if op == Op::Change {
                    self.splice(s, e, vec![]);
                    self.to_insert();
                    return;
                }
                if !lw {
                    self.splice(s, e, vec![]);
                    return;
                }
                let mut above = false;
                if e < len {
                    e += 1;
                } else if s > 0 {
                    s -= 1;
                    above = true;
                }
                self.text.drain(s..e);
                let t = &self.text;
                let p = first_non_blank(t, if above { line_start(t, s) } else { s });
                self.set_off(p);
                return;
            }
            Op::Case(case) => case,
        };
        let f = match case {
            CaseOp::Lower => lower(&sel),
            CaseOp::Upper => upper(&sel),
            CaseOp::Toggle => swap_case(&sel),
        };
        self.begin_change();
        self.splice(s, e, f);
        self.cursor = s;
    }

    fn simple(&mut self, c: char, arg: Option<char>, count: Option<usize>) {
        let n = count.unwrap_or(1);
        let t = &self.text;
        let off = self.cursor;
        let ls = line_start(t, off);
        let le = line_end(t, off);
        let eol = eol_after(t, off, n);
        let range = |start, end, linewise| Range { start, end, linewise };
        match c {
            'x' => {
                if le > off {
                    let end = graphemes_forward(t, off, n, le);
                    self.operate(Op::Delete, range(off, end, false));
                }
            }
            'X' => {
                if off > ls {
                    let start = graphemes_back(t, off, n, ls);
                    self.operate(Op::Delete, range(start, off, false));
                }
            }
            'D' => self.operate(Op::Delete, range(off, eol, false)),
            'C' => self.operate(Op::Change, range(off, eol, false)),
            's' => {
                let end = graphemes_forward(t, off, n, le);
                self.operate(Op::Change, range(off, end, false));
            }
            'S' => self.operate(Op::Change, range(ls, eol, true)),
            'Y' => self.operate(Op::Yank, range(ls, eol, true)),
            'p' | 'P' => self.paste(c == 'P', n),
            'u' => {
                for _ in 0..n {
                    self.vi_undo();
                }
            }
            'i' | 'a' | 'I' | 'A' => {
                let p = match c {
                    'a' => next_grapheme(t, off).min(le),
                    'I' => first_non_blank(t, ls),
                    'A' => le,
                    _ => off,
                };
                self.begin_change();
                self.set_off(p);
                self.to_insert();
            }
            'o' | 'O' => {
                let at = if c == 'o' { le } else { ls };
                self.begin_change();
                self.text.insert(at, '\n');
                self.cursor = if c == 'o' { at + 1 } else { at };
                self.to_insert();
            }
            'J' => self.join(off, n),
            '~' => {
                let end = (off + n).min(le);
                if end > off {
                    let swapped = swap_case(&t[off..end]);
                    self.begin_change();
                    self.splice(off, end, swapped);
                }
            }
            'r' => {
                if off + n <= le
                    && let Some(a) = arg
                {
                    self.begin_change();
                    self.splice(off, off + n, vec![a; n]);
                    self.cursor -= 1;
                }
            }
            '.' => self.repeat(count),
            'v' | 'V' => {
                self.anchor = off;
                self.mode = if c == 'v' { ViMode::Visual } else { ViMode::VLine };
            }
            _ => {}
        }
    }

    fn exec_visual(&mut self, k: &[char]) -> bool {
        let mut i = 0;
        let count = num(k, &mut i);
        let n = count.unwrap_or(1);
        let Some(w) = word(k, &mut i) else {
            return true;
        };
        let arg = match w {
            ['f' | 'F' | 't' | 'T' | 'i' | 'a' | 'r'] => match k.get(i) {
                Some(&a) => Some(a),
                None => return true,
            },
            _ => None,
        };
        let off = self.cursor;
        if !matches!(w, ['j'] | ['k']) {
            self.want_col = None;
        }
        if let (['i' | 'a'], Some(a)) = (w, arg) {
            let Some(r) = text_object(&self.text, off, w == ['i'], a, false) else {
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
        if let ['j' | 'k'] = w {
            self.vertical_n(w == ['k'], n);
            self.clamp_normal();
            return false;
        }
        if let Parse::Done(m) = motion_of(w, arg.as_ref()) {
            if let Motion::Find(f) = m {
                self.last_find = Some(f);
            }
            if let Some(tg) = target(&self.text, off, m, count, None, self.last_find) {
                self.set_off(tg.off);
                if m == Motion::LineEnd {
                    self.want_col = Some(usize::MAX);
                }
            }
            self.clamp_normal();
            return false;
        }
        if let ['o' | 'O'] = w {
            let a = self.anchor;
            self.anchor = off;
            self.set_off(a);
            self.clamp_normal();
            return false;
        }
        if let ['v' | 'V'] = w {
            let m = if w == ['v'] { ViMode::Visual } else { ViMode::VLine };
            self.mode = if self.mode == m { ViMode::Normal } else { m };
            self.clamp_normal();
            return false;
        }
        let sel = self.selection(self.mode == ViMode::VLine);
        let lines = self.selection(true);
        let action = match w {
            ['d' | 'x'] => Some((Op::Delete, sel)),
            ['X' | 'D'] => Some((Op::Delete, lines)),
            ['c' | 's'] => Some((Op::Change, sel)),
            ['C' | 'S' | 'R'] => Some((Op::Change, lines)),
            ['y'] => Some((Op::Yank, sel)),
            ['Y'] => Some((Op::Yank, lines)),
            ['~'] | ['g', '~'] => Some((Op::Case(CaseOp::Toggle), sel)),
            ['u'] | ['g', 'u'] => Some((Op::Case(CaseOp::Lower), sel)),
            ['U'] | ['g', 'U'] => Some((Op::Case(CaseOp::Upper), sel)),
            ['J' | 'p' | 'P' | 'r' | '>' | '<'] => None,
            _ => return false,
        };
        self.mode = ViMode::Normal;
        if !matches!(w, ['y' | 'Y']) {
            self.last_change = None;
        }
        match (action, w) {
            (Some((op, r)), _) => self.operate(op, r),
            (None, ['J']) => {
                let t = &self.text;
                let count = line_index(t, lines.end) - line_index(t, lines.start) + 1;
                self.join(lines.start, count);
            }
            (None, ['p' | 'P']) => self.replace_selection(sel, n, w == ['p']),
            (None, ['r']) => {
                let e = sel.end.min(self.text.len());
                let a = arg.unwrap_or(' ');
                let mid: Vec<char> = self.text[sel.start..e].iter().map(|&c| if c == '\n' { c } else { a }).collect();
                self.begin_change();
                self.splice(sel.start, e, mid);
                self.cursor = sel.start;
            }
            (None, ['>']) => self.shift(lines, n as isize),
            (None, ['<']) => self.shift(lines, -(n as isize)),
            _ => {}
        }
        if self.mode == ViMode::Normal {
            self.finish_change();
            self.clamp_normal();
        }
        false
    }

    fn selection(&self, linewise: bool) -> Range {
        let t = &self.text;
        let a = self.anchor.min(self.cursor);
        let b = self.anchor.max(self.cursor);
        if linewise {
            Range { start: line_start(t, a), end: line_end(t, b), linewise: true }
        } else {
            Range { start: a, end: next_grapheme(t, b).max(b + 1), linewise: false }
        }
    }

    fn block(&self, n: usize) -> Vec<char> {
        if self.reg.linewise {
            vec![self.reg.text.clone(); n].join(&'\n')
        } else {
            self.reg.text.repeat(n)
        }
    }

    fn replace_selection(&mut self, sel: Range, n: usize, swap: bool) {
        if self.reg.text.is_empty() && !self.reg.linewise {
            return;
        }
        let linewise = self.reg.linewise;
        let e = sel.end.min(self.text.len());
        let wrap = linewise && !sel.linewise;
        let mut block = self.block(n);
        if wrap {
            block.insert(0, '\n');
            block.push('\n');
        }
        let block_len = block.len();
        self.begin_change();
        let removed: Vec<char> = self.text.splice(sel.start..e, block).collect();
        if swap {
            self.reg = Register { text: removed, linewise: sel.linewise };
        }
        let p = if linewise {
            first_non_blank(&self.text, sel.start + wrap as usize)
        } else {
            sel.start + block_len.saturating_sub(1)
        };
        self.set_off(p);
    }

    fn shift(&mut self, r: Range, n: isize) {
        let body: String = self.text[r.start..r.end].iter().collect();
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
        self.splice(r.start, r.end, chars(&out));
        self.set_off(first_non_blank(&self.text, r.start));
    }

    fn paste(&mut self, before: bool, n: usize) {
        if self.reg.text.is_empty() && !self.reg.linewise {
            return;
        }
        let mut block = self.block(n);
        let t = &self.text;
        let off = self.cursor;
        let ls = line_start(t, off);
        let le = line_end(t, off);
        if self.reg.linewise {
            let at = if before {
                block.push('\n');
                ls
            } else {
                block.insert(0, '\n');
                le
            };
            self.begin_change();
            self.splice(at, at, block);
            self.set_off(first_non_blank(&self.text, if before { ls } else { le + 1 }));
            return;
        }
        let at = if before || le == ls { off } else { next_grapheme(t, off).min(le) };
        self.begin_change();
        self.splice(at, at, block);
        self.cursor = self.cursor.saturating_sub(1).max(at);
    }

    fn join(&mut self, off: usize, count: usize) {
        self.begin_change();
        let mut pos = None;
        for _ in 0..count.max(2) - 1 {
            let text = &self.text;
            let le = line_end(text, pos.unwrap_or(off));
            if le >= text.len() {
                break;
            }
            let mut q = le + 1;
            while q < text.len() && (text[q] == ' ' || text[q] == '\t') {
                q += 1;
            }
            let empty = line_start(text, le) == le;
            let bare = empty
                || q >= text.len()
                || text[q] == '\n'
                || text[q] == ')'
                || text[..le].last().is_some_and(|&c| c == ' ' || c == '\t');
            let sep = if bare { vec![] } else { vec![' '] };
            self.text.splice(le..q, sep);
            pos = Some(le);
        }
        if let Some(p) = pos {
            self.set_off(p);
        }
    }

    fn repeat(&mut self, count: Option<usize>) {
        let Some((cmd, inserted)) = self.last_change.clone() else {
            return;
        };
        let cmd = match count {
            Some(n) => {
                let rest = if cmd.first().is_some_and(|c| ('1'..='9').contains(c)) {
                    &cmd[cmd.iter().take_while(|c| c.is_ascii_digit()).count()..]
                } else {
                    &cmd[..]
                };
                [&chars(&n.to_string())[..], rest].concat()
            }
            None => cmd,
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
            KeyCode::Tab => self.insert_raw(TAB),
            KeyCode::Backspace => {
                if c > 0 {
                    self.remove(prev_grapheme(t, c), c);
                }
            }
            KeyCode::Delete => {
                if c < t.len() {
                    let end = next_grapheme(t, c);
                    self.text.drain(c..end);
                }
            }
            KeyCode::Left => self.cursor = prev_grapheme(t, c),
            KeyCode::Right => self.cursor = next_grapheme(t, c),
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
        let sel = matches!(self.mode, ViMode::Visual | ViMode::VLine).then(|| self.selection(self.mode == ViMode::VLine));
        let style = |o: usize| match sel {
            Some(r) if r.start <= o && o < r.end => select,
            _ => Style::default(),
        };
        let mut rows: Vec<Line<'static>> = vec![];
        let mut row: Vec<(char, Style)> = vec![];
        let mut row_width = 0;
        let mut cursor = (0, 0);
        let mut offset = 0;
        for line in self.text.split(|&c| c == '\n') {
            if line.is_empty()
                && let Some(r) = sel
                && r.start <= offset
                && (offset < r.end || (r.linewise && offset == r.end))
            {
                row.push((' ', select));
            }
            for (i, &c) in line.iter().enumerate() {
                let o = offset + i;
                if o == self.cursor {
                    cursor = (rows.len(), row_width);
                }
                let (shown, n) = if c == '\t' { (' ', TAB.len()) } else { (c, 1) };
                let w = char_width(shown) * n;
                if row_width + w > width {
                    rows.push(group(&std::mem::take(&mut row)));
                    row_width = 0;
                    if o == self.cursor {
                        cursor = (rows.len(), 0);
                    }
                }
                row.extend(std::iter::repeat_n((shown, style(o)), n));
                row_width += w;
            }
            if offset + line.len() == self.cursor {
                if row_width >= width {
                    rows.push(group(&std::mem::take(&mut row)));
                    row_width = 0;
                }
                cursor = (rows.len(), row_width);
            }
            rows.push(group(&std::mem::take(&mut row)));
            row_width = 0;
            offset += line.len() + 1;
        }
        (rows, cursor)
    }
}
