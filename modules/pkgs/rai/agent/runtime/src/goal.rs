use std::{collections::VecDeque, time::Duration};

use rai_agent::{Outcome, SANDBOX_GONE, TurnEnd};
use rai_protocol::{Event, GoalInfo, QueueKind, Queued, Response};
use rai_tree::{ForkKind, Generation, Node, NodeId, SandboxMode, context_percent};
use tokio_util::sync::CancellationToken;

use crate::{ConnId, Launch, LaunchParams, Runtime};

const HANDOVER_PROMPT: &str = "The conversation is about to be handed over to the next agent. Update the current documentation with handover notes. At most 5 turns, but most of the time it can be done in less.";
const HANDOVER_MAX_TURNS: u32 = 5;
const MAX_FAILURES: u32 = 3;
const RETRY_DELAYS: [Duration; 2] = [Duration::from_secs(5), Duration::from_secs(30)];
const SANDBOX_WAIT: Duration = Duration::from_secs(300);
const SANDBOX_POLL: Duration = Duration::from_secs(1);
const CANCELLED: &str = "Goal cancelled. Use /goal-resume to resume it.";

fn continuation_prompt(objective: &str) -> String {
    format!(
        "Continue working toward the active goal.

Objective: {objective}

Choose the next concrete action toward the objective and avoid repeating work that is already done. Maintain up-to-date and correct notes, remove incorrect or outdated notes.

Before deciding the goal is achieved, verify with evidence that every requirement is met. Call complete_goal if and only if the goal is fully verified to be achieved."
    )
}

fn retry_prompt(error: &str) -> String {
    format!("The previous run was interrupted ({error}). Continue where you left off.")
}

pub(crate) fn valid_limit(limit: Option<f64>) -> Result<Option<f64>, String> {
    match limit {
        Some(l) if !(l > 0.0 && l <= 100.0) => {
            Err("Goal limit must be a percentage between 0 and 100".to_string())
        }
        limit => Ok(limit),
    }
}

pub(crate) struct Goal {
    objective: String,
    conn: ConnId,
    params: LaunchParams,
    limit: Option<f64>,
    last_lap: bool,
    handover_now: bool,
    handover: Option<u32>,
    lap: u32,
    failures: u32,
    generation: Option<String>,
    leaf: Option<NodeId>,
    retrying: bool,
    cancel: CancellationToken,
}

impl Goal {
    fn info(&self, locked: bool) -> GoalInfo {
        GoalInfo {
            objective: self.objective.clone(),
            lap: self.lap,
            locked,
            last_lap: self.last_lap,
            handover: self.handover.is_some() || self.handover_now,
            retrying: self.retrying,
            limit: self.limit,
        }
    }
}

#[derive(Default)]
pub(crate) struct Goals {
    active: Option<Goal>,
    last: Option<String>,
    locked: bool,
}

impl Goals {
    fn info(&self) -> Option<GoalInfo> {
        self.active.as_ref().map(|g| g.info(self.locked))
    }

    fn check_completion(&self, generation: &str) -> Result<(), &'static str> {
        if !self.owns(generation) {
            return Err("No active goal for this generation.");
        }
        if self.locked {
            return Err("The current goal's status cannot be modified. Continue working toward the objective.");
        }
        Ok(())
    }

    pub(crate) fn waiting(&self) -> bool {
        self.active.as_ref().is_some_and(|g| g.generation.is_none())
    }

    pub(crate) fn owns(&self, generation: &str) -> bool {
        self.active
            .as_ref()
            .is_some_and(|g| g.generation.as_deref() == Some(generation))
    }
}

pub(crate) enum Next {
    Stop,
    Lap,
    Retry { error: String, sandbox: bool },
}

pub(crate) struct Started {
    pub user: Node,
    pub generation: Generation,
    pub cancel: CancellationToken,
    pub launch: Launch,
}

impl Runtime {
    pub fn goal_info(&self) -> Option<GoalInfo> {
        self.inner.goals.lock().unwrap().info()
    }

    fn publish_goal(&self, goals: &Goals, notice: Option<String>) {
        let _ = self.inner.events.send(Event::GoalChanged {
            goal: goals.info(),
            notice,
        });
    }

    fn end_goal_locked(&self, goals: &mut Goals, notice: &str) {
        if let Some(goal) = goals.active.take() {
            goal.cancel.cancel();
            self.publish_goal(goals, Some(notice.to_string()));
            self.inner.finished.notify_one();
        }
    }

