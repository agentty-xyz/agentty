//! Why Sync refused a request: the outcomes a caller must react to, and the
//! failure that carries every other error.

use ag_sync_types::decision_change::DecisionChange;
use ag_sync_types::human_input::When;
use ag_sync_types::model::{Holder, Milestone, MilestoneStatus, TaskState, TaskSummary};

use crate::BoxError;
use crate::body::UnsettledClaims;
use crate::domain::automatic_release::LostClaim;
use crate::domain::task::TaskStatus;

/// A request Sync will not carry out as asked.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Refusal {
    /// A value is outside its limits; the message names the field.
    Invalid(String),
    /// No project has the key.
    ProjectNotFound,
    /// The project has no task with the number.
    TaskNotFound(u64),
    /// The project has no milestone with the number.
    MilestoneNotFound(u64),
    /// A project with the key exists.
    ProjectExists,
    /// The task is done or canceled.
    TaskClosed {
        /// Whether Sync finished it by itself when its pull request merged.
        by_merge: bool,
        /// The task's number.
        number: u64,
        /// Whether it is done or canceled.
        status: TaskStatus,
    },
    /// The task has no live claim to end.
    TaskUnclaimed(u64),
    /// The task is unset or forecast as `none`, so it takes no person's
    /// input.
    NoHumanInput(u64),
    /// Another claim holds the task, and the caller did not ask for, or may
    /// not make, a takeover.
    TaskHeld {
        /// The session that holds the task.
        holder: Holder,
        /// The task's number.
        number: u64,
        /// [`TaskState::InProgress`] or [`TaskState::Stale`].
        state: TaskState,
        /// Whether the caller asked for a takeover that the rules refuse.
        takeover_refused: bool,
        /// Whether the claim is stale and another account's, and the
        /// project keeps no `takeover` standing decision, so only that
        /// decision keeps the caller from taking it over.
        needs_decision: bool,
    },
    /// A `required` forecast of the task has no recorded input, so it takes
    /// no claim or takeover when it is due before start, and no finish when
    /// it is due at landing.
    HumanInputRequired(Box<Gated>),
    /// The account holds claims in the project that it settles before it
    /// starts other work there, so nothing was claimed or filed.
    UnsettledClaims {
        /// The claims to settle.
        claims: Box<UnsettledClaims>,
        /// Whether the refused claim was one of a new task.
        creating: bool,
    },
    /// The `claim_id` is not the task's live claim.
    NotYourClaim {
        /// What the events of the task's claims tell of the lost claim.
        lost: LostClaim,
        /// The task's number.
        number: u64,
    },
    /// The milestone is done or canceled, so it takes no new text and
    /// closes no further.
    MilestoneClosed {
        /// The milestone's number.
        number: u64,
        /// Whether it is done or canceled.
        status: MilestoneStatus,
    },
    /// The milestone is open, so there is nothing to reopen.
    MilestoneOpen(u64),
    /// An added dependency would close a cycle; the text names its tasks by
    /// number only.
    DependencyCycle(String),
    /// Open tasks that may describe the same work: `blocking`, those the
    /// request did not name as not duplicates, and `named`, those it did,
    /// each best first.
    PossibleDuplicates {
        /// The open tasks that block the request.
        blocking: Vec<TaskSummary>,
        /// The open tasks the request named as not duplicates.
        named: Vec<TaskSummary>,
    },
    /// Tasks of one `create_tasks` call that open tasks may already
    /// describe, by position; nothing of the call was created.
    PossibleDuplicatesInCall(Vec<CallDuplicates>),
    /// Another session holds the work a start asked for: `task`, with its
    /// holder and `milestone`, in the project whose key is `project`.
    TaskInProgress {
        /// The milestone the task is filed under.
        milestone: Box<Milestone>,
        /// The key of the project.
        project: String,
        /// The task, with its holder.
        task: Box<TaskSummary>,
    },
    /// A start of work would create a task, and no open milestone of the
    /// project whose key is `project` is close enough to file it under.
    MilestoneRequired {
        /// The key of the project.
        project: String,
    },
    /// Only the project's owner changes its invitations, its members, its
    /// ownership, its repositories, its standing decisions, its rules, and
    /// whether agents decide in it, decides the
    /// proposals for its ideas, and removes another account's usage report,
    /// and the asking member is not it.
    NotOwner,
    /// A standing decision was asked for a topic a person always answers;
    /// the message names those topics.
    AlwaysAsks(String),
    /// An agent may not decide the question: only a person answers it, it has
    /// an answer, the task asks none, or agents do not decide in the project;
    /// the message says which.
    NotDecidable(String),
    /// A person changed what an agent decided on the task, and the finishing
    /// session did not say that the work follows the change.
    DecisionChanged {
        /// The changed decisions, each with the person's latest answer.
        changes: Vec<DecisionChange>,
        /// The task's number.
        number: u64,
    },
    /// Only the project's owner and the creator of the task with the number
    /// change what an agent decided on it, and the asking member is neither.
    NotDecisionChanger(u64),
    /// The account to invite is a member of the project already.
    AlreadyMember,
    /// The project or the account has as many of something as it may, such
    /// as members, invitations, workers, sources of a task's usage,
    /// projects an agent creates, or live rules; the message says which.
    LimitReached(String),
    /// No pending invitation of the account has the identifier.
    InvitationNotFound,
    /// The account to remove is not a member of the project.
    MemberNotFound,
    /// The owner would leave the project or be removed from it, which must
    /// keep an owner.
    OwnerCannotLeave,
    /// The project took as many ideas as it may in one UTC day; the message
    /// says when the day ends.
    IdeaLimit(String),
    /// The project has no idea with the identifier.
    IdeaNotFound,
    /// The idea is not `proposed`, so no proposal waits for the owner to
    /// accept or reject.
    IdeaNotProposed,
    /// The project does not plan: no planner runs, or the host leaves the
    /// project out, so it takes no idea and shows none.
    PlanningOff,
    /// The account has no worker with the name.
    WorkerNotFound,
    /// The worker, by its name, still reports, so it is not removed: it
    /// would come back with its next report.
    WorkerOnline(String),
}

