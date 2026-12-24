//! The values Sync reads and writes: what a task, a milestone, a log entry,
//! a roadmap, and a status are, as the JSON a reader gets them. Times are
//! milliseconds since the Unix epoch in fields that end in `_at_ms`.

use serde::{Deserialize, Serialize};

use crate::health::BoardHealth;
use crate::human_input::{Kind, Level, Topic, When};
use crate::review::ReviewTask;
use crate::roadmap::RoadmapState;
use crate::usage::{MilestoneUsage, SourceUsage};

/// The person a request acts for, as the server vouches for them.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Actor {
    /// GitHub's stable numeric account identifier.
    pub github_id: u64,
    /// The account's GitHub login.
    pub github_login: String,
}

/// What a task is for: ordinary work, the fix of a defect found in merged
/// code, in CI, or by a user, a checkpoint for work not planned yet, a spike
/// that tests a hypothesis, or a review of the project's health.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    /// Ordinary work, and every task an answer names no kind for.
    #[default]
    Task,
    /// The fix of a defect.
    Bug,
    /// Work not planned yet: whoever takes it plans it and files the tasks
    /// it produces as its follow-ups.
    Checkpoint,
    /// A time-boxed experiment on a hypothesis that ends in a recorded
    /// outcome rather than in landed work; see [`Spike`].
    Spike,
    /// A time-boxed review of the project through one lens, which Sync files
    /// when its schedule is due and which ends in a recorded review rather
    /// than in landed work; see [`ReviewTask`].
    Review,
}

impl TaskKind {
    /// Returns the kind's name, as it is serialized.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Bug => "bug",
            Self::Checkpoint => "checkpoint",
            Self::Spike => "spike",
            Self::Review => "review",
        }
    }

    /// Returns whether the kind is [`TaskKind::Task`], which an answer
    /// leaves out.
    pub fn is_task(&self) -> bool {
        *self == Self::Task
    }
}

/// The hypothesis a spike tests, as the spike keeps it once filed.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Spike {
    /// What the spike tests, one line of at most
    /// [`SPIKE_HYPOTHESIS_MAX_CHARS`](crate::limit::SPIKE_HYPOTHESIS_MAX_CHARS)
    /// characters.
    pub hypothesis: String,
    /// What is left out of the experiment, at most
    /// [`SPIKE_OUT_OF_SCOPE_MAX`](crate::limit::SPIKE_OUT_OF_SCOPE_MAX) lines
    /// of at most
    /// [`SPIKE_OUT_OF_SCOPE_LINE_MAX_CHARS`](crate::limit::SPIKE_OUT_OF_SCOPE_LINE_MAX_CHARS)
    /// characters; left out when there is none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub out_of_scope: Vec<String>,
    /// How the spike will show whether the hypothesis holds, one line of at
    /// most [`SPIKE_SIGNAL_MAX_CHARS`](crate::limit::SPIKE_SIGNAL_MAX_CHARS)
    /// characters.
    pub signal: String,
    /// How many whole hours the work may take once claimed, from
    /// [`TIME_BOX_MIN_HOURS`](crate::limit::TIME_BOX_MIN_HOURS)
    /// to [`TIME_BOX_MAX_HOURS`](crate::limit::TIME_BOX_MAX_HOURS).
    pub time_box_hours: u64,
}

/// What a finished spike found out about its hypothesis.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpikeOutcome {
    /// The signal showed the hypothesis holds.
    Confirmed,
    /// The signal showed the hypothesis does not hold.
    Refuted,
    /// The spike could not tell either way.
    Inconclusive,
}

impl SpikeOutcome {
    /// Every outcome, in the order a status lists them.
    pub const ALL: [Self; 3] = [Self::Confirmed, Self::Refuted, Self::Inconclusive];

    /// Returns the outcome's name, as it is serialized.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Refuted => "refuted",
            Self::Inconclusive => "inconclusive",
        }
    }

    /// Returns the outcome `name` names, as [`SpikeOutcome::as_str`] spells
    /// it.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|outcome| outcome.as_str() == name)
    }
}

/// What a reader sees of a task, derived from its stored status and claim.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    /// Open, and no session holds it.
    Unclaimed,
    /// Open, and a session holds it.
    InProgress,
    /// Open, held, and quiet for longer than the stale threshold.
    Stale,
    /// Finished.
    Done,
    /// Abandoned on purpose.
    Canceled,
}

impl TaskState {
    /// Returns the state's name, as it is serialized.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unclaimed => "unclaimed",
            Self::InProgress => "in_progress",
            Self::Stale => "stale",
            Self::Done => "done",
            Self::Canceled => "canceled",
        }
    }
}