    fn end_goal(&self, notice: &str) {
        let mut goals = self.inner.goals.lock().unwrap();
        self.end_goal_locked(&mut goals, notice);
    }

    pub(crate) fn goal_owns(&self, generation: &str) -> bool {
        self.inner.goals.lock().unwrap().owns(generation)
    }

    pub(crate) fn cancel_goal_for_generation(&self, generation: &str) {
        let mut goals = self.inner.goals.lock().unwrap();
        if goals.owns(generation) {
            self.end_goal_locked(&mut goals, CANCELLED);
        }
    }

    pub(crate) fn cancel_goal_for_parent(&self, parent: Option<&NodeId>) {
        let mut goals = self.inner.goals.lock().unwrap();
        let aimed = goals
            .active
            .as_ref()
            .is_some_and(|g| g.generation.is_none() && g.leaf.as_ref() == parent && parent.is_some());
        if aimed {
            self.end_goal_locked(&mut goals, CANCELLED);
        }
    }

    pub(crate) fn goal_complete(&self, generation: &str) -> Result<(), &'static str> {
        let mut goals = self.inner.goals.lock().unwrap();
        goals.check_completion(generation)?;
        self.end_goal_locked(&mut goals, "Goal complete.");
        Ok(())
    }

    pub fn toggle_goal_lock(&self) -> Response {
        let mut goals = self.inner.goals.lock().unwrap();
        goals.locked = !goals.locked;
        let notice = if goals.locked { "Goal lock on." } else { "Goal lock off." };
        self.publish_goal(&goals, Some(notice.to_string()));
        Response::Ok
    }

    pub(crate) fn goal_follow(&self, from: &str, to: &str) {
        let mut goals = self.inner.goals.lock().unwrap();
        if let Some(goal) = goals.active.as_mut()
            && goal.generation.as_deref() == Some(from)
        {
            goal.generation = Some(to.to_string());
        }
    }

    pub async fn goal_start(
        &self,
        conn: ConnId,
        objective: Option<String>,
        parent: Option<NodeId>,
        generation: Option<String>,
        params: LaunchParams,
        limit: Option<f64>,
    ) -> Result<Response, String> {
        let limit = valid_limit(limit)?;
        let launch = self.launch(conn, &params)?;
        let objective = {
            let mut goals = self.inner.goals.lock().unwrap();
            if goals.active.is_some() {
                return Err("A goal is already active".to_string());
            }
            let objective = match objective.map(|o| o.trim().to_string()).filter(|o| !o.is_empty()) {
                Some(objective) => objective,
                None => goals.last.clone().ok_or("No previous goal to resume.")?,
            };
            let attach = generation.filter(|id| {
                self.inner
                    .gens
                    .lock()
                    .unwrap()
                    .get(id)
                    .is_some_and(|r| r.accepting)
            });
            goals.last = Some(objective.clone());
            goals.active = Some(Goal {
                objective: objective.clone(),
                conn,
                params,
                limit,
                last_lap: false,
                handover_now: false,
                handover: None,
                lap: 1,
                failures: 0,
                generation: attach.clone(),
                leaf: None,
                retrying: false,
                cancel: CancellationToken::new(),
            });
            if attach.is_some() {
                self.publish_goal(
                    &goals,
                    Some(format!("Goal set: {objective} (the current run is the first lap)")),
                );
                return Ok(Response::Ok);
            }
            self.publish_goal(&goals, Some(format!("Goal set: {objective}")));
            objective
        };

        let started = self
            .start_generation(
                parent,
                continuation_prompt(&objective),
                None,
                &launch,
                VecDeque::new(),
                false,
            )
            .await;
        let (user, generation, cancel) = match started {
            Ok(started) => started,
            Err(e) => {
                self.end_goal(&format!("Goal failed to start: {e}"));
                return Err(e);
            }
        };
        self.goal_attach(&generation.id, &cancel);
        tokio::spawn(
            self.clone()
                .run_generation(generation.clone(), user.clone(), launch, cancel),
        );
        Ok(Response::Submitted(rai_protocol::Submitted {
            user,
            generation,
            notice: None,
        }))
    }

    fn goal_attach(&self, generation: &str, cancel: &CancellationToken) {
        let mut goals = self.inner.goals.lock().unwrap();
        match goals.active.as_mut() {
            Some(goal) if goal.generation.is_none() => {
                goal.generation = Some(generation.to_string());
                goal.retrying = false;
                self.publish_goal(&goals, None);
            }
            _ => cancel.cancel(),
        }
    }

    pub fn goal_last_lap(&self, value: Option<bool>) -> Result<Response, String> {
        let mut goals = self.inner.goals.lock().unwrap();
        let Some(goal) = goals.active.as_mut() else {
            return Err("No active goal.".to_string());
        };
        goal.last_lap = value.unwrap_or(!goal.last_lap);
        let notice = match goal.last_lap {
            true => "Last lap: the goal will end without resetting the context.",
            false => "Last lap off: the goal loop will continue.",
        };
        self.publish_goal(&goals, Some(notice.to_string()));
        Ok(Response::Ok)
    }

    pub fn goal_limit(&self, limit: Option<f64>) -> Result<Response, String> {
        let limit = valid_limit(limit)?;
        let mut goals = self.inner.goals.lock().unwrap();
        if let Some(goal) = goals.active.as_mut() {
            goal.limit = limit;
            self.publish_goal(&goals, None);
        }
        Ok(Response::Ok)
    }

    pub fn goal_handover(&self) -> Result<Response, String> {
        let mut goals = self.inner.goals.lock().unwrap();
        let Some(goal) = goals.active.as_mut() else {
            return Err("No active goal.".to_string());
        };
        if goal.handover.is_some() || goal.handover_now {
            return Err("Handover already in progress.".to_string());
        }
        if goal.generation.is_none() {
            return Err("No goal run in progress.".to_string());
        }
        goal.handover_now = true;
        self.publish_goal(
            &goals,
            Some("Goal will hand over at the end of the current turn.".to_string()),
        );
        Ok(Response::Ok)
    }

    pub fn goal_cancel(&self) -> Result<Response, String> {
        let mut goals = self.inner.goals.lock().unwrap();
        if goals.active.is_none() {
            return Err("No active goal.".to_string());
        }
        self.end_goal_locked(&mut goals, CANCELLED);
        Ok(Response::Ok)
    }

    pub(crate) fn goal_turn_end(&self, generation: &str, node: &Node, window: u64) -> TurnEnd {
        let mut goals = self.inner.goals.lock().unwrap();
        let Some(goal) = goals
            .active
            .as_mut()
            .filter(|g| g.generation.as_deref() == Some(generation))
        else {
            return TurnEnd::Continue;
        };
        if let Some(turns) = goal.handover.as_mut() {
            *turns += 1;
            let tools = node.turn().is_some_and(|t| !t.tool_calls().is_empty());
            return match *turns >= HANDOVER_MAX_TURNS && tools {
                true => TurnEnd::Stop,
                false => TurnEnd::Continue,
            };
        }
        let percent = node
            .turn()
            .and_then(|t| t.message.usage())
            .and_then(|u| context_percent(u.total, window));
        let reached = matches!((goal.limit, percent), (Some(l), Some(p)) if p >= l);
        if !goal.handover_now && !reached {
            return TurnEnd::Continue;
        }
        goal.handover_now = false;
        goal.handover = Some(0);
        let notice = match percent {
            Some(p) if reached => format!("Context at {p:.1}%, handing over goal."),
            _ => "Handing over goal.".to_string(),
        };
        {
            let mut gens = self.inner.gens.lock().unwrap();
            if let Some(running) = gens.get_mut(generation).filter(|r| r.accepting) {
                running.queue.push_back(Queued {
                    kind: QueueKind::Steer,
                    text: HANDOVER_PROMPT.to_string(),
                });
                let _ = self.inner.events.send(Event::QueueChanged {
                    generation: generation.to_string(),
                    queue: running.queue.iter().cloned().collect(),
                });
            }
        }
        self.publish_goal(&goals, Some(notice));
        TurnEnd::Continue
    }

    pub(crate) fn goal_next(&self, generation: &Generation, outcome: &Outcome, mode: SandboxMode) -> Next {
        let mut goals = self.inner.goals.lock().unwrap();
        let Some(goal) = goals
            .active
            .as_mut()
            .filter(|g| g.generation.as_deref() == Some(generation.id.as_str()))
        else {
            return Next::Stop;
        };
        goal.generation = None;
        goal.leaf = Some(generation.leaf_node_id.clone());
        match outcome {
            Outcome::Aborted => {
                self.end_goal_locked(&mut goals, CANCELLED);
                Next::Stop
            }
            Outcome::Done | Outcome::Steered | Outcome::TurnLimit => {
                goal.failures = 0;
                if goal.last_lap {
                    self.end_goal_locked(
                        &mut goals,
                        "Goal loop ended; context kept. Use /goal-resume to restart.",
                    );
                    return Next::Stop;
                }
                goal.lap += 1;
                goal.handover = None;
                goal.handover_now = false;
                Next::Lap
            }
            Outcome::Error(e) => {
                goal.failures += 1;
                let sandbox = e == SANDBOX_GONE;
                if sandbox && mode == SandboxMode::Session {
                    self.end_goal_locked(
                        &mut goals,
                        "Goal paused: the session sandbox is gone. Use /goal-resume to continue.",
                    );
                    return Next::Stop;
                }
                if goal.failures >= MAX_FAILURES {
                    let notice = format!(
                        "Goal paused after {MAX_FAILURES} failed attempts ({e}). Use /goal-resume to continue."
                    );
                    self.end_goal_locked(&mut goals, &notice);
                    return Next::Stop;
                }
                goal.retrying = true;
                let notice = match sandbox {
                    true => format!("Goal run failed ({e}), retrying once the sandbox is back."),
                    false => format!("Goal run failed ({e}), retrying."),
                };
                self.publish_goal(&goals, Some(notice));
                Next::Retry {
                    error: e.clone(),
                    sandbox,
                }
            }
        }
    }

    pub(crate) async fn goal_wait(&self, sandbox: bool) -> bool {
        let (cancel, conn, sandbox_id, failures) = {
            let goals = self.inner.goals.lock().unwrap();
            let Some(goal) = goals.active.as_ref() else {
                return false;
            };
            (
                goal.cancel.clone(),
                goal.conn,
                goal.params.sandbox.clone(),
                goal.failures,
            )
        };
        if !sandbox {
            let delay = RETRY_DELAYS[(failures.max(1) as usize - 1).min(RETRY_DELAYS.len() - 1)];
            return tokio::select! {
                _ = cancel.cancelled() => false,
                _ = tokio::time::sleep(delay) => !cancel.is_cancelled(),
            };
        }
        let deadline = tokio::time::Instant::now() + SANDBOX_WAIT;
        loop {
            if cancel.is_cancelled() {
                return false;
            }
            if self.inner.sandboxes.get(conn, &sandbox_id).is_ok() {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                self.end_goal("Goal paused: the sandbox did not come back. Use /goal-resume to continue.");
                return false;
            }
            tokio::select! {
                _ = cancel.cancelled() => return false,
                _ = tokio::time::sleep(SANDBOX_POLL) => {}
            }
        }
    }

    pub(crate) async fn goal_begin(&self, parent: NodeId, retry: Option<String>) -> Option<Started> {
        let (conn, params, objective) = {
            let goals = self.inner.goals.lock().unwrap();
            let goal = goals.active.as_ref().filter(|g| g.generation.is_none())?;
            (goal.conn, goal.params.clone(), goal.objective.clone())
        };
        let launch = match self.launch(conn, &params) {
            Ok(launch) => launch,
            Err(e) => {
                self.end_goal(&format!("Goal paused: {e}. Use /goal-resume to continue."));
                return None;
            }
        };
        let reset = retry.is_none();
        let text = match retry {
            Some(error) => retry_prompt(&error),
            None => continuation_prompt(&objective),
        };
        let started = self
            .start_generation(
                Some(parent),
                text,
                Some(ForkKind::Tail),
                &launch,
                VecDeque::new(),
                reset,
            )
            .await;
        match started {
            Ok((user, generation, cancel)) => {
                self.goal_attach(&generation.id, &cancel);
                Some(Started {
                    user,
                    generation,
                    cancel,
                    launch,
                })
            }
            Err(e) => {
                self.end_goal(&format!("Goal paused: {e}. Use /goal-resume to continue."));
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_checks_live_lock_and_goal_owner() {
        let mut goals = Goals {
            active: Some(Goal {
                objective: "test".into(), conn: 1,
                params: LaunchParams {
                    sandbox: "session".into(), model: "test".into(), thinking: "off".into(),
                    daybreak: None, subagent_model: Default::default(),
                },
                limit: None, last_lap: false, handover_now: false, handover: None, lap: 1,
                failures: 0, generation: Some("owner".into()), leaf: None, retrying: false,
                cancel: CancellationToken::new(),
            }),
            ..Goals::default()
        };
        assert_eq!(goals.check_completion("owner"), Ok(()));
        goals.locked = true;
        assert!(goals.info().unwrap().locked);
        assert_eq!(goals.check_completion("owner"), Err("The current goal's status cannot be modified. Continue working toward the objective."));
        goals.locked = false;
        assert_eq!(goals.check_completion("owner"), Ok(()));
        assert!(goals.check_completion("other").is_err());
    }
}
