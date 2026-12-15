//! Program Status Protocol (OSC 7501): tells the terminal whether rai is idle,
//! working, done, or failed. Terminals such as Rex use it to mark the tab and
//! to notify the user when a run finishes or fails.
//!
//! Spec: https://www.superlogical.com/rex/docs/build/program-status

use std::{
    io::{self, Write},
    os::fd::RawFd,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use base64::prelude::*;

/// Identifies rai to the terminal, for grouping and icons.
const APP: &str = "rai";
/// The decoded `msg` limit. Its base64 stays under the 2732-byte encoded limit.
const MAX_MSG_BYTES: usize = 2048;
/// The protocol query, then a primary device attributes request. Every
/// terminal answers the latter, and a supporting terminal answers the query
/// first, so the device attributes reply ends the wait either way.
const QUERY: &[u8] = b"\x1b]7501;?\x1b\\\x1b[c";
const REPLY: &[u8] = b"\x1b]7501;?";
const DETECT_TIMEOUT: Duration = Duration::from_millis(500);
const CLEAR: &str = "\x1b]7501;state=clear\x1b\\";
/// `1` reports without asking the terminal, `0` never reports.
const OVERRIDE_ENV: &str = "RAI_PROGRAM_STATUS";

static ENABLED: AtomicBool = AtomicBool::new(false);
static REPORTED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Idle,
    Working,
    Done,
    Error,
}

impl State {
    fn as_str(self) -> &'static str {
        match self {
            State::Idle => "idle",
            State::Working => "working",
            State::Done => "done",
            State::Error => "error",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub state: State,
    pub msg: Option<String>,
}

impl Status {
    pub fn idle() -> Status {
        Status {
            state: State::Idle,
            msg: None,
        }
    }

    pub fn working(msg: Option<String>) -> Status {
        Status {
            state: State::Working,
            msg,
        }
    }

    pub fn done() -> Status {
        Status {
            state: State::Done,
            msg: None,
        }
    }

