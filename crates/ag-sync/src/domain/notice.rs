//! Question notices: what Sync keeps of each email to a task's creator, so
//! a question is asked about once, and how a notice ends or tries again.

use crate::domain::project::{ProjectId, ProjectKey};
use crate::domain::refusal::Refusal;
use crate::domain::secret::SecretHash;
use crate::notice::NoticeOutcome;

/// What names a notice within its project: the task and the `set_at_ms` of
/// the forecast that is the question. A changed forecast is a new question,
/// so it is a new key.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct NoticeKey {
    /// The number of the task whose forecast is the question.
    pub task: u64,
    /// The forecast's `set_at_ms`.
    pub set_at_ms: u64,
}

impl NoticeKey {
    /// Returns the identifier of the notice in the project `project`: the hex
    /// of a SHA-256 over the project, the task, and the forecast time, so it
    /// is unique per question and a delivery can send under it once.
    pub fn id(&self, project: &ProjectKey) -> String {
        let name = format!(
            "sync/question-notice/v1/{}/{}/{}",
            project.as_str(),
            self.task,
            self.set_at_ms
        );

        hex::encode(SecretHash::of(&name).as_bytes())
    }
}

/// What names a milestone-closed notice within its project: the milestone and
/// the time it closed at. A milestone that is reopened and closes again is a
/// new close, so it is a new key.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ClosureKey {
    /// The milestone's number.
    pub milestone: u64,
    /// The milestone's `closed_at_ms`.
    pub closed_at_ms: u64,
}

impl ClosureKey {
    /// Returns the identifier of the notice in the project `project`: the hex
    /// of a SHA-256 over the project, the milestone, and the close time, so
    /// it is unique per close and a delivery can send under it once.
    pub fn id(&self, project: &ProjectKey) -> String {
        let name = format!(
            "sync/milestone-closed-notice/v1/{}/{}/{}",
            project.as_str(),
            self.milestone,
            self.closed_at_ms
        );

        hex::encode(SecretHash::of(&name).as_bytes())
    }
}

/// What names a stale-claim notice within its project: the task and since when
/// its claim has been quiet. A claim that has activity or is marked held until
/// a date starts a new quiet, so it is a new key.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct StaleKey {
    /// The task whose claim is quiet.
    pub task: u64,
    /// Since when the claim is quiet, as
    /// [`crate::domain::task::Hold::quiet_since_ms`] reads it.
    pub quiet_since_ms: u64,
    /// Whether it is a reminder that follows the notice. Sync records none,
    /// and ends a pending one that a store holds without a call.
    pub reminder: bool,
}

/// What names a wait notice within its project: the task, the `check_at` of
/// its block, and the member the block waits on. A store keeps one per task
/// and date, whoever it tells; a date that moves is a new key.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct WaitKey {
    /// The number of the blocked task.
    pub task: u64,
    /// The block's `check_at`, in Unix epoch milliseconds.
    pub check_at_ms: u64,
    /// The GitHub identifier of the member the block waits on, who is told.
    pub recipient_github_id: u64,
}

impl WaitKey {
    /// Returns the identifier of the notice in the project `project`: the hex
    /// of a SHA-256 over the project, the task, the date, and the member, so
    /// it is unique per notice and a delivery can send under it once.
    pub fn id(&self, project: &ProjectKey) -> String {
        let name = format!(
            "sync/wait-notice/v1/{}/{}/{}/{}",
            project.as_str(),
            self.task,
            self.check_at_ms,
            self.recipient_github_id
        );

        hex::encode(SecretHash::of(&name).as_bytes())
    }
}

/// What names a decision digest within its project: the last decision it
/// covers.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct DigestKey {
    /// The `seq` of the last decision the digest covers.
    pub through_seq: u64,
}

impl DigestKey {
    /// Returns the identifier of the digest in the project `project`: the hex
    /// of a SHA-256 over the project and the last decision, so it is unique
    /// per digest and a delivery can send under it once.
    pub fn id(&self, project: &ProjectKey) -> String {
        let name = format!(
            "sync/decision-digest/v1/{}/{}",
            project.as_str(),
            self.through_seq
        );

        hex::encode(SecretHash::of(&name).as_bytes())
    }
}

/// Returns the refusal of a digest through a decision its project lacks.
pub fn no_such_decision() -> Refusal {
    Refusal::invalid("through_seq must name a recorded decision of the project")
}

/// Where a notice stands.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum NoticeStatus {
    /// Waiting for its `due_at_ms`, or for another try.
    Pending,
    /// The delivery handed the notice to its sender.
    Sent,
    /// The delivery answered another outcome than `sent`: it sent nothing.
    Skipped,
    /// The question stopped being one, so no call was made or retried.
    Obsolete,
    /// Every attempt failed.
    Failed,
}

