use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{ModelInfo, StopReason};

static NULL: Value = Value::Null;

#[derive(Clone, Debug, PartialEq)]
pub enum Block<'a> {
    Text(&'a str),
    Thinking { text: &'a str, redacted: bool },
    ToolCall(ToolCall<'a>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub arguments: &'a Value,
    pub error: Option<&'a str>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub total: u64,
    pub cost: f64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(transparent)]
pub struct AssistantMessage(pub Value);

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

impl AssistantMessage {
    pub fn pending(info: &ModelInfo, thinking: &str, timestamp: i64) -> AssistantMessage {
        AssistantMessage(json!({
            "role": "assistant",
            "content": [],
            "api": info.api,
            "provider": info.provider,
            "model": info.model,
            "usage": {
                "input": 0,
                "output": 0,
                "cacheRead": 0,
                "cacheWrite": 0,
                "totalTokens": 0,
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0},
            },
            "stopReason": "pending",
            "thinkingLevel": thinking,
            "timestamp": timestamp,
        }))
    }

    pub fn blocks(&self) -> Vec<Block<'_>> {
        let Some(content) = self.0.get("content").and_then(Value::as_array) else {
            return vec![];
        };
        content
            .iter()
            .filter_map(|b| match str_field(b, "type")? {
                "text" => Some(Block::Text(str_field(b, "text").unwrap_or_default())),
                "thinking" => Some(Block::Thinking {
                    text: str_field(b, "thinking").unwrap_or_default(),
                    redacted: b.get("redacted").and_then(Value::as_bool).unwrap_or(false),
                }),
                "toolCall" => Some(Block::ToolCall(ToolCall {
                    id: str_field(b, "id").unwrap_or_default(),
                    name: str_field(b, "name").unwrap_or_default(),
                    arguments: b.get("arguments").unwrap_or(&NULL),
                    error: str_field(b, "argumentsError"),
                })),
                _ => None,
            })
            .collect()
    }

    pub fn tool_calls(&self) -> Vec<ToolCall<'_>> {
        self.blocks()
            .into_iter()
            .filter_map(|b| match b {
                Block::ToolCall(call) => Some(call),
                _ => None,
            })
            .collect()
    }

    pub fn text(&self) -> String {
        self.blocks()
            .into_iter()
            .filter_map(|b| match b {
                Block::Text(text) => Some(text),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn has_content(&self) -> bool {
        self.blocks().iter().any(|b| match b {
            Block::Text(text) => !text.is_empty(),
            Block::Thinking { text, redacted } => *redacted || !text.is_empty(),
            Block::ToolCall(_) => true,
        })
    }

    pub fn usage(&self) -> Option<Usage> {
        let usage = self.0.get("usage")?;
        let get = |k: &str| usage.get(k).and_then(Value::as_u64).unwrap_or(0);
        let total = get("totalTokens");
        if total == 0 {
            return None;
        }
        Some(Usage {
            input: get("input"),
            output: get("output"),
            cache_read: get("cacheRead"),
            cache_write: get("cacheWrite"),
            total,
            cost: usage
                .get("cost")
                .and_then(|c| c.get("total"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
        })
    }

    pub fn pi_stop_reason(&self) -> Option<&str> {
        str_field(&self.0, "stopReason")
    }

    pub fn stop_reason(&self) -> StopReason {
        StopReason::from_pi(self.pi_stop_reason().unwrap_or_default())
    }

    pub fn error_message(&self) -> Option<&str> {
        str_field(&self.0, "errorMessage")
    }

    pub fn thinking_level(&self) -> Option<&str> {
        str_field(&self.0, "thinkingLevel")
    }

    pub fn is_replayable(&self) -> bool {
        !matches!(
            self.pi_stop_reason(),
            None | Some("pending" | "error" | "aborted")
        )
    }

    pub fn set_stop_reason(&mut self, reason: &str) {
        if let Some(obj) = self.0.as_object_mut() {
            obj.insert("stopReason".to_string(), json!(reason));
        }
    }

    pub fn mark_aborted(&mut self) {
        self.set_stop_reason("aborted");
    }
}
