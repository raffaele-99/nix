use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{ModelInfo, StopReason, Thinking};

type Extra = Map<String, Value>;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum PiStop {
    #[default]
    Pending,
    Stop,
    Length,
    ToolUse,
    Error,
    Aborted,
}

impl From<PiStop> for StopReason {
    fn from(stop: PiStop) -> StopReason {
        match stop {
            PiStop::Stop => StopReason::Stop,
            PiStop::Length => StopReason::Length,
            PiStop::ToolUse => StopReason::ToolUse,
            PiStop::Aborted => StopReason::Aborted,
            PiStop::Pending | PiStop::Error => StopReason::Error,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    #[default]
    Assistant,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub arguments: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments_error: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Content {
    Text {
        #[serde(default)]
        text: String,
        #[serde(flatten)]
        extra: Extra,
    },
    Thinking {
        #[serde(default)]
        thinking: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        redacted: bool,
        #[serde(flatten)]
        extra: Extra,
    },
    ToolCall(ToolCall),
    #[serde(untagged)]
    Other(Value),
}

impl Content {
    pub fn has_content(&self) -> bool {
        match self {
            Content::Text { text, .. } => !text.is_empty(),
            Content::Thinking {
                thinking, redacted, ..
            } => *redacted || !thinking.is_empty(),
            Content::ToolCall(_) | Content::Other(_) => true,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Cost {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    pub total: f64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub total_tokens: u64,
    #[serde(default)]
    pub cost: Cost,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AssistantMessage {
    pub role: Role,
    #[serde(default)]
    pub content: Vec<Content>,
    pub api: String,
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub usage: TokenUsage,
    #[serde(default)]
    pub stop_reason: PiStop,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<Thinking>,
    #[serde(default)]
    pub timestamp: i64,
    #[serde(flatten)]
    pub extra: Extra,
}

impl AssistantMessage {
    pub fn pending(info: &ModelInfo, thinking: Thinking, timestamp: i64) -> AssistantMessage {
        AssistantMessage {
            api: info.api.clone(),
            provider: info.provider.clone(),
            model: info.model.clone(),
            thinking_level: Some(thinking),
            timestamp,
            ..AssistantMessage::default()
        }
    }

    pub fn tool_calls(&self) -> impl Iterator<Item = &ToolCall> {
        self.content.iter().filter_map(|c| match c {
            Content::ToolCall(call) => Some(call),
            _ => None,
        })
    }

    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter_map(|c| match c {
                Content::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn has_content(&self) -> bool {
        self.content.iter().any(Content::has_content)
    }

    pub fn usage(&self) -> Option<&TokenUsage> {
        (self.usage.total_tokens > 0).then_some(&self.usage)
    }

    pub fn is_replayable(&self) -> bool {
        !matches!(
            self.stop_reason,
            PiStop::Pending | PiStop::Error | PiStop::Aborted
        )
    }
}