impl NoticeStatus {
    /// Returns the name the store keeps.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Sent => "sent",
            Self::Skipped => "skipped",
            Self::Obsolete => "obsolete",
            Self::Failed => "failed",
        }
    }

    /// Returns the status `name` spells, if any.
    pub fn parse(name: &str) -> Option<Self> {
        [
            Self::Pending,
            Self::Sent,
            Self::Skipped,
            Self::Obsolete,
            Self::Failed,
        ]
        .into_iter()
        .find(|status| status.as_str() == name)
    }
}

/// Returns the name the store keeps of `outcome`: the one the
/// delivery's answer spells.
pub fn outcome_name(outcome: NoticeOutcome) -> &'static str {
    match outcome {
        NoticeOutcome::Sent => "sent",
        NoticeOutcome::NoAddress => "no_address",
        NoticeOutcome::OptedOut => "opted_out",
        NoticeOutcome::NotEligible => "not_eligible",
        NoticeOutcome::Unconfigured => "unconfigured",
    }
}

/// Returns the outcome `name` spells, if any.
pub fn parse_outcome(name: &str) -> Option<NoticeOutcome> {
    [
        NoticeOutcome::Sent,
        NoticeOutcome::NoAddress,
        NoticeOutcome::OptedOut,
        NoticeOutcome::NotEligible,
        NoticeOutcome::Unconfigured,
    ]
    .into_iter()
    .find(|outcome| outcome_name(*outcome) == name)
}

/// How a pending notice ends.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NoticeEnding {
    /// The delivery answered `outcome`: `sent` for [`NoticeOutcome::Sent`],
    /// `skipped` for any other.
    Answered(NoticeOutcome),
    /// The question stopped being one before a call was made.
    Obsolete,
    /// The last attempt failed.
    Failed,
}

impl NoticeEnding {
    /// Returns the status a notice with this ending has.
    pub fn status(self) -> NoticeStatus {
        match self {
            Self::Answered(NoticeOutcome::Sent) => NoticeStatus::Sent,
            Self::Answered(_) => NoticeStatus::Skipped,
            Self::Obsolete => NoticeStatus::Obsolete,
            Self::Failed => NoticeStatus::Failed,
        }
    }

    /// Returns the delivery's answer, when it gave one.
    pub fn outcome(self) -> Option<NoticeOutcome> {
        match self {
            Self::Answered(outcome) => Some(outcome),
            Self::Obsolete | Self::Failed => None,
        }
    }

    /// Returns whether the ending follows a call, which counts as an
    /// attempt.
    fn follows_a_call(self) -> bool {
        !matches!(self, Self::Obsolete)
    }
}

/// What becomes of a pending notice.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NoticeChange {
    /// It stays pending and is due at `due_at_ms`; no call was made.
    Defer {
        /// When it is due again.
        due_at_ms: u64,
    },
    /// It ends.
    End(NoticeEnding),
    /// A call failed, and it is tried again at `due_at_ms`.
    Retry {
        /// When it is due again.
        due_at_ms: u64,
    },
    /// It ends after a call that [`Notice::started`] counted already.
    Settle(NoticeEnding),
}

impl NoticeChange {
    /// Returns the change for a notice whose call [`Notice::started`] counted
    /// before it was made, so that the call is not counted twice.
    #[must_use]
    pub fn of_started(self) -> Self {
        match self {
            Self::End(ending) => Self::Settle(ending),
            Self::Retry { due_at_ms } => Self::Defer { due_at_ms },
            Self::Defer { .. } | Self::Settle(_) => self,
        }
    }
}

/// A notice as the store keeps it, named by `Key`: a [`NoticeKey`] for a
/// question, a [`ClosureKey`] for a milestone that closed, a [`StaleKey`] for a
/// claim that went stale, a [`WaitKey`] for a block that waits on a member, a
/// [`DigestKey`] for what agents decided.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Notice<Key = NoticeKey> {
    /// How many calls were made for it.
    pub attempts: u64,
    /// When it was inserted.
    pub created_at_ms: u64,
    /// When it is next due, while it is pending.
    pub due_at_ms: u64,
    /// Names the notice.
    pub key: Key,
    /// What the delivery answered, for `sent` and `skipped` only.
    pub outcome: Option<NoticeOutcome>,
    /// Where it stands.
    pub status: NoticeStatus,
    /// When it was last changed: its ending, once it is not pending.
    pub updated_at_ms: u64,
}

impl<Key: Copy> Notice<Key> {
    /// Returns the notice `key` as inserted at `created_at_ms`, pending and
    /// due at `due_at_ms`, with no attempt made.
    pub fn new(key: Key, due_at_ms: u64, created_at_ms: u64) -> Self {
        Self {
            attempts: 0,
            created_at_ms,
            due_at_ms,
            key,
            outcome: None,
            status: NoticeStatus::Pending,
            updated_at_ms: created_at_ms,
        }
    }

