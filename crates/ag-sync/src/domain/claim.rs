//! Claims: who may take a task, take one over, and act on it with a
//! `claim_id`.

use ag_sync_types::calendar;
use ag_sync_types::human_input::When;
use ag_sync_types::limit::{
    HELD_UNTIL_MAX_DAYS, HELD_UNTIL_MAX_MS, NOTE_MAX_CHARS, SESSION_MAX_CHARS,
};
use ag_sync_types::model::{EventKind, TaskState};

use crate::clock::rfc3339;
use crate::domain::account::Account;
use crate::domain::project::ProjectKey;
use crate::domain::refusal::Refusal;
use crate::domain::secret::SecretHash;
use crate::domain::task::{self, Hold, Staleness, Task, TaskEntry};
use crate::domain::{closing_check, text};

/// A note a claim's holder adds to its task, and what it does to the time the
/// claim is marked held until.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Note {
    /// What the note does to the mark.
    pub held: HeldChange,
    /// The note's text, cleaned and in its limits, which says what the note
    /// does to the mark when it changes it.
    pub text: String,
}

impl Note {
    /// Returns a note of `text` that keeps the claim's mark as it is.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            held: HeldChange::Keep,
            text: text.into(),
        }
    }

    /// Returns the note a holder adds at `now_ms`: `note`, its text, and what
    /// `held_until` does to the claim's mark. Left out, it keeps the mark;
    /// empty, it clears it; and a date or an RFC 3339 time, as
    /// [`calendar::instant`] reads it, marks the claim held until then. A
    /// change of the mark is written after the text, so the note's event
    /// records it.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] naming `note` for a text outside its
    /// limits, the line that records the mark included, and naming
    /// `held_until` for a time that is none, has passed, or lies more than
    /// [`HELD_UNTIL_MAX_DAYS`] days ahead.
    pub fn with_held_until(
        note: &str,
        held_until: Option<&str>,
        now_ms: u64,
    ) -> Result<Self, Refusal> {
        let text = text::text("note", note, 1, NOTE_MAX_CHARS)?;
        let (held, line) = match held_until.map(str::trim) {
            None => return Ok(Self::new(text)),
            Some("") => (HeldChange::Clear, "No longer held on purpose".to_owned()),
            Some(until) => {
                let until_ms = held_until_ms(until, now_ms)?;

                (
                    HeldChange::Until(until_ms),
                    format!("Held until {}", rfc3339(until_ms)),
                )
            }
        };
        let recorded = format!("{text}\n\n{line}");
        let over = recorded.chars().count().saturating_sub(NOTE_MAX_CHARS);
        if over > 0 {
            return Err(Refusal::invalid(format!(
                "note must be {over} characters shorter: with held_until, Sync records the \
                 claim's mark after it, within the same {NOTE_MAX_CHARS} characters"
            )));
        }

        Ok(Self {
            held,
            text: recorded,
        })
    }
}

/// Returns the time `held_until` names, in Unix epoch milliseconds, when a
/// claim may be marked held until it at `now_ms`.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `held_until` otherwise.
fn held_until_ms(held_until: &str, now_ms: u64) -> Result<u64, Refusal> {
    let until_ms = calendar::instant(held_until).ok_or_else(|| {
        Refusal::invalid(
            "held_until must be a date, as YYYY-MM-DD, or an RFC 3339 time, such as \
             2026-12-24T09:00:00Z, or empty to clear the mark",
        )
    })?;
    if until_ms <= now_ms {
        return Err(Refusal::invalid(
            "held_until must be in the future: a date is the start of that day in UTC, so name a \
             later one, or an RFC 3339 time",
        ));
    }
    if until_ms - now_ms > HELD_UNTIL_MAX_MS {
        return Err(Refusal::invalid(format!(
            "held_until must be at most {HELD_UNTIL_MAX_DAYS} days ahead"
        )));
    }

    Ok(until_ms)
}

