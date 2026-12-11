use async_trait::async_trait;
use rai_ai::Tool;
use rai_tree::ToolResult;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::{ToolEnd, ToolOutput, parse_args};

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
    async fn spawn(&self, task: Task<'_>, cancel: CancellationToken) -> ToolOutput;
}

#[derive(Deserialize)]
struct Args {
    prompt: String,
    #[serde(default)]
    fork: Option<bool>,
}

pub async fn run(
    spawner: Option<&dyn Spawner>,
    turn_id: &str,
    call_id: &str,
    args: &Value,
    cancel: &CancellationToken,
) -> ToolOutput {
    let Some(spawner) = spawner else {
        return (
            ToolResult::new(
                "Subagents are currently disabled. Continue working on your own.",
                true,
            ),
            ToolEnd::Done,
        );
    };
    let args: Args = match parse_args(args) {
        Ok(args) => args,
        Err(result) => return (result, ToolEnd::Done),
    };
    if args.prompt.trim().is_empty() {
        return (
            ToolResult::new("Invalid arguments: \"prompt\" must not be empty", true),
            ToolEnd::Done,
        );
    }
    let task = Task {
        turn_id,
        call_id,
        prompt: &args.prompt,
        fork: args.fork.unwrap_or(false),
    };
    spawner.spawn(task, cancel.child_token()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn disabled_subagent_returns_rejection_message() {
        let cancel = CancellationToken::new();
        let (result, end) = run(None, "turn", "call", &json!({ "prompt": "hi" }), &cancel).await;
        assert_eq!(end, ToolEnd::Done);
        assert!(result.is_error);
        assert_eq!(
            result.content,
            "Subagents are currently disabled. Continue working on your own."
        );
    }
}