/// What an event records.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    /// A task was created.
    TaskCreated,
    /// A session claimed an unclaimed task.
    TaskClaimed,
    /// A session ended the live claim and took a new one.
    ClaimTakenOver,
    /// The holder added a note; the body is the note.
    NoteAdded,
    /// The live claim ended without finishing; the body is the note, if any.
    ClaimReleased,
    /// The holder finished the task; the body is the summary.
    TaskFinished,
    /// The task was canceled; the body is the reason.
    TaskCanceled,
    /// A milestone was created.
    MilestoneCreated,
    /// A milestone's title or goal changed.
    MilestoneEdited,
    /// A milestone was placed or moved in the project's order; the body is
    /// where it moved, as `before M3, was 4th` or `before M3` at creation.
    MilestoneMoved,
    /// A milestone's urgency changed; the body is the new urgency and the
    /// old one, as `P0, was P1`.
    MilestoneUrgencyChanged,
    /// The milestone began to depend on another; the body names it, as
    /// `M2`.
    MilestoneDependencyAdded,
    /// The milestone stopped depending on another; the body names it, as
    /// `M2`.
    MilestoneDependencyRemoved,
    /// A milestone was closed as done.
    MilestoneDone,
    /// A milestone was closed as canceled.
    MilestoneCanceled,
    /// A closed milestone was opened again.
    MilestoneReopened,
    /// A task was filed under the milestone the event names.
    TaskMilestoneSet,
    /// A task left the milestone the event names for none, when a task
    /// could be filed under none: the log keeps such events, and no change
    /// appends one now.
    TaskMilestoneCleared,
    /// The task began to depend on another; the body names it, as `#12`.
    TaskDependencyAdded,
    /// The task stopped depending on another; the body names it, as `#12`.
    TaskDependencyRemoved,
    /// The task gained a link or a link's label changed; the body is the
    /// link, as `label: target` or its target alone.
    TaskLinkAdded,
    /// The task lost a link; the body is its target.
    TaskLinkRemoved,
    /// The task's kind was corrected; the body is the new kind, with where
    /// a bug was found, as `bug, found in <target>`.
    TaskKindChanged,
    /// The task was blocked, or its reason changed; the body is the reason.
    TaskBlocked,
    /// The task was unblocked; the body is the note, if any.
    TaskUnblocked,
    /// The task's title, brief, or both were corrected; the body names what
    /// changed, with the title a rename replaced, as `title, was "<old>"`.
    TaskEdited,
    /// The task came to name a repository; the body is it, with the one it
    /// named before, as `owner/name, was other/name`.
    TaskRepositorySet,
    /// The task's human-input forecast was set or changed; the body is the
    /// forecast, as `required, decision, before start: <what>` or `none`,
    /// with the level it replaced, as `, was likely`.
    TaskHumanInputSet,
    /// A person or a standing decision recorded input for the task; the
    /// body is the text, which for a decision's is
    /// `from the standing decision on merge: <text>`.
    HumanInputRecorded,
    /// Revoking a standing decision, or changing the forecast to a question
    /// it does not cover, withdrew its recorded input from the task; the body
    /// is `from the standing decision on merge`.
    HumanInputWithdrawn,
    /// The project began to list a repository; the body is it. The event
    /// names neither a task nor a milestone.
    ProjectRepositoryAdded,
    /// The project stopped listing a repository; the body is it. The event
    /// names neither a task nor a milestone.
    ProjectRepositoryRemoved,
    /// The owner set a standing decision; the body is the topic and the
    /// text, as `merge: <text>`, with the text it replaced, as
    /// `, was "<old text>"`. The event names neither a task nor a milestone.
    DecisionSet,
    /// The owner revoked a standing decision; the body is its topic. The
    /// event names neither a task nor a milestone.
    DecisionRevoked,
    /// An agent that holds the task made a choice; the body is the question on
    /// its first line and the choice from the second on. The choice is the
    /// agent's and never a person's answer.
    DecisionRecorded,
    /// The owner said whether agents decide questions of their tasks; the
    /// body is `on` or `off`. The event names neither a task nor a milestone.
    AgentsDecideSet,
    /// The owner approved a rule or replaced one; the body is its question on
    /// the first line and its text from the second on. The event names
    /// neither a task nor a milestone.
    RuleSet,
    /// The owner revoked a rule; the body is its question. The event names
    /// neither a task nor a milestone.
    RuleRevoked,
    /// A person submitted an idea; the body is its identifier. The event
    /// names neither a task nor a milestone.
    IdeaSubmitted,
    /// The planner proposed a plan for the idea; the body is its
    /// identifier. The event names neither a task nor a milestone.
    IdeaProposed,
    /// The planner run ended without a valid proposal; the body is the
    /// idea's identifier. The event names neither a task nor a milestone.
    IdeaFailed,
    /// The owner accepted the proposal for the idea; the body is its
    /// identifier, then `: milestone 7, tasks #31, #32` with the milestone
    /// the tasks were filed under and the tasks it created, in order. The
    /// event names neither a task nor a milestone.
    IdeaAccepted,
    /// The owner rejected the proposal for the idea; the body is its
    /// identifier, then `: ` and the owner's reason when it gave one. The
    /// event names neither a task nor a milestone.
    IdeaRejected,
    /// A held task's time box passed before it finished; the body is the
    /// time box, as `8 hours`.
    TimeBoxPassed,
    /// The owner set the review schedule of a lens, or edited it; the body is
    /// the lens's name. The event names no task, and a milestone only as the
    /// schedule's.
    ReviewScheduleSet,
    /// The owner removed the review schedule of a lens; the body is the
    /// lens's name. The event names no task, and a milestone only as the
    /// removed schedule's.
    ReviewScheduleRemoved,
    /// A review was finished with its record; the body is the lens's name,
    /// then `: ` and `clean` or the number of findings. The event names the
    /// review task.
    ReviewRecorded,
}

impl EventKind {
    /// Returns the kind's name, as it is serialized.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TaskCreated => "task_created",
            Self::TaskClaimed => "task_claimed",
            Self::ClaimTakenOver => "claim_taken_over",
            Self::NoteAdded => "note_added",
            Self::ClaimReleased => "claim_released",
            Self::TaskFinished => "task_finished",
            Self::TaskCanceled => "task_canceled",
            Self::MilestoneCreated => "milestone_created",
            Self::MilestoneEdited => "milestone_edited",
            Self::MilestoneMoved => "milestone_moved",
            Self::MilestoneUrgencyChanged => "milestone_urgency_changed",
            Self::MilestoneDependencyAdded => "milestone_dependency_added",
            Self::MilestoneDependencyRemoved => "milestone_dependency_removed",
            Self::MilestoneDone => "milestone_done",
            Self::MilestoneCanceled => "milestone_canceled",
            Self::MilestoneReopened => "milestone_reopened",
            Self::TaskMilestoneSet => "task_milestone_set",
            Self::TaskMilestoneCleared => "task_milestone_cleared",
            Self::TaskDependencyAdded => "task_dependency_added",
            Self::TaskDependencyRemoved => "task_dependency_removed",
            Self::TaskLinkAdded => "task_link_added",
            Self::TaskLinkRemoved => "task_link_removed",
            Self::TaskKindChanged => "task_kind_changed",
            Self::TaskBlocked => "task_blocked",
            Self::TaskUnblocked => "task_unblocked",
            Self::TaskEdited => "task_edited",
            Self::TaskRepositorySet => "task_repository_set",
            Self::TaskHumanInputSet => "task_human_input_set",
            Self::HumanInputRecorded => "human_input_recorded",
            Self::HumanInputWithdrawn => "human_input_withdrawn",
            Self::ProjectRepositoryAdded => "project_repository_added",
            Self::ProjectRepositoryRemoved => "project_repository_removed",
            Self::DecisionSet => "decision_set",
            Self::DecisionRevoked => "decision_revoked",
            Self::DecisionRecorded => "decision_recorded",
            Self::AgentsDecideSet => "agents_decide_set",
            Self::RuleSet => "rule_set",
            Self::RuleRevoked => "rule_revoked",
            Self::IdeaSubmitted => "idea_submitted",
            Self::IdeaProposed => "idea_proposed",
            Self::IdeaFailed => "idea_failed",
            Self::IdeaAccepted => "idea_accepted",
            Self::IdeaRejected => "idea_rejected",
            Self::TimeBoxPassed => "time_box_passed",
            Self::ReviewScheduleSet => "review_schedule_set",
            Self::ReviewScheduleRemoved => "review_schedule_removed",
            Self::ReviewRecorded => "review_recorded",
        }
    }
}

/// A project.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Project {
    /// Whether an agent may settle a question of its task that does not need
    /// a person. A Sync older than the field leaves it out, which a caller
    /// reads as the default, on.
    #[serde(default = "agents_decide_by_default")]
    pub agents_decide: bool,
    /// When the project was created.
    pub created_at_ms: u64,
    /// Identifies the project in URLs; it never changes.
    pub key: String,
    /// The label people see.
    pub name: String,
    /// The GitHub repositories the project's work is done in, as
    /// `owner/name`, in the order they were added, at most
    /// [`PROJECT_REPOSITORIES_MAX`](crate::limit::PROJECT_REPOSITORIES_MAX).
    /// Sync never dials them. A Sync older than the field leaves it out,
    /// which a caller reads as empty.
    #[serde(default)]
    pub repositories: Vec<String>,
}

/// Returns whether agents decide in a project whose owner never said.
pub fn agents_decide_by_default() -> bool {
    true
}