/// The task that a `required` forecast gates, and what it waits for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Gated {
    /// The gated task's number.
    pub number: u64,
    /// The key of the project the task is in.
    pub project: String,
    /// What the input is, as the forecast words it.
    pub what: String,
    /// When the input is due: before start, or at landing.
    pub when: When,
    /// The gated task and its milestone, which the service adds for a
    /// front end's answer; the tools need only the text.
    pub work: Option<(TaskSummary, Milestone)>,
}

impl Gated {
    /// Returns the text of the refusal, which names what the input is and
    /// `page`, where the person can answer it.
    pub fn message(&self, page: &str) -> String {
        ag_sync_types::human_input::required_message(self.number, &self.what, self.when, page)
    }

    /// Returns the text of the refusal with the path of the task's page, as
    /// the tools and the endpoint's errors word it.
    pub(crate) fn page_message(&self) -> String {
        self.message(&format!(
            "/sync/projects/{}/tasks/{}",
            self.project, self.number
        ))
    }
}

/// A task of a `create_tasks` call that the duplicate guard refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CallDuplicates {
    /// The similar open tasks its `not_duplicates` did not name, best
    /// first.
    pub blocking: Vec<TaskSummary>,
    /// The open tasks with its title, which it did not name: never in a
    /// printed `not_duplicates`.
    pub equal: Vec<TaskSummary>,
    /// The similar open tasks its `not_duplicates` named, best first.
    pub named: Vec<TaskSummary>,
    /// Its position in the call, counted from 1.
    pub position: usize,
    /// Its cleaned title.
    pub title: String,
}

impl Refusal {
    /// Returns the refusal of a value outside its limits. `message` names
    /// the field first.
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }

    /// Returns the refusal of the task at `position` of a `create_tasks`
    /// call: a value outside its limits names the position first, as in
    /// `@2: title ...`; any other refusal stays as it is.
    #[must_use]
    pub fn at(self, position: usize) -> Self {
        match self {
            Self::Invalid(message) => Self::Invalid(format!("@{position}: {message}")),
            other => other,
        }
    }
}

/// Why a request failed.
#[derive(Debug)]
pub enum SyncError {
    /// Sync refused it; the caller can act on why.
    Refused(Refusal),
    /// Something failed that the caller cannot fix, such as the store. It
    /// is logged, so it never carries task text, tokens, or claim ids.
    Internal(BoxError),
}

impl From<Refusal> for SyncError {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

impl From<BoxError> for SyncError {
    fn from(error: BoxError) -> Self {
        Self::Internal(error)
    }
}

#[cfg(test)]
#[path = "refusal_test.rs"]
mod tests;
