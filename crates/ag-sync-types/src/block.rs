//! The rules of a task's block, which Sync's stores and its readers both decide
//! by: what a request to block or unblock an open task asks, and what it
//! changes.
//!
//! A block is a reason that an open task cannot move until something outside
//! Sync happens, such as a person's decision. It names what it waits on, a
//! member, an outside event, or a date, and may name a date to look at it
//! again. A new reason, wait, or date replaces the old one and keeps when the
//! task was first blocked; the same block again, and unblocking a task that is
//! not blocked, change nothing.

use crate::limit::{
    BLOCK_CHECK_AT_MAX_DAYS, BLOCK_CHECK_AT_MAX_MS, BLOCKED_REASON_MAX_CHARS, NOTE_MAX_CHARS,
};
use crate::model::{Actor, Blocked, EventKind, Wait};
use crate::{calendar, text};

/// What a caller says a block waits on and when to check it again, as the
/// caller spelled it. [`Request::new`] checks it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WaitInput<'a> {
    /// When to look at the block again, in Unix epoch milliseconds.
    pub check_at_ms: Option<u64>,
    /// The project member a `person` wait names, already resolved to a
    /// current member by the caller; none for any other wait.
    pub member: Option<&'a Actor>,
    /// What the block waits on, as its name: `person`, `outside`, or `date`;
    /// `outside` when left out.
    pub waits_on: Option<&'a str>,
}

/// What a caller asks of a task's block, its text cleaned and in its limits.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Request {
    /// Block the task for this reason, or change what it is blocked for.
    Block {
        /// When to look at the block again, if it says.
        check_at_ms: Option<u64>,
        /// Why the task is blocked, one line.
        reason: String,
        /// What the block waits on.
        wait: Wait,
    },
    /// Unblock the task, with an optional note on what cleared.
    Unblock(Option<String>),
}

/// What an allowed request changes, and the event that records it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Change {
    /// The task's block after the change; `None` when it is unblocked.
    pub blocked: Option<Blocked>,
    /// The event's body: the reason of a block, with its wait and date in
    /// parentheses when it names either, or the note of an unblocking.
    pub body: Option<String>,
    /// [`EventKind::TaskBlocked`] or [`EventKind::TaskUnblocked`].
    pub kind: EventKind,
}

impl Request {
    /// Returns the request `reason` and `note` make: a reason blocks the
    /// task for `wait`, and none unblocks it. The reason is cleaned as one
    /// line and the note as text; an empty note is none. `now_ms` is the time
    /// a `check_at_ms` is judged against.
    ///
    /// # Errors
    ///
    /// Returns the refusal's message, which names the field, for:
    ///
    /// - a reason that is empty or longer than [`BLOCKED_REASON_MAX_CHARS`], a
    ///   note longer than [`NOTE_MAX_CHARS`], and a note beside a reason;
    /// - a wait, member, or date beside no reason;
    /// - a `waits_on` that is not `person`, `outside`, or `date`, and one that
    ///   names a task, whose refusal says to use `edit_task_dependencies`;
    /// - a `person` wait without a member, and a member beside another wait;
    /// - a `person` or `date` wait without a `check_at`, and a `check_at` that
    ///   is not after `now_ms` or is more than [`BLOCK_CHECK_AT_MAX_DAYS`]
    ///   ahead.
    pub fn new(
        reason: Option<&str>,
        note: Option<&str>,
        wait: &WaitInput<'_>,
        now_ms: u64,
    ) -> Result<Self, String> {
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

                Ok(Self::Block {
                    check_at_ms: wait.check_at_ms,
                    reason,
                    wait: check_wait(wait, now_ms)?,
                })
            }
            None if *wait != WaitInput::default() => Err("waits_on, member, and check_at are \
                                                          taken only when blocking, with a reason"
                .to_owned()),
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
            (
                Self::Block {
                    check_at_ms,
                    reason,
                    wait,
                },
                _,
            ) => {
                let blocked = Blocked {
                    check_at_ms: *check_at_ms,
                    reason: reason.clone(),
                    since_ms: current.map_or(at_ms, |blocked| blocked.since_ms),
                    waits_on: wait.clone(),
                };
                if current == Some(&blocked) {
                    return None;
                }

                Some(Change {
                    body: Some(describe(&blocked)),
                    blocked: Some(blocked),
                    kind: EventKind::TaskBlocked,
                })
            }
            (Self::Unblock(_), None) => None,
            (Self::Unblock(note), Some(_)) => Some(Change {
                blocked: None,
                body: note.clone(),
                kind: EventKind::TaskUnblocked,
            }),
        }
    }
}