/// How many tasks of a project or a milestone are in each state.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct TaskCounts {
    /// Abandoned on purpose.
    #[serde(default)]
    pub canceled: u64,
    /// Done or canceled: [`TaskCounts::done`] and [`TaskCounts::canceled`]
    /// together.
    pub closed: u64,
    /// Finished.
    #[serde(default)]
    pub done: u64,
    /// Held and active.
    pub in_progress: u64,
    /// Held and quiet for longer than the stale threshold.
    pub stale: u64,
    /// Open and held by no session.
    pub unclaimed: u64,
}

impl TaskCounts {
    /// Returns how many tasks are held: in progress or stale.
    pub fn held(&self) -> u64 {
        self.in_progress + self.stale
    }

    /// Returns how many tasks are open: held or unclaimed.
    pub fn open(&self) -> u64 {
        self.held() + self.unclaimed
    }

    /// Returns how many tasks there are in all.
    pub fn total(&self) -> u64 {
        self.open() + self.closed
    }
}

/// What a member may do in a project.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberRole {
    /// Created the project or was handed it; the only one who invites
    /// accounts, revokes invitations, removes members, hands ownership on,
    /// and changes the project's repositories.
    Owner,
    /// Joined the project by accepting an invitation, or handed ownership
    /// on.
    Member,
}

impl MemberRole {
    /// Returns the role as the API names it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Member => "member",
        }
    }
}

/// The session that holds a task. It never carries the claim's secret.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Holder {
    /// When the claim was taken.
    pub claimed_at_ms: u64,
    /// The holding account's GitHub login.
    pub github_login: String,
    /// When the claim was last active: taken, noted on or reported active by
    /// its holder, or left by a block of its task that ended.
    pub last_activity_at_ms: u64,
    /// The label the holding session chose, if any.
    pub session: Option<String>,
    /// The name of the account's worker the claim was taken for, if any.
    /// Left out of the JSON when there is none, so a holder without one
    /// reads as it did before workers existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<String>,
    /// When the holder marked the claim held on purpose until, such as a
    /// stack that waits days for a review, if it did and that time has not
    /// passed. Until then the claim is not stale. Left out of the JSON when
    /// there is none, so a holder without one reads as it did before the mark
    /// existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_until_ms: Option<u64>,
}

/// A link a task keeps while it is open: a pull request, a branch, or a
/// plan entry, with an optional label. A label never replaces its target
/// where a reader sees it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TaskLink {
    /// A short name for the link, such as `pull request`, if any.
    #[serde(default)]
    pub label: Option<String>,
    /// What the link points at, one line: an address, a branch name, or a
    /// plan entry. It is a task's link once.
    pub target: String,
}

/// Why an open task cannot move until something outside Sync happens, such
/// as a person's decision, and since when.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Blocked {
    /// What the task waits for, one line of at most
    /// [`BLOCKED_REASON_MAX_CHARS`](crate::limit::BLOCKED_REASON_MAX_CHARS)
    /// characters.
    pub reason: String,
    /// When the task was first blocked; a new reason keeps it.
    pub since_ms: u64,
    /// What the block waits on. Left out of the JSON for an outside wait, so
    /// a block written before waits existed reads as one.
    #[serde(default, skip_serializing_if = "Wait::is_outside")]
    pub waits_on: Wait,
    /// When to look at the block again, if it names a date, in Unix epoch
    /// milliseconds. Left out of the JSON when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_at_ms: Option<u64>,
}

/// What a block waits on: a member who must act, an event outside Sync and
/// outside anyone's account, or a date. Work that a session could do is never
/// a wait: the task depends on a task for it instead.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Wait {
    /// A member of the project who must do something, such as review a
    /// stack.
    Person {
        /// The member's GitHub account id.
        github_id: u64,
        /// The member's GitHub login, as it was when the block was set.
        github_login: String,
    },
    /// Something outside Sync that nobody here can do or date, such as a
    /// vendor's answer.
    #[default]
    Outside,
    /// A date alone: the block ends when its `check_at` passes.
    Date,
}

impl Wait {
    /// Returns whether the wait is outside, the kind a block without a wait
    /// reads as.
    pub fn is_outside(&self) -> bool {
        matches!(self, Self::Outside)
    }

    /// Returns the wait's kind as the API names it: `person`, `outside`, or
    /// `date`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Person { .. } => "person",
            Self::Outside => "outside",
            Self::Date => "date",
        }
    }
}

/// The input a task needs from a person, forecast when the task was filed,
/// and since when.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HumanInput {
    /// What kind of input it is; left out for the level `none`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<Kind>,
    /// How likely the task is to need input.
    pub level: Level,
    /// When the forecast was last set; creating a task with one counts.
    pub set_at_ms: u64,
    /// The question, the access, or the action, one line of at most
    /// [`HUMAN_INPUT_WHAT_MAX_CHARS`](crate::limit::HUMAN_INPUT_WHAT_MAX_CHARS)
    /// characters; left out for the level `none`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub what: Option<String>,
    /// What the question is about; left out when the forecast names none,
    /// and by a Sync older than the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<Topic>,
    /// When the input is needed; left out for the level `none`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<When>,
}

/// A person's answer to a task's forecast, or a standing decision's.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HumanInputRecorded {
    /// When the person recorded it.
    pub at_ms: u64,
    /// The GitHub login of the person.
    pub by: String,
    /// The answer, Markdown of at most
    /// [`HUMAN_INPUT_TEXT_MAX_CHARS`](crate::limit::HUMAN_INPUT_TEXT_MAX_CHARS)
    /// characters.
    pub text: String,
    /// The topic of the standing decision that gave the answer, whose
    /// setter `by` is and whose time `at_ms` is; left out for a person's
    /// answer, and by a Sync older than the field, which a caller reads as
    /// one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<Topic>,
}

/// A task in a list.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TaskSummary {
    /// See [`Task::blocked`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked: Option<Blocked>,
    /// The canceled tasks it depends on, ascending, in the reads that say
    /// what a task waits on; left out by the others.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub broken: Option<Vec<u64>>,
    /// See [`Task::closed_at_ms`]. Left out for an open task, and by a Sync
    /// older than the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at_ms: Option<u64>,
    /// See [`Task::first_claimed_at_ms`]. Left out for a task never
    /// claimed, and by a Sync older than the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_claimed_at_ms: Option<u64>,
    /// See [`Task::follows_up`]. Left out when the task follows up nothing,
    /// so a list of tasks that do not keeps its shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follows_up: Option<u64>,
    /// The session that holds it, if any.
    pub holder: Option<Holder>,
    /// See [`Task::human_input`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human_input: Option<HumanInput>,
    /// See [`Task::human_input_recorded`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human_input_recorded: Option<HumanInputRecorded>,
    /// See [`Task::kind`]: left out for a task of kind `task`.
    #[serde(default, skip_serializing_if = "TaskKind::is_task")]
    pub kind: TaskKind,
    /// The task's latest link, answered for the held tasks of a board and
    /// of a status only, and left out when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<TaskLink>,
    /// See [`Task::milestone`].
    pub milestone: u64,
    /// Counts from 1 inside the project.
    pub number: u64,
    /// See [`Task::repository`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// See [`Task::spike_outcome`]. Left out for a task that is no finished
    /// spike, and by a Sync older than the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spike_outcome: Option<SpikeOutcome>,
    /// Derived from the stored status and the claim.
    pub state: TaskState,
    /// When the time box of a spike that has been claimed ends, as
    /// [`time_box::ends_at`](crate::time_box::ends_at) reads it
    /// from [`Task::first_claimed_at_ms`]. Left out for a task that is no
    /// spike or review or was never claimed, and by a Sync older than the
    /// field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_box_ends_at_ms: Option<u64>,
    /// The task's title.
    pub title: String,
    /// When the task last changed.
    pub updated_at_ms: u64,
    /// The open tasks it depends on, ascending, in the reads that say what
    /// a task waits on; left out by the others.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waits_on: Option<Vec<u64>>,
    /// The open milestones its milestone depends on, ascending, for an open
    /// task in the reads that know every milestone it waits on: a board, a
    /// milestone's detail, a project's context, and a task's dependencies
    /// and dependents; left out by the others and by a Sync older than the
    /// field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waits_on_milestones: Option<Vec<u64>>,
}

