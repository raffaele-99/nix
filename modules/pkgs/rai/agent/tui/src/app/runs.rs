//! Decides what this pane reports to the terminal: working while a run it
//! started or showed is going, then how that run ended. Runs of other panes
//! on the same workspace are left out unless this pane opens them.

use std::collections::{HashMap, HashSet};

use rai_protocol::{Generation, GenerationState, GoalPhase};

use super::App;
use crate::status::Status;

#[derive(Default)]
pub(super) struct Runs {
    /// Running generations this pane submitted or showed.
    watched: HashSet<String>,
    /// Outcomes of generations that ended before this pane knew it owned
    /// them, such as a submit that failed before its response arrived.
    ended: HashMap<String, Status>,
    /// This pane started the active goal. A goal keeps working between laps,
    /// including while it waits to retry.
    pub goal: bool,
    /// How the last run ended, reported while nothing runs.
    rest: Option<Status>,
}

impl Runs {
    pub fn submitted(&mut self, generation: &str) {
        match self.ended.remove(generation) {
            Some(outcome) => self.rest = Some(outcome),
            None => {
                self.watched.insert(generation.to_string());
            }
        }
    }
}

fn outcome(g: &Generation) -> Option<Status> {
    Some(match g.state {
        GenerationState::Running => return None,
        GenerationState::Done => Status::done(),
        // The user stopped it, so there is nothing to look at.
        GenerationState::Aborted => Status::idle(),
        GenerationState::Error => Status::error(g.error.as_deref().unwrap_or_default()),
        GenerationState::Interrupted => Status::error("Generation interrupted"),
    })
}

impl App {
    /// Call before the generation leaves `server.gens`.
    pub(super) fn note_finished(&mut self, g: &Generation) {
        let Some(outcome) = outcome(g) else {
            return;
        };
        let viewed = self.viewed_generation().as_ref() == Some(&g.id);
        let goal_lap = self.runs.goal && self.server.goal.is_some();
        if self.runs.watched.remove(&g.id) || viewed || goal_lap {
            self.runs.rest = Some(outcome);
        } else {
            self.runs.ended.insert(g.id.clone(), outcome);
        }
    }

    pub fn program_status(&mut self) -> Status {
        if let Some(id) = self.viewed_generation() {
            self.runs.watched.insert(id);
        }
        let goal = self.server.goal.as_ref().filter(|_| self.runs.goal);
        if let Some(goal) = goal {
            let msg = match goal.phase {
                GoalPhase::Retrying => format!("Goal lap {}, retrying", goal.lap),
                _ => format!("Goal lap {}", goal.lap),
            };
            return Status::working(Some(msg));
        }
        if !self.runs.watched.is_empty() {
            return Status::working(None);
        }
        self.runs.rest.clone().unwrap_or_else(Status::idle)
    }
}