/// What a write does to the time a live claim is marked held on purpose
/// until, its [`Hold::held_until_ms`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HeldChange {
    /// Leaves the mark as it is, set or not.
    Keep,
    /// Takes the mark away.
    Clear,
    /// Marks the claim held until this time, in Unix epoch milliseconds.
    Until(u64),
}

/// A session's request to hold a task.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClaimRequest {
    /// The account that asks for the claim.
    pub account: Account,
    /// The hash of the new claim's `claim_id`.
    pub id_hash: SecretHash,
    /// The label of the asking session.
    pub session: Option<String>,
    /// The time of the request and the stale threshold.
    pub staleness: Staleness,
    /// Whether the caller asks to end another live claim.
    pub takeover: bool,
    /// Whether the project keeps a `takeover` standing decision, which
    /// allows taking over another account's stale claim. A store reads it in
    /// the same step that grants the claim.
    pub takeover_decision: bool,
    /// The name of the account's worker the claim is for, if any, which
    /// [`check_worker`] must accept before the claim is granted.
    pub worker: Option<String>,
}

impl ClaimRequest {
    /// Returns the request of `account`'s session labeled `session` for a
    /// claim whose `claim_id` hashes to `id_hash`, for no worker.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] naming `session` when the label is too
    /// long.
    pub fn new(
        account: Account,
        id_hash: SecretHash,
        session: Option<&str>,
        staleness: Staleness,
        takeover: bool,
    ) -> Result<Self, Refusal> {
        Ok(Self {
            account,
            id_hash,
            session: session_label(session)?,
            staleness,
            takeover,
            takeover_decision: false,
            worker: None,
        })
    }

    /// Returns the request for the account's worker `worker`, or for none
    /// when it is left out or blank.
    #[must_use]
    pub fn for_worker(self, worker: Option<&str>) -> Self {
        Self {
            worker: worker
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned),
            ..self
        }
    }

    /// Returns the hold the claim records, taken now.
    pub fn hold(&self) -> Hold {
        Hold {
            account: self.account.clone(),
            claimed_at_ms: self.staleness.now_ms,
            last_activity_at_ms: self.staleness.now_ms,
            session: self.session.clone(),
            worker: self.worker.clone(),
            held_until_ms: None,
        }
    }
}

/// Returns `request` with the worker it names spelled as `workers`, the
/// names of the account's workers, spell it, or unchanged when it names
/// none. A store loads the names in the same step that grants the claim.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `worker` when no worker of the
/// account bears that name in any letter case.
pub fn check_worker(request: ClaimRequest, workers: &[String]) -> Result<ClaimRequest, Refusal> {
    let Some(asked) = &request.worker else {
        return Ok(request);
    };
    let Some(name) = workers.iter().find(|name| name.eq_ignore_ascii_case(asked)) else {
        return Err(Refusal::invalid(
            "worker must be the name of one of your account's workers, as report_worker reported \
             it; report the machine first, or leave worker out",
        ));
    };

    Ok(ClaimRequest {
        worker: Some(name.clone()),
        ..request
    })
}

/// Checks that a creation names a worker, `worker`, only when it `claims`
/// the new task, since a worker is recorded on a claim.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `worker` for a worker that is not
/// blank on a creation without a claim.
pub fn check_worker_claims(claims: bool, worker: Option<&str>) -> Result<(), Refusal> {
    if !claims && worker.is_some_and(|name| !name.trim().is_empty()) {
        return Err(Refusal::invalid(
            "worker names the worker that holds the new task, so it needs claim=true",
        ));
    }

    Ok(())
}

/// Returns whether `hold` names a worker other than the one `request` names.
/// A request or a hold without a worker names no other worker.
fn other_worker(hold: &Hold, request: &ClaimRequest) -> bool {
    match (&hold.worker, &request.worker) {
        (Some(holding), Some(asking)) => !holding.eq_ignore_ascii_case(asking),
        _ => false,
    }
}

