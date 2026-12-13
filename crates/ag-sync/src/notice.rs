//! The bodies of the notices Sync sends and what their delivery came to: a
//! question notice tells who must answer that an unanswered forecast is about
//! to stop the work, and a milestone-closed notice tells a project's owner
//! that Sync closed a milestone because its last open task closed. Each
//! carries the project, what it is about, and an identifier that a delivery
//! can send under once.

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

/// The task whose forecast is the question.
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
