use std::sync::Mutex;

use async_trait::async_trait;
use rai_agent::{
    Outcome, RunContext, SANDBOX_GONE, ToolEnd, TurnEnd,
    bash::MAX_BYTES,
    task::{Spawner, Task},
};
use rai_tree::{Body, Node, NodeStatus, SpawnRef, ToolResult, UserPayload, new_id, now_ms};
use tokio_util::sync::CancellationToken;

use crate::{Launch, LocalStore, Runtime};

const EMPTY_REPORT: &str = "(the subagent finished without a report)";
const TRUNCATED: &str = "\n\n[report truncated]";

pub(crate) struct SubagentSpawner<'a> {
    pub rt: &'a Runtime,
    pub launch: &'a Launch,
}

fn truncate(text: String) -> String {
    if text.len() <= MAX_BYTES {
        return text;
    }
    let mut end = MAX_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{TRUNCATED}", &text[..end])
}

impl SubagentSpawner<'_> {
    async fn report(&self, leaf: String) -> String {
        self.rt
            .read(move |s| s.node(&leaf))
            .await
            .ok()
            .flatten()
            .and_then(|n| n.turn().map(|t| t.text()))
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_default()
    }
}

#[async_trait]
impl Spawner for SubagentSpawner<'_> {
    async fn spawn(&self, task: Task<'_>, cancel: CancellationToken) -> (ToolResult, ToolEnd) {
        let slots = self.rt.inner.subagent_slots.clone();
        let _permit = tokio::select! {
            permit = slots.acquire_owned() => match permit {
                Ok(permit) => permit,
                Err(e) => return (ToolResult::new(format!("Subagent failed: {e}"), true), ToolEnd::Done),
            },
            _ = cancel.cancelled() => {
                return (ToolResult::new("Subagent aborted", true), ToolEnd::Aborted);
            }
        };

        let id = new_id();
        let root = Node {
            id: id.clone(),
            parent_id: None,
            body: Body::User(UserPayload {
                text: task.prompt.to_string(),
                bash: None,
                reset: false,
            }),
            status: NodeStatus::Complete,
            stop_reason: None,
            exchange_root_id: id.clone(),
            fork_kind: None,
            created_at: now_ms(),
            spawned_by: Some(SpawnRef {
                turn_id: task.turn_id.to_string(),
                call_id: task.call_id.to_string(),
                fork: task.fork,
            }),
        };
        if let Err(e) = self.rt.insert_node(root, None).await {
            return (
                ToolResult::new(format!("Subagent failed to start: {e}"), true),
                ToolEnd::Done,
            );
        }

        let store = LocalStore {
            rt: self.rt.clone(),
            generation: None,
            leaf: Mutex::new(id.clone()),
        };
        let model = &self.launch.subagent;
        let inner = &self.rt.inner;
        let (agent, system_prompt) = match task.fork {
            true => (&inner.forked, &inner.system_prompt),
            false => (&inner.subagent, &inner.subagent_system_prompt),
        };
        let outcome = agent
            .run(
                RunContext {
                    store: &store,
                    sandbox: &*self.launch.sandbox,
                    bridge: &self.rt.inner.bridge,
                    model: &model.model,
                    thinking: &model.thinking,
                    system_prompt,
                    pin: model.pin.as_deref(),
                    daybreak: model.daybreak,
                    cancel: &cancel,
                    steer_pending: &|| false,
                    turn_end: &|_| TurnEnd::Continue,
                    goal: &|| false,
                    goal_complete: &|| Err("No active goal for this generation."),
                    spawner: None,
                },
                &id,
            )
            .await;

        let report = self.report(store.leaf.into_inner().unwrap()).await;
        let (content, is_error, end) = match outcome {
            Outcome::Done | Outcome::Steered => {
                let report = match report.is_empty() {
                    true => EMPTY_REPORT.to_string(),
                    false => report,
                };
                (report, false, ToolEnd::Done)
            }
            Outcome::Aborted => ("Subagent aborted".to_string(), true, ToolEnd::Aborted),
            Outcome::TurnLimit => {
                let e = format!("Turn limit of {} reached", agent.max_turns);
                let content = match report.is_empty() {
                    true => format!("Subagent failed: {e}"),
                    false => format!("Subagent failed: {e}\n\nLast output:\n{report}"),
                };
                (content, true, ToolEnd::Done)
            }
            Outcome::Error(e) if e == SANDBOX_GONE => (e, true, ToolEnd::SandboxGone),
            Outcome::Error(e) => {
                let content = match report.is_empty() {
                    true => format!("Subagent failed: {e}"),
                    false => format!("Subagent failed: {e}\n\nLast output:\n{report}"),
                };
                (content, true, ToolEnd::Done)
            }
        };

        let mut result = ToolResult::new(truncate(content), is_error);
        result.subagent = Some(id);
        (result, end)
    }
}