/// One entry of a project's log. It names a task, a milestone, or both.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Event {
    /// The GitHub login of the account that made the change.
    pub actor: String,
    /// When the change happened.
    pub at_ms: u64,
    /// The note, the summary, the reason, or nothing.
    pub body: Option<String>,
    /// What changed.
    pub kind: EventKind,
    /// The number of the milestone the event names: the one created,
    /// changed, closed, or reopened, the one a task was created under or
    /// filed under, or the one a task left.
    #[serde(default)]
    pub milestone: Option<u64>,
    /// Counts from 1 inside the project without gaps.
    pub seq: u64,
    /// The acting session's label, if it has one.
    pub session: Option<String>,
    /// The number of the task the event names, if it names one.
    pub task: Option<u64>,
}

/// What a milestone is stored as.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MilestoneStatus {
    /// Tasks may be filed under it, and its title and goal may change.
    Open,
    /// Achieved.
    Done,
    /// Abandoned on purpose.
    Canceled,
}

impl MilestoneStatus {
    /// Returns the status's name, as it is serialized.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Done => "done",
            Self::Canceled => "canceled",
        }
    }
}

/// A milestone: a higher-level goal of a project that its tasks serve.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Milestone {
    /// What must be true for the milestone to count as done: at most
    /// [`ACCEPTANCE_CRITERIA_MAX`](crate::limit::ACCEPTANCE_CRITERIA_MAX)
    /// plain sentences, in order, kept apart from the goal; left out when
    /// there are none, and by a Sync older than the field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acceptance_criteria: Vec<String>,
    /// When the milestone was closed, if it is.
    pub closed_at_ms: Option<u64>,
    /// When the milestone was created.
    pub created_at_ms: u64,
    /// The GitHub login of the account that created it.
    pub created_by: String,
    /// Whether the session that closed the milestone as done confirmed its
    /// criteria; left out when false, and by a Sync older than the field.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub criteria_confirmed: bool,
    /// The numbers of the milestones it depends on, ascending: those whose
    /// work must be done before its own can land. A Sync older than the
    /// field leaves it out, which reads as none.
    #[serde(default)]
    pub depends_on: Vec<u64>,
    /// The earliest [`Task::first_claimed_at_ms`] of the tasks filed under
    /// it, read from the log. Its work runs from here to
    /// [`Milestone::closed_at_ms`], or to the reader's now while it is open.
    /// Left out when none of its tasks was ever claimed, and by a Sync older
    /// than the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_claimed_at_ms: Option<u64>,
    /// What the milestone achieves and what done means.
    pub goal: String,
    /// Counts from 1 inside the project, apart from task numbers: `M3`.
    pub number: u64,
    /// Dense 1-based rank within the project. A Sync older than the field
    /// leaves it out, which reads as 0.
    #[serde(default)]
    pub position: u64,
    /// Open, done, or canceled.
    pub status: MilestoneStatus,
    /// The milestone's title.
    pub title: String,
    /// When the latest event that names it happened.
    pub updated_at_ms: u64,
}

/// A milestone with its tasks' counts.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MilestoneSummary {
    /// Its tasks by state.
    pub counts: TaskCounts,
    /// The milestone.
    pub milestone: Milestone,
}

/// A milestone with what a reader of one milestone needs: what it depends
/// on, its log, and its tasks.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MilestoneDetail {
    /// Its tasks by state, all of them.
    pub counts: TaskCounts,
    /// The milestones it depends on, by number. A Sync older than the field
    /// leaves it out, which reads as none.
    #[serde(default)]
    pub dependencies: Vec<Milestone>,
    /// The milestones that depend on it, by number. A Sync older than the
    /// field leaves it out, which reads as none.
    #[serde(default)]
    pub dependents: Vec<Milestone>,
    /// The last [`MILESTONE_EVENTS`](crate::limit::MILESTONE_EVENTS) events
    /// that name it, oldest first.
    pub events: Vec<Event>,
    /// The milestone.
    pub milestone: Milestone,
    /// Tasks filed under it that [`MilestoneDetail::tasks`] leaves out.
    pub more_tasks: u64,
    /// At most [`MILESTONE_TASKS`](crate::limit::MILESTONE_TASKS) tasks filed
    /// under it: the open ones by number, then the closed ones, the most
    /// recently closed first.
    pub tasks: Vec<TaskSummary>,
    /// What all its tasks reported of their usage, those `tasks` leaves out
    /// included. Only a read of the milestone states it, so the answer to a
    /// change leaves it out, and so does a Sync older than the field.
    #[serde(default)]
    pub usage: Option<MilestoneUsage>,
}

/// A project's board: its held, unclaimed, and recently closed tasks, its
/// latest events, its milestones, and its owner queue.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Board {
    /// The last [`BOARD_CLOSED_TASKS`](crate::limit::BOARD_CLOSED_TASKS)
    /// closed tasks, most recently closed first.
    pub closed: Vec<TaskSummary>,
    /// The last [`BOARD_EVENTS`](crate::limit::BOARD_EVENTS) events, oldest
    /// first.
    pub events: Vec<Event>,
    /// Held tasks, stale ones included, by number.
    pub in_progress: Vec<TaskSummary>,
    /// The `seq` of the project's latest event, or 0 before the first.
    pub latest_seq: u64,
    /// Every milestone of the project, by number, with its counts.
    pub milestones: Vec<MilestoneSummary>,
    /// The owner queue in its order, at most
    /// [`OWNER_QUEUE_TASKS`](crate::limit::OWNER_QUEUE_TASKS) tasks. A Sync
    /// older than the field leaves it out, which a caller reads as empty.
    #[serde(default)]
    pub owner_queue: Vec<OwnerQueueTask>,
    /// How many more tasks the owner queue holds than `owner_queue` lists. A
    /// Sync older than the field leaves it out, which a caller reads as 0.
    #[serde(default)]
    pub owner_queue_more: u64,
    /// The project.
    pub project: Project,
    /// Open tasks no session holds, by number.
    pub unclaimed: Vec<TaskSummary>,
}

