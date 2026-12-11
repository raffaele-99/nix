pub mod client;

pub use rai_ai::{
    AssistantMessage, Content, Daybreak, EndpointRow, INHERIT, ModelInfo, OPENROUTER, Pin, PiStop,
    ROUTING_API, StopReason, SubagentModel, Thinking, TokenUsage, ToolCall, UsageCredits,
    UsageInfo, UsageSnapshot, UsageSource, UsageWindow, percentiles, routable,
};
pub use rai_tree::{
    BashResult, Body, ForkKind, Generation, GenerationState, Node, NodeId, NodeKind, NodeStatus,
    NodeSummary, SandboxMode, SpawnRef, ToolResult, ToolState, ToolSummary, TurnPayload, UserBash,
    UserPayload, context_percent, context_used, now_ms, one_line,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClientMsg {
    pub id: u64,
    pub request: Request,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Children { parent: Option<NodeId> },
    Exchange { user_id: NodeId },
    Path { node: NodeId },
    PathSummaries { node: NodeId },
    Node { id: NodeId },
    Subagents { turn: NodeId },
    Search { query: String },
    Attach { session: Option<String> },
    Submit {
        parent: Option<NodeId>,
        text: String,
        #[serde(flatten)]
        launch: LaunchParams,
        #[serde(default)]
        reset: bool,
    },
    GoalStart {
        objective: Option<String>,
        parent: Option<NodeId>,
        generation: Option<String>,
        #[serde(flatten)]
        launch: LaunchParams,
        limit: Option<f64>,
    },
    GoalLastLap { value: Option<bool> },
    GoalLimit { limit: Option<f64> },
    GoalSubagents { subagents: bool },
    GoalLock,
    GoalHandover,
    GoalCancel,
    Abort { generation: String },
    Queue {
        generation: String,
        kind: QueueKind,
        text: String,
    },
    Dequeue { generation: String },
    Endpoints { model: String },
    Usage { model: String },
    Pin { model: String, pin: Pin },
    RefreshPin { model: String },
    Complete { sandbox: String, prefix: String },
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LaunchParams {
    pub sandbox: String,
    pub model: String,
    pub thinking: Thinking,
    pub daybreak: Option<Daybreak>,
    #[serde(default)]
    pub subagent_model: SubagentModel,
    #[serde(default = "default_true")]
    pub subagents: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum QueueKind {
    Steer,
    FollowUp,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Queued {
    pub kind: QueueKind,
    pub text: String,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SandboxState {
    Starting,
    Ready,
    Gone,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SandboxInfo {
    pub id: String,
    pub mode: SandboxMode,
    pub state: SandboxState,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Submitted {
    pub user: Node,
    pub generation: Generation,
    pub notice: Option<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GoalPhase {
    Running,
    LastLap,
    Handover,
    Retrying,
}

impl GoalPhase {
    pub fn label(self) -> Option<&'static str> {
        match self {
            GoalPhase::Running => None,
            GoalPhase::LastLap => Some("last lap"),
            GoalPhase::Handover => Some("handover"),
            GoalPhase::Retrying => Some("retrying"),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct GoalInfo {
    pub objective: String,
    pub lap: u32,
    #[serde(default)]
    pub locked: bool,
    pub phase: GoalPhase,
    pub limit: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EndpointList {
    pub model: String,
    pub rows: Vec<EndpointRow>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CostChange {
    pub model: String,
    pub pin: Pin,
    pub previous: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Completion {
    pub value: String,
    pub dir: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExchangeView {
    pub user_id: NodeId,
    pub chain: Vec<NodeSummary>,
    pub forks: Vec<NodeSummary>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Response {
    Summaries(Vec<NodeSummary>),
    Exchange(ExchangeView),
    Path(Vec<Node>),
    Node(Option<Node>),
    Sandboxes(Vec<SandboxInfo>),
    Submitted(Submitted),
    Endpoints(EndpointList),
    Usage(Option<UsageInfo>),
    PinCost(Option<CostChange>),
    Completions(Vec<Completion>),
    Dequeued(Vec<Queued>),
    Goal(Option<GoalInfo>),
    Ok,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "event", content = "value", rename_all = "snake_case")]
pub enum Event {
    NodeCreated(Node),
    NodeUpdated(Node),
    GenerationStarted(Generation),
    GenerationFinished(Generation),
    SandboxReady(SandboxInfo),
    SandboxGone(SandboxInfo),
    QueueChanged {
        generation: String,
        queue: Vec<Queued>,
    },
    GoalChanged {
        goal: Option<GoalInfo>,
        notice: Option<String>,
    },
    ModelsChanged {
        models: Vec<ModelInfo>,
    },
    Resync,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Hello {
    pub workspace: String,
    pub models: Vec<ModelInfo>,
    pub default_model: String,
    pub generations: Vec<Generation>,
    pub pins: std::collections::HashMap<String, Pin>,
    pub queues: std::collections::HashMap<String, Vec<Queued>>,
    #[serde(default)]
    pub goal: Option<GoalInfo>,
    #[serde(default = "default_true")]
    pub subagents: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMsg {
    Hello(Hello),
    Response {
        id: u64,
        result: Result<Response, String>,
    },
    Event {
        event: Event,
    },
}

pub async fn write_msg<W: AsyncWrite + Unpin, T: Serialize>(
    w: &mut W,
    msg: &T,
) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(msg).map_err(std::io::Error::other)?;
    line.push(b'\n');
    w.write_all(&line).await?;
    w.flush().await
}

pub async fn read_msg<R: AsyncBufRead + Unpin, T: DeserializeOwned>(
    r: &mut R,
    buf: &mut String,
) -> std::io::Result<Option<T>> {
    loop {
        buf.clear();
        if r.read_line(buf).await? == 0 {
            return Ok(None);
        }
        if buf.trim().is_empty() {
            continue;
        }
        return serde_json::from_str(buf)
            .map(Some)
            .map_err(std::io::Error::other);
    }
}
