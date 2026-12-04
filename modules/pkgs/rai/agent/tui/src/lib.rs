mod app;
mod commands;
mod complete;
mod conversation;
mod editor;
mod graph;
mod keymap;
mod markdown;
mod shell;
mod term;
mod text;
mod theme;
mod ui;
mod vi;

use std::{io::Write, sync::Arc, time::Duration};

use base64::prelude::*;
use futures::StreamExt;
use rai_client::{Connection, Incoming};
use rai_protocol::{Daybreak, Hello, SubagentModel};
use rai_tree::SandboxMode;
use ratatui::crossterm::{
    cursor::SetCursorStyle,
    event::{DisableBracketedPaste, EnableBracketedPaste, Event as TermEvent, EventStream, KeyEventKind},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, supports_keyboard_enhancement},
};
use tokio::sync::mpsc;

use crate::{
    app::{App, Local},
    keymap::Mode,
    term::{Screen, ansi},
};

const BUSY_TICK: Duration = Duration::from_millis(80);
const IDLE_TICK: Duration = Duration::from_secs(1);

fn restore() {
    let mut out = std::io::stdout();
    if term::ALT.swap(false, std::sync::atomic::Ordering::SeqCst) {
        let _ = out.write_all(term::alt_keys_off().as_bytes());
        let _ = out.write_all(b"\x1b[?1049l");
    }
    let _ = out.write_all(term::keys_off().as_bytes());
    let _ = execute!(out, DisableBracketedPaste);
    let _ = out.write_all(b"\x1b[?25h\x1b[?2026l");
    let _ = execute!(out, SetCursorStyle::DefaultUserShape);
    let _ = disable_raw_mode();
}

fn draw(screen: &mut Screen, app: &mut App) -> std::io::Result<()> {
    let width = screen.width();
    if app.in_graph() {
        let (lines, cursor) = app.graph_lines(width, screen.height());
        let lines = lines.iter().map(|l| ansi(l, width)).collect();
        screen.draw_alt(lines, cursor)
    } else {
        let (lines, cursor) = ui::document(app, width);
        screen.render(lines, cursor)
    }
}

pub async fn run(
    conn: Arc<Connection>,
    hello: Hello,
    mut in_rx: mpsc::UnboundedReceiver<Incoming>,
    session: Option<String>,
    mode: SandboxMode,
    model: String,
    daybreak: Option<Daybreak>,
    subagent_model: SubagentModel,
    default_goal: Option<String>,
    goal_limit: Option<f64>,
) -> Result<(), String> {
    let (local_tx, mut local_rx) = mpsc::unbounded_channel::<Local>();

    enable_raw_mode().map_err(|e| format!("Failed to enable raw mode: {e}"))?;
    let kitty = supports_keyboard_enhancement().unwrap_or(false);
    term::KITTY.store(kitty, std::sync::atomic::Ordering::SeqCst);
    let _ = std::io::stdout().write_all(term::keys_on().as_bytes());
    let _ = execute!(std::io::stdout(), EnableBracketedPaste);
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore();
        hook(info);
    }));
    let mut screen = match Screen::new() {
        Ok(s) => s,
        Err(e) => {
            restore();
            return Err(format!("Failed to read terminal size: {e}"));
        }
    };

    let mut app = App::new(
        conn,
        local_tx,
        session,
        mode,
        model,
        daybreak,
        subagent_model,
        default_goal,
        goal_limit,
    );
    app.on_hello(hello);
    let mut events = EventStream::new();
    let mut exit_error: Option<String> = None;
    let mut bar: Option<bool> = None;

    loop {
        if let Err(e) = draw(&mut screen, &mut app) {
            exit_error = Some(format!("Failed to draw: {e}"));
            break;
        }

        let want_bar = matches!(
            app.mode,
            Mode::Insert | Mode::Search | Mode::Models | Mode::Endpoints
        );
        if bar != Some(want_bar) {
            let style = if want_bar {
                SetCursorStyle::SteadyBar
            } else {
                SetCursorStyle::SteadyBlock
            };
            let _ = execute!(std::io::stdout(), style);
            bar = Some(want_bar);
        }

        if let Some(text) = app.yank.take() {
            let mut stdout = std::io::stdout();
            let _ = write!(stdout, "\x1b]52;c;{}\x07", BASE64_STANDARD.encode(text));
            let _ = stdout.flush();
        }

        if app.quit {
            break;
        }

        let tick = if app.busy() { BUSY_TICK } else { IDLE_TICK };

        tokio::select! {
            ev = events.next() => match ev {
                Some(Ok(TermEvent::Key(key))) if key.kind != KeyEventKind::Release => app.on_key(key),
                Some(Ok(TermEvent::Paste(text))) => app.on_paste(text),
                Some(Ok(TermEvent::Resize(w, h))) => screen.resize(w, h),
                Some(Ok(_)) => {}
                Some(Err(e)) => {
                    exit_error = Some(format!("Terminal error: {e}"));
                    break;
                }
                None => break,
            },
            msg = in_rx.recv() => match msg {
                Some(msg) => {
                    exit_error = app.on_incoming(msg);
                    while exit_error.is_none()
                        && let Ok(next) = in_rx.try_recv()
                    {
                        exit_error = app.on_incoming(next);
                    }
                    if exit_error.is_some() {
                        break;
                    }
                }
                None => {
                    exit_error = Some("Server disconnected".to_string());
                    break;
                }
            },
            Some(msg) = local_rx.recv() => app.on_local(msg),
            _ = tokio::time::sleep(tick) => {}
        }
    }

    let _ = screen.finish();
    restore();

    match exit_error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}
