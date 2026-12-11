pub mod bash;
pub mod goal;
pub mod task;
pub mod truncate;
pub mod web_search;

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use futures::{StreamExt, stream::FuturesUnordered};
use rai_ai::{
    AssistantMessage, Bridge, Daybreak, ModelInfo, PiStop, StopReason, StreamEvent, StreamRequest,
    Thinking, Tool,
};
use rai_sandbox::Sandbox;
use rai_tree::{
    ABORTED_RESULT, Body, Node, NodeId, NodeStatus, ToolResult, TurnPayload, new_id, now_ms,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

const FLUSH_INTERVAL: Duration = Duration::from_millis(100);
const ABORT_GRACE: Duration = Duration::from_secs(10);

pub const SANDBOX_GONE: &str = "sandbox exited";

#[async_trait]
pub trait Host: Send + Sync {
    async fn path(&self, leaf: &str) -> Result<Vec<Node>, String>;
    async fn insert_turn(&self, node: &Node) -> Result<(), String>;
    async fn update_turn(&self, node: &Node) -> Result<(), String>;
    fn publish_turn(&self, node: &Node);
    fn steer_pending(&self) -> bool;
    fn turn_end(&self, node: &Node) -> TurnEnd;
    fn goal_active(&self) -> bool;
    fn goal_complete(&self) -> Result<(), &'static str>;
    fn spawner(&self) -> Option<&dyn task::Spawner>;
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Done,
    TurnLimit(usize),
    Aborted,
    SandboxGone,
    Error(String),
}

impl Outcome {
    pub fn error(&self) -> Option<String> {
        match self {
            Outcome::Done | Outcome::Aborted => None,
            Outcome::TurnLimit(turns) => Some(format!("Turn limit of {turns} reached")),
            Outcome::SandboxGone => Some(SANDBOX_GONE.to_string()),
            Outcome::Error(e) => Some(e.clone()),
        }
    }
}

pub struct RunEnd {
    pub outcome: Outcome,
    pub leaf: NodeId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnEnd {
    Continue,
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ToolEnd {
    Done,
    Aborted,
    SandboxGone,
}

pub type ToolOutput = (ToolResult, ToolEnd);

fn parse_args<T: DeserializeOwned>(args: &Value) -> Result<T, ToolResult> {
    if let Value::String(raw) = args {
        return Err(ToolResult::new(
            format!("Invalid JSON arguments: {raw}"),
            true,
        ));
    }
    serde_json::from_value(args.clone())
        .map_err(|e| ToolResult::new(format!("Invalid arguments: {e}"), true))
}

#[derive(Clone, Debug, Default)]
pub struct Tools {
    pub bash: bool,
    pub web_search: Option<PathBuf>,
    pub task: bool,
}

impl Tools {
    fn definitions(&self, goal: bool, task: bool) -> Vec<Tool> {
        let mut tools = vec![];
        if self.bash {
            tools.push(bash::tool());
        }
        if self.web_search.is_some() {
            tools.push(web_search::tool());
        }
        if self.task && task {
            tools.push(task::tool());
        }
        if goal {
            tools.push(goal::tool());
        }
        tools
    }
}

#[derive(Clone)]
pub struct ModelLaunch {
    pub model: ModelInfo,
    pub thinking: Thinking,
    pub pin: Option<String>,
    pub daybreak: Option<Daybreak>,
}

pub struct Agent {
    pub max_turns: usize,
    pub tools: Tools,
}

#[derive(Clone, Copy)]
pub struct RunContext<'a> {
    pub host: &'a dyn Host,
    pub sandbox: &'a dyn Sandbox,
    pub bridge: &'a Bridge,
    pub model: &'a ModelLaunch,
    pub system_prompt: &'a str,
    pub cancel: &'a CancellationToken,
}

struct Call {
    id: String,
    name: String,
    arguments: Value,
    error: Option<String>,
}

enum StreamEnd {
    Finished(StopReason),
    Aborted,
    Error(String),
}

fn build_messages(path: &[Node]) -> Vec<Value> {
    let mut messages = vec![];
    for node in path {
        match &node.body {
            Body::User(u) => {
                let text = match &u.bash {
                    Some(bash) if bash.exclude => continue,
                    Some(bash) => bash::context(bash),
                    None => u.text.clone(),
                };
                messages.push(json!({
                    "role": "user",
                    "content": text,
                    "timestamp": node.created_at,
                }));
            }
            Body::Turn(t) => {
                if !t.message.is_replayable() {
                    continue;
                }
                messages.push(json!(t.message));
                for call in t.message.tool_calls() {
                    let (content, is_error) = match t.tool_results.get(&call.id) {
                        Some(r) => (r.content.as_str(), r.is_error),
                        None => (ABORTED_RESULT, true),
                    };
                    messages.push(json!({
                        "role": "toolResult",
                        "toolCallId": call.id,
                        "toolName": call.name,
                        "content": [{"type": "text", "text": content}],
                        "isError": is_error,
                        "timestamp": node.created_at,
                    }));
                }
            }
        }
    }
    messages
}

fn turn(node: &mut Node) -> &mut TurnPayload {
    node.turn_mut().expect("turn node")
}

async fn end(host: &dyn Host, node: &mut Node, outcome: Outcome) -> Result<Outcome, String> {
    let (status, stop) = match outcome {
        Outcome::Aborted => (NodeStatus::Aborted, StopReason::Aborted),
        _ => (NodeStatus::Error, StopReason::Error),
    };
    node.status = status;
    node.stop_reason = Some(stop);
    let t = turn(node);
    t.fill_missing_results();
    if let Some(error) = outcome.error() {
        t.error = Some(error);
    }
    host.update_turn(node).await?;
    Ok(outcome)
}

impl Agent {
    pub async fn run(&self, ctx: RunContext<'_>, user_id: &str) -> RunEnd {
        let mut leaf = user_id.to_string();
        let outcome = self
            .run_inner(&ctx, &mut leaf)
            .await
            .unwrap_or_else(Outcome::Error);
        RunEnd { outcome, leaf }
    }

    async fn run_inner(&self, ctx: &RunContext<'_>, leaf: &mut NodeId) -> Result<Outcome, String> {
        let RunContext {
            host,
            model,
            system_prompt,
            cancel,
            ..
        } = *ctx;

        for _ in 0..self.max_turns {
            if cancel.is_cancelled() {
                return Ok(Outcome::Aborted);
            }

            let path = host.path(leaf).await?;
            let (Some(root), Some(last)) = (path.first(), path.last()) else {
                return Err(format!("node {leaf} not found"));
            };
            let session_id = root.id.clone();
            let exchange_root_id = last.exchange_root_id.clone();

            let context = json!({
                "systemPrompt": system_prompt,
                "messages": build_messages(&path),
                "tools": self.tools.definitions(host.goal_active(), host.spawner().is_some()),
            });

            let mut node = Node {
                id: new_id(),
                parent_id: Some(leaf.clone()),
                body: Body::Turn(TurnPayload {
                    message: AssistantMessage::pending(&model.model, model.thinking, now_ms()),
                    tool_results: Default::default(),
                    error: None,
                }),
                status: NodeStatus::Streaming,
                stop_reason: None,
                exchange_root_id,
                fork_kind: None,
                created_at: now_ms(),
                spawned_by: None,
            };
            host.insert_turn(&node).await?;
            *leaf = node.id.clone();

            let stop = match self
                .stream_turn(ctx, context, &session_id, &mut node)
                .await?
            {
                StreamEnd::Finished(stop) => stop,
                StreamEnd::Aborted => return end(host, &mut node, Outcome::Aborted).await,
                StreamEnd::Error(e) => return end(host, &mut node, Outcome::Error(e)).await,
            };

            let calls: Vec<Call> = turn(&mut node)
                .message
                .tool_calls()
                .map(|c| Call {
                    id: c.id.clone(),
                    name: c.name.clone(),
                    arguments: c.arguments.clone(),
                    error: c.arguments_error.clone(),
                })
                .collect();

            if calls.is_empty() {
                node.status = NodeStatus::Complete;
                node.stop_reason = Some(stop);
                host.update_turn(&node).await?;
                host.turn_end(&node);
                return Ok(Outcome::Done);
            }

            node.status = NodeStatus::RunningTools;
            node.stop_reason = Some(StopReason::ToolUse);
            host.update_turn(&node).await?;

            let mut rest = calls.as_slice();
            while !rest.is_empty() {
                if cancel.is_cancelled() {
                    return end(host, &mut node, Outcome::Aborted).await;
                }

                let len = match rest[0].name == task::NAME {
                    true => rest.iter().take_while(|c| c.name == task::NAME).count(),
                    false => 1,
                };
                let (batch, tail) = rest.split_at(len);
                rest = tail;

                match self.run_batch(ctx, &mut node, batch).await? {
                    ToolEnd::Done => {}
                    ToolEnd::Aborted => return end(host, &mut node, Outcome::Aborted).await,
                    ToolEnd::SandboxGone => {
                        return end(host, &mut node, Outcome::SandboxGone).await;
                    }
                }
            }

            node.status = NodeStatus::Complete;
            host.update_turn(&node).await?;

            if host.turn_end(&node) == TurnEnd::Stop || host.steer_pending() {
                return Ok(Outcome::Done);
            }
        }
        Ok(Outcome::TurnLimit(self.max_turns))
    }

    async fn stream_turn(
        &self,
        ctx: &RunContext<'_>,
        context: Value,
        session_id: &str,
        node: &mut Node,
    ) -> Result<StreamEnd, String> {
        let RunContext {
            host,
            bridge,
            model,
            cancel,
            ..
        } = *ctx;

        let key = model.model.key();
        let request = StreamRequest {
            model: &key,
            context,
            reasoning: model.thinking,
            session_id,
            pin: model.pin.as_deref(),
            daybreak: model.daybreak,
        };
        let mut stream = match bridge.stream(request).await {
            Ok(stream) => stream,
            Err(e) => {
                turn(node).message.stop_reason = PiStop::Error;
                return Ok(StreamEnd::Error(e));
            }
        };

        let mut tick = tokio::time::interval(FLUSH_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut dirty = false;
        let mut abort_deadline: Option<tokio::time::Instant> = None;

        loop {
            let deadline = abort_deadline.unwrap_or_else(tokio::time::Instant::now);
            tokio::select! {
                _ = cancel.cancelled(), if abort_deadline.is_none() => {
                    stream.abort();
                    abort_deadline = Some(tokio::time::Instant::now() + ABORT_GRACE);
                }
                _ = tokio::time::sleep_until(deadline), if abort_deadline.is_some() => {
                    turn(node).message.stop_reason = PiStop::Aborted;
                    return Ok(StreamEnd::Aborted);
                }
                ev = stream.events.recv() => match ev {
                    Some(StreamEvent::Partial(message)) => {
                        turn(node).message = message;
                        host.publish_turn(node);
                        dirty = true;
                    }
                    Some(StreamEvent::Done(message)) => {
                        turn(node).message = message;
                        break;
                    }
                    Some(StreamEvent::Failed(e)) => {
                        turn(node).message.stop_reason = PiStop::Error;
                        return Ok(StreamEnd::Error(e));
                    }
                    None => {
                        turn(node).message.stop_reason = PiStop::Error;
                        return Ok(StreamEnd::Error("pi bridge closed the stream".to_string()));
                    }
                },
                _ = tick.tick(), if dirty => {
                    host.update_turn(node).await?;
                    dirty = false;
                }
            }
        }

        let message = &turn(node).message;
        Ok(match StopReason::from(message.stop_reason) {
            StopReason::Aborted => StreamEnd::Aborted,
            StopReason::Error => StreamEnd::Error(
                message
                    .error_message
                    .clone()
                    .unwrap_or_else(|| "The provider stopped the response".to_string()),
            ),
            stop => StreamEnd::Finished(stop),
        })
    }

    async fn run_batch(
        &self,
        ctx: &RunContext<'_>,
        node: &mut Node,
        batch: &[Call],
    ) -> Result<ToolEnd, String> {
        let turn_id = node.id.clone();
        let mut pending: FuturesUnordered<_> = batch
            .iter()
            .map(|call| {
                let turn_id = &turn_id;
                async move {
                    let started = Instant::now();
                    let (mut result, end) = self.run_tool(ctx, turn_id, call).await;
                    result.duration_ms = Some(started.elapsed().as_millis() as u64);
                    (call.id.clone(), result, end)
                }
            })
            .collect();

        let mut worst = ToolEnd::Done;
        while let Some((id, result, end)) = pending.next().await {
            turn(node).tool_results.insert(id, result);
            worst = worst.max(end);
            if end == ToolEnd::Done {
                ctx.host.update_turn(node).await?;
            }
        }
        Ok(worst)
    }

    async fn run_tool(&self, ctx: &RunContext<'_>, turn_id: &str, call: &Call) -> ToolOutput {
        if let Some(error) = &call.error {
            return (ToolResult::new(error.clone(), true), ToolEnd::Done);
        }
        let RunContext {
            host,
            sandbox,
            cancel,
            ..
        } = *ctx;
        let args = &call.arguments;
        match call.name.as_str() {
            bash::NAME if self.tools.bash => bash::run(sandbox, args, cancel).await,
            web_search::NAME if let Some(bx) = &self.tools.web_search => {
                web_search::run(bx, args, cancel).await
            }
            task::NAME if self.tools.task => {
                task::run(host.spawner(), turn_id, &call.id, args, cancel).await
            }
            goal::NAME if host.goal_active() => {
                let result = match host.goal_complete() {
                    Ok(()) => ToolResult::new(goal::RESULT, false),
                    Err(message) => ToolResult::new(message, true),
                };
                (result, ToolEnd::Done)
            }
            other => (
                ToolResult::new(format!("Unknown tool: {other}"), true),
                ToolEnd::Done,
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subagent_tool_requires_both_server_and_spawner() {
        let tools = Tools {
            bash: true,
            web_search: None,
            task: true,
        };
        let has_task = |enabled: bool| {
            tools
                .definitions(false, enabled)
                .iter()
                .any(|t| t.name == task::NAME)
        };
        assert!(has_task(true));
        assert!(!has_task(false));

        let disabled = Tools {
            task: false,
            ..tools
        };
        assert!(!disabled.definitions(false, true).iter().any(|t| t.name == task::NAME));
    }
}
