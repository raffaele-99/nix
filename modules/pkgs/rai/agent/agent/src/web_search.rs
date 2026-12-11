use std::{path::Path, process::Stdio, time::Duration};

use rai_ai::Tool;
use rai_tree::ToolResult;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::{
    ToolEnd, ToolOutput, parse_args,
    truncate::{self, MAX_BYTES, MAX_LINES},
};

pub const NAME: &str = "web_search";
const TIMEOUT: Duration = Duration::from_secs(60);
const MAX_TOKENS: &str = "2048";

pub fn tool() -> Tool {
    Tool {
        name: NAME.to_string(),
        description: format!(
            "Search the web via Brave Search (the 'bx' CLI). Output is JSON, truncated to the \
            first {MAX_LINES} lines or {}KB (whichever is hit first).",
            MAX_BYTES / 1024
        ),
        parameters: json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "The search query"},
            },
            "required": ["query"],
        }),
    }
}

#[derive(Deserialize)]
struct Args {
    query: String,
}

fn failed(message: impl std::fmt::Display) -> ToolOutput {
    (
        ToolResult::new(format!("web_search failed: {message}"), true),
        ToolEnd::Done,
    )
}

pub async fn run(bx: &Path, args: &Value, cancel: &CancellationToken) -> ToolOutput {
    let args: Args = match parse_args(args) {
        Ok(args) => args,
        Err(result) => return (result, ToolEnd::Done),
    };

    let child = Command::new(bx)
        .args(["context", &args.query, "--max-tokens", MAX_TOKENS])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn();
    let child = match child {
        Ok(child) => child,
        Err(e) => return failed(e),
    };

    let output = tokio::select! {
        _ = cancel.cancelled() => {
            return (ToolResult::new("Search aborted", true), ToolEnd::Aborted);
        }
        output = tokio::time::timeout(TIMEOUT, child.wait_with_output()) => output,
    };
    let output = match output {
        Err(_) => {
            return (
                ToolResult::new(
                    format!("web_search timed out after {} seconds", TIMEOUT.as_secs()),
                    true,
                ),
                ToolEnd::Done,
            );
        }
        Ok(Err(e)) => return failed(e),
        Ok(Ok(output)) => output,
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return match stderr.trim() {
            "" => failed(output.status),
            s => failed(s),
        };
    }

    let out = truncate::head(&String::from_utf8_lossy(&output.stdout));
    let body = match (out.text.is_empty(), out.truncated) {
        (true, _) => "(no results)".to_string(),
        (false, true) => format!(
            "{}\n\n[Output truncated: showing the first {} of {} lines]",
            out.text, out.shown, out.total
        ),
        (false, false) => out.text,
    };
    (ToolResult::new(body, false), ToolEnd::Done)
}
