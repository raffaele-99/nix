use std::time::Instant;

use rai_ai::Tool;
use rai_sandbox::{ExecRequest, ExecStatus, Sandbox};
use rai_tree::{BashResult, ToolResult, UserBash};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::{SANDBOX_GONE, ToolEnd};

pub const NAME: &str = "bash";
pub const DEFAULT_TIMEOUT: f64 = 10.0;
pub const MAX_TIMEOUT: f64 = 60.0;
pub const MAX_LINES: usize = 2000;
pub const MAX_BYTES: usize = 50 * 1024;

pub fn tool() -> Tool {
    Tool {
        name: NAME.to_string(),
        description: format!(
            "Execute a bash command in the current working directory. Returns stdout and stderr. \
            Output is truncated to the last {MAX_LINES} lines or {}KB (whichever is hit first). \
            If no timeout is given, a default of {DEFAULT_TIMEOUT}s is applied. The maximum \
            timeout is {MAX_TIMEOUT}s.",
            MAX_BYTES / 1024
        ),
        parameters: json!({
            "type": "object",
            "properties": {
                "command": {"type": "string", "description": "Bash command to execute"},
                "timeout": {
                    "type": "number",
                    "description": format!("Timeout in seconds (optional, defaults to {DEFAULT_TIMEOUT}s, maximum {MAX_TIMEOUT}s)"),
                },
            },
            "required": ["command"],
        }),
    }
}

fn error(content: impl Into<String>) -> ToolResult {
    ToolResult::new(content, true)
}

pub struct BashOutcome {
    pub result: ToolResult,
    pub end: ToolEnd,
}

pub async fn run(sandbox: &dyn Sandbox, args: &Value, cancel: &CancellationToken) -> BashOutcome {
    let done = |result| BashOutcome {
        result,
        end: ToolEnd::Done,
    };

    if let Value::String(raw) = args {
        return done(error(format!("Invalid JSON arguments: {raw}")));
    }

    let Some(command) = args.get("command").and_then(Value::as_str) else {
        return done(error(
            "Invalid arguments: expected {\"command\": string, \"timeout\"?: number}",
        ));
    };

    let timeout = match args.get("timeout").and_then(Value::as_f64) {
        Some(t) if t > 0.0 => t.min(MAX_TIMEOUT),
        _ => DEFAULT_TIMEOUT,
    };

    exec(sandbox, command, Some(timeout), cancel).await
}

async fn exec(
    sandbox: &dyn Sandbox,
    command: &str,
    timeout: Option<f64>,
    cancel: &CancellationToken,
) -> BashOutcome {
    let out = sandbox
        .exec(
            ExecRequest {
                command: command.to_string(),
                timeout,
            },
            cancel.clone(),
        )
        .await;

    let text = String::from_utf8_lossy(&out.output);
    let mut body = truncate_tail(&text, out.dropped_bytes > 0);

    let (suffix, is_error, end) = match &out.status {
        ExecStatus::Exited(0) => (None, false, ToolEnd::Done),
        ExecStatus::Exited(code) => (
            Some(format!("Command exited with code {code}")),
            true,
            ToolEnd::Done,
        ),
        ExecStatus::TimedOut(_) => (
            Some(format!(
                "Command timed out after {} seconds",
                timeout.unwrap_or_default()
            )),
            true,
            ToolEnd::Done,
        ),
        ExecStatus::Aborted => (Some("Command aborted".to_string()), true, ToolEnd::Aborted),
        ExecStatus::Error(message) => (Some(format!("Error: {message}")), true, ToolEnd::Done),
        ExecStatus::Gone => (
            Some(format!("Error: {SANDBOX_GONE}")),
            true,
            ToolEnd::SandboxGone,
        ),
    };

    if let Some(suffix) = suffix {
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        body.push_str(&suffix);
    } else if body.is_empty() {
        body.push_str("(no output)");
    }

    BashOutcome {
        result: ToolResult::new(body, is_error),
        end,
    }
}

fn truncate_tail(text: &str, already_truncated: bool) -> String {
    let (output, shown, total) = tail(text);
    if shown < total || already_truncated {
        let note = if already_truncated {
            format!("[Output truncated: showing the last {shown} lines]")
        } else {
            format!("[Output truncated: showing the last {shown} of {total} lines]")
        };
        format!("{note}\n{output}")
    } else {
        output
    }
}

fn tail(text: &str) -> (String, usize, usize) {
    let text = text.strip_suffix('\n').unwrap_or(text);
    if text.is_empty() {
        return (String::new(), 0, 0);
    }

    let lines: Vec<&str> = text.split('\n').collect();
    let total = lines.len();

    let mut kept: Vec<&str> = vec![];
    let mut bytes = 0usize;
    let mut partial: Option<String> = None;

    for line in lines.iter().rev() {
        if kept.len() >= MAX_LINES {
            break;
        }
        let cost = line.len() + 1;
        if bytes + cost > MAX_BYTES {
            if kept.is_empty() {
                let mut start = line.len().saturating_sub(MAX_BYTES);
                while !line.is_char_boundary(start) {
                    start += 1;
                }
                partial = Some(line[start..].to_string());
            }
            break;
        }
        bytes += cost;
        kept.push(line);
    }

    let output = match partial {
        Some(p) => p,
        None => {
            kept.reverse();
            kept.join("\n")
        }
    };

    let shown = if output.is_empty() { 0 } else { output.split('\n').count() };
    (output, shown, total)
}

pub async fn run_user(
    sandbox: &dyn Sandbox,
    command: &str,
    cancel: &CancellationToken,
) -> (BashResult, ToolEnd) {
    let started = Instant::now();
    let out = sandbox
        .exec(
            ExecRequest {
                command: command.to_string(),
                timeout: None,
            },
            cancel.clone(),
        )
        .await;

    let text = String::from_utf8_lossy(&out.output);
    let (output, shown, total) = tail(&text);
    let mut result = BashResult {
        output,
        exit_code: None,
        cancelled: false,
        truncated: shown < total || out.dropped_bytes > 0,
        error: None,
        duration_ms: Some(started.elapsed().as_millis() as u64),
    };
    let end = match out.status {
        ExecStatus::Exited(code) => {
            result.exit_code = Some(code);
            ToolEnd::Done
        }
        ExecStatus::Aborted => {
            result.cancelled = true;
            ToolEnd::Aborted
        }
        ExecStatus::TimedOut(message) | ExecStatus::Error(message) => {
            result.error = Some(message);
            ToolEnd::Done
        }
        ExecStatus::Gone => {
            result.error = Some(SANDBOX_GONE.to_string());
            ToolEnd::SandboxGone
        }
    };
    (result, end)
}

pub fn context(bash: &UserBash) -> String {
    let mut text = format!("Ran `{}`\n", bash.command);
    let Some(result) = &bash.result else {
        text.push_str("(no output)\n\n(command cancelled)");
        return text;
    };
    if result.output.is_empty() {
        text.push_str("(no output)");
    } else {
        text.push_str(&format!("```\n{}\n```", result.output));
    }
    if result.cancelled {
        text.push_str("\n\n(command cancelled)");
    } else if let Some(error) = &result.error {
        text.push_str(&format!("\n\nError: {error}"));
    } else if let Some(code) = result.exit_code.filter(|c| *c != 0) {
        text.push_str(&format!("\n\nCommand exited with code {code}"));
    }
    if result.truncated {
        text.push_str("\n\n[Output truncated]");
    }
    text
}
