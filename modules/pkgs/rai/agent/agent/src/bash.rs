use std::time::Instant;

use rai_ai::Tool;
use rai_sandbox::{ExecRequest, ExecStatus, Sandbox};
use rai_tree::{BashResult, ToolResult, UserBash};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::{
    SANDBOX_GONE, ToolEnd, ToolOutput, parse_args,
    truncate::{self, MAX_BYTES, MAX_LINES},
};

pub const NAME: &str = "bash";
const DEFAULT_TIMEOUT: f64 = 10.0;
const MAX_TIMEOUT: f64 = 60.0;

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

#[derive(Deserialize)]
struct Args {
    command: String,
    timeout: Option<f64>,
}

pub async fn run(sandbox: &dyn Sandbox, args: &Value, cancel: &CancellationToken) -> ToolOutput {
    let args: Args = match parse_args(args) {
        Ok(args) => args,
        Err(result) => return (result, ToolEnd::Done),
    };
    let timeout = args
        .timeout
        .filter(|t| *t > 0.0)
        .map_or(DEFAULT_TIMEOUT, |t| t.min(MAX_TIMEOUT));
    let (result, end) = exec(sandbox, &args.command, Some(timeout), cancel).await;
    (ToolResult::new(render(&result), is_error(&result)), end)
}

pub async fn exec(
    sandbox: &dyn Sandbox,
    command: &str,
    timeout: Option<f64>,
    cancel: &CancellationToken,
) -> (BashResult, ToolEnd) {
    let started = Instant::now();
    let request = ExecRequest {
        command: command.to_string(),
        timeout,
    };
    let out = sandbox.exec(request, cancel.clone()).await;
    let output = truncate::tail(&String::from_utf8_lossy(&out.output));
    let mut result = BashResult {
        output: output.text,
        exit_code: None,
        cancelled: false,
        truncated: output.truncated || out.dropped_bytes > 0,
        error: None,
        duration_ms: Some(started.elapsed().as_millis() as u64),
    };
    let end = match out.status {
        ExecStatus::Exited(code) => {
            result.exit_code = Some(code);
            ToolEnd::Done
        }
        ExecStatus::TimedOut(secs) => {
            result.error = Some(format!("Command timed out after {secs} seconds"));
            ToolEnd::Done
        }
        ExecStatus::Aborted => {
            result.cancelled = true;
            ToolEnd::Aborted
        }
        ExecStatus::Error(message) => {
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

fn is_error(result: &BashResult) -> bool {
    result.cancelled || result.error.is_some() || result.exit_code.is_some_and(|c| c != 0)
}

fn status_note(result: &BashResult) -> Option<String> {
    if result.cancelled {
        return Some("Command aborted".to_string());
    }
    if let Some(error) = &result.error {
        return Some(format!("Error: {error}"));
    }
    result
        .exit_code
        .filter(|c| *c != 0)
        .map(|code| format!("Command exited with code {code}"))
}

fn render(result: &BashResult) -> String {
    let mut text = String::new();
    if result.truncated {
        let shown = result.output.split('\n').count();
        text.push_str(&format!(
            "[Output truncated: showing the last {shown} lines]\n"
        ));
    }
    text.push_str(&result.output);
    match status_note(result) {
        Some(note) => {
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(&note);
        }
        None if text.is_empty() => text.push_str("(no output)"),
        None => {}
    }
    text
}

pub fn context(bash: &UserBash) -> String {
    let body = bash
        .result
        .as_ref()
        .map_or_else(|| "Command aborted".to_string(), render);
    format!("Ran `{}`\n{body}", bash.command)
}
