pub mod bash;
pub mod goal;
pub mod task;
pub mod web_search;

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use futures::{StreamExt, stream::FuturesUnordered};
use rai_ai::{
    AssistantMessage, Bridge, Daybreak, ModelInfo, StopReason, StreamEvent, StreamRequest, Tool,
};
use rai_sandbox::Sandbox;
use rai_tree::{
    ABORTED_RESULT, Body, Node, NodeStatus, ToolResult, TurnPayload, new_id, now_ms,
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

const FLUSH_INTERVAL: Duration = Duration::from_millis(100);
const ABORT_GRACE: Duration = Duration::from_secs(10);

#[async_trait]
pub trait TurnStore: Send + Sync {
    async fn path(&self, leaf: &str) -> Result<Vec<Node>, String>;
    async fn insert_turn(&self, node: &Node) -> Result<(), String>;
    async fn update_turn(&self, node: &Node) -> Result<(), String>;
    fn publish_turn(&self, node: &Node);
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Done,
    Steered,
    TurnLimit,
    Aborted,
    Error(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnEnd {
    Continue,
    Stop,
}

pub const SANDBOX_GONE: &str = "sandbox exited";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ToolEnd {
    Done,
    Aborted,
    SandboxGone,
}

#[derive(Clone, Debug, Default)]
pub struct Tools {
    pub bash: bool,
    pub web_search: Option<PathBuf>,
    pub task: bool,
}

impl Tools {
    fn definitions(&self, goal: bool) -> Vec<Tool> {
        let mut tools = vec![];
        if self.bash {
            tools.push(bash::tool());
        }
        if self.web_search.is_some() {
            tools.push(web_search::tool());
        }
        if self.task {
            tools.push(task::tool());
        }
        if goal {
            tools.push(goal::tool());
        }
        tools
    }
}

pub struct Agent {
    pub max_turns: usize,
    pub tools: Tools,
}

#[derive(Clone, Copy)]
pub struct RunContext<'a> {
    pub store: &'a dyn TurnStore,
    pub sandbox: &'a dyn Sandbox,
    pub bridge: &'a Bridge,
    pub model: &'a ModelInfo,
    pub thinking: &'a str,
    pub system_prompt: &'a str,
    pub pin: Option<&'a str>,
    pub daybreak: Option<Daybreak>,
    pub cancel: &'a CancellationToken,
    pub steer_pending: &'a (dyn Fn() -> bool + Sync),
    pub turn_end: &'a (dyn Fn(&Node) -> TurnEnd + Sync),
    pub goal: &'a (dyn Fn() -> bool + Sync),
    pub goal_complete: &'a (dyn Fn() -> Result<(), &'static str> + Sync),
    pub spawner: Option<&'a dyn task::Spawner>,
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

pub fn build_messages(path: &[Node]) -> Vec<Value> {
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
                messages.push(t.message.0.clone());
                for call in t.tool_calls() {
                    let (content, is_error) = match t.tool_results.get(call.id) {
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

impl Agent {
    pub async fn run(&self, ctx: RunContext<'_>, user_id: &str) -> Outcome {
        match self.run_inner(&ctx, user_id).await {
            Ok(outcome) => outcome,
            Err(e) => Outcome::Error(e),
        }
    }

    async fn run_inner(&self, ctx: &RunContext<'_>, user_id: &str) -> Result<Outcome, String> {
        let RunContext {
            store,
            model,
            thinking,
            system_prompt,
            cancel,
            steer_pending,
            turn_end,
            goal,
            ..
        } = *ctx;
        let mut leaf = user_id.to_string();
        let mut turns = 0usize;

        loop {
            if turns >= self.max_turns {
                return Ok(Outcome::TurnLimit);
            }
            if cancel.is_cancelled() {
                return Ok(Outcome::Aborted);
            }

            let path = store.path(&leaf).await?;
            let (Some(root), Some(last)) = (path.first(), path.last()) else {
                return Err(format!("node {leaf} not found"));
            };
            let session_id = root.id.clone();
            let exchange_root_id = last.exchange_root_id.clone();

            let context = json!({
                "systemPrompt": system_prompt,
                "messages": build_messages(&path),
                "tools": self.tools.definitions(goal()),
            });

            let mut node = Node {
                id: new_id(),
                parent_id: Some(leaf.clone()),
                body: Body::Turn(TurnPayload {
                    message: AssistantMessage::pending(model, thinking, now_ms()),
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
            store.insert_turn(&node).await?;

            let stop = match self.stream_turn(ctx, context, &session_id, &mut node).await? {
                StreamEnd::Finished(stop) => stop,
                StreamEnd::Aborted => {
                    finalize(&mut node, NodeStatus::Aborted, StopReason::Aborted, None);
                    store.update_turn(&node).await?;
                    return Ok(Outcome::Aborted);
                }
                StreamEnd::Error(e) => {
                    finalize(&mut node, NodeStatus::Error, StopReason::Error, Some(e.clone()));
                    store.update_turn(&node).await?;
                    return Ok(Outcome::Error(e));
                }
            };

            let calls: Vec<Call> = turn(&mut node)
                .tool_calls()
                .iter()
                .map(|c| Call {
                    id: c.id.to_string(),
                    name: c.name.to_string(),
                    arguments: c.arguments.clone(),
                    error: c.error.map(str::to_string),
                })
                .collect();

            if calls.is_empty() {
                node.status = NodeStatus::Complete;
                node.stop_reason = Some(stop);
                store.update_turn(&node).await?;
                turn_end(&node);
                return Ok(Outcome::Done);
            }

            node.status = NodeStatus::RunningTools;
            node.stop_reason = Some(StopReason::ToolUse);
            store.update_turn(&node).await?;

            let mut rest = calls.as_slice();
            while !rest.is_empty() {
                if cancel.is_cancelled() {
                    finalize(&mut node, NodeStatus::Aborted, StopReason::Aborted, None);
                    store.update_turn(&node).await?;
                    return Ok(Outcome::Aborted);
                }

                let len = match rest[0].name == task::NAME {
                    true => rest.iter().take_while(|c| c.name == task::NAME).count(),
                    false => 1,
                };
                let (batch, tail) = rest.split_at(len);
                rest = tail;

                match self.run_batch(ctx, &mut node, batch).await? {
                    ToolEnd::Done => {}
                    ToolEnd::Aborted => {
                        finalize(&mut node, NodeStatus::Aborted, StopReason::Aborted, None);
                        store.update_turn(&node).await?;
                        return Ok(Outcome::Aborted);
                    }
                    ToolEnd::SandboxGone => {
                        let error = SANDBOX_GONE.to_string();
                        finalize(
                            &mut node,
                            NodeStatus::Error,
                            StopReason::Error,
                            Some(error.clone()),
                        );
                        store.update_turn(&node).await?;
                        return Ok(Outcome::Error(error));
                    }
                }
            }

            node.status = NodeStatus::Complete;
            store.update_turn(&node).await?;

            if turn_end(&node) == TurnEnd::Stop {
                return Ok(Outcome::Done);
            }
            if steer_pending() {
                return Ok(Outcome::Steered);
            }

            leaf = node.id.clone();
            turns += 1;
        }
    }

    async fn stream_turn(
        &self,
        ctx: &RunContext<'_>,
        context: Value,
        session_id: &str,
        node: &mut Node,
    ) -> Result<StreamEnd, String> {
        let RunContext {
            store,
            bridge,
            model,
            thinking,
            pin,
            daybreak,
            cancel,
            ..
        } = *ctx;

        let key = model.key();
        let request = StreamRequest {
            model: &key,
            context,
            reasoning: thinking,
            session_id,
            pin,
            daybreak,
        };
        let mut stream = match bridge.stream(request).await {
            Ok(stream) => stream,
            Err(e) => {
                turn(node).message.set_stop_reason("error");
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
                    turn(node).message.mark_aborted();
                    return Ok(StreamEnd::Aborted);
                }
                ev = stream.events.recv() => match ev {
                    Some(StreamEvent::Partial(message)) => {
                        turn(node).message = message;
                        store.publish_turn(node);
                        dirty = true;
                    }
                    Some(StreamEvent::Done(message)) => {
                        turn(node).message = message;
                        break;
                    }
                    Some(StreamEvent::Failed(e)) => {
                        turn(node).message.set_stop_reason("error");
                        return Ok(StreamEnd::Error(e));
                    }
                    None => {
                        turn(node).message.set_stop_reason("error");
                        return Ok(StreamEnd::Error("pi bridge closed the stream".to_string()));
                    }
                },
                _ = tick.tick(), if dirty => {
                    store.update_turn(node).await?;
                    dirty = false;
                }
            }
        }

        let message = &turn(node).message;
        Ok(match message.stop_reason() {
            StopReason::Aborted => StreamEnd::Aborted,
            StopReason::Error => StreamEnd::Error(
                message
                    .error_message()
                    .unwrap_or("The provider stopped the response")
                    .to_string(),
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
                ctx.store.update_turn(node).await?;
            }
        }
        Ok(worst)
    }

    async fn run_tool(
        &self,
        ctx: &RunContext<'_>,
        turn_id: &str,
        call: &Call,
    ) -> (ToolResult, ToolEnd) {
        if let Some(error) = &call.error {
            return (ToolResult::new(error.clone(), true), ToolEnd::Done);
        }
        let cancel = ctx.cancel;
        if call.name == goal::NAME && (ctx.goal)() {
            let result = match (ctx.goal_complete)() {
                Ok(()) => ToolResult::new(goal::RESULT, false),
                Err(message) => ToolResult::new(message, true),
            };
            return (result, ToolEnd::Done);
        }
        match (call.name.as_str(), &self.tools.web_search, ctx.spawner) {
            (bash::NAME, _, _) if self.tools.bash => {
                let out = bash::run(ctx.sandbox, &call.arguments, cancel).await;
                (out.result, out.end)
            }
            (web_search::NAME, Some(bx), _) => {
                web_search::run(bx, &call.arguments, cancel).await
            }
            (task::NAME, _, Some(spawner)) if self.tools.task => {
                task::run(spawner, turn_id, &call.id, &call.arguments, cancel).await
            }
            (task::NAME, _, _) => (
                ToolResult::new("Subagents are disabled", true),
                ToolEnd::Done,
            ),
            (other, _, _) => (
                ToolResult::new(format!("Unknown tool: {other}"), true),
                ToolEnd::Done,
            ),
        }
    }
}

fn finalize(node: &mut Node, status: NodeStatus, stop: StopReason, error: Option<String>) {
    node.status = status;
    node.stop_reason = Some(stop);
    let t = turn(node);
    t.fill_missing_results();
    if error.is_some() {
        t.error = error;
    }
}
