//! The bodies of the notices Sync sends and what their delivery came to: a
//! question notice tells who must answer that an unanswered forecast is about
//! to stop the work, a milestone-closed notice tells a project's owner
//! that Sync closed a milestone because its last open task closed, a
//! stale-claim notice tells an account that a claim it holds went stale, a
//! wait notice tells a member that the date of a block that waits on them came,
//! and a decision digest tells a project's owner what agents decided.
//! Each carries the project, what it is about, and an identifier that a
//! delivery can send under once.

use ag_sync_types::human_input::{Kind, Level, When};
use ag_sync_types::model::MilestoneStatus;

/// The project a notice is about.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NoticeProject {
    /// The project's key.
    pub key: String,
    /// The project's name.
    pub name: String,
}

/// The task a notice is about: the one whose forecast is the question, whose
/// claim went stale, or whose block waits on a member.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NoticeTask {
    /// The task's number.
    pub number: u64,
    /// The task's title.
    pub title: String,
}

/// The unanswered forecast a notice asks its reader to answer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NoticeQuestion {
    /// What kind of input it is.
    pub kind: Kind,
    /// How likely the task is to need input; a notice carries a gate, so
    /// `required`.
    pub level: Level,
    /// The question, the access, or the action, one line.
    pub what: String,
    /// When the input is needed.
    pub when: When,
}

/// A question that is about to stop the work: who to tell, which question it
/// is, and what it stops.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QuestionNotice {
    /// How many tasks the question stops.
    pub blocks: u64,
    /// The GitHub identifier of the task's creator, who is told.
    pub creator_github_id: u64,
    /// The number of the first task the question stops in work order.
    pub first_blocked: u64,
    /// The notice's identifier, unique per task and forecast `set_at_ms`; a
    /// delivery that sends under it sends nothing twice.
    pub notice_id: String,
    /// The project.
    pub project: NoticeProject,
    /// The question.
    pub question: NoticeQuestion,
    /// How many tasks can still start before the question stops work.
    pub runway: u64,
    /// The task whose forecast is the question.
    pub task: NoticeTask,
}

/// The milestone a notice is about.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NoticeMilestone {
    /// How many of its tasks were canceled.
    pub canceled: u64,
    /// When it closed, in Unix epoch milliseconds.
    pub closed_at_ms: u64,
    /// Whether closing it confirmed its acceptance criteria.
    pub criteria_confirmed: bool,
    /// How many of its tasks were finished.
    pub done: u64,
    /// Its number within the project.
    pub number: u64,
    /// How it closed: `done` when any of its tasks was finished, otherwise
    /// `canceled`.
    pub status: MilestoneStatus,
    /// Its title.
    pub title: String,
}

/// A milestone that Sync closed by itself because the last of its open tasks
/// closed: who is told, which milestone it is, and how it closed. It is sent
/// once per close, and a milestone that is reopened and closes again is
/// another close.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MilestoneClosedNotice {
    /// The milestone.
    pub milestone: NoticeMilestone,
    /// The notice's identifier, unique per milestone and close time; a
    /// delivery that sends under it sends nothing twice.
    pub notice_id: String,
    /// The GitHub identifier of the project's owner, who is told.
    pub owner_github_id: u64,
    /// The project.
    pub project: NoticeProject,
}

/// A claim that went stale: who holds it, which task it is, and how long it
/// has been quiet. It is sent to the holder alone, once when the claim turns
/// stale and once more as a reminder if it is still held and stale after a
/// longer interval. A claim that has activity and goes stale again is sent
/// its own notices.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StaleClaimNotice {
    /// When the claim was taken, in Unix epoch milliseconds.
    pub claimed_at_ms: u64,
    /// The GitHub identifier of the account that holds the claim, who is
    /// told.
    pub holder_github_id: u64,
    /// When the claim was last active, in Unix epoch milliseconds: the moment
    /// its quiet began.
    pub last_activity_at_ms: u64,
    /// The address of the pull request the task links, when Sync noted on
    /// the task that it merged, so the task may only need finishing. The note
    /// says why the merge did not finish it: it may have gone into another
    /// branch than the default one, or the task may be blocked.
    pub merged_pull_request: Option<String>,
    /// The notice's identifier, unique per task, quiet of its claim, and
    /// notice; a delivery that sends under it sends nothing twice.
    pub notice_id: String,
    /// The project.
    pub project: NoticeProject,
    /// The moment before which Sync does not release the claim, in Unix epoch
    /// milliseconds, as it stood when the notice was sent; `None` for a host
    /// that releases no claim. Word it as "not before": the release may come
    /// later.
    pub release_not_before_ms: Option<u64>,
    /// Whether this is the reminder that follows the first notice.
    pub reminder: bool,
    /// How long a claim may be quiet before it is stale, in milliseconds.
    pub stale_after_ms: u64,
    /// The task whose claim is stale.
    pub task: NoticeTask,
}

/// A block that waits on a member and whose date came: who is told, which task
/// it is, and what it waits for. It is sent once per task and date.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WaitNotice {
    /// The block's `check_at`, in Unix epoch milliseconds.
    pub check_at_ms: u64,
    /// The notice's identifier, unique per task, date, and member; a delivery
    /// that sends under it sends nothing twice.
    pub notice_id: String,
    /// The project.
    pub project: NoticeProject,
    /// Why the task is blocked, one line.
    pub reason: String,
    /// The GitHub identifier of the member the block waits on, who is told.
    pub recipient_github_id: u64,
    /// The blocked task.
    pub task: NoticeTask,
}

/// A decision that a digest lists. Every text is as the agent wrote it, so a
/// delivery escapes it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NoticeDecision {
    /// The option the agent chose.
    pub choice: String,
    /// The question it decided.
    pub question: String,
    /// Why it chose so.
    pub reason: String,
    /// The sequence number of the event that recorded the decision, which
    /// names it within the project.
    pub seq: u64,
    /// The label of the session that decided, when it gave one.
    pub session: Option<String>,
    /// The task the decision is about.
    pub task: NoticeTask,
    /// How to undo the choice.
    pub undo: String,
}

/// What agents decided in a project since its owner was last told. It is sent
/// to the owner alone, at most once a day, and asks for no answer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionDigestNotice {
    /// The decisions, the oldest first, at least one and at most
    /// [`DECISION_DIGEST_LISTED`](ag_sync_types::limit::DECISION_DIGEST_LISTED).
    pub decisions: Vec<NoticeDecision>,
    /// The notice's identifier, unique per digest; a delivery that sends under
    /// it sends nothing twice. A retry keeps it, though its list may be
    /// shorter.
    pub notice_id: String,
    /// How many decisions the list leaves out.
    pub omitted: u64,
    /// The GitHub identifier of the project's owner, who is told.
    pub owner_github_id: u64,
    /// The project.
    pub project: NoticeProject,
    /// What the reader must be told beside the list:
    /// [`Self::STATEMENT`], in plain text.
    pub statement: &'static str,
}

impl DecisionDigestNotice {
    /// Who decided, and what a person can still do about it.
    pub const STATEMENT: &str = "Agents decided these without asking a person. A person can \
                                 change any of them, and the project's owner can make one a rule.";
}

/// What a delivery did with a notice. Each ends it, and none is retried.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum NoticeOutcome {
    /// The notice was handed to the sender.
    Sent,
    /// There is no verified address to send to.
    NoAddress,
    /// The creator turned notices off.
    OptedOut,
    /// The creator is not someone notices are sent to.
    NotEligible,
    /// No delivery is configured.
    Unconfigured,
}
