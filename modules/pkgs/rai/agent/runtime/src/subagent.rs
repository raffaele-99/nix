use async_trait::async_trait;
use rai_agent::{
    Outcome, RunContext, SANDBOX_GONE, ToolEnd, ToolOutput,
    task::{Spawner, Task},
    truncate,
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

impl SubagentSpawner<'_> {
    async fn report(&self, leaf: String) -> String {
        self.rt
            .read(move |s| s.node(&leaf))
            .await
            .ok()
            .flatten()
            .and_then(|n| n.turn().map(|t| t.message.text()))
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_default()
    }
}

fn failure(error: &str, report: &str) -> String {
    match report.is_empty() {
        true => format!("Subagent failed: {error}"),
        false => format!("Subagent failed: {error}\n\nLast output:\n{report}"),
    }
}

#[async_trait]
impl Spawner for SubagentSpawner<'_> {
    async fn spawn(&self, task: Task<'_>, cancel: CancellationToken) -> ToolOutput {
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

        let model = &self.launch.subagent;
        let host = LocalStore {
            rt: self.rt,
            generation: None,
            window: model.model.context_window,
            spawner: None,
        };
        let inner = &self.rt.inner;
        let (agent, system_prompt) = match task.fork {
            true => (&inner.forked, &inner.system_prompt),
            false => (&inner.subagent, &inner.subagent_system_prompt),
        };
        let ctx = RunContext {
            host: &host,
            sandbox: &*self.launch.sandbox,
            bridge: &inner.bridge,
            model,
            system_prompt,
            cancel: &cancel,
        };
        let end = agent.run(ctx, &id).await;

        let report = self.report(end.leaf).await;
        let (content, is_error, tool_end) = match &end.outcome {
            Outcome::Done if report.is_empty() => (EMPTY_REPORT.to_string(), false, ToolEnd::Done),
            Outcome::Done => (report, false, ToolEnd::Done),
            Outcome::Aborted => ("Subagent aborted".to_string(), true, ToolEnd::Aborted),
            Outcome::SandboxGone => (SANDBOX_GONE.to_string(), true, ToolEnd::SandboxGone),
            other => (
                failure(&other.error().unwrap_or_default(), &report),
                true,
                ToolEnd::Done,
            ),
        };

        let out = truncate::head(&content);
        let content = match out.truncated {
            true => format!("{}{TRUNCATED}", out.text),
            false => content,
        };
        let mut result = ToolResult::new(content, is_error);
        result.subagent = Some(id);
        (result, tool_end)
    }
}
