use std::{path::Path, process::Stdio, time::Duration};

use rai_ai::Tool;
use rai_tree::ToolResult;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::{
    ToolEnd,
    bash::{MAX_BYTES, MAX_LINES},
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

fn result(content: impl Into<String>, is_error: bool) -> ToolResult {
    ToolResult::new(content, is_error)
}

pub async fn run(bx: &Path, args: &Value, cancel: &CancellationToken) -> (ToolResult, ToolEnd) {
    if let Value::String(raw) = args {
        return (
            result(format!("Invalid JSON arguments: {raw}"), true),
            ToolEnd::Done,
        );
    }

    let Some(query) = args.get("query").and_then(Value::as_str) else {
        return (
            result("Invalid arguments: expected {\"query\": string}", true),
            ToolEnd::Done,
        );
    };

    let child = Command::new(bx)
        .args(["context", query, "--max-tokens", MAX_TOKENS])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn();
    let child = match child {
        Ok(child) => child,
        Err(e) => {
            return (
                result(format!("web_search failed: {e}"), true),
                ToolEnd::Done,
            );
        }
    };

    let output = tokio::select! {
        _ = cancel.cancelled() => {
            return (result("Search aborted", true), ToolEnd::Aborted);
        }
        _ = tokio::time::sleep(TIMEOUT) => {
            return (
                result(format!("web_search timed out after {} seconds", TIMEOUT.as_secs()), true),
                ToolEnd::Done,
            );
        }
        output = child.wait_with_output() => output,
    };

    let output = match output {
        Ok(output) => output,
        Err(e) => {
            return (
                result(format!("web_search failed: {e}"), true),
                ToolEnd::Done,
            );
        }
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let message = match stderr.trim() {
            "" => output.status.to_string(),
            s => s.to_string(),
        };
        return (
            result(format!("web_search failed: {message}"), true),
            ToolEnd::Done,
        );
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let body = match truncate_head(&stdout) {
        b if b.is_empty() => "(no results)".to_string(),
        b => b,
    };
    (result(body, false), ToolEnd::Done)
}

fn truncate_head(text: &str) -> String {
    let text = text.strip_suffix('\n').unwrap_or(text);
    let lines: Vec<&str> = text.split('\n').collect();
    let total = lines.len();

    let mut kept: Vec<&str> = vec![];
    let mut bytes = 0usize;
    for line in &lines {
        if kept.len() >= MAX_LINES || bytes + line.len() + 1 > MAX_BYTES {
            break;
        }
        bytes += line.len() + 1;
        kept.push(line);
    }

    let output = kept.join("\n");
    if kept.len() < total {
        format!(
            "{output}\n\n[Output truncated: showing the first {} of {total} lines]",
            kept.len()
        )
    } else {
        output
    }
}