/// A task of the owner queue, with what waits on it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct OwnerQueueTask {
    /// How many open tasks of the project depend on it, directly or through
    /// others, each counted once, as [`RoadmapTask::holds_up`] counts them.
    /// Left out when the project has more open tasks than a roadmap reads,
    /// which orders the queue without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holds_up: Option<u64>,
    /// The task, with its `human_input`.
    #[serde(flatten)]
    pub task: TaskSummary,
}

/// Where a project stands, in one bounded read. Every list has a limit in
/// [`crate::limit`] and carries titles and labels, never a brief, a summary,
/// or a whole goal.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProjectStatus {
    /// At most [`STATUS_ACTIVE_TASKS`](crate::limit::STATUS_ACTIVE_TASKS)
    /// tasks in progress with their holders, latest activity first.
    pub active: Vec<TaskSummary>,
    /// How many tasks were created, done, and canceled before the window and
    /// on each day of it, read with the counts so the two add up. A Sync
    /// older than the field leaves it out, which a caller reads as `None`.
    #[serde(default)]
    pub activity: Option<Activity>,
    /// At most [`STATUS_BLOCKED_TASKS`](crate::limit::STATUS_BLOCKED_TASKS)
    /// tasks blocked with a reason, the longest blocked first. A Sync older
    /// than the field leaves it out, which a caller reads as `None`.
    #[serde(default)]
    pub blocked: Option<Vec<TaskSummary>>,
    /// All of its tasks by state.
    pub counts: TaskCounts,
    /// How many of its open tasks are bugs. A Sync older than the field
    /// leaves it out, which a caller reads as `None`.
    #[serde(default)]
    pub open_bugs: Option<u64>,
    /// Its latest [`STATUS_FINISHED_TASKS`](crate::limit::STATUS_FINISHED_TASKS)
    /// done tasks, most recently closed first.
    pub finished: Vec<FinishedTask>,
    /// At most [`STATUS_MILESTONES`](crate::limit::STATUS_MILESTONES)
    /// milestones with their counts: the open ones by position, then by
    /// number, then the closed ones, the most recently closed first.
    pub milestones: Vec<StatusMilestone>,
    /// Milestones that [`ProjectStatus::milestones`] leaves out.
    pub more_milestones: u64,
    /// The project.
    pub project: Project,
    /// Sync's time when it read the status, at which every state was
    /// derived. Sync takes it before it waits for its database, so a time
    /// in the answer can be later than it.
    pub read_at_ms: u64,
    /// At most [`STATUS_STALE_TASKS`](crate::limit::STATUS_STALE_TASKS) stale
    /// tasks with their holders, the longest quiet first.
    pub stale: Vec<TaskSummary>,
    /// Sync's stale threshold: a held task quiet for longer reads as stale.
    pub stale_after_ms: u64,
    /// The times of the tasks done within the window of
    /// [`ProjectStatus::activity`], derived from the
    /// log. A Sync older than the field leaves it out, which a caller reads
    /// as `None`.
    #[serde(default)]
    pub timing: Option<StatusTiming>,
    /// The forecasts of the tasks closed within the same window against what
    /// happened to them, derived from the log. A Sync
    /// older than the field leaves it out, which a caller reads as `None`.
    #[serde(default)]
    pub forecast: Option<StatusForecast>,
    /// How the board reads at [`ProjectStatus::read_at_ms`], derived by Sync
    /// alone. A Sync older than the field leaves it out, which a caller
    /// reads as `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<BoardHealth>,
}

/// A project's history: the last
/// [`STATUS_ACTIVITY_DAYS`](crate::limit::STATUS_ACTIVITY_DAYS) UTC days,
/// ending with the day of its status's read time.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Activity {
    /// What happened before the window.
    pub before: ActivityCounts,
    /// Each day of the window that changed anything, oldest first. A time
    /// later than the window counts on its last day.
    pub days: Vec<DayActivity>,
    /// The start of the window's first UTC day.
    pub since_ms: u64,
}

/// How many tasks were created, done, and canceled in a span of time.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ActivityCounts {
    /// Tasks canceled.
    pub canceled: u64,
    /// Tasks created.
    pub created: u64,
    /// Tasks finished.
    pub done: u64,
}

/// One UTC day of a project's history.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DayActivity {
    /// What happened that day.
    #[serde(flatten)]
    pub counts: ActivityCounts,
    /// The start of the day.
    pub day_ms: u64,
}

/// The forecasts of the human input of the tasks a project's status covers,
/// compared with the blocks they had.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct StatusForecast {
    /// One row for each [`ForecastLevel`], in its order, even for a level no
    /// covered task had.
    pub levels: Vec<ForecastRow>,
    /// The latest tasks forecast `none` or unset that were blocked, the most
    /// recently closed first, at most
    /// [`STATUS_SURPRISES`](crate::limit::STATUS_SURPRISES).
    pub surprises: Vec<Surprise>,
}

/// What a forecast level was worth: how the covered tasks that had it fared.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ForecastRow {
    /// How many of the tasks have a recorded input.
    pub answered: u64,
    /// How many of the tasks were blocked at least once.
    pub blocked: u64,
    /// The level the row counts.
    pub level: ForecastLevel,
    /// The median time blocked of the tasks that were blocked, milliseconds;
    /// left out when none was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_blocked_ms: Option<u64>,
    /// How many covered tasks have the level.
    pub tasks: u64,
}

/// The level a task was forecast, or that it was not forecast.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ForecastLevel {
    /// No person's input was forecast.
    None,
    /// Input was forecast as likely.
    Likely,
    /// Input was forecast as certain.
    Certain,
    /// Input was forecast as required.
    Required,
    /// The task has no forecast.
    Unset,
}

impl ForecastLevel {
    /// Every level, in the order a status lists them.
    pub const ALL: [Self; 5] = [
        Self::None,
        Self::Likely,
        Self::Certain,
        Self::Required,
        Self::Unset,
    ];

    /// Returns the level of a task whose forecast is `level`, or unset for a
    /// task with none.
    #[must_use]
    pub fn of(level: Option<Level>) -> Self {
        match level {
            None => Self::Unset,
            Some(Level::None) => Self::None,
            Some(Level::Likely) => Self::Likely,
            Some(Level::Certain) => Self::Certain,
            Some(Level::Required) => Self::Required,
        }
    }
}

/// A task that was blocked though no person's input was forecast for it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Surprise {
    /// How long it was blocked, milliseconds.
    pub blocked_ms: u64,
    /// When the task closed.
    pub closed_at_ms: u64,
    /// The level it was forecast: `none` or `unset`.
    pub level: ForecastLevel,
    /// The number of the milestone it is filed under, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub milestone: Option<u64>,
    /// The task's number.
    pub number: u64,
    /// The task's title.
    pub title: String,
}

/// The times of the tasks a project's status covers, over the project, per
/// milestone, and per week.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct StatusTiming {
    /// One set for each milestone with a covered task, by number, at most
    /// [`STATUS_MILESTONES`](crate::limit::STATUS_MILESTONES).
    pub milestones: Vec<MilestoneTiming>,
    /// All the covered tasks, left out when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<Timing>,
    /// One set for each 7-day span of the window with a covered task,
    /// oldest first.
    pub weeks: Vec<WeekTiming>,
}

