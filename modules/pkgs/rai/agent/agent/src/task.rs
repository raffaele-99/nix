use async_trait::async_trait;
use rai_ai::Tool;
use rai_tree::ToolResult;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::ToolEnd;

pub const NAME: &str = "subagent";

pub fn tool() -> Tool {
    Tool {
        name: NAME.to_string(),
        description: "Delegate a task to a subagent. The subagent's response will be returned to \
            you."
            .to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "prompt": {
                    "type": "string",
                    "description": "The prompt for the subagent. Must be self-contained unless \
                        `fork` is true.",
                },
                "fork": {
                    "type": "boolean",
                    "description": "If true, the subagent starts with a copy of this \
                        conversation so far, and the prompt can refer to it.",
                },
            },
            "required": ["prompt"],
        }),
    }
}

pub struct Task<'a> {
    pub turn_id: &'a str,
    pub call_id: &'a str,
    pub prompt: &'a str,
    pub fork: bool,
}

#[async_trait]
pub trait Spawner: Send + Sync {
    async fn spawn(&self, task: Task<'_>, cancel: CancellationToken) -> (ToolResult, ToolEnd);
}

pub async fn run(
    spawner: &dyn Spawner,
    turn_id: &str,
    call_id: &str,
    args: &Value,
    cancel: &CancellationToken,
) -> (ToolResult, ToolEnd) {
    if let Value::String(raw) = args {
        return (
            ToolResult::new(format!("Invalid JSON arguments: {raw}"), true),
            ToolEnd::Done,
        );
    }
    let Some(prompt) = args
        .get("prompt")
        .and_then(Value::as_str)
        .filter(|v| !v.trim().is_empty())
    else {
        return (
            ToolResult::new("Invalid arguments: expected {\"prompt\": string}", true),
            ToolEnd::Done,
        );
    };
    let fork = match args.get("fork") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(fork)) => *fork,
        Some(_) => {
            return (
                ToolResult::new("Invalid arguments: expected \"fork\" to be a boolean", true),
                ToolEnd::Done,
            );
        }
    };
    spawner
        .spawn(
            Task {
                turn_id,
                call_id,
                prompt,
                fork,
            },
            cancel.child_token(),
        )
        .await
}
