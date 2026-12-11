//! The onboarding funnel: how many of the projects created in a window
//! reach each of five steps. This module decides the steps for Sync's
//! in-memory store and a front end's alike, and holds the answer's body.

use std::collections::{BTreeSet, HashSet};

use serde::{Deserialize, Serialize};

use crate::model::{Event, EventKind};

/// The longest window the funnel answers: 3,650 days.
pub const MAX_WINDOW_MS: u64 = 3_650 * 24 * 60 * 60 * 1_000;

/// The counts of the projects created in a window, one for each step.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct OnboardingFunnel {
    /// Projects whose log has a claim or an event with a session label.
    pub agent_connected: u64,
    /// Projects created at or after `from_ms` and before `to_ms`.
    pub created: u64,
    /// The start of the window, inclusive.
    pub from_ms: u64,
    /// Projects whose log finishes a seeded onboarding task.
    pub repository_set_up: u64,
    /// Projects whose log claims a task other than a seeded one.
    pub task_claimed: u64,
    /// Projects whose log finishes a task other than a seeded one.
    pub task_done: u64,
    /// The end of the window, exclusive.
    pub to_ms: u64,
}

impl OnboardingFunnel {
    /// Returns the funnel of the window from `from_ms` to `to_ms` that has
    /// counted no project.
    #[must_use]
    pub fn new(from_ms: u64, to_ms: u64) -> Self {
        Self {
            from_ms,
            to_ms,
            ..Self::default()
        }
    }

    /// Counts one project of the window that reached the steps `reached`
    /// names.
    pub fn count(&mut self, reached: &Reached) {
        let has = |step| u64::from(reached.contains(&step));
        self.created += 1;
        self.agent_connected += has(Step::AgentConnected);
        self.repository_set_up += has(Step::RepositorySetUp);
        self.task_claimed += has(Step::TaskClaimed);
        self.task_done += has(Step::TaskDone);
    }
}

/// A step after creation that a project can reach.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Step {
    /// A claim, or an event that carries a session label, is in its log.
    AgentConnected,
    /// A seeded task of it is done.
    RepositorySetUp,
    /// A task other than a seeded one was claimed.
    TaskClaimed,
    /// A task other than a seeded one is done.
    TaskDone,
}

/// The steps after creation that one project reached.
pub type Reached = BTreeSet<Step>;

/// Returns why the window from `from_ms` to `to_ms` is not one the funnel
/// answers, or `None` when it is.
#[must_use]
pub fn window_refusal(from_ms: u64, to_ms: u64) -> Option<&'static str> {
    if from_ms >= to_ms {
        Some("from_ms must be less than to_ms")
    } else if to_ms - from_ms > MAX_WINDOW_MS {
        Some("the window must span at most 3650 days")
    } else {
        None
    }
}

/// Returns the steps the project created at `created_at_ms` reached, from
/// its `events`. A seeded task is one whose `task_created` event happened at
/// `created_at_ms`, which is when creating the project seeds them.
#[must_use]
pub fn reached(created_at_ms: u64, events: &[Event]) -> Reached {
    let seeded: HashSet<u64> = events
        .iter()
        .filter(|event| event.kind == EventKind::TaskCreated && event.at_ms == created_at_ms)
        .filter_map(|event| event.task)
        .collect();
    let is_seeded = |event: &Event| event.task.is_some_and(|task| seeded.contains(&task));
    let mut reached = Reached::new();
    for event in events {
        let claim = matches!(
            event.kind,
            EventKind::TaskClaimed | EventKind::ClaimTakenOver
        );
        if claim || event.session.is_some() {
            reached.insert(Step::AgentConnected);
        }
        match event.kind {
            EventKind::TaskClaimed if !is_seeded(event) => reached.insert(Step::TaskClaimed),
            EventKind::TaskFinished if is_seeded(event) => reached.insert(Step::RepositorySetUp),
            EventKind::TaskFinished => reached.insert(Step::TaskDone),
            _ => false,
        };
    }

    reached
}

#[cfg(test)]
#[path = "funnel_test.rs"]
mod tests;
