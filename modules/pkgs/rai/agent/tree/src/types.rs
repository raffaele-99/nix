use std::collections::BTreeMap;

use rai_ai::{AssistantMessage, Block, StopReason, ToolCall};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub type NodeId = String;

pub const ABORTED_RESULT: &str = "aborted";
pub const SUBAGENT_TOOL: &str = "subagent";
const FORK_SELF_RESULT: &str = "Forked into a subagent.";
const FORK_SIBLING_RESULT: &str = "Running in a separate subagent.";
const FORK_PENDING_RESULT: &str = "Not yet run.";

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    User,
    Turn,
}

impl NodeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            NodeKind::User => "user",
            NodeKind::Turn => "turn",
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NodeStatus {
    Complete,
    Streaming,
    RunningTools,
    Error,
    Aborted,
}

impl NodeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            NodeStatus::Complete => "complete",
            NodeStatus::Streaming => "streaming",
            NodeStatus::RunningTools => "running_tools",
            NodeStatus::Error => "error",
            NodeStatus::Aborted => "aborted",
        }
    }

    pub fn parse(s: &str) -> Option<NodeStatus> {
        Some(match s {
            "complete" => NodeStatus::Complete,
            "streaming" => NodeStatus::Streaming,
            "running_tools" => NodeStatus::RunningTools,
            "error" => NodeStatus::Error,
            "aborted" => NodeStatus::Aborted,
            _ => return None,
        })
    }

    pub fn is_running(self) -> bool {
        matches!(self, NodeStatus::Streaming | NodeStatus::RunningTools)
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ForkKind {
    Tail,
    Interior,
}

impl ForkKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ForkKind::Tail => "tail",
            ForkKind::Interior => "interior",
        }
    }

    pub fn parse(s: &str) -> Option<ForkKind> {
        match s {
            "tail" => Some(ForkKind::Tail),
            "interior" => Some(ForkKind::Interior),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct UserPayload {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bash: Option<UserBash>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reset: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct UserBash {
    pub command: String,
    pub exclude: bool,
    #[serde(default)]
    pub result: Option<BashResult>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BashResult {
    pub output: String,
    pub exit_code: Option<i32>,
    pub cancelled: bool,
    pub truncated: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
}

impl BashResult {
    pub fn failed(&self) -> bool {
        self.cancelled || self.error.is_some() || self.exit_code.is_some_and(|c| c != 0)
    }
}

impl UserBash {
    pub fn parse(text: &str) -> Option<UserBash> {
        let text = text.trim();
        let (rest, exclude) = match text.strip_prefix("!!") {
            Some(rest) => (rest, true),
            None => (text.strip_prefix('!')?, false),
        };
        let command = rest.trim();
        (!command.is_empty()).then(|| UserBash {
            command: command.to_string(),
            exclude,
            result: None,
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ToolResult {
    pub content: String,
    pub is_error: bool,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<NodeId>,
}

impl ToolResult {
    pub fn new(content: impl Into<String>, is_error: bool) -> ToolResult {
        ToolResult {
            content: content.into(),
            is_error,
            duration_ms: None,
            subagent: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SpawnRef {
    pub turn_id: NodeId,
    pub call_id: String,
    #[serde(default)]
    pub fork: bool,
}

pub fn fork_directive(prompt: &str) -> String {
    format!(
        "You are now a forked subagent. The conversation above is context only. You cannot ask \
        questions, and the delegating agent sees only your final reply. Unless stated otherwise, \
        reply with a single paragraph upon completion.\n\nTask:\n{prompt}"
    )
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TurnPayload {
    pub message: AssistantMessage,
    #[serde(default)]
    pub tool_results: BTreeMap<String, ToolResult>,
    #[serde(default)]
    pub error: Option<String>,
}

impl TurnPayload {
    pub fn tool_calls(&self) -> Vec<ToolCall<'_>> {
        self.message.tool_calls()
    }

    pub fn text(&self) -> String {
        self.message.text()
    }

    pub fn fill_missing_results(&mut self) {
        let missing: Vec<String> = self
            .tool_calls()
            .iter()
            .filter(|c| !self.tool_results.contains_key(c.id))
            .map(|c| c.id.to_string())
            .collect();
        for id in missing {
            self.tool_results
                .insert(id, ToolResult::new(ABORTED_RESULT, true));
        }
    }

    pub fn freeze_for_fork(&mut self, call_id: &str) {
        let calls: Vec<(String, bool)> = self
            .tool_calls()
            .iter()
            .map(|c| (c.id.to_string(), c.name == SUBAGENT_TOOL))
            .collect();
        let Some(pos) = calls.iter().position(|(id, _)| id == call_id) else {
            return;
        };
        let start = calls[..pos]
            .iter()
            .rposition(|(_, subagent)| !subagent)
            .map_or(0, |i| i + 1);
        let end = calls[pos..]
            .iter()
            .position(|(_, subagent)| !subagent)
            .map_or(calls.len(), |i| pos + i);
        for (i, (id, _)) in calls.into_iter().enumerate().skip(start) {
            let content = match i {
                i if i == pos => FORK_SELF_RESULT,
                i if i < end => FORK_SIBLING_RESULT,
                _ => FORK_PENDING_RESULT,
            };
            self.tool_results.insert(id, ToolResult::new(content, false));
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
pub enum Body {
    User(UserPayload),
    Turn(TurnPayload),
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Node {
    pub id: NodeId,
    pub parent_id: Option<NodeId>,
    pub body: Body,
    pub status: NodeStatus,
    pub stop_reason: Option<StopReason>,
    pub exchange_root_id: NodeId,
    pub fork_kind: Option<ForkKind>,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawned_by: Option<SpawnRef>,
}

impl Node {
    pub fn kind(&self) -> NodeKind {
        match self.body {
            Body::User(_) => NodeKind::User,
            Body::Turn(_) => NodeKind::Turn,
        }
    }

    pub fn turn(&self) -> Option<&TurnPayload> {
        match &self.body {
            Body::Turn(t) => Some(t),
            Body::User(_) => None,
        }
    }

    pub fn turn_mut(&mut self) -> Option<&mut TurnPayload> {
        match &mut self.body {
            Body::Turn(t) => Some(t),
            Body::User(_) => None,
        }
    }

    pub fn user(&self) -> Option<&UserPayload> {
        match &self.body {
            Body::User(u) => Some(u),
            Body::Turn(_) => None,
        }
    }

    pub fn is_reset(&self) -> bool {
        self.user().is_some_and(|u| u.reset)
    }

    pub fn user_text(&self) -> Option<&str> {
        match &self.body {
            Body::User(u) => Some(&u.text),
            Body::Turn(_) => None,
        }
    }

    pub fn user_bash(&self) -> Option<&UserBash> {
        match &self.body {
            Body::User(u) => u.bash.as_ref(),
            Body::Turn(_) => None,
        }
    }

    pub fn user_bash_mut(&mut self) -> Option<&mut UserBash> {
        match &mut self.body {
            Body::User(u) => u.bash.as_mut(),
            Body::Turn(_) => None,
        }
    }

    pub fn search_text(&self) -> String {
        match &self.body {
            Body::User(u) => u.text.clone(),
            Body::Turn(t) => {
                let mut parts = vec![t.text()];
                for call in t.tool_calls() {
                    parts.push(tool_label(call.name, call.arguments, usize::MAX));
                }
                parts.join("\n")
            }
        }
    }

    pub fn summary(&self) -> NodeSummary {
        let (label, reasoning, error, tools) = match &self.body {
            Body::User(u) => {
                let tools = u
                    .bash
                    .iter()
                    .map(|b| ToolSummary {
                        label: format!("bash {}", one_line(&b.command, 60)),
                        state: match &b.result {
                            Some(r) if r.failed() => ToolState::Error,
                            Some(_) => ToolState::Ok,
                            None => ToolState::Pending,
                        },
                    })
                    .collect();
                (one_line(&u.text, 200), None, None, tools)
            }
            Body::Turn(t) => {
                let text = t.text();
                let blocks = t.message.blocks();
                let has_text = !text.trim().is_empty();
                let label = if has_text {
                    one_line(&text, 200)
                } else if blocks.iter().any(|b| {
                    matches!(b, Block::Thinking { text, redacted } if *redacted || !text.trim().is_empty())
                }) {
                    "(thinking)".to_string()
                } else {
                    String::new()
                };
                let reasoning = if has_text {
                    None
                } else {
                    blocks.iter().find_map(|b| match b {
                        Block::Thinking { text, .. } => text
                            .lines()
                            .map(str::trim)
                            .find(|l| !l.is_empty())
                            .map(|l| one_line(l, 200)),
                        _ => None,
                    })
                };
                let tools = t
                    .tool_calls()
                    .iter()
                    .map(|c| ToolSummary {
                        label: tool_label(c.name, c.arguments, 60),
                        state: match t.tool_results.get(c.id) {
                            Some(r) if r.is_error => ToolState::Error,
                            Some(_) => ToolState::Ok,
                            None => ToolState::Pending,
                        },
                    })
                    .collect();
                (label, reasoning, t.error.clone(), tools)
            }
        };

        NodeSummary {
            id: self.id.clone(),
            parent_id: self.parent_id.clone(),
            kind: self.kind(),
            status: self.status,
            stop_reason: self.stop_reason,
            exchange_root_id: self.exchange_root_id.clone(),
            fork_kind: self.fork_kind,
            created_at: self.created_at,
            spawned_by: self.spawned_by.clone(),
            label,
            reasoning,
            error,
            tools,
        }
    }

    pub fn mark_aborted(&mut self) {
        let streaming = self.status == NodeStatus::Streaming;
        if let Some(turn) = self.turn_mut() {
            if streaming {
                turn.message.mark_aborted();
            }
            turn.fill_missing_results();
        }
        self.status = NodeStatus::Aborted;
        self.stop_reason = Some(StopReason::Aborted);
    }

    pub fn is_clean_end(&self) -> bool {
        match &self.body {
            Body::User(u) => u.bash.as_ref().is_some_and(|b| b.result.is_some()),
            Body::Turn(_) => {
                self.status == NodeStatus::Complete && self.stop_reason == Some(StopReason::Stop)
            }
        }
    }
}

pub fn context_used(path: &[Node]) -> u64 {
    for node in path.iter().rev() {
        if node.is_reset() {
            return 0;
        }
        if let Some(t) = node.turn()
            && !matches!(t.message.pi_stop_reason(), Some("aborted" | "error"))
            && let Some(usage) = t.message.usage()
        {
            return usage.total;
        }
    }
    0
}

pub fn context_percent(used: u64, window: u64) -> Option<f64> {
    (window > 0).then(|| used as f64 * 100.0 / window as f64)
}

pub fn tool_label(name: &str, arguments: &Value, max: usize) -> String {
    if name == "bash"
        && let Some(command) = arguments.get("command").and_then(Value::as_str)
    {
        return format!("bash {}", one_line(command, max));
    }
    if name == SUBAGENT_TOOL
        && let Some(prompt) = arguments.get("prompt").and_then(Value::as_str)
    {
        let label = match arguments.get("fork").and_then(Value::as_bool) {
            Some(true) => "subagent (fork)",
            _ => "subagent",
        };
        return format!("{label} {}", one_line(prompt, max));
    }
    name.to_string()
}

pub fn one_line(text: &str, max: usize) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() <= max {
        joined
    } else {
        let mut s: String = joined.chars().take(max.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ToolState {
    Pending,
    Ok,
    Error,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ToolSummary {
    pub label: String,
    pub state: ToolState,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct NodeSummary {
    pub id: NodeId,
    pub parent_id: Option<NodeId>,
    pub kind: NodeKind,
    pub status: NodeStatus,
    pub stop_reason: Option<StopReason>,
    pub exchange_root_id: NodeId,
    pub fork_kind: Option<ForkKind>,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawned_by: Option<SpawnRef>,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    pub error: Option<String>,
    pub tools: Vec<ToolSummary>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GenerationState {
    Running,
    Done,
    Error,
    Aborted,
    Interrupted,
}

impl GenerationState {
    pub fn as_str(self) -> &'static str {
        match self {
            GenerationState::Running => "running",
            GenerationState::Done => "done",
            GenerationState::Error => "error",
            GenerationState::Aborted => "aborted",
            GenerationState::Interrupted => "interrupted",
        }
    }

    pub fn parse(s: &str) -> Option<GenerationState> {
        Some(match s {
            "running" => GenerationState::Running,
            "done" => GenerationState::Done,
            "error" => GenerationState::Error,
            "aborted" => GenerationState::Aborted,
            "interrupted" => GenerationState::Interrupted,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum SandboxMode {
    Ro,
    Rw,
    RwGit,
    Session,
    None,
}

impl SandboxMode {
    pub fn as_str(self) -> &'static str {
        match self {
            SandboxMode::Ro => "ro",
            SandboxMode::Rw => "rw",
            SandboxMode::RwGit => "rw_git",
            SandboxMode::Session => "session",
            SandboxMode::None => "none",
        }
    }

    pub fn parse(s: &str) -> Option<SandboxMode> {
        Some(match s {
            "ro" => SandboxMode::Ro,
            "rw" => SandboxMode::Rw,
            "rw_git" => SandboxMode::RwGit,
            "session" => SandboxMode::Session,
            "none" => SandboxMode::None,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            SandboxMode::Ro => "ro",
            SandboxMode::Rw => "rw",
            SandboxMode::RwGit => "rw+git",
            SandboxMode::Session => "session",
            SandboxMode::None => "no sandbox",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Generation {
    pub id: String,
    pub root_user_id: NodeId,
    pub leaf_node_id: NodeId,
    pub state: GenerationState,
    pub model: String,
    pub sandbox_id: String,
    pub sandbox_mode: SandboxMode,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub error: Option<String>,
}
