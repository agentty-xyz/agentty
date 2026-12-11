//! Ideas: what a project takes of a member's free-form text and how an idea
//! moves while a planner turns it into a proposal. The types and the states
//! are [`ag_sync_types::idea`] and [`ag_sync_types::proposal`]; this module
//! decides a submission against the day's limit and the moves of the
//! planner's run and the owner's decision, which every store applies under
//! the project's lock.

use ag_sync_types::idea::{self, Idea, IdeaState};
use ag_sync_types::limit::{IDEA_FAILURE_MAX_CHARS, IDEA_REJECTION_MAX_CHARS, IDEAS_PER_DAY};
use ag_sync_types::model::MemberRole;
use ag_sync_types::proposal::Proposal;
use ag_sync_types::text;

use crate::BoxError;
use crate::clock::rfc3339;
use crate::domain::account::Account;
use crate::domain::activity::DAY_MS;
use crate::domain::project::ProjectKey;
use crate::domain::refusal::Refusal;
use crate::domain::secret::{self, IDEA_ID_PREFIX};
use crate::entropy::Entropy;

/// The session label of the events a planner run appends.
pub const PLANNER_SESSION: &str = "planner";

/// How many times a planner run may take an idea in all: a run that Sync's
/// stop interrupted counts, and the idea of a third interrupted run is
/// failed instead of taken again.
pub const MAX_RUNS: u32 = 3;

/// Why an idea whose [`MAX_RUNS`] runs were all interrupted is failed.
const INTERRUPTED: &str = "The planner run was interrupted 3 times";

/// What the failure of a planner run says when it names no reason.
const NO_REASON: &str = "The planner run failed";

/// What names an idea within its project: [`IDEA_ID_PREFIX`] and 24
/// lowercase hexadecimal digits, random and unrelated to its project and
/// submitter.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct IdeaId(String);

impl IdeaId {
    /// Returns a new random identifier from `entropy`.
    ///
    /// # Errors
    ///
    /// Returns an error when `entropy` fails.
    pub fn issue(entropy: &dyn Entropy) -> Result<Self, BoxError> {
        Ok(Self(secret::idea_id(entropy)?))
    }

    /// Returns `value` as an idea identifier, or `None` for any other
    /// shape, which names no idea.
    pub fn parse(value: &str) -> Option<Self> {
        value
            .strip_prefix(IDEA_ID_PREFIX)
            .is_some_and(|digits| {
                digits.len() == 24
                    && digits
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
            })
            .then(|| Self(value.to_owned()))
    }

    /// Returns the identifier of `idea`, which a store holds: it was
    /// issued, and every read of the idea answers it.
    pub fn of(idea: &Idea) -> Self {
        Self(idea.id.clone())
    }

    /// Returns the identifier's text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Returns the UTC day of `at_ms` as the times it spans: its first
/// millisecond and the first of the next day.
pub fn day_of(at_ms: u64) -> (u64, u64) {
    let start = at_ms - at_ms % DAY_MS;

    (start, start.saturating_add(DAY_MS))
}

/// Decides taking the idea `text` of `submitter` at `at_ms` in the project
/// `project`, which took `taken_today` ideas on that UTC day, and returns
/// the idea as stored: `submitted`, with the text cleaned.
///
/// # Errors
///
/// Refuses with [`Refusal::Invalid`] naming `text` when it is empty or too
/// long once cleaned, which counts for nothing, and then with
/// [`Refusal::IdeaLimit`], which says when the day ends, when the project
/// has taken [`IDEAS_PER_DAY`] ideas that day.
pub fn submit(
    (id, project): (&IdeaId, &ProjectKey),
    text: &str,
    taken_today: usize,
    (submitter, at_ms): (&Account, u64),
) -> Result<Idea, Refusal> {
    let text = idea::clean_text(text).map_err(Refusal::invalid)?;
    if taken_today >= IDEAS_PER_DAY {
        let (_, ends_at_ms) = day_of(at_ms);

        return Err(Refusal::IdeaLimit(idea::limit_message(&rfc3339(
            ends_at_ms,
        ))));
    }

    Ok(Idea {
        failure: None,
        id: id.as_str().to_owned(),
        project: project.as_str().to_owned(),
        proposal: None,
        state: IdeaState::Submitted,
        submitted_at_ms: at_ms,
        submitter: submitter.github_login.clone(),
        text,
    })
}

/// Returns `idea` once a planner run takes it, or `None` when it is not
/// `submitted`.
pub fn begin_planning(idea: &Idea) -> Option<Idea> {
    moved(idea, IdeaState::Planning, |idea| idea)
}

/// What recovering an idea that a stopped run left `planning` makes of it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Recovery {
    /// The idea waits again as `submitted`, for a new run.
    Requeue(Idea),
    /// The idea is `failed`, because its runs are spent.
    Fail(Idea),
}

impl Recovery {
    /// Returns the idea as recovery leaves it.
    pub fn idea(&self) -> &Idea {
        match self {
            Self::Requeue(idea) | Self::Fail(idea) => idea,
        }
    }
}

/// Returns whether a run still holds the idea that moved to `planning` at
/// `updated_at_ms`, `now_ms` being before the end of its `lease_ms`. A run
/// that holds an idea, possibly of another instance, is never taken over.
pub fn held(updated_at_ms: u64, (now_ms, lease_ms): (u64, u64)) -> bool {
    updated_at_ms.saturating_add(lease_ms) > now_ms
}

