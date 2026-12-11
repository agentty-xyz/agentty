//! The rules of a task's block, which Sync's stores and a front end's
//! in-memory adapter both decide by: what a request to block or unblock an
//! open task asks, and what it changes.
//!
//! A block is a reason that an open task cannot move until something outside
//! Sync happens, such as a person's decision. A new reason replaces the old
//! one and keeps when the task was first blocked; the same reason, and
//! unblocking a task that is not blocked, change nothing.

use crate::limit::{BLOCKED_REASON_MAX_CHARS, NOTE_MAX_CHARS};
use crate::model::{Blocked, EventKind};
use crate::text;

/// What a caller asks of a task's block, its text cleaned and in its limits.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Request {
    /// Block the task for this reason, or change the reason it is blocked
    /// for.
    Block(String),
    /// Unblock the task, with an optional note on what cleared.
    Unblock(Option<String>),
}

/// What an allowed request changes, and the event that records it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Change {
    /// The task's block after the change; `None` when it is unblocked.
    pub blocked: Option<Blocked>,
    /// The event's body: the reason of a block, the note of an unblocking.
    pub body: Option<String>,
    /// [`EventKind::TaskBlocked`] or [`EventKind::TaskUnblocked`].
    pub kind: EventKind,
}

impl Request {
    /// Returns the request `reason` and `note` make: a reason blocks the
    /// task, and none unblocks it. The reason is cleaned as one line and the
    /// note as text; an empty note is none.
    ///
    /// # Errors
    ///
    /// Returns the refusal's message, which names the field, for a reason
    /// that is empty or longer than [`BLOCKED_REASON_MAX_CHARS`], a note
    /// longer than [`NOTE_MAX_CHARS`], and a note beside a reason.
    pub fn new(reason: Option<&str>, note: Option<&str>) -> Result<Self, String> {
        let note = note.map(text::text).filter(|note| !note.is_empty());
        match reason {
            Some(_) if note.is_some() => {
                Err("note is taken only when unblocking, without a reason".to_owned())
            }
            Some(reason) => {
                let reason = text::line(reason);
                let length = reason.chars().count();
                if length == 0 || length > BLOCKED_REASON_MAX_CHARS {
                    return Err(format!(
                        "reason must be 1 to {BLOCKED_REASON_MAX_CHARS} characters"
                    ));
                }

                Ok(Self::Block(reason))
            }
            None if note
                .as_ref()
                .is_some_and(|note| note.chars().count() > NOTE_MAX_CHARS) =>
            {
                Err(format!("note must be at most {NOTE_MAX_CHARS} characters"))
            }
            None => Ok(Self::Unblock(note)),
        }
    }

    /// Returns what the request does to an open task blocked as `current`,
    /// if at all, at `at_ms`, or `None` when it leaves the task as it was.
    pub fn decide(&self, current: Option<&Blocked>, at_ms: u64) -> Option<Change> {
        match (self, current) {
            (Self::Block(reason), Some(blocked)) if blocked.reason == *reason => None,
            (Self::Block(reason), _) => Some(Change {
                blocked: Some(Blocked {
                    reason: reason.clone(),
                    since_ms: current.map_or(at_ms, |blocked| blocked.since_ms),
                }),
                body: Some(reason.clone()),
                kind: EventKind::TaskBlocked,
            }),
            (Self::Unblock(_), None) => None,
            (Self::Unblock(note), Some(_)) => Some(Change {
                blocked: None,
                body: note.clone(),
                kind: EventKind::TaskUnblocked,
            }),
        }
    }
}

#[cfg(test)]
#[path = "block_test.rs"]
mod tests;
