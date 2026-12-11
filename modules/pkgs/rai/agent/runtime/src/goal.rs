use std::time::Duration;

use rai_agent::{Outcome, TurnEnd};
use rai_protocol::{Event, GoalInfo, GoalPhase, QueueKind, Queued, Submitted};
use rai_tree::{ForkKind, Generation, Node, NodeId, SandboxMode, context_percent};
use tokio::sync::broadcast::error::RecvError;
use tokio_util::sync::CancellationToken;

use crate::{ConnId, Launch, LaunchParams, NewGen, Runtime, Started, State};

const HANDOVER_PROMPT: &str = "The conversation is about to be handed over to the next agent. Update the current documentation with handover notes. At most 5 turns, but most of the time it can be done in less.";
const HANDOVER_MAX_TURNS: u32 = 5;
const MAX_FAILURES: u32 = 3;
const RETRY_DELAYS: [Duration; 2] = [Duration::from_secs(5), Duration::from_secs(30)];
const SANDBOX_WAIT: Duration = Duration::from_secs(300);
const CANCELLED: &str = "Goal cancelled. Use /goal-resume to resume it.";
const NO_GOAL: &str = "No active goal.";

fn continuation_prompt(objective: &str) -> String {
    format!(
        "Continue working toward the active goal.

Objective: {objective}

Choose the next concrete action toward the objective and avoid repeating work that is already done. Maintain up-to-date and correct notes. Any context not written to a note will be completely discarded at the end of each cycle.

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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Handover {
    Idle,
    Requested,
    Running(u32),
}

pub(crate) struct Goal {
    objective: String,
    conn: ConnId,
    params: LaunchParams,
    limit: Option<f64>,
    last_lap: bool,
    handover: Handover,
    lap: u32,
    failures: u32,
    pub(crate) generation: Option<String>,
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
            phase: if self.retrying {
                GoalPhase::Retrying
            } else if self.handover != Handover::Idle {
                GoalPhase::Handover
            } else if self.last_lap {
                GoalPhase::LastLap
            } else {
                GoalPhase::Running
            },
            limit: self.limit,
        }
    }
}

impl State {
    fn goal_info(&self) -> Option<GoalInfo> {
        self.goal.as_ref().map(|g| g.info(self.goal_locked))
    }

    fn check_goal_completion(&self, generation: &str) -> Result<(), &'static str> {
        if !self.owns_goal(generation) {
            return Err("No active goal for this generation.");
        }
        if self.goal_locked {
            return Err(
                "The current goal's status cannot be modified. Continue working toward the objective.",
            );
        }
        Ok(())
    }

    fn set_goal_subagents(&mut self, subagents: bool) {
        if let Some(goal) = self.goal.as_mut() {
            goal.params.subagents = subagents;
        }
    }
}

pub(crate) enum Next {
    Stop,
    Lap,
    Retry { error: String, sandbox: bool },
}

impl Runtime {
    pub fn goal_info(&self) -> Option<GoalInfo> {
        self.state().goal_info()
    }

    fn publish_goal(&self, state: &State, notice: Option<String>) {
        let _ = self.inner.events.send(Event::GoalChanged {
            goal: state.goal_info(),
            notice,
        });
    }

    fn end_goal_locked(&self, state: &mut State, notice: &str) {
        if let Some(goal) = state.goal.take() {
            goal.cancel.cancel();
            self.publish_goal(state, Some(notice.to_string()));
            self.inner.finished.notify_one();
        }
    }

    fn end_goal(&self, notice: &str) {
        self.end_goal_locked(&mut self.state(), notice);
    }

    pub(crate) fn cancel_goal_locked(&self, state: &mut State, generation: &str) {
        if state.owns_goal(generation) {
            self.end_goal_locked(state, CANCELLED);
        }
    }

    pub(crate) fn cancel_goal_for_generation(&self, generation: &str) {
        self.cancel_goal_locked(&mut self.state(), generation);
    }

