//! Events: the append-only log of every change to a project's tasks,
//! milestones, and repositories.

use ag_sync_types::model::{self, EventKind};

/// One entry of a project's log, naming a task, a milestone, or both, or,
/// for a change of the project's repositories, neither. A store appends it
/// in the same transaction as the change it records and never edits or
/// deletes it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Event {
    /// The login of the account that made the change.
    pub actor: String,
    /// When it happened, in Unix epoch milliseconds.
    pub at_ms: u64,
    /// The note, the summary, the reason of a cancellation, or nothing.
    pub body: Option<String>,
    /// What happened.
    pub kind: EventKind,
    /// The number of the milestone it names, if any.
    pub milestone: Option<u64>,
    /// Counts from 1 inside the project and only grows along its log. An
    /// upgrade that deletes events leaves gaps, so it does not count them.
    pub seq: u64,
    /// The label of the session that acted, if it gave one.
    pub session: Option<String>,
    /// The number of the task it names, if any.
    pub task: Option<u64>,
}

impl Event {
    /// Returns the event as readers see it, its text cleaned again.
    pub fn to_api(&self) -> model::Event {
        model::Event {
            actor: ag_sync_types::text::line(&self.actor),
            at_ms: self.at_ms,
            body: self.body.as_deref().map(ag_sync_types::text::text),
            kind: self.kind,
            milestone: self.milestone,
            seq: self.seq,
            session: self.session.as_deref().map(ag_sync_types::text::line),
            task: self.task,
        }
    }
}

/// What an event names: a task, a milestone, both, or, for a change of the
/// project's repositories, neither.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Subject {
    /// The number of the milestone it concerns, if any.
    pub milestone: Option<u64>,
    /// The number of the task it concerns, if any.
    pub task: Option<u64>,
}

impl Subject {
    /// Names the project alone: neither a task nor a milestone.
    pub fn project() -> Self {
        Self {
            milestone: None,
            task: None,
        }
    }

    /// Names task `number` alone.
    pub fn task(number: u64) -> Self {
        Self {
            milestone: None,
            task: Some(number),
        }
    }

    /// Names milestone `number` alone.
    pub fn milestone(number: u64) -> Self {
        Self {
            milestone: Some(number),
            task: None,
        }
    }

    /// Names task `number` and the milestone `milestone`.
    pub fn task_in(number: u64, milestone: u64) -> Self {
        Self {
            milestone: Some(milestone),
            task: Some(number),
        }
    }
}

#[cfg(test)]
#[path = "event_test.rs"]
mod tests;