/// Returns what the account `departing` leaving the project does to an open
/// task blocked as `blocked`: a wait on that member becomes an outside wait,
/// with the same reason, times, and date, since nobody of the project can
/// clear it any more. Any other block stays, which is `None`.
pub fn depart(blocked: &Blocked, departing: u64) -> Option<Change> {
    let Wait::Person {
        github_id,
        github_login,
    } = &blocked.waits_on
    else {
        return None;
    };
    let outside = Blocked {
        waits_on: Wait::Outside,
        ..blocked.clone()
    };

    (*github_id == departing).then(|| Change {
        body: Some(format!(
            "{}: {github_login} is no longer a member",
            describe(&outside)
        )),
        blocked: Some(outside),
        kind: EventKind::TaskBlocked,
    })
}

/// Returns the wait `input` names, with its `check_at` checked against
/// `now_ms`.
fn check_wait(input: &WaitInput<'_>, now_ms: u64) -> Result<Wait, String> {
    let name = input.waits_on.map_or_else(
        || "outside".to_owned(),
        |name| text::line(name).to_lowercase(),
    );
    let wait = match (name.as_str(), input.member) {
        ("person", Some(member)) => Wait::Person {
            github_id: member.github_id,
            github_login: member.github_login.clone(),
        },
        ("person", None) => return Err("member is required when waits_on is person".to_owned()),
        ("outside" | "date", Some(_)) => {
            return Err("member is taken only when waits_on is person".to_owned());
        }
        ("outside", None) => Wait::Outside,
        ("date", None) => Wait::Date,
        (other, _) if names_a_task(other) => {
            return Err(
                "waits_on cannot be a task: when the work waits on another task, add it with \
                 edit_task_dependencies"
                    .to_owned(),
            );
        }
        _ => {
            return Err(
                "waits_on must be person, outside, or date; a wait on another task is a \
                 dependency, which edit_task_dependencies adds"
                    .to_owned(),
            );
        }
    };
    check_at(&wait, input.check_at_ms, now_ms)?;

    Ok(wait)
}

/// Checks that `check_at_ms` is given where `wait` needs it and lies after
/// `now_ms` by at most [`BLOCK_CHECK_AT_MAX_DAYS`].
fn check_at(wait: &Wait, check_at_ms: Option<u64>, now_ms: u64) -> Result<(), String> {
    let Some(check_at_ms) = check_at_ms else {
        return if wait.is_outside() {
            Ok(())
        } else {
            Err(format!(
                "check_at is required when waits_on is {}",
                wait.as_str()
            ))
        };
    };
    if check_at_ms <= now_ms {
        return Err(
            "check_at must be in the future: a date is the start of that day in UTC, so name a \
             later one, or an RFC 3339 time"
                .to_owned(),
        );
    }
    if check_at_ms - now_ms > BLOCK_CHECK_AT_MAX_MS {
        return Err(format!(
            "check_at must be at most {BLOCK_CHECK_AT_MAX_DAYS} days ahead"
        ));
    }

    Ok(())
}

/// Returns whether the lowercase wait name `name` points at a task: `task`,
/// `task 12`, `#12`, or a bare number.
fn names_a_task(name: &str) -> bool {
    name.starts_with("task")
        || name.starts_with('#')
        || (!name.is_empty() && name.chars().all(|digit| digit.is_ascii_digit()))
}

/// Returns `blocked` as an event's body and every text answer word it: its
/// reason, followed by its wait and date in parentheses when it names
/// either.
pub fn describe(blocked: &Blocked) -> String {
    let mut parts = Vec::new();
    match &blocked.waits_on {
        Wait::Person { github_login, .. } => {
            parts.push(format!("waits on person {github_login}"));
        }
        Wait::Date => parts.push("waits on date".to_owned()),
        Wait::Outside if blocked.check_at_ms.is_some() => {
            parts.push("waits on outside".to_owned());
        }
        Wait::Outside => {}
    }
    if let Some(check_at_ms) = blocked.check_at_ms {
        parts.push(format!("check at {}", calendar::date(check_at_ms)));
    }
    if parts.is_empty() {
        return blocked.reason.clone();
    }

    format!("{} ({})", blocked.reason, parts.join(", "))
}

#[cfg(test)]
#[path = "block_test.rs"]
mod tests;