    pub(crate) fn cancel_goal_for_parent(&self, parent: Option<&NodeId>) {
        let mut state = self.state();
        let aimed = parent.is_some()
            && state
                .goal
                .as_ref()
                .is_some_and(|g| g.generation.is_none() && g.leaf.as_ref() == parent);
        if aimed {
            self.end_goal_locked(&mut state, CANCELLED);
        }
    }

    pub(crate) fn goal_complete(&self, generation: &str) -> Result<(), &'static str> {
        let mut state = self.state();
        state.check_goal_completion(generation)?;
        self.end_goal_locked(&mut state, "Goal complete.");
        Ok(())
    }

    pub fn toggle_goal_lock(&self) {
        let mut state = self.state();
        state.goal_locked = !state.goal_locked;
        let notice = if state.goal_locked {
            "Goal lock on."
        } else {
            "Goal lock off."
        };
        self.publish_goal(&state, Some(notice.to_string()));
    }

    pub(crate) fn goal_follow(&self, from: &str, to: &str) {
        let mut state = self.state();
        if let Some(goal) = state.goal.as_mut()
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
    ) -> Result<Option<Submitted>, String> {
        let limit = valid_limit(limit)?;
        let launch = self.launch(conn, &params)?;
        let objective = {
            let mut state = self.state();
            if state.goal.is_some() {
                return Err("A goal is already active".to_string());
            }
            let objective = match objective
                .map(|o| o.trim().to_string())
                .filter(|o| !o.is_empty())
            {
                Some(objective) => objective,
                None => state
                    .last_goal
                    .clone()
                    .ok_or("No previous goal to resume.")?,
            };
            let attach = generation.filter(|id| state.gens.get(id).is_some_and(|r| r.accepting));
            let notice = match attach {
                Some(_) => format!("Goal set: {objective} (the current run is the first lap)"),
                None => format!("Goal set: {objective}"),
            };
            let attached = attach.is_some();
            state.last_goal = Some(objective.clone());
            state.goal = Some(Goal {
                objective: objective.clone(),
                conn,
                params,
                limit,
                last_lap: false,
                handover: Handover::Idle,
                lap: 1,
                failures: 0,
                generation: attach,
                leaf: None,
                retrying: false,
                cancel: CancellationToken::new(),
            });
            self.publish_goal(&state, Some(notice));
            if attached {
                return Ok(None);
            }
            objective
        };

        let request = NewGen::new(parent, continuation_prompt(&objective));
        let started = match self.start_generation(request, &launch).await {
            Ok(started) => started,
            Err(e) => {
                self.end_goal(&format!("Goal failed to start: {e}"));
                return Err(e);
            }
        };
        self.goal_attach(&started);
        let submitted = started.submitted(None);
        self.spawn_generation(started, launch);
        Ok(Some(submitted))
    }

    fn goal_attach(&self, started: &Started) {
        let mut state = self.state();
        match state.goal.as_mut() {
            Some(goal) if goal.generation.is_none() => {
                goal.generation = Some(started.generation.id.clone());
                goal.retrying = false;
                self.publish_goal(&state, None);
            }
            _ => started.cancel.cancel(),
        }
    }

    fn with_goal(
        &self,
        f: impl FnOnce(&mut Goal) -> Result<Option<String>, String>,
    ) -> Result<(), String> {
        let mut state = self.state();
        let goal = state.goal.as_mut().ok_or(NO_GOAL)?;
        let notice = f(goal)?;
        self.publish_goal(&state, notice);
        Ok(())
    }

    pub fn goal_last_lap(&self, value: Option<bool>) -> Result<(), String> {
        self.with_goal(|goal| {
            goal.last_lap = value.unwrap_or(!goal.last_lap);
            let notice = match goal.last_lap {
                true => "Last lap: the goal will end without resetting the context.",
                false => "Last lap off: the goal loop will continue.",
            };
            Ok(Some(notice.to_string()))
        })
    }

    pub fn goal_limit(&self, limit: Option<f64>) -> Result<(), String> {
        let limit = valid_limit(limit)?;
        let mut state = self.state();
        if let Some(goal) = state.goal.as_mut() {
            goal.limit = limit;
            self.publish_goal(&state, None);
        }
        Ok(())
    }

    pub fn goal_subagents(&self, subagents: bool) {
        self.state().set_goal_subagents(subagents);
    }

    pub fn goal_handover(&self) -> Result<(), String> {
        self.with_goal(|goal| {
            if goal.handover != Handover::Idle {
                return Err("Handover already in progress.".to_string());
            }
            if goal.generation.is_none() {
                return Err("No goal run in progress.".to_string());
            }
            goal.handover = Handover::Requested;
            Ok(Some(
                "Goal will hand over at the end of the current turn.".to_string(),
            ))
        })
    }

    pub fn goal_cancel(&self) -> Result<(), String> {
        let mut state = self.state();
        if state.goal.is_none() {
            return Err(NO_GOAL.to_string());
        }
        self.end_goal_locked(&mut state, CANCELLED);
        Ok(())
    }

    pub(crate) fn goal_turn_end(&self, generation: &str, node: &Node, window: u64) -> TurnEnd {
        let mut state = self.state();
        let State { gens, goal, .. } = &mut *state;
        let Some(goal) = goal
            .as_mut()
            .filter(|g| g.generation.as_deref() == Some(generation))
        else {
            return TurnEnd::Continue;
        };
        if let Handover::Running(turns) = &mut goal.handover {
            *turns += 1;
            let tools = node
                .turn()
                .is_some_and(|t| t.message.tool_calls().next().is_some());
            return match *turns >= HANDOVER_MAX_TURNS && tools {
                true => TurnEnd::Stop,
                false => TurnEnd::Continue,
            };
        }
        let percent = node
            .turn()
            .and_then(|t| t.message.usage())
            .and_then(|u| context_percent(u.total_tokens, window));
        let reached = matches!((goal.limit, percent), (Some(l), Some(p)) if p >= l);
        if goal.handover == Handover::Idle && !reached {
            return TurnEnd::Continue;
        }
        goal.handover = Handover::Running(0);
        let notice = match percent {
            Some(p) if reached => format!("Context at {p:.1}%, handing over goal."),
            _ => "Handing over goal.".to_string(),
        };
        if let Some(running) = gens.get_mut(generation).filter(|r| r.accepting) {
            running.queue.push_back(Queued {
                kind: QueueKind::Steer,
                text: HANDOVER_PROMPT.to_string(),
            });
            self.publish_queue(generation, running);
        }
        self.publish_goal(&state, Some(notice));
        TurnEnd::Continue
    }

    pub(crate) fn goal_next(
        &self,
        generation: &Generation,
        outcome: &Outcome,
        mode: SandboxMode,
    ) -> Next {
        let mut state = self.state();
        let Some(goal) = state
            .goal
            .as_mut()
            .filter(|g| g.generation.as_deref() == Some(generation.id.as_str()))
        else {
            return Next::Stop;
        };
        goal.generation = None;
        goal.leaf = Some(generation.leaf_node_id.clone());
        let error = match outcome {
            Outcome::Aborted => {
                self.end_goal_locked(&mut state, CANCELLED);
                return Next::Stop;
            }
            Outcome::Done | Outcome::TurnLimit(_) => {
                goal.failures = 0;
                if goal.last_lap {
                    self.end_goal_locked(
                        &mut state,
                        "Goal loop ended; context kept. Use /goal-resume to restart.",
                    );
                    return Next::Stop;
                }
                goal.lap += 1;
                goal.handover = Handover::Idle;
                return Next::Lap;
            }
            Outcome::SandboxGone | Outcome::Error(_) => outcome.error().unwrap_or_default(),
        };
        goal.failures += 1;
        let sandbox = *outcome == Outcome::SandboxGone;
        if sandbox && mode == SandboxMode::Session {
            self.end_goal_locked(
                &mut state,
                "Goal paused: the session sandbox is gone. Use /goal-resume to continue.",
            );
            return Next::Stop;
        }
        if goal.failures >= MAX_FAILURES {
            let notice = format!(
                "Goal paused after {MAX_FAILURES} failed attempts ({error}). Use /goal-resume to continue."
            );
            self.end_goal_locked(&mut state, &notice);
            return Next::Stop;
        }
        goal.retrying = true;
        let notice = match sandbox {
            true => format!("Goal run failed ({error}), retrying once the sandbox is back."),
            false => format!("Goal run failed ({error}), retrying."),
        };
        self.publish_goal(&state, Some(notice));
        Next::Retry { error, sandbox }
    }

    pub(crate) async fn goal_wait(&self, sandbox: bool) -> bool {
        let mut events = self.inner.events.subscribe();
        let (cancel, conn, sandbox_id, failures) = {
            let state = self.state();
            let Some(goal) = state.goal.as_ref() else {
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
        let ready = async {
            while self.inner.sandboxes.get(conn, &sandbox_id).is_err() {
                if let Err(RecvError::Closed) = events.recv().await {
                    std::future::pending::<()>().await;
                }
            }
        };
        tokio::select! {
            _ = cancel.cancelled() => false,
            waited = tokio::time::timeout(SANDBOX_WAIT, ready) => match waited {
                Ok(()) => !cancel.is_cancelled(),
                Err(_) => {
                    self.end_goal("Goal paused: the sandbox did not come back. Use /goal-resume to continue.");
                    false
                }
            },
        }
    }

    pub(crate) async fn goal_begin(
        &self,
        parent: NodeId,
        retry: Option<String>,
    ) -> Option<(Started, Launch)> {
        let (conn, params, objective) = {
            let state = self.state();
            let goal = state.goal.as_ref().filter(|g| g.generation.is_none())?;
            (goal.conn, goal.params.clone(), goal.objective.clone())
        };
        let paused =
            |e: String| self.end_goal(&format!("Goal paused: {e}. Use /goal-resume to continue."));
        let launch = self.launch(conn, &params).map_err(paused).ok()?;
        let reset = retry.is_none();
        let text = match retry {
            Some(error) => retry_prompt(&error),
            None => continuation_prompt(&objective),
        };
        let request = NewGen {
            fork_kind: Some(ForkKind::Tail),
            reset,
            ..NewGen::new(Some(parent), text)
        };
        let started = self
            .start_generation(request, &launch)
            .await
            .map_err(paused)
            .ok()?;
        self.goal_attach(&started);
        Some((started, launch))
    }
}

#[cfg(test)]
mod tests {
    use rai_ai::Thinking;

    use super::*;

    #[test]
    fn completion_checks_live_lock_and_goal_owner() {
        let mut state = State {
            goal: Some(Goal {
                objective: "test".into(),
                conn: 1,
                params: LaunchParams {
                    sandbox: "session".into(),
                    model: "test".into(),
                    thinking: Thinking::Off,
                    daybreak: None,
                    subagent_model: Default::default(),
                    subagents: true,
                },
                limit: None,
                last_lap: false,
                handover: Handover::Idle,
                lap: 1,
                failures: 0,
                generation: Some("owner".into()),
                leaf: None,
                retrying: false,
                cancel: CancellationToken::new(),
            }),
            ..State::default()
        };
        assert_eq!(state.check_goal_completion("owner"), Ok(()));
        state.goal_locked = true;
        assert!(state.goal_info().unwrap().locked);
        assert_eq!(
            state.check_goal_completion("owner"),
            Err("The current goal's status cannot be modified. Continue working toward the objective.")
        );
        state.goal_locked = false;
        assert_eq!(state.check_goal_completion("owner"), Ok(()));
        assert!(state.check_goal_completion("other").is_err());
    }

    #[test]
    fn goal_subagents_updates_active_goal_params() {
        let mut state = State {
            goal: Some(Goal {
                objective: "test".into(),
                conn: 1,
                params: LaunchParams {
                    sandbox: "session".into(),
                    model: "test".into(),
                    thinking: Thinking::Off,
                    daybreak: None,
                    subagent_model: Default::default(),
                    subagents: true,
                },
                limit: None,
                last_lap: false,
                handover: Handover::Idle,
                lap: 1,
                failures: 0,
                generation: Some("owner".into()),
                leaf: None,
                retrying: false,
                cancel: CancellationToken::new(),
            }),
            ..State::default()
        };
        state.set_goal_subagents(false);
        assert!(!state.goal.as_ref().unwrap().params.subagents);
    }
}