    /// Reports the first line of `error`, the way a terminal shows `msg`.
    pub fn error(error: &str) -> Status {
        let line = error.lines().map(str::trim).find(|l| !l.is_empty());
        Status {
            state: State::Error,
            msg: Some(line.unwrap_or("Generation failed").to_string()),
        }
    }
}

/// Asks the terminal whether it supports the protocol and enables reporting
/// if it does. Call this in raw mode, before anything else reads input:
/// crossterm would parse the terminal's reply as key presses.
pub fn detect() {
    let enabled = match std::env::var(OVERRIDE_ENV).as_deref() {
        Ok("1") => true,
        Ok("0") => false,
        _ => query(libc::STDIN_FILENO, DETECT_TIMEOUT).unwrap_or(false),
    };
    ENABLED.store(enabled, Ordering::SeqCst);
}

/// Replaces the terminal's record of rai's state.
pub fn report(status: &Status) {
    if ENABLED.load(Ordering::SeqCst) {
        REPORTED.store(true, Ordering::SeqCst);
        write(&encode(status));
    }
}

/// Removes rai's record, for example on exit, so a finished run does not
/// outlive the program that reported it.
pub fn clear() {
    if ENABLED.load(Ordering::SeqCst) && REPORTED.swap(false, Ordering::SeqCst) {
        write(CLEAR);
    }
}

fn write(seq: &str) {
    let mut out = io::stdout();
    let _ = out.write_all(seq.as_bytes());
    let _ = out.flush();
}

fn encode(status: &Status) -> String {
    let mut out = format!("\x1b]7501;state={}:app={APP}", status.state.as_str());
    if let Some(msg) = status.msg.as_deref().map(clean).filter(|m| !m.is_empty()) {
        out.push_str(":msg=");
        out.push_str(&BASE64_STANDARD.encode(msg));
    }
    out.push_str("\x1b\\");
    out
}

/// Terminals discard a report whose text holds a control character, so they
/// become spaces, and text past the limit is cut at a character boundary.
fn clean(msg: &str) -> String {
    let msg: String = msg
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let msg = msg.trim();
    let mut end = msg.len().min(MAX_MSG_BYTES);
    while !msg.is_char_boundary(end) {
        end -= 1;
    }
    msg[..end].trim_end().to_string()
}

fn query(fd: RawFd, timeout: Duration) -> io::Result<bool> {
    // SAFETY: isatty only inspects the descriptor.
    if unsafe { libc::isatty(fd) } != 1 {
        return Ok(false);
    }
    let mut out = io::stdout();
    out.write_all(QUERY)?;
    out.flush()?;

    let deadline = Instant::now() + timeout;
    let mut replies = Vec::new();
    loop {
        if let Some(supported) = answered(&replies) {
            return Ok(supported);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(false);
        }
        match readable(fd, left) {
            Ok(true) => {}
            Ok(false) => return Ok(false),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
        let mut chunk = [0u8; 256];
        // SAFETY: the buffer is valid for chunk.len() bytes.
        let n = unsafe { libc::read(fd, chunk.as_mut_ptr().cast(), chunk.len()) };
        match n {
            n if n > 0 => replies.extend_from_slice(&chunk[..n as usize]),
            0 => return Ok(false),
            _ => {
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::Interrupted {
                    return Err(e);
                }
            }
        }
    }
}

/// Waits until `fd` can be read. Uses select() because it handles terminal
/// devices on every Unix, which poll() has not always done on macOS.
fn readable(fd: RawFd, timeout: Duration) -> io::Result<bool> {
    let mut tv = libc::timeval {
        tv_sec: timeout.as_secs() as libc::time_t,
        tv_usec: timeout.subsec_micros() as libc::suseconds_t,
    };
    // SAFETY: fd_set is plain data, initialized by FD_ZERO before use, and fd
    // is a terminal descriptor below FD_SETSIZE.
    unsafe {
        let mut set: libc::fd_set = std::mem::zeroed();
        libc::FD_ZERO(&mut set);
        libc::FD_SET(fd, &mut set);
        match libc::select(fd + 1, &mut set, std::ptr::null_mut(), std::ptr::null_mut(), &mut tv) {
            -1 => Err(io::Error::last_os_error()),
            n => Ok(n > 0),
        }
    }
}

/// `Some(supported)` once the device attributes reply has arrived. The
/// protocol reply, if any, comes before it.
fn answered(replies: &[u8]) -> Option<bool> {
    let da = device_attributes(replies)?;
    Some(replies[..da].windows(REPLY.len()).any(|w| w == REPLY))
}

/// The offset of a primary device attributes reply, `CSI ? Ps ; ... c`.
fn device_attributes(buf: &[u8]) -> Option<usize> {
    (0..buf.len()).find(|&i| {
        let Some(rest) = buf[i..].strip_prefix(b"\x1b[?") else {
            return false;
        };
        let params = rest
            .iter()
            .take_while(|b| b.is_ascii_digit() || **b == b';')
            .count();
        rest.get(params) == Some(&b'c')
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(seq: &str) -> Vec<(String, String)> {
        let body = seq
            .strip_prefix("\x1b]7501;")
            .and_then(|s| s.strip_suffix("\x1b\\"))
            .expect("framed as OSC 7501 ... ST");
        body.split(':')
            .map(|pair| {
                let (k, v) = pair.split_once('=').expect("key=value");
                (k.to_string(), v.to_string())
            })
            .collect()
    }

    #[test]
    fn encodes_state_and_app() {
        assert_eq!(
            decode(&encode(&Status::working(None))),
            [("state".into(), "working".into()), ("app".into(), "rai".into())]
        );
        assert_eq!(encode(&Status::idle()), "\x1b]7501;state=idle:app=rai\x1b\\");
    }

    #[test]
    fn encodes_msg_as_base64_of_one_clean_line() {
        let pairs = decode(&encode(&Status::working(Some("Goal\tlap\n2 ".into()))));
        let msg = &pairs.iter().find(|(k, _)| k == "msg").unwrap().1;
        let text = String::from_utf8(BASE64_STANDARD.decode(msg).unwrap()).unwrap();
        assert_eq!(text, "Goal lap 2");
        assert!(msg.bytes().all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b)));
    }

    #[test]
    fn leaves_out_empty_msg() {
        let status = Status::working(Some(" \n ".into()));
        assert_eq!(encode(&status), "\x1b]7501;state=working:app=rai\x1b\\");
    }

    #[test]
    fn error_reports_first_line() {
        let status = Status::error("\n  429 Too Many Requests  \nretry later");
        assert_eq!(status.state, State::Error);
        assert_eq!(status.msg.as_deref(), Some("429 Too Many Requests"));
        assert_eq!(Status::error("").msg.as_deref(), Some("Generation failed"));
    }

    #[test]
    fn truncates_msg_at_char_boundary() {
        let long = "é".repeat(MAX_MSG_BYTES);
        let msg = clean(&long);
        assert!(msg.len() <= MAX_MSG_BYTES);
        assert!(msg.chars().all(|c| c == 'é'));
        assert!(encode(&Status::working(Some(long))).len() < 4096);
    }

    #[test]
    fn detects_reply_before_device_attributes() {
        assert_eq!(answered(b""), None);
        assert_eq!(answered(b"\x1b]7501;?\x1b\\"), None);
        assert_eq!(answered(b"\x1b]7501;?\x1b\\\x1b[?62;22"), None);
        assert_eq!(answered(b"\x1b]7501;?\x1b\\\x1b[?62;22c"), Some(true));
        assert_eq!(
            answered(b"\x1b]7501;?:states=idle,working,done,blocked,error\x07\x1b[?1;2c"),
            Some(true)
        );
        assert_eq!(answered(b"\x1b[?62;4c"), Some(false));
        assert_eq!(answered(b"x\x1b[?c\x1b]7501;?\x1b\\"), Some(false));
    }
}
