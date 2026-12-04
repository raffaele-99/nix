use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const THINKING_LEVELS: &[&str] = &["off", "minimal", "low", "medium", "high", "xhigh", "max"];
pub const DEFAULT_THINKING: &str = "medium";

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    Stop,
    Length,
    ToolUse,
    Error,
    Aborted,
}

impl StopReason {
    pub fn as_str(self) -> &'static str {
        match self {
            StopReason::Stop => "stop",
            StopReason::Length => "length",
            StopReason::ToolUse => "tool_use",
            StopReason::Error => "error",
            StopReason::Aborted => "aborted",
        }
    }

    pub fn parse(s: &str) -> Option<StopReason> {
        Some(match s {
            "stop" => StopReason::Stop,
            "length" => StopReason::Length,
            "tool_use" => StopReason::ToolUse,
            "error" => StopReason::Error,
            "aborted" => StopReason::Aborted,
            _ => return None,
        })
    }

    pub fn from_pi(s: &str) -> StopReason {
        match s {
            "stop" => StopReason::Stop,
            "length" => StopReason::Length,
            "toolUse" => StopReason::ToolUse,
            "aborted" => StopReason::Aborted,
            _ => StopReason::Error,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Tool {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

const DAYBREAK_MODELS: &[(&str, &str)] = &[
    ("openai-codex", "openai-codex-responses"),
    ("openai", "openai-responses"),
];

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Daybreak {
    Blue,
    Red,
}

impl Daybreak {
    pub fn as_str(self) -> &'static str {
        match self {
            Daybreak::Blue => "blue",
            Daybreak::Red => "red",
        }
    }

    pub fn parse(s: &str) -> Option<Daybreak> {
        match s {
            "blue" => Some(Daybreak::Blue),
            "red" => Some(Daybreak::Red),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelInfo {
    pub provider: String,
    pub api: String,
    pub model: String,
    pub context_window: u64,
    pub thinking_levels: Vec<String>,
}

impl ModelInfo {
    pub fn key(&self) -> String {
        format!("{}/{}", self.provider, self.model)
    }

    pub fn supports_daybreak(&self) -> bool {
        DAYBREAK_MODELS
            .iter()
            .any(|(provider, api)| self.provider == *provider && self.api == *api)
    }

    pub fn reasoning(&self) -> bool {
        self.thinking_levels.iter().any(|l| l != "off")
    }

    pub fn clamp_thinking(&self, level: &str) -> String {
        let supported = |l: &str| self.thinking_levels.iter().any(|s| s == l);
        if supported(level) {
            return level.to_string();
        }
        let fallback = || {
            self.thinking_levels
                .first()
                .cloned()
                .unwrap_or_else(|| "off".to_string())
        };
        let Some(index) = THINKING_LEVELS.iter().position(|l| *l == level) else {
            return fallback();
        };
        THINKING_LEVELS[index..]
            .iter()
            .chain(THINKING_LEVELS[..index].iter().rev())
            .find(|l| supported(l))
            .map(|l| l.to_string())
            .unwrap_or_else(fallback)
    }

    pub fn next_thinking(&self, current: &str) -> String {
        let levels = &self.thinking_levels;
        match levels.iter().position(|l| l == current) {
            Some(i) => levels[(i + 1) % levels.len()].clone(),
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