    /// Returns the notice ended as `ending` at `now_ms`, counting the call
    /// the ending follows, or `None` when it is no longer pending.
    pub fn ended(&self, ending: NoticeEnding, now_ms: u64) -> Option<Self> {
        (self.status == NoticeStatus::Pending).then(|| Self {
            attempts: self.attempts + u64::from(ending.follows_a_call()),
            outcome: ending.outcome(),
            status: ending.status(),
            updated_at_ms: now_ms,
            ..*self
        })
    }

    /// Returns the pending notice after a failed attempt at `now_ms`, due
    /// again at `due_at_ms`, or `None` when it is no longer pending.
    pub fn rescheduled(&self, due_at_ms: u64, now_ms: u64) -> Option<Self> {
        (self.status == NoticeStatus::Pending).then(|| Self {
            attempts: self.attempts + 1,
            due_at_ms,
            updated_at_ms: now_ms,
            ..*self
        })
    }

    /// Returns the pending notice put off at `now_ms` until `due_at_ms`
    /// without an attempt, or `None` when it is no longer pending.
    pub fn deferred(&self, due_at_ms: u64, now_ms: u64) -> Option<Self> {
        (self.status == NoticeStatus::Pending).then_some(Self {
            due_at_ms,
            updated_at_ms: now_ms,
            ..*self
        })
    }

    /// Returns the pending notice as `change` leaves it at `now_ms`, or
    /// `None` when it is no longer pending.
    pub fn changed(&self, change: NoticeChange, now_ms: u64) -> Option<Self> {
        match change {
            NoticeChange::Defer { due_at_ms } => self.deferred(due_at_ms, now_ms),
            NoticeChange::End(ending) => self.ended(ending, now_ms),
            NoticeChange::Retry { due_at_ms } => self.rescheduled(due_at_ms, now_ms),
            NoticeChange::Settle(ending) => self.settled(ending, now_ms),
        }
    }

    /// Returns the notice ended as `ending` at `now_ms` after a call that
    /// [`Self::started`] counted, or `None` when it is no longer pending. It
    /// was last due at `now_ms`: the time a start sets is no attempt.
    fn settled(&self, ending: NoticeEnding, now_ms: u64) -> Option<Self> {
        self.ended(ending, now_ms).map(|ended| Self {
            attempts: self.attempts,
            due_at_ms: now_ms,
            ..ended
        })
    }
}

impl<Key: Copy + Eq> Notice<Key> {
    /// Returns the pending notice as a call that starts at `now_ms` leaves it,
    /// counted before it is made and due again at `due_at_ms` in case its end
    /// is never recorded, or `None` when the notice changed since it was read
    /// as `read`: another process has it.
    pub fn started(&self, read: &Self, due_at_ms: u64, now_ms: u64) -> Option<Self> {
        if self != read {
            return None;
        }

        self.rescheduled(due_at_ms, now_ms)
    }
}

/// Returns how many of a project's notices never arrived: those that failed
/// after the latest one that was sent, whatever their kinds. `endings` holds
/// the status and `updated_at_ms` of every notice the project keeps; one that
/// is pending, skipped, or obsolete counts for nothing.
pub fn undelivered(endings: impl Iterator<Item = (NoticeStatus, u64)>) -> u64 {
    let mut failed = Vec::new();
    let mut latest_sent_ms = None;
    for (status, at_ms) in endings {
        match status {
            NoticeStatus::Failed => failed.push(at_ms),
            NoticeStatus::Sent => latest_sent_ms = latest_sent_ms.max(Some(at_ms)),
            NoticeStatus::Pending | NoticeStatus::Skipped | NoticeStatus::Obsolete => {}
        }
    }

    failed
        .into_iter()
        .map(|at_ms| u64::from(Some(at_ms) > latest_sent_ms))
        .sum()
}

/// A project, the `seq` of its latest event, 0 before the first, and how
/// many members it has: the notifier compares them with what it last read to
/// find a project that changed. Joining a project adds no event, so the
/// count tells the notifier that its eligible readers changed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectHead {
    /// The sequence number of the latest event.
    pub latest_seq: u64,
    /// How many members the project has.
    pub members: u64,
    /// The project.
    pub project: ProjectId,
}

/// A pending notice that is due, with the project it belongs to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DueNotice<Key = NoticeKey> {
    /// The notice.
    pub notice: Notice<Key>,
    /// The project the notice belongs to.
    pub project: ProjectId,
}

#[cfg(test)]
#[path = "notice_test.rs"]
mod tests;