/// A milestone's [`Timing`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MilestoneTiming {
    /// The milestone's number.
    pub milestone: u64,
    /// The times of its covered tasks.
    #[serde(flatten)]
    pub timing: Timing,
}

/// The [`Timing`] of the tasks closed in one 7-day span of a status's window.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WeekTiming {
    /// The times of the tasks closed in the span.
    #[serde(flatten)]
    pub timing: Timing,
    /// The start of the span, a UTC day.
    pub week_ms: u64,
}

/// The times of a set of done tasks, as spreads over its tasks.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Timing {
    /// Time blocked, milliseconds.
    pub blocked_ms: Spread,
    /// How many of the tasks were blocked at least once.
    pub blocked_tasks: u64,
    /// Releases and takeovers, counted.
    pub churn: Spread,
    /// First claim to closing, milliseconds, of the tasks that were claimed;
    /// left out when none was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle_ms: Option<Spread>,
    /// Creation to closing, milliseconds.
    pub lead_ms: Spread,
    /// How many tasks the set covers.
    pub tasks: u64,
    /// Creation to first claim, milliseconds, of the tasks that were claimed;
    /// left out when none was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_ms: Option<Spread>,
}

/// The median and the 90th percentile of a figure over tasks, each the
/// figure of one of them.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Spread {
    /// The value at rank `ceil(n / 2)` of the `n` sorted values.
    pub median: u64,
    /// The value at rank `ceil(9n / 10)`.
    pub p90: u64,
}

/// A milestone as a project's status shows it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct StatusMilestone {
    /// When the milestone was closed, if it is.
    pub closed_at_ms: Option<u64>,
    /// Its tasks by state, all of them.
    pub counts: TaskCounts,
    /// The first line of its goal, at most
    /// [`STATUS_GOAL_LINE_MAX_CHARS`](crate::limit::STATUS_GOAL_LINE_MAX_CHARS)
    /// characters, ending in `…` when it was cut.
    pub goal_line: String,
    /// Counts from 1 inside the project, apart from task numbers.
    pub number: u64,
    /// Open, done, or canceled.
    pub status: MilestoneStatus,
    /// The milestone's title.
    pub title: String,
}

/// A done task as a project's status shows it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct FinishedTask {
    /// When the task was finished.
    pub closed_at_ms: u64,
    /// See [`Task::first_claimed_at_ms`]. Left out for a task never
    /// claimed, and by a Sync older than the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_claimed_at_ms: Option<u64>,
    /// See [`Task::milestone`].
    pub milestone: u64,
    /// Counts from 1 inside the project.
    pub number: u64,
    /// See [`Task::repository`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// See [`Task::result_url`].
    pub result_url: Option<String>,
    /// The task's title.
    pub title: String,
}

/// A project's roadmap: what its open tasks wait on and in which order they
/// can land, derived by [`crate::roadmap::build`] and bounded by
/// [`ROADMAP_TASKS`](crate::limit::ROADMAP_TASKS),
/// [`ROADMAP_LANES`](crate::limit::ROADMAP_LANES),
/// [`ROADMAP_CHAIN`](crate::limit::ROADMAP_CHAIN), and
/// [`ROADMAP_OPEN_TASKS`](crate::limit::ROADMAP_OPEN_TASKS).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Roadmap {
    /// The longest chain of the scope's open work, step `i` in wave `i`:
    /// its first [`ROADMAP_CHAIN`](crate::limit::ROADMAP_CHAIN) steps but
    /// one, and its last. Empty under overflow, without open tasks, and from
    /// a Sync older than the field.
    #[serde(default)]
    pub chain: Vec<ChainStep>,
    /// How many steps the longest chain takes, the ones `chain` leaves out
    /// counted.
    #[serde(default)]
    pub chain_length: u64,
    /// Whether a step of the longest chain, one `chain` leaves out
    /// included, is an open checkpoint, so the work takes at least
    /// [`Roadmap::chain_length`] steps; `false` from a Sync older than the
    /// field.
    #[serde(default)]
    pub chain_passes_checkpoint: bool,
    /// How many open checkpoints the scope holds: work ahead that is not
    /// planned yet. None under overflow, and from a Sync older than the
    /// field.
    #[serde(default)]
    pub checkpoints: u64,
    /// The scope's tasks by roadmap state; `None` under overflow.
    pub counts: Option<RoadmapCounts>,
    /// Whether [`Roadmap::tasks`] ends with the scope's done tasks, because
    /// they were asked for or the scope is small; `false` from a Sync older
    /// than the field.
    #[serde(default)]
    pub done_shown: bool,
    /// A lane per milestone that has a task, open ones first, whatever the
    /// scope.
    pub lanes: Vec<RoadmapLane>,
    /// Milestones with a task that [`Roadmap::lanes`] leaves out.
    pub more_lanes: u64,
    /// Open tasks of the scope that [`Roadmap::tasks`] leaves out.
    pub more_tasks: u64,
    /// Whether the project has too many open tasks for a roadmap, so the
    /// answer counts tasks by state only.
    pub overflow: bool,
    /// How much of the scope's open work can run at once and what sets its
    /// longest chain; `None` under overflow, and from a Sync older than the
    /// field.
    #[serde(default)]
    pub parallel: Option<Parallel>,
    /// The project.
    pub project: Project,
    /// Sync's time when it read the roadmap, at which every state was
    /// derived.
    pub read_at_ms: u64,
    /// Which tasks the roadmap answers.
    pub scope: RoadmapScope,
    /// Sync's stale threshold.
    pub stale_after_ms: u64,
    /// The scope's tasks by state.
    pub states: TaskCounts,
    /// The scope's open tasks of the earliest waves, by wave and then
    /// number, each after the outside tasks it brings, then, when
    /// [`Roadmap::done_shown`], its done tasks, the most recently closed
    /// first.
    pub tasks: Vec<RoadmapTask>,
    /// How many waves the project's open tasks take.
    pub waves: u64,
}

/// How much of a roadmap scope's open work can run at once and which
/// dependencies set its longest chain, derived from the task dependencies
/// alone by [`crate::roadmap::build`]; a milestone's dependencies on other
/// milestones count for none of it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Parallel {
    /// How many steps the longest chain takes, as
    /// [`Roadmap::chain_length`].
    pub chain_length: u64,
    /// Whether the chain is tied: it has dependencies, every one was tried,
    /// it does not end in a cycle left over, and removing none shortens it,
    /// because another chain is as long.
    pub chain_ties: bool,
    /// Up to [`ROADMAP_MOST_WAITED_ON`](crate::limit::ROADMAP_MOST_WAITED_ON)
    /// open tasks of the scope that the most open work waits on, the most
    /// first and then by number; none that holds up nothing.
    pub most_waited_on: Vec<WaitedOn>,
    /// How many open tasks the scope holds.
    pub open: u64,
    /// How many of them read as [`RoadmapState::Ready`].
    pub ready: u64,
    /// The dependencies between steps of the longest chain whose removal
    /// shortens it, from its first step, of the first
    /// [`ROADMAP_CHAIN_TRIES`](crate::limit::ROADMAP_CHAIN_TRIES) tried.
    pub sets_chain: Vec<ChainDependency>,
    /// How many of the scope's open tasks each wave holds, for each wave
    /// that holds one, ascending.
    pub wave_widths: Vec<WaveWidth>,
    /// The wave of [`Parallel::wave_widths`] that holds the most, the
    /// earliest on a tie: among tasks whose milestones do not wait on each
    /// other, a lower bound on how much can run at once, never a capacity.
    /// `None` without open tasks.
    pub widest_wave: Option<WaveWidth>,
}

