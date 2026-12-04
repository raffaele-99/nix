use std::{
    fmt::Write as _,
    io::{self, Write},
    sync::atomic::{AtomicBool, Ordering},
};

use ratatui::{
    style::{Color, Modifier, Style},
    text::Line,
};
use unicode_width::UnicodeWidthChar;

pub static ALT: AtomicBool = AtomicBool::new(false);

pub static KITTY: AtomicBool = AtomicBool::new(false);

const KITTY_ON: &str = "\x1b[>1u";
const KITTY_OFF: &str = "\x1b[<u";
const OTHER_KEYS_ON: &str = "\x1b[>4;2m";
const OTHER_KEYS_OFF: &str = "\x1b[>4;0m";

pub fn keys_on() -> &'static str {
    if KITTY.load(Ordering::SeqCst) {
        KITTY_ON
    } else {
        OTHER_KEYS_ON
    }
}

pub fn keys_off() -> &'static str {
    if KITTY.load(Ordering::SeqCst) {
        KITTY_OFF
    } else {
        OTHER_KEYS_OFF
    }
}

pub fn alt_keys_on() -> &'static str {
    if KITTY.load(Ordering::SeqCst) { KITTY_ON } else { "" }
}

pub fn alt_keys_off() -> &'static str {
    if KITTY.load(Ordering::SeqCst) { KITTY_OFF } else { "" }
}

fn color(out: &mut String, c: Color, base: u8) {
    match c {
        Color::Rgb(r, g, b) => {
            let _ = write!(out, ";{};2;{r};{g};{b}", base + 8);
        }
        Color::Indexed(i) => {
            let _ = write!(out, ";{};5;{i}", base + 8);
        }
        _ => {}
    }
}

fn sgr(out: &mut String, style: Style) {
    out.push_str("\x1b[0");
    let m = style.add_modifier;
    for (flag, code) in [
        (Modifier::BOLD, "1"),
        (Modifier::DIM, "2"),
        (Modifier::ITALIC, "3"),
        (Modifier::UNDERLINED, "4"),
        (Modifier::REVERSED, "7"),
        (Modifier::CROSSED_OUT, "9"),
    ] {
        if m.contains(flag) {
            out.push(';');
            out.push_str(code);
        }
    }
    if let Some(c) = style.fg {
        color(out, c, 30);
    }
    if let Some(c) = style.bg {
        color(out, c, 40);
    }
    out.push('m');
}

pub fn ansi(line: &Line, width: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    'spans: for span in &line.spans {
        sgr(&mut out, line.style.patch(span.style));
        for c in span.content.chars() {
            let w = c.width().unwrap_or(0);
            if used + w > width {
                break 'spans;
            }
            used += w;
            out.push(c);
        }
    }
    out.push_str("\x1b[0m");
    out
}

pub struct Screen {
    width: u16,
    height: u16,
    prev: Vec<String>,
    prev_cursor: Option<(usize, usize)>,
    row: usize,
    rows: usize,
    clear: bool,
    alt: bool,
}

impl Screen {
    pub fn new() -> io::Result<Screen> {
        let (width, height) = crossterm::terminal::size()?;
        Ok(Screen {
            width,
            height,
            prev: vec![],
            prev_cursor: None,
            row: 0,
            rows: 0,
            clear: false,
            alt: false,
        })
    }

    pub fn width(&self) -> usize {
        self.width as usize
    }

    pub fn height(&self) -> usize {
        self.height as usize
    }

    pub fn resize(&mut self, width: u16, height: u16) {
        if (width, height) != (self.width, self.height) {
            self.width = width;
            self.height = height;
            self.clear = true;
        }
    }

    fn top(&self) -> usize {
        self.rows.saturating_sub(self.height as usize)
    }

    fn move_to(&mut self, buf: &mut String, row: usize) {
        if row < self.row {
            let _ = write!(buf, "\x1b[{}A", self.row - row);
        } else if row > self.row {
            let _ = write!(buf, "\x1b[{}B", row - self.row);
        }
        self.row = row;
    }

    pub fn render(&mut self, lines: Vec<String>, cursor: (usize, usize)) -> io::Result<()> {
        if self.alt {
            self.leave_alt()?;
        }
        let start = if self.clear {
            Some(0)
        } else {
            (0..lines.len().max(self.prev.len())).find(|&i| lines.get(i) != self.prev.get(i))
        };
        if start.is_none() && self.prev_cursor == Some(cursor) {
            return Ok(());
        }

        let mut buf = String::from("\x1b[?2026h\x1b[?25l");
        if let Some(start) = start {
            if self.clear || start < self.top() {
                buf.push_str("\x1b[2J\x1b[H\x1b[3J");
                buf.push_str(&lines.join("\r\n"));
                self.row = lines.len().saturating_sub(1);
                self.rows = lines.len();
                self.clear = false;
            } else {
                if start >= self.prev.len() && !self.prev.is_empty() {
                    self.move_to(&mut buf, self.prev.len() - 1);
                    buf.push_str("\r\n");
                    self.row += 1;
                } else {
                    self.move_to(&mut buf, start);
                    buf.push('\r');
                }
                buf.push_str("\x1b[J");
                buf.push_str(&lines[start.min(lines.len())..].join("\r\n"));
                self.row = (lines.len().max(start + 1)) - 1;
                self.rows = self.rows.max(self.row + 1);
            }
        }

        self.move_to(&mut buf, cursor.0);
        buf.push('\r');
        if cursor.1 > 0 {
            let _ = write!(buf, "\x1b[{}C", cursor.1);
        }
        buf.push_str("\x1b[?25h\x1b[?2026l");

        self.prev = lines;
        self.prev_cursor = Some(cursor);
        let mut out = io::stdout();
        out.write_all(buf.as_bytes())?;
        out.flush()
    }

    pub fn draw_alt(&mut self, lines: Vec<String>, cursor: Option<(usize, usize)>) -> io::Result<()> {
        let mut buf = String::new();
        if !self.alt {
            buf.push_str("\x1b[?1049h");
            buf.push_str(alt_keys_on());
            self.alt = true;
            ALT.store(true, Ordering::SeqCst);
        }
        buf.push_str("\x1b[?2026h\x1b[?25l\x1b[H");
        let height = self.height as usize;
        for i in 0..height {
            buf.push_str("\x1b[2K");
            if let Some(line) = lines.get(i) {
                buf.push_str(line);
            }
            if i + 1 < height {
                buf.push_str("\r\n");
            }
        }
        if let Some((row, col)) = cursor {
            let _ = write!(buf, "\x1b[{};{}H\x1b[?25h", row + 1, col + 1);
        }
        buf.push_str("\x1b[?2026l");
        let mut out = io::stdout();
        out.write_all(buf.as_bytes())?;
        out.flush()
    }

    fn leave_alt(&mut self) -> io::Result<()> {
        self.alt = false;
        ALT.store(false, Ordering::SeqCst);
        self.prev_cursor = None;
        let mut out = io::stdout();
        out.write_all(alt_keys_off().as_bytes())?;
        out.write_all(b"\x1b[?1049l")?;
        out.flush()
    }

    pub fn finish(&mut self) -> io::Result<()> {
        if self.alt {
            self.leave_alt()?;
        }
        let mut buf = String::new();
        if !self.prev.is_empty() {
            self.move_to(&mut buf, self.prev.len() - 1);
            buf.push_str("\r\n");
        }
        buf.push_str("\x1b[?25h");
        let mut out = io::stdout();
        out.write_all(buf.as_bytes())?;
        out.flush()
    }
}
