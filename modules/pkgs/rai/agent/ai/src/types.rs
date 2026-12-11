use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Thinking {
    Off,
    Minimal,
    Low,
    #[default]
    Medium,
    High,
    Xhigh,
    Max,
}

serde_plain::derive_display_from_serialize!(Thinking);
serde_plain::derive_fromstr_from_deserialize!(Thinking);

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    Stop,
    Length,
    ToolUse,
    Error,
    Aborted,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Tool {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Daybreak {
    Blue,
    Red,
}

serde_plain::derive_display_from_serialize!(Daybreak);
serde_plain::derive_fromstr_from_deserialize!(Daybreak);

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelInfo {
    pub provider: String,
    pub api: String,
    pub model: String,
    pub context_window: u64,
    pub thinking_levels: Vec<Thinking>,
}

impl ModelInfo {
    pub fn key(&self) -> String {
        format!("{}/{}", self.provider, self.model)
    }

    pub fn supports_daybreak(&self) -> bool {
        matches!(
            (self.provider.as_str(), self.api.as_str()),
            ("openai-codex", "openai-codex-responses") | ("openai", "openai-responses")
        )
    }

    pub fn reasoning(&self) -> bool {
        self.thinking_levels.iter().any(|l| *l != Thinking::Off)
    }

    pub fn clamp_thinking(&self, level: Thinking) -> Thinking {
        let levels = &self.thinking_levels;
        if levels.contains(&level) {
            return level;
        }
        levels
            .iter()
            .filter(|l| **l > level)
            .min()
            .or_else(|| levels.iter().filter(|l| **l < level).max())
            .copied()
            .unwrap_or(Thinking::Off)
    }

    pub fn next_thinking(&self, current: Thinking) -> Thinking {
        let levels = &self.thinking_levels;
        match levels.iter().position(|l| *l == current) {
            Some(i) => levels[(i + 1) % levels.len()],
            None => self.clamp_thinking(current),
        }
    }
}

pub const INHERIT: &str = "inherit";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum SubagentModel {
    #[default]
    Inherit,
    Model(String),
}

impl SubagentModel {
    pub fn parse(s: &str) -> SubagentModel {
        match s {
            INHERIT => SubagentModel::Inherit,
            key => SubagentModel::Model(key.to_string()),
        }
    }

    pub fn key(&self) -> Option<&str> {
        match self {
            SubagentModel::Inherit => None,
            SubagentModel::Model(key) => Some(key),
        }
    }

    pub fn label(&self) -> &str {
        self.key().unwrap_or(INHERIT)
    }
}

impl From<String> for SubagentModel {
    fn from(s: String) -> SubagentModel {
        SubagentModel::parse(&s)
    }
}

impl From<SubagentModel> for String {
    fn from(m: SubagentModel) -> String {
        m.label().to_string()
    }
}