/// An open task that other open work waits on.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WaitedOn {
    /// How many open tasks of the project, in the scope or not, wait on it,
    /// directly or through others, as [`RoadmapTask::holds_up`].
    pub holds_up: u64,
    /// Counts from 1 inside the project.
    pub number: u64,
}

/// A dependency of the longest chain whose removal shortens it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ChainDependency {
    /// The step it depends on.
    pub depends_on: u64,
    /// How many steps the longest chain takes without it.
    pub length_without: u64,
    /// The step that depends.
    pub task: u64,
}

/// How many open tasks of a roadmap's scope a wave holds.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WaveWidth {
    /// How many.
    pub tasks: u64,
    /// The wave, counted from 0.
    pub wave: u64,
}

/// One step of a roadmap's longest chain.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ChainStep {
    /// See [`Task::kind`]: left out for a task of kind `task`, and by a Sync
    /// older than the field.
    #[serde(default, skip_serializing_if = "TaskKind::is_task")]
    pub kind: TaskKind,
    /// See [`Task::milestone`].
    pub milestone: u64,
    /// Counts from 1 inside the project.
    pub number: u64,
    /// Its roadmap state.
    pub state: RoadmapState,
    /// Its wave, which is its place in the chain, counted from 0.
    pub wave: u64,
}

/// Which tasks a roadmap answers. Waves are always the whole project's.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RoadmapScope {
    /// Every task of the project.
    All,
    /// The tasks filed under the milestone of this number.
    Milestone(u64),
}

impl RoadmapScope {
    /// Returns whether a task filed under `milestone` is in the scope.
    pub fn holds(self, milestone: u64) -> bool {
        match self {
            Self::All => true,
            Self::Milestone(number) => milestone == number,
        }
    }
}

/// Whether a roadmap answers the scope's done tasks, as `?done=` asks.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DoneWork {
    /// Answer them, as many as the cut leaves.
    Show,
    /// Answer none.
    Fold,
}

impl DoneWork {
    /// Returns the choice `value` of `?done=` names, if it names one.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "show" => Some(Self::Show),
            "fold" => Some(Self::Fold),
            _ => None,
        }
    }
}

/// How many tasks are in each roadmap state.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct RoadmapCounts {
    /// Open, and blocked or depending on a canceled task.
    pub blocked: u64,
    /// Abandoned on purpose.
    pub canceled: u64,
    /// Finished.
    pub done: u64,
    /// Held.
    pub in_progress: u64,
    /// Unclaimed, and every task it depends on is done.
    pub ready: u64,
    /// Held and quiet for longer than the stale threshold.
    pub stale: u64,
    /// Unclaimed, and depending on an open task.
    pub waiting: u64,
}

impl RoadmapCounts {
    /// Counts `count` tasks in `state`.
    pub fn add(&mut self, state: RoadmapState, count: u64) {
        let counted = match state {
            RoadmapState::Blocked => &mut self.blocked,
            RoadmapState::Canceled => &mut self.canceled,
            RoadmapState::Done => &mut self.done,
            RoadmapState::InProgress => &mut self.in_progress,
            RoadmapState::Ready => &mut self.ready,
            RoadmapState::Stale => &mut self.stale,
            RoadmapState::Waiting => &mut self.waiting,
        };
        *counted += count;
    }
}

/// One milestone on a roadmap.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RoadmapLane {
    /// Its tasks by roadmap state; `None` under overflow.
    pub counts: Option<RoadmapCounts>,
    /// The numbers of the milestones its milestone depends on, ascending. A
    /// Sync older than the field leaves it out, which reads as none.
    #[serde(default)]
    pub depends_on: Vec<u64>,
    /// The milestone's number.
    pub milestone: u64,
    /// Its rank among the project's milestones, from 1.
    #[serde(default)]
    pub position: u64,
    /// Its tasks by state, for a state bar.
    pub states: TaskCounts,
    /// The milestone's status.
    pub status: MilestoneStatus,
    /// The milestone's title.
    pub title: String,
    /// Its open tasks by wave and roadmap state, the waves that hold one,
    /// rising, whatever the cut left out; empty under overflow.
    pub waves: Vec<WaveCounts>,
}

/// The open tasks of a lane in one wave.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WaveCounts {
    /// Its tasks by roadmap state.
    pub counts: RoadmapCounts,
    /// Counts from 0.
    pub wave: u64,
}

/// An open task on a roadmap.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RoadmapTask {
    /// The open tasks it depends on through an edge that runs against the
    /// milestones: each is filed under a milestone that depends, directly
    /// or through others, on this task's milestone. Ascending; left out
    /// when empty, and by a Sync older than the field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub against: Vec<u64>,
    /// See [`Task::blocked`]. A Sync older than the field leaves it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked: Option<Blocked>,
    /// The canceled tasks it depends on, ascending.
    pub broken: Vec<u64>,
    /// Every task it depends on, ascending.
    pub depends_on: Vec<u64>,
    /// The session that holds it, if any.
    pub holder: Option<Holder>,
    /// How many open tasks of the project depend on it, directly or through
    /// others, each counted once. A Sync older than the field leaves it out.
    #[serde(default)]
    pub holds_up: u64,
    /// Its implied dependencies, by
    /// [`roadmap::implied`](crate::roadmap::implied): the open tasks it
    /// depends on directly that it already reaches through another open
    /// task it depends on, so they order nothing that path does not.
    /// Empty for a task in a cycle or one that waits on a cycle.
    /// Ascending; empty under overflow, and left out when empty, and by a
    /// Sync older than the field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub implied: Vec<u64>,
    /// See [`Task::kind`]: left out for a task of kind `task`, and by a Sync
    /// older than the field.
    #[serde(default, skip_serializing_if = "TaskKind::is_task")]
    pub kind: TaskKind,
    /// The latest link of a held task, the last in the order they were
    /// added; left out for a task no session holds, for one without links,
    /// and by a Sync older than the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<TaskLink>,
    /// See [`Task::milestone`].
    pub milestone: u64,
    /// Counts from 1 inside the project.
    pub number: u64,
    /// Whether it is outside the scope, answered because a task of the
    /// scope depends on it.
    pub outside: bool,
    /// See [`Task::repository`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// Its roadmap state.
    pub state: RoadmapState,
    /// The task's title.
    pub title: String,
    /// The open tasks it depends on, ascending.
    pub waits_on: Vec<u64>,
    /// The open milestones its milestone depends on, ascending; left out
    /// when empty, and by a Sync older than the field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waits_on_milestones: Vec<u64>,
    /// Its wave, counted from 0; every open task has one.
    pub wave: Option<u64>,
}