/// Returns what recovers the `planning` idea that `runs` runs took and none
/// holds: back to `submitted`, or `failed` once [`MAX_RUNS`] runs took it;
/// `None` when it is not `planning`.
pub fn recover(idea: &Idea, runs: u32) -> Option<Recovery> {
    if runs >= MAX_RUNS {
        fail(idea, INTERRUPTED).map(Recovery::Fail)
    } else {
        moved(idea, IdeaState::Submitted, |idea| idea).map(Recovery::Requeue)
    }
}

/// Returns `idea` once the planner proposes `proposal` for it, or `None`
/// when it is not `planning`.
pub fn propose(idea: &Idea, proposal: &Proposal) -> Option<Idea> {
    moved(idea, IdeaState::Proposed, |idea| Idea {
        proposal: Some(proposal.clone()),
        ..idea
    })
}

/// Returns `idea` once its planner run fails for `reason`, kept as one
/// cleaned line of at most [`IDEA_FAILURE_MAX_CHARS`] characters, or `None`
/// when it is not `planning`.
pub fn fail(idea: &Idea, reason: &str) -> Option<Idea> {
    moved(idea, IdeaState::Failed, |idea| Idea {
        failure: Some(failure_reason(reason)),
        ..idea
    })
}

/// Decides the owner's accept of `proposal` for `found`, the idea the
/// project holds, for the member whose role is `role`, and returns the idea
/// once accepted, holding the proposal that was applied.
///
/// # Errors
///
/// Refuses with [`Refusal::NotOwner`] for any role but the owner's, then
/// with [`Refusal::IdeaNotFound`] for no idea and [`Refusal::IdeaNotProposed`]
/// for one that is not `proposed`.
pub fn accept(
    role: MemberRole,
    found: Option<&Idea>,
    proposal: &Proposal,
) -> Result<Idea, Refusal> {
    let waiting = decidable(role, found)?;

    moved(waiting, IdeaState::Accepted, |idea| Idea {
        proposal: Some(proposal.clone()),
        ..idea
    })
    .ok_or(Refusal::IdeaNotProposed)
}

/// Decides the owner's reject of `found` with `reason` for the member whose
/// role is `role`, and returns the idea once rejected, with its proposal as
/// it was, and the body of the `idea_rejected` event.
///
/// # Errors
///
/// Refuses as [`accept`] does, then with [`Refusal::Invalid`] naming
/// `reason` when it is longer than [`IDEA_REJECTION_MAX_CHARS`] characters
/// on one cleaned line.
pub fn reject(
    role: MemberRole,
    found: Option<&Idea>,
    reason: &str,
) -> Result<(Idea, String), Refusal> {
    let waiting = decidable(role, found)?;
    let reason = text::bounded("reason", text::line(reason), 0, IDEA_REJECTION_MAX_CHARS)
        .map_err(Refusal::invalid)?;
    let rejected =
        moved(waiting, IdeaState::Rejected, |idea| idea).ok_or(Refusal::IdeaNotProposed)?;
    let body = if reason.is_empty() {
        rejected.id.clone()
    } else {
        format!("{}: {reason}", rejected.id)
    };

    Ok((rejected, body))
}

/// Returns the body of the `idea_accepted` event of the idea `id`, whose
/// tasks `tasks` were created, in order, under the milestone `milestone`.
pub fn accepted_body(id: &IdeaId, milestone: u64, tasks: &[u64]) -> String {
    let tasks: Vec<String> = tasks.iter().map(|number| format!("#{number}")).collect();

    format!(
        "{}: milestone {milestone}, tasks {}",
        id.as_str(),
        tasks.join(", ")
    )
}

/// Returns `found` when `role` is the owner's and the idea is `proposed`.
fn decidable(role: MemberRole, found: Option<&Idea>) -> Result<&Idea, Refusal> {
    if role != MemberRole::Owner {
        return Err(Refusal::NotOwner);
    }
    let found = found.ok_or(Refusal::IdeaNotFound)?;
    if found.state != IdeaState::Proposed {
        return Err(Refusal::IdeaNotProposed);
    }

    Ok(found)
}

/// Returns the reason `reason` names as the idea keeps it: one cleaned
/// line, cut to [`IDEA_FAILURE_MAX_CHARS`] characters, which says that the
/// run failed when nothing is left.
pub fn failure_reason(reason: &str) -> String {
    let line: String = text::line(reason)
        .chars()
        .take(IDEA_FAILURE_MAX_CHARS)
        .collect();
    let line = line.trim_end();

    if line.is_empty() {
        NO_REASON.to_owned()
    } else {
        line.to_owned()
    }
}

/// Returns `idea` as readers see it: its text, its failure, and its
/// submitter cleaned again.
pub fn answer(idea: Idea) -> Idea {
    Idea {
        failure: idea.failure.as_deref().map(text::line),
        submitter: text::line(&idea.submitter),
        text: text::text(&idea.text),
        ..idea
    }
}

/// Returns `idea` in `next`, changed by `change`, or `None` when its state
/// may not become `next`.
fn moved(idea: &Idea, next: IdeaState, change: impl FnOnce(Idea) -> Idea) -> Option<Idea> {
    idea.state.can_become(next).then(|| {
        change(Idea {
            state: next,
            ..idea.clone()
        })
    })
}

#[cfg(test)]
#[path = "idea_test.rs"]
mod tests;