/// Returns the cleaned session label a caller gave, or nothing when it gave
/// none or a blank one. A claim and a task created without one limit it
/// alike.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `session` when the label is too long
/// or is [`closing_check::SESSION`], which tells the checks Sync files from
/// the tasks of a session.
pub fn session_label(session: Option<&str>) -> Result<Option<String>, Refusal> {
    let label = text::optional_line("session", session, SESSION_MAX_CHARS)?;
    if label.as_deref() == Some(closing_check::SESSION) {
        return Err(Refusal::invalid(format!(
            "session must not be `{}`, the label of the checks Sync files itself; choose another",
            closing_check::SESSION
        )));
    }

    Ok(label)
}

/// How a granted claim takes the task.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClaimDecision {
    /// No session held it.
    Fresh,
    /// The live claim ends and the caller's replaces it.
    TakeOver,
}

impl ClaimDecision {
    /// Returns the kind of the event that records the claim.
    pub fn event_kind(self) -> EventKind {
        match self {
            Self::Fresh => EventKind::TaskClaimed,
            Self::TakeOver => EventKind::ClaimTakenOver,
        }
    }
}

/// Decides whether `request` may hold `entry`, a task of the project `key`.
/// A takeover is allowed when the caller is the account that holds the
/// task, or when the task is stale and the account holds it or the project
/// keeps a `takeover` standing decision. A live claim that names one of the
/// account's workers is not taken over by a request that names another: one
/// worker never ends another's live claim, while the same worker and a
/// session that names no worker may. A claim or a takeover that the rules
/// allow is refused while a
/// `required` forecast due before start has no recorded input, which leaves
/// a claim already held as it is.
///
/// # Errors
///
/// Returns [`Refusal::TaskClosed`] for a closed task,
/// [`Refusal::TaskHeld`] while another claim holds it and no takeover is
/// asked for or allowed, which says when only the project's `takeover`
/// decision is missing, and then [`Refusal::HumanInputRequired`] for the
/// gated claim or takeover.
pub fn decide(
    entry: &TaskEntry,
    request: &ClaimRequest,
    key: &ProjectKey,
) -> Result<ClaimDecision, Refusal> {
    task::check_open(&entry.task)?;
    let Some(hold) = &entry.hold else {
        entry.task.check_gate(key, When::BeforeStart)?;

        return Ok(ClaimDecision::Fresh);
    };
    let stale = request.staleness.is_stale(hold);
    let same_account = hold.account.github_id == request.account.github_id;
    let own = same_account && !other_worker(hold, request);
    let needs_decision = stale && !same_account && !request.takeover_decision;
    if request.takeover && (own || (stale && !needs_decision)) {
        entry.task.check_gate(key, When::BeforeStart)?;

        return Ok(ClaimDecision::TakeOver);
    }

    Err(Refusal::TaskHeld {
        holder: hold.to_api(request.staleness),
        number: entry.task.number,
        state: if stale {
            TaskState::Stale
        } else {
            TaskState::InProgress
        },
        takeover_refused: request.takeover,
        needs_decision,
    })
}

/// Checks that `proof`, the hash of the `claim_id` a caller presents, is
/// `live`, the hash of `task`'s live claim, as adding a note, finishing, and
/// releasing require.
///
/// # Errors
///
/// Returns [`Refusal::TaskClosed`] for a closed task and
/// [`Refusal::NotYourClaim`] when the task has no live claim or another one.
pub fn check_proof(
    task: &Task,
    live: Option<&SecretHash>,
    proof: &SecretHash,
) -> Result<(), Refusal> {
    task::check_open(task)?;
    if live == Some(proof) {
        return Ok(());
    }

    Err(Refusal::NotYourClaim(task.number))
}

/// Checks that `entry` has a live claim for an administrator to end.
///
/// # Errors
///
/// Returns [`Refusal::TaskUnclaimed`] when it has none.
pub fn check_held(entry: &TaskEntry) -> Result<(), Refusal> {
    match entry.hold {
        Some(_) => Ok(()),
        None => Err(Refusal::TaskUnclaimed(entry.task.number)),
    }
}

#[cfg(test)]
#[path = "claim_test.rs"]
mod tests;