/// A whole task.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Task {
    /// What must be true for the task to count as done: at most
    /// [`ACCEPTANCE_CRITERIA_MAX`](crate::limit::ACCEPTANCE_CRITERIA_MAX)
    /// plain sentences, in order, kept apart from the brief; left out when
    /// there are none, and by a Sync older than the field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acceptance_criteria: Vec<String>,
    /// Why the open task cannot move until something outside Sync happens,
    /// and since when; left out for a task that is not blocked, and by a
    /// Sync older than the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked: Option<Blocked>,
    /// The goal, what done means, and the decisions made so far.
    pub brief: String,
    /// When the task was finished or canceled.
    pub closed_at_ms: Option<u64>,
    /// When the task was created.
    pub created_at_ms: u64,
    /// The GitHub login of the account that created it.
    pub created_by: String,
    /// Whether the session that finished the task confirmed its criteria;
    /// left out when false, and by a Sync older than the field.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub criteria_confirmed: bool,
    /// The numbers of the tasks it depends on, ascending: those that must be
    /// done before it can land. A Sync older than the field leaves it out,
    /// which a caller reads as `None`.
    #[serde(default)]
    pub depends_on: Option<Vec<u64>>,
    /// When the task was first claimed: the time of the earliest
    /// `task_claimed` event that names it, read from the log. Its work runs
    /// from here to [`Task::closed_at_ms`], or to the reader's now while it
    /// is open. Left out for a task never claimed, and by a Sync older than
    /// the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_claimed_at_ms: Option<u64>,
    /// The number of the done or canceled task it follows up, if any. It is
    /// set when the task is created and never changes.
    #[serde(default)]
    pub follows_up: Option<u64>,
    /// Where a bug was found, such as the commit, the pull request, or the
    /// CI run: one link, and only a bug has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub found_in: Option<TaskLink>,
    /// The input the task needs from a person, forecast when it was filed;
    /// left out for a task that has no forecast, which is unset and not
    /// `none`, and by a Sync older than the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human_input: Option<HumanInput>,
    /// A person's answer to the forecast, the latest one; left out until
    /// someone answers, and by a Sync older than the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human_input_recorded: Option<HumanInputRecorded>,
    /// Whether it is ordinary work, a bug, a checkpoint, a spike, or a
    /// review; left out for `task`, which is also what a Sync older than the
    /// field means.
    #[serde(default, skip_serializing_if = "TaskKind::is_task")]
    pub kind: TaskKind,
    /// Its links in order, the latest last: answered by the task's read, and
    /// `None` from any other answer or from a Sync older than the field.
    #[serde(default)]
    pub links: Option<Vec<TaskLink>>,
    /// The number of the milestone it is filed under, which every task
    /// has. It can change.
    pub milestone: u64,
    /// Counts from 1 inside the project.
    pub number: u64,
    /// The repository of the project's list the task's work is done in,
    /// spelled as the list spells it; left out for a task that names none,
    /// and by a Sync older than the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// What the work produced, such as its pull request.
    pub result_url: Option<String>,
    /// The lens, the point its delta counts from, and the time box of a
    /// review; left out for every other kind, and by a Sync older than the
    /// field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ReviewTask>,
    /// The hypothesis, signal, time box, and exclusions of a spike; left
    /// out for every other kind, and by a Sync older than the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spike: Option<Spike>,
    /// What the finished spike found out; left out until a spike is
    /// finished and for every other kind, and by a Sync older than the
    /// field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spike_outcome: Option<SpikeOutcome>,
    /// Derived from the stored status and the claim.
    pub state: TaskState,
    /// What the finished work did, or, for a canceled task, the reason it
    /// was canceled. A Sync older than the reason answers none for a canceled
    /// task.
    pub summary: Option<String>,
    /// The task's title.
    pub title: String,
    /// When the task last changed.
    pub updated_at_ms: u64,
    /// The open milestones its milestone depends on, ascending, for an open
    /// task read whole; left out by the reads that do not say and by a Sync
    /// older than the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waits_on_milestones: Option<Vec<u64>>,
}

/// A task with what a reader of one task needs: its log, its dependencies,
/// and what follows it up.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TaskDetail {
    /// The tasks it depends on, by number: those that must be done before it
    /// can land. A Sync older than the field leaves it out.
    #[serde(default)]
    pub dependencies: Option<Vec<TaskSummary>>,
    /// The tasks that depend on it, by number, at most
    /// [`crate::limit::TASK_DEPENDENTS`]. A Sync older than the field leaves
    /// it out.
    #[serde(default)]
    pub dependents: Option<Vec<TaskSummary>>,
    /// Every event that names it, oldest first.
    pub events: Vec<Event>,
    /// Tasks that follow it up, the open ones first, each by number, at
    /// most [`crate::limit::TASK_FOLLOW_UPS`]. A Sync older than the field
    /// leaves it out.
    #[serde(default)]
    pub follow_ups: Option<Vec<TaskSummary>>,
    /// The task it follows up, if any.
    #[serde(default)]
    pub follows_up: Option<TaskSummary>,
    /// The session that holds it, if any.
    pub holder: Option<Holder>,
    /// The milestone it is filed under.
    pub milestone: Milestone,
    /// Tasks that depend on it that `dependents` leaves out.
    #[serde(default)]
    pub more_dependents: u64,
    /// Tasks that follow it up that `follow_ups` leaves out.
    #[serde(default)]
    pub more_follow_ups: u64,
    /// The task.
    pub task: Task,
    /// Every source's report of its usage, ordered by the reporting account's
    /// identifier and then by source, which
    /// [`Totals::of`](crate::usage::Totals::of) adds up: empty when nobody
    /// reported any. Only a read of the task states it, so the answer to a
    /// change leaves it out, and so does a Sync older than the field.
    #[serde(default)]
    pub usage: Option<Vec<SourceUsage>>,
}

/// A standing decision: the owner's answer to every question of one topic
/// in a project.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct StandingDecision {
    /// When it was set, or last changed.
    pub set_at_ms: u64,
    /// The GitHub login of the account that set it.
    pub set_by: String,
    /// The answer, Markdown of 1 to
    /// [`STANDING_DECISION_TEXT_MAX_CHARS`](crate::limit::STANDING_DECISION_TEXT_MAX_CHARS)
    /// characters.
    pub text: String,
    /// What the questions it answers are about; at most one decision a
    /// project keeps per topic.
    pub topic: Topic,
}

/// An access token as its listing shows it, without the token.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TokenSummary {
    /// When the token was created.
    pub created_at_ms: u64,
    /// Identifies the token for revocation; it is neither the token nor its
    /// hash.
    pub id: String,
    /// When the token was last used, recorded at most once a minute.
    pub last_used_at_ms: Option<u64>,
    /// The label the administrator chose.
    pub name: String,
}

#[cfg(test)]
#[path = "model_test.rs"]
mod tests;
