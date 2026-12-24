use std::collections::{BTreeMap, BTreeSet, HashMap};

use ag_sync_types::block::Request as BlockRequest;
use ag_sync_types::calibration::{Closed, status_forecast};
use ag_sync_types::decision_change::PersonAnswer;
use ag_sync_types::decision_record::{AgentDecision, DecisionRecord, RuleDraft};
use ag_sync_types::edit::Request as EditRequest;
use ag_sync_types::funnel::OnboardingFunnel;
use ag_sync_types::human_input::Topic;
use ag_sync_types::idea::Idea;
use ag_sync_types::milestone::Placement;
use ag_sync_types::model::{
    Activity, DoneWork, EventKind, MilestoneStatus, RoadmapScope, StandingDecision, StatusForecast,
    StatusTiming, TaskKind, TaskLink, TaskState,
};
use ag_sync_types::proposal::{Proposal, Snapshot};
use ag_sync_types::review::{Lens, ReviewRecord, ReviewSchedule, Schedule};
use ag_sync_types::roadmap::{RoadmapLimits, RoadmapRead, Unmet};
use ag_sync_types::timing::{DoneTiming, TaskTiming, status_timing};
use ag_sync_types::usage::{MilestoneUsage, SourceUsage, UsageReport};
use ag_sync_types::worker::WorkerReport;
use async_trait::async_trait;

use crate::body::FiledFollowUp;
use crate::domain::account::Account;
use crate::domain::activity::{self, TaskTimes};
use crate::domain::automatic_release::{AutomaticRelease, ReleasedTask};
use crate::domain::block_wait::KnownLogin;
use crate::domain::claim::{ClaimRequest, NextRelease, Note, OtherClaims, ReleaseStep};
use crate::domain::decision_record::{
    DecisionQuery, DigestDecisions, DigestQuery, RecentDecisions, RecentQuery,
};
use crate::domain::dependency::{Cost, DependencyChange};
use crate::domain::earlier_decision::{Compared, EarlierQuery};
use crate::domain::empty_milestone::{EmptyMilestone, NextCheck};
use crate::domain::event::Event;
use crate::domain::funnel::Window;
use crate::domain::guard;
use crate::domain::idea::IdeaId;
use crate::domain::link::LinkChange;
use crate::domain::member::{Departure, Invitation, InvitationId, Members, Received};
use crate::domain::milestone::{self, Milestone, MilestoneDraft, MilestoneEdit};
use crate::domain::notice::{
    ClosureKey, DigestKey, DueNotice, Notice, NoticeChange, NoticeEnding, NoticeKey, ProjectHead,
    StaleKey, WaitKey,
};
use crate::domain::project::{Project, ProjectAccess, ProjectId, ProjectKey};
use crate::domain::pull_request::{Applied, ClosedPullRequest, LinkedTask};
use crate::domain::refusal::SyncError;
use crate::domain::related::{Embedded, Filed, Finished};
use crate::domain::repair::Followed;
use crate::domain::review::{Due, Outcome, Request, Requested, Requester, Standing};
use crate::domain::roster::RosterMember;
use crate::domain::search::{Ranking, SearchQuery};
use crate::domain::secret::SecretHash;
use crate::domain::task::{
    self, Cancellation, Draft, Finish, Hold, KindChange, Staleness, TaskEntry, TaskStatus,
};
use crate::domain::time_box::Passed;
use crate::domain::token::{AuthenticatedToken, NewToken, Token};
use crate::domain::usage::UsageChange;
use crate::domain::wait::{AccountWaits, NextWait, SentWait};
use crate::domain::work::Work;
use crate::domain::worker::{Reported, WorkerClaim};
use crate::embedding::{Pending, PendingDecision, Position};

/// An idea a planner run took, with the project it belongs to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TakenIdea {
    /// The idea, now `planning`.
    pub idea: Idea,
    /// The project the idea belongs to.
    pub project: ProjectId,
}

/// What recovering the ideas that stopped runs left `planning` did.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Recovered {
    /// Ideas that were `planning` past their lease and are `failed`: their
    /// runs are spent.
    pub failed: u64,
    /// When the earliest lease of an idea still `planning` ends, if one is.
    pub next_ms: Option<u64>,
    /// Ideas that were `planning` past their lease and are `submitted`
    /// again.
    pub requeued: u64,
}

/// The milestone the owner's accept files the proposal's tasks under.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Filing {
    /// An open milestone of the project, by its number.
    Existing(u64),
    /// A milestone the accept creates, as [`Store::create_milestone`] does.
    New(NewMilestone),
}

/// What the owner's accept applies, built from the proposal by the same
/// domain functions the MCP tools `create_milestone` and `create_tasks` use.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Acceptance {
    /// The milestone the tasks are filed under.
    pub milestone: Filing,
    /// The proposal as it is applied, which the idea keeps.
    pub proposal: Proposal,
    /// The tasks in order, unclaimed, each behind its own duplicate guard.
    /// The store files every one of them under the milestone, whose number
    /// the new milestone takes only when it is created.
    pub tasks: Vec<PlannedTask>,
}

/// What the owner's accept created.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Accepted {
    /// The idea, now `accepted`, holding the proposal that was applied.
    pub idea: Idea,
    /// The number of the milestone the tasks were filed under.
    pub milestone: u64,
    /// The tasks it created, in order.
    pub tasks: Vec<TaskEntry>,
}

/// What a search found: the tasks, best first, and how many words of the
/// query counted.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Searched {
    /// The tasks found.
    pub found: Vec<Found>,
    /// See [`crate::domain::search::Ranking::words`].
    pub words: usize,
}

impl Searched {
    /// Returns what `ranking` found, each match with its entry among
    /// `entries`; a match without one is left out.
    pub fn of(ranking: Ranking, entries: impl IntoIterator<Item = TaskEntry>) -> Self {
        let mut by_number: HashMap<u64, TaskEntry> = entries
            .into_iter()
            .map(|entry| (entry.task.number, entry))
            .collect();

        Self {
            found: ranking
                .matches
                .into_iter()
                .filter_map(|found| {
                    by_number.remove(&found.number).map(|entry| Found {
                        close: found.close,
                        entry,
                        in_title: found.in_title,
                        matched: found.matched,
                    })
                })
                .collect(),
            words: ranking.words,
        }
    }
}

/// A task a search found and why it ranks where it does.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Found {
    /// Whether its meaning is close to the query's.
    pub close: bool,
    /// The task entry.
    pub entry: TaskEntry,
    /// How many of the counted words match its title.
    pub in_title: usize,
    /// How many of the counted words match its title, brief, or summary;
    /// none when only its meaning is close.
    pub matched: usize,
}

/// How many tasks of a project or a milestone are in each derived state.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Counts {
    /// How many tasks are canceled.
    pub canceled: u64,
    /// Done and canceled together.
    pub closed: u64,
    /// How many tasks are done.
    pub done: u64,
    /// How many tasks are in progress.
    pub in_progress: u64,
    /// Open bugs among them, which a project's list answers.
    pub open_bugs: u64,
    /// Open tasks in the owner queue, which a project's list answers.
    pub owner_queue: u64,
    /// How many tasks are stale.
    pub stale: u64,
    /// How many tasks are unclaimed.
    pub unclaimed: u64,
}

impl Counts {
    /// Counts one task in `state`.
    pub fn count(&mut self, state: TaskState) {
        self.add(state, 1);
    }

    /// Counts `entry` in the state it reads as at `staleness`, as an open
    /// bug when it is one, and in the owner queue when it is in that of a
    /// project where agents decide when `agents_decide` says so.
    pub fn count_entry(&mut self, entry: &TaskEntry, staleness: Staleness, agents_decide: bool) {
        self.count(entry.state(staleness));
        if entry.task.kind == TaskKind::Bug && entry.task.status == TaskStatus::Open {
            self.open_bugs += 1;
        }
        if entry.task.waits_on_a_person(agents_decide) {
            self.owner_queue += 1;
        }
    }

    /// Returns how many tasks there are in all.
    pub fn total(&self) -> u64 {
        self.in_progress + self.stale + self.unclaimed + self.closed
    }

    /// Counts `count` tasks in `state`.
    pub fn add(&mut self, state: TaskState, count: u64) {
        let counted = match state {
            TaskState::Unclaimed => &mut self.unclaimed,
            TaskState::InProgress => &mut self.in_progress,
            TaskState::Stale => &mut self.stale,
            TaskState::Done => &mut self.done,
            TaskState::Canceled => &mut self.canceled,
        };
        *counted += count;
        if matches!(state, TaskState::Done | TaskState::Canceled) {
            self.closed += count;
        }
    }
}

/// A milestone with the counts of its tasks.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MilestoneEntry {
    /// Its tasks by state.
    pub counts: Counts,
    /// The milestone.
    pub milestone: Milestone,
}

/// A finished spike with the number of tasks that follow it up.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FinishedSpike {
    /// The spike, done, with its outcome and findings.
    pub entry: TaskEntry,
    /// How many tasks follow it up, whatever their state.
    pub follow_ups: u64,
}

/// The tasks that earlier reviews filed, and which tasks are reviews.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReviewFound {
    /// The tasks that follow up a review, of any state, oldest first.
    pub found: Vec<Filed>,
    /// The numbers of the project's review tasks, whatever their state.
    pub reviews: BTreeSet<u64>,
}

/// A project's latest state, for its board and its context.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Overview {
    /// The most recently closed tasks, most recently closed first.
    pub closed: Vec<TaskEntry>,
    /// The latest events, oldest first.
    pub events: Vec<Event>,
    /// The `seq` of the latest event, or 0 before the first.
    pub latest_seq: u64,
    /// Every milestone, by number.
    pub milestones: Vec<MilestoneEntry>,
    /// Every open task, by number.
    pub open: Vec<TaskEntry>,
    /// The project.
    pub project: Project,
    /// What the open tasks wait on, by number; a task that waits on
    /// nothing may be left out.
    pub unmet: BTreeMap<u64, Unmet>,
}

/// Where a project stands, for its status page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Status {
    /// Its tasks in progress, the latest active first, without their brief,
    /// summary, and result.
    pub active: Vec<TaskEntry>,
    /// Its history, from the same read as its counts.
    pub activity: Activity,
    /// Its blocked tasks by [`task::longest_blocked`], without their brief,
    /// summary, and result.
    pub blocked: Vec<TaskEntry>,
    /// All of its tasks by the derived state.
    pub counts: Counts,
    /// Its most recently closed done tasks, most recently closed first,
    /// without their brief, summary, and claim.
    pub finished: Vec<TaskEntry>,
    /// Its forecasts of human input against what happened to the tasks that
    /// closed within the window of its history, from the log.
    pub forecast: StatusForecast,
    /// Its milestones by [`milestone::shown_in_status`].
    pub milestones: Vec<MilestoneEntry>,
    /// Milestones that `milestones` leaves out.
    pub more_milestones: u64,
    /// The project.
    pub project: Project,
    /// Its stale tasks, the longest quiet first, without their brief,
    /// summary, and result.
    pub stale: Vec<TaskEntry>,
    /// The times of its tasks done within the window of its history, from
    /// the log.
    pub timing: StatusTiming,
}

impl Status {
    /// Returns the status of what a store read, at `staleness`, within
    /// `limits`, by the domain's rules, so every store answers alike. A
    /// status shows no brief and no summary, and no result of a held task
    /// or claim of a done one, so it keeps none of them, whichever store
    /// read them.
    pub fn new(read: StatusRead, limits: StatusLimits, staleness: Staleness) -> Self {
        let held: Vec<TaskEntry> = read.held.into_iter().map(without_text).collect();
        let blocked: Vec<TaskEntry> = task::longest_blocked(&read.blocked, limits.blocked)
            .into_iter()
            .map(without_text)
            .collect();
        let mut counts = Counts::default();
        let mut filed: HashMap<u64, Counts> = HashMap::new();
        let held_counts = held
            .iter()
            .map(|entry| (entry.task.milestone, entry.state(staleness), 1));
        for (milestone, state, count) in read.unheld.iter().copied().chain(held_counts) {
            counts.add(state, count);
            filed.entry(milestone).or_default().add(state, count);
        }
        counts.open_bugs = read.open_bugs;
        let (stale, active) = task::held_by_state(&held, staleness, limits.stale, limits.active);
        let (milestones, more_milestones) =
            milestone::shown_in_status(read.milestones, limits.milestones);
        let shown: Vec<u64> = milestones
            .iter()
            .map(|milestone| milestone.number)
            .collect();
        let done: Vec<DoneTiming> = read
            .done
            .iter()
            .map(|life| DoneTiming {
                closed_at_ms: life.closed_at_ms,
                milestone: life.milestone,
                timing: TaskTiming::of(
                    life.created_at_ms,
                    Some(life.closed_at_ms),
                    staleness.now_ms,
                    life.marks.iter().copied(),
                ),
            })
            .collect();

        Self {
            active,
            activity: activity::history(read.history, staleness.now_ms),
            blocked,
            counts,
            finished: read
                .finished
                .into_iter()
                .map(|mut entry| {
                    entry.hold = None;
                    entry.task.brief.clear();
                    entry.task.summary = None;

                    entry
                })
                .collect(),
            forecast: status_forecast(&read.closed, staleness.now_ms),
            milestones: milestones
                .into_iter()
                .map(|milestone| MilestoneEntry {
                    counts: filed.remove(&milestone.number).unwrap_or_default(),
                    milestone,
                })
                .collect(),
            more_milestones,
            project: read.project,
            stale,
            timing: status_timing(&done, staleness.now_ms, &shown),
        }
    }
}

/// Returns `entry` without its brief, summary, result, and human input,
/// which a status shows for no open task. The block it reads as stays, the
/// derived one of a gated task included, since the forecast that derives it
/// goes.
fn without_text(mut entry: TaskEntry) -> TaskEntry {
    entry.task.blocked = entry.blocked();
    entry.task.brief.clear();
    entry.task.decided_seq = None;
    entry.task.human_input = None;
    entry.task.human_input_recorded = None;
    entry.task.result_url = None;
    entry.task.summary = None;

    entry
}

/// What a store reads for a project's status, which [`Status::new`] shapes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StatusRead {
    /// Its open blocked tasks: all of them, or at least the limit's longest
    /// blocked.
    pub blocked: Vec<TaskEntry>,
    /// Its most recently closed done tasks, most recently closed first, at
    /// most the limit asked for.
    pub finished: Vec<TaskEntry>,
    /// Every task done at or after the start of the history's window, with
    /// what its times need of its log.
    pub done: Vec<DoneLife>,
    /// Every task closed at or after the start of the history's window, done
    /// or canceled, with what its forecast comparison needs of it.
    pub closed: Vec<Closed>,
    /// Every open task a session holds, with its claim.
    pub held: Vec<TaskEntry>,
    /// When every task of the project was created and closed.
    pub history: Vec<TaskTimes>,
    /// Every milestone.
    pub milestones: Vec<Milestone>,
    /// How many of its open tasks are bugs.
    pub open_bugs: u64,
    /// The project.
    pub project: Project,
    /// How many of the other tasks, closed or held by no session, there are
    /// under each milestone in each state.
    pub unheld: Vec<(u64, TaskState, u64)>,
}

/// A done task as its times need it: when it was created and closed, the
/// milestone it is filed under, and the kind and time of the events of its
/// log that its times follow from, oldest first.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DoneLife {
    /// When the task closed, in Unix epoch milliseconds.
    pub closed_at_ms: u64,
    /// When the task was created, in Unix epoch milliseconds.
    pub created_at_ms: u64,
    /// The events that marked the task's life, with their times.
    pub marks: Vec<(EventKind, u64)>,
    /// The number of the milestone the task is filed under.
    pub milestone: u64,
}

/// The kinds of event a task's times follow from: its claims, releases,
/// takeovers, and blocks.
pub const TIMING_EVENT_KINDS: [EventKind; 5] = [
    EventKind::TaskClaimed,
    EventKind::ClaimTakenOver,
    EventKind::ClaimReleased,
    EventKind::TaskBlocked,
    EventKind::TaskUnblocked,
];

/// How much of a project's status a read answers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StatusLimits {
    /// The tasks in progress it answers.
    pub active: usize,
    /// The blocked tasks it answers.
    pub blocked: usize,
    /// The done tasks it answers.
    pub finished: usize,
    /// The milestones it answers.
    pub milestones: usize,
    /// The stale tasks it answers.
    pub stale: usize,
}

impl StatusLimits {
    /// Returns the limits of the status answer.
    pub const ANSWER: Self = Self {
        active: ag_sync_types::limit::STATUS_ACTIVE_TASKS,
        blocked: ag_sync_types::limit::STATUS_BLOCKED_TASKS,
        finished: ag_sync_types::limit::STATUS_FINISHED_TASKS,
        milestones: ag_sync_types::limit::STATUS_MILESTONES,
        stale: ag_sync_types::limit::STATUS_STALE_TASKS,
    };
}

/// A task with its dependencies, milestone, and history.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskView {
    /// The tasks it depends on, each by number, with their live claims.
    pub dependencies: Vec<TaskEntry>,
    /// The tasks that depend on it, each by number, at most
    /// [`ag_sync_types::limit::TASK_DEPENDENTS`].
    pub dependents: Vec<TaskEntry>,
    /// The numbers of the tasks it depends on, ascending.
    pub depends_on: Vec<u64>,
    /// The task entry.
    pub entry: TaskEntry,
    /// Events that name it, oldest first.
    pub events: Vec<Event>,
    /// Tasks that follow it up, the open ones first, each by number, at most
    /// [`ag_sync_types::limit::TASK_FOLLOW_UPS`].
    pub follow_ups: Vec<TaskEntry>,
    /// The task it follows up, if any.
    pub follows_up: Option<TaskEntry>,
    /// Its links, in the order they were added.
    pub links: Vec<TaskLink>,
    /// The kind and time of every event of [`TIMING_EVENT_KINDS`] that names
    /// it, oldest first, those `events` leaves out included.
    pub marks: Vec<(EventKind, u64)>,
    /// The milestone it is filed under.
    pub milestone: Milestone,
    /// Tasks that depend on it that `dependents` leaves out.
    pub more_dependents: u64,
    /// Tasks that follow it up that `follow_ups` leaves out.
    pub more_follow_ups: u64,
    /// What the open tasks of `dependencies` and `dependents` wait on, by
    /// number; a task that waits on nothing may be left out.
    pub unmet: BTreeMap<u64, Unmet>,
}

impl TaskView {
    /// Returns the task's times over its whole history, read at `now_ms`.
    #[must_use]
    pub fn timing(&self, now_ms: u64) -> TaskTiming {
        let task = &self.entry.task;

        TaskTiming::of(
            task.created_at_ms,
            task.closed_at_ms,
            now_ms,
            self.marks.iter().copied(),
        )
    }
}

/// A person's answer that a task keeps.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AnswerRecorded {
    /// The answer as the decision it is recorded as.
    pub answer: DecisionRecord,
    /// The decision of an agent, or the earlier change of one, that the answer
    /// changed, as it stood before; `None` for any other answer.
    pub changed: Option<DecisionRecord>,
    /// The task that Sync filed to make done work follow the change, if it
    /// did.
    pub follow_up: Option<FiledFollowUp>,
    /// The answered task.
    pub task: TaskEntry,
}

/// A task that closed, and the milestone that closing it settled.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClosedTask {
    /// The task, closed.
    pub entry: TaskEntry,
    /// The milestone the task's closing left without an open task of its
    /// own, if it did and Sync settles it.
    pub settled: Option<EmptiedMilestone>,
}

/// A milestone whose last open task closed, as
/// [`crate::domain::milestone::automatic_closure`] settled it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EmptiedMilestone {
    /// The number of the closing check filed under it, if one was. Without
    /// one, a milestone that is still open waits for its owner to decide.
    pub check: Option<u64>,
    /// The milestone as it stands now: closed, or still open.
    pub milestone: Milestone,
}

/// A milestone with its tasks and history.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MilestoneView {
    /// The milestones it depends on, by number.
    pub dependencies: Vec<Milestone>,
    /// The milestones that depend on it, by number.
    pub dependents: Vec<Milestone>,
    /// The milestone with the counts of all its tasks.
    pub entry: MilestoneEntry,
    /// Events that name it, oldest first.
    pub events: Vec<Event>,
    /// Tasks filed under it that `tasks` leaves out.
    pub more_tasks: u64,
    /// Tasks filed under it: the open ones by number, then the closed ones,
    /// the most recently closed first, cut to the limit asked for.
    pub tasks: Vec<TaskEntry>,
    /// What its open tasks of `tasks` wait on, by number; a task that waits
    /// on nothing may be left out.
    pub unmet: BTreeMap<u64, Unmet>,
}

/// How much of a milestone a read answers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MilestoneLimits {
    /// The latest events it answers.
    pub events: usize,
    /// The tasks it answers, the open ones first, then the closed ones.
    pub tasks: usize,
    /// The closed tasks it answers even when the open ones fill `tasks`.
    pub closed_tasks: usize,
}

impl MilestoneLimits {
    /// Returns the limits of the milestone answers.
    pub const ANSWER: Self = Self {
        events: ag_sync_types::limit::MILESTONE_EVENTS,
        tasks: ag_sync_types::limit::MILESTONE_TASKS,
        closed_tasks: 0,
    };
}

/// A new milestone to create.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NewMilestone {
    /// When it is created, in Unix epoch milliseconds.
    pub at_ms: u64,
    /// The account that creates it.
    pub creator: Account,
    /// The numbers of the milestones it depends on, as the caller named
    /// them.
    pub depends_on: Vec<u64>,
    /// Its title and goal.
    pub draft: MilestoneDraft,
    /// Where to place it relative to another open milestone, or last when
    /// `None`.
    pub placement: Option<Placement>,
}

/// What a project starts with when it is created: an optional first
/// milestone and the tasks filed under it, created in the same step.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Seed {
    /// The milestone to create, if any.
    pub milestone: Option<NewMilestone>,
    /// The tasks to create.
    pub tasks: Vec<NewTask>,
}

/// A new task to create.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NewTask {
    /// The body `task_created` carries in place of a follow-up's, for a
    /// review a member asked for before its time: who asked and why. None
    /// for every other task.
    pub body: Option<String>,
    /// The claim to take on it at once, if the creator asks for one.
    pub claim: Option<ClaimRequest>,
    /// The account that creates it.
    pub creator: Account,
    /// The numbers of the tasks it depends on, as the caller named them.
    pub depends_on: Vec<u64>,
    /// Its title and brief.
    pub draft: Draft,
    /// The number of the done or canceled task it follows up, if any.
    pub follows_up: Option<u64>,
    /// Whether it is ordinary work or a bug, and where a bug was found,
    /// checked by [`crate::domain::task::check_kind`].
    pub kind: KindChange,
    /// Its links in order, cleaned and decided by
    /// [`crate::domain::link::new_links`]; its `task_created` adds them.
    pub links: Vec<TaskLink>,
    /// The duplicate guard to apply, as the numbers the caller has judged
    /// not to be duplicates, or none to skip the guard.
    pub guard: Option<Vec<u64>>,
    /// The repository the caller names for it. [`Store::create_task`] and
    /// [`Store::create_tasks`] file it by
    /// [`crate::domain::repository::file`] against the project's list
    /// under the lock; a start of work names one the list holds.
    pub repository: Option<String>,
    /// The cleaned label of the creator's session, for the event of a task
    /// created without a claim. A claim's own label wins.
    pub session: Option<String>,
    /// The time of creation and the stale threshold the guard's answer is
    /// read at.
    pub staleness: Staleness,
}

impl NewTask {
    /// Returns the body `task_created` carries: [`NewTask::body`], or the
    /// task a follow-up follows up, or none.
    pub fn event_body(&self) -> Option<String> {
        self.body
            .clone()
            .or_else(|| self.follows_up.map(task::follow_up_body))
    }

    /// Returns the session label `task_created` carries: the claim's when
    /// the task is claimed at once, the creator's own otherwise.
    pub fn event_session(&self) -> Option<String> {
        self.claim
            .as_ref()
            .map_or_else(|| self.session.clone(), |claim| claim.session.clone())
    }

    /// Returns the task as [`crate::domain::guard`] reads it: `reports` is the
    /// finished task whose failure it reports, by
    /// [`crate::domain::repair::reported`].
    pub fn guarded(&self, reports: Option<u64>) -> guard::Guarded<'_> {
        guard::Guarded {
            title: self.draft.title.as_str(),
            not_duplicates: self.guard.as_deref().unwrap_or_default(),
            follows_up: self.follows_up,
            depends_on: self.depends_on.as_slice(),
            kind: self.kind.kind,
            milestone: self.draft.milestone,
            reports,
        }
    }
}

/// A task of one `create_tasks` call.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlannedTask {
    /// The positions, counted from 1, of the earlier tasks of the call it
    /// depends on.
    pub depends_on_new: Vec<u64>,
    /// The task, unclaimed, behind its own duplicate guard.
    pub task: NewTask,
}

/// What a change that may add dependencies wrote, with what each dependency
/// it added costs, by [`crate::domain::dependency::costs`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Costed<T> {
    /// What each added dependency costs; none for one that costs nothing.
    pub costs: Vec<Cost>,
    /// What the change wrote.
    pub value: T,
}

/// What granting a claim replaced.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Claimed {
    /// The task entry.
    pub entry: TaskEntry,
    /// The time box the claim's write found passed, which the same step
    /// recorded; see [`crate::domain::time_box::due`].
    pub passed: Option<Passed>,
    /// The automatic release that had left the task unclaimed, if one had.
    pub released: Option<AutomaticRelease>,
    /// The live claim a takeover ended.
    pub replaced: Option<Hold>,
}

/// What adding a note did.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Noted {
    /// The time box the note's write found passed, which the same step
    /// recorded; see [`crate::domain::time_box::due`].
    pub passed: Option<Passed>,
    /// The `seq` of the `note_added` event.
    pub seq: u64,
}

/// What editing a task did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Edited {
    /// The task entry after the edit.
    pub entry: TaskEntry,
    /// The time box the edit's write found passed, which the same step
    /// recorded, judged by the box the edit left; see
    /// [`crate::domain::time_box::due`].
    pub passed: Option<Passed>,
    /// The topic of the standing decision whose answer the edit withdrew,
    /// since the forecast it set left that topic.
    pub withdrawn: Option<Topic>,
}

/// Who ends a live claim without finishing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Releaser {
    /// The holding session, by the hash of its `claim_id`, with an
    /// optional note.
    Holder {
        /// A note on where the work stands.
        note: Option<String>,
        /// The hash of the claim's proof.
        proof: SecretHash,
    },
    /// An administrator, whatever the claim.
    Administrator,
}

/// A project as the project list shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Listed {
    /// Its tasks by derived state.
    pub counts: Counts,
    /// Its open milestones, in no particular order.
    pub open_milestones: Vec<Milestone>,
    /// The project.
    pub project: Project,
}

/// What a start of work did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Started {
    /// Whether the start created the task.
    pub created: bool,
    /// Tasks the started task depends on, ascending by number.
    pub dependencies: Vec<TaskEntry>,
    /// The task the session now holds.
    pub entry: TaskEntry,
    /// Links attached to the started task, oldest first.
    pub links: Vec<TaskLink>,
    /// The milestone that task is filed under.
    pub milestone: Milestone,
    /// The project's open tasks after the start, by number.
    pub open: Vec<TaskEntry>,
    /// The project the work started in.
    pub project: Project,
    /// What the open tasks wait on, by number; a task that waits on
    /// nothing may be left out.
    pub unmet: BTreeMap<u64, Unmet>,
}

/// The project's events after a `seq`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Changes {
    /// Oldest first.
    pub events: Vec<Event>,
    /// The `seq` of the project's latest event, or 0 before the first.
    pub latest_seq: u64,
}

/// Everything Sync keeps.
#[async_trait]
pub trait Store: Send + Sync {
    /// Creates `project` with its owner as its `owner` member, and when
    /// `seed` names them, its first milestone and tasks in order, in one
    /// step, each appending its event.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectExists` when a project of any account has its
    /// key, since no two projects share one, creating nothing.
    async fn create_project(&self, project: Project, seed: Seed) -> Result<Project, SyncError>;

    /// Creates `project` as [`create_project`](Self::create_project) does
    /// when what its creator has allows an agent to create one more, as
    /// [`check_quota`](crate::domain::project::check_quota) decides on the
    /// day the project is created. The count and the creation are one step,
    /// so simultaneous calls for one creator never pass a limit together.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectExists` as
    /// [`create_project`](Self::create_project) does, and then with
    /// `LimitReached`, creating nothing.
    async fn create_project_in_quota(
        &self,
        project: Project,
        seed: Seed,
    ) -> Result<Project, SyncError>;

    /// Returns every project the account `member` is a member of, whoever
    /// owns it, by key and then owner, with its task counts by the state
    /// derived at `staleness` and its open milestones.
    async fn list_projects(
        &self,
        member: u64,
        staleness: Staleness,
    ) -> Result<Vec<Listed>, SyncError>;

    /// Returns every project the account `member` is a member of, whoever
    /// owns it, by key and then owner, without its task counts: the cheap
    /// read of which projects an account reaches and what each lists.
    async fn member_projects(&self, member: u64) -> Result<Vec<Project>, SyncError>;

    /// Returns the one project with `key` when the account `member` is one
    /// of its members, owned or joined, and `None` when no project has the
    /// key or the account is not a member of the one that has it.
    async fn find_project(
        &self,
        member: u64,
        key: &ProjectKey,
    ) -> Result<Option<Project>, SyncError>;

    /// Returns the project's open tasks, its `closed_limit` most recently
    /// closed tasks, its `event_limit` latest events, and every milestone
    /// with its task counts by the state derived at `staleness`.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn overview(
        &self,
        project: &ProjectAccess,
        closed_limit: usize,
        event_limit: usize,
        staleness: Staleness,
    ) -> Result<Overview, SyncError>;

    /// Returns the project's status in one read: the counts of all its
    /// tasks and of each milestone's, by the state derived at `staleness`, its
    /// stale and in-progress tasks and its milestones within `limits`, and its
    /// `limits.finished` most recently closed done tasks, shaped by
    /// [`Status::new`]. It reads every held task and every milestone, and
    /// counts the rest.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn status(
        &self,
        project: &ProjectAccess,
        limits: StatusLimits,
        staleness: Staleness,
    ) -> Result<Status, SyncError>;

    /// Returns what the project's roadmap reads, in one read, for
    /// [`ag_sync_types::roadmap::build`]: every milestone, the closed tasks
    /// counted by milestone and status, and, when `limits` does not overflow,
    /// every open task without its brief and the dependencies of the open
    /// tasks with what each task depended on is stored as; otherwise the
    /// open tasks counted by milestone and the state derived at
    /// `staleness`, and no dependency. When the read
    /// [shows done work](RoadmapRead::shows_done) for `done`, it also reads
    /// the scope's `limits.tasks` most recently closed done tasks, the
    /// higher number first among those closed at once, each with the
    /// numbers it depends on. Text is cleaned.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, and with `MilestoneNotFound` for a
    /// `scope` that names no milestone of the project.
    async fn roadmap(
        &self,
        project: &ProjectAccess,
        scope: RoadmapScope,
        done: Option<DoneWork>,
        limits: RoadmapLimits,
        staleness: Staleness,
    ) -> Result<RoadmapRead, SyncError>;

    /// Returns task `number` with its dependencies, its milestone, and its
    /// latest `event_limit` events, or every event when `event_limit` is
    /// `None`.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound` or `TaskNotFound`.
    async fn task(
        &self,
        project: &ProjectAccess,
        number: u64,
        event_limit: Option<usize>,
    ) -> Result<TaskView, SyncError>;

    /// Returns the `limit` most recently finished spikes whose milestone is
    /// open, the latest first, each with the number of tasks that follow it
    /// up, read in one read-only transaction. A spike of a closed
    /// milestone is not among them.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn recent_spike_outcomes(
        &self,
        project: &ProjectAccess,
        limit: usize,
    ) -> Result<Vec<FinishedSpike>, SyncError>;

    /// Returns at most `query.limit` tasks in `query.scope`, best first, as
    /// [`SearchQuery::rank`] ranks them: those that match at least one of the
    /// query's words in their title, brief, or summary, and, when the query
    /// has a vector, those whose own vector of the same model is close to
    /// it, each with how many of the query's words matched, how many of
    /// those matched in its title, and whether its meaning is close.
    ///
    /// Both stores rank with [`SearchQuery::rank`] over the text of every
    /// task of the project, and over its vectors of the query's model, read
    /// with the tasks in one read-only transaction; vectors of another model
    /// are ignored. They answer alike. That is a scan: when a project
    /// outgrows it, an index, such as a full-text or vector one, replaces
    /// it, as long as it answers the same tasks in the same order.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn search(
        &self,
        project: &ProjectAccess,
        query: &SearchQuery,
    ) -> Result<Searched, SyncError>;

    /// Returns every open task of the project that has a vector made by
    /// `model`, with its number and title, oldest first, read in one
    /// read-only transaction. Tasks without a vector, or with one of another
    /// model, are left out. Like [`Self::search`] it is a scan that an index
    /// replaces when a project outgrows it.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn open_embeddings(
        &self,
        project: &ProjectAccess,
        model: &str,
    ) -> Result<Vec<Embedded>, SyncError>;

    /// Returns every finished spike of the project, of any milestone, with
    /// its number, title, outcome, and findings, oldest first, read in one
    /// read-only transaction. A spike has the vector of `model`, when it
    /// has one and `model` is given; one without is still returned, to be
    /// compared by its title. A spike that was canceled has no outcome and is
    /// left out. Like [`Self::search`] it is a scan that an index replaces
    /// when a project outgrows it.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn finished_spikes(
        &self,
        project: &ProjectAccess,
        model: Option<&str>,
    ) -> Result<Vec<Finished>, SyncError>;

    /// Returns what earlier reviews found, in one read-only transaction:
    /// every task that follows up a review, of any state and milestone,
    /// with the review's lens and, once the review finished, the severity
    /// its record gave the task, oldest first, and the numbers of the
    /// project's review tasks. A task has the vector of `model`, when it has
    /// one and `model` is given; one without is still returned, to be
    /// compared by its title. Like [`Self::finished_spikes`] it is a scan.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn review_found(
        &self,
        project: &ProjectAccess,
        model: Option<&str>,
    ) -> Result<ReviewFound, SyncError>;

    /// Returns at most `limit` tasks of every project whose vector is
    /// missing or made by a model other than `model`, after `after` in the
    /// order of [`Position`], with the text each has now. It is the
    /// embedder's read, which names no account: no tool or route reaches it.
    ///
    /// # Errors
    ///
    /// Fails only as [`SyncError::Internal`].
    async fn pending_embeddings(
        &self,
        model: &str,
        after: Option<&Position>,
        limit: usize,
    ) -> Result<Vec<Pending>, SyncError>;

    /// Stores `vector`, made by `model`, as the vector of the task
    /// `pending` names, when its title, brief, and summary are still those
    /// of `pending`, and returns whether it did. It neither appends an event
    /// nor counts as the task's activity.
    ///
    /// # Errors
    ///
    /// Fails only as [`SyncError::Internal`].
    async fn store_embedding(
        &self,
        pending: &Pending,
        model: &str,
        vector: &[f32],
    ) -> Result<bool, SyncError>;

    /// Returns at most `limit` events after `after`, oldest first.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn changes(
        &self,
        project: &ProjectAccess,
        after: u64,
        limit: usize,
    ) -> Result<Changes, SyncError>;

    /// Creates a task numbered next in the project, appending
    /// `task_created`, and, when `task.claim` is set, claims it for that
    /// session, appending `task_claimed`. A claim that names a worker
    /// records it as [`crate::domain::claim::check_worker`] spells it from
    /// the names of the creator's workers, read in the same step. When
    /// `task.guard` is set, it first compares the task with every open task by
    /// [`crate::domain::guard::single`], its title and, for a bug, the
    /// finished task whose failure it reports, and refuses while that finds
    /// one the guard does not name, all under the project's lock, so two
    /// sessions cannot both create the same work or the same repair. Comparing
    /// reads every open task's title; an index of title words replaces that
    /// scan when a project outgrows it.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `Invalid` naming `worker` by
    /// [`crate::domain::claim::check_worker`], `Invalid` naming `repository` by
    /// [`crate::domain::repository::file`], `Invalid` naming `milestone` for
    /// a milestone that is not an open milestone of the project by
    /// [`crate::domain::milestone::check_filing`], `Invalid` naming
    /// `not_duplicates`, `follows_up`, or `depends_on` by
    /// [`crate::domain::guard::check_named`],
    /// [`crate::domain::task::check_follow_up`], and
    /// [`crate::domain::dependency::plan_new`], `PossibleDuplicates`, or,
    /// with a claim, `UnsettledClaims` by
    /// [`crate::domain::claim::check_settled`] over the project's held tasks
    /// read in the same step. The
    /// task's dependencies are stored in the same step and append no event
    /// of their own. It answers what they cost, by
    /// [`crate::domain::dependency::costs`] over the open tasks read under
    /// the same lock.
    async fn create_task(
        &self,
        project: &ProjectAccess,
        task: NewTask,
    ) -> Result<Costed<TaskEntry>, SyncError>;

    /// Creates every task of `tasks` in order, all or none, as one change
    /// under the project's lock: each checked as [`Store::create_task`]
    /// checks one, its dependencies decided by
    /// [`crate::domain::dependency::plan_call`], and the duplicate guard
    /// applied by [`crate::domain::guard::bulk`] against the open titles and
    /// their milestones, read once before the first is created. Two bugs of the
    /// call that report one failure are refused by
    /// [`crate::domain::guard::check_reported`]. Each appends
    /// its own `task_created`; none is claimed. Returns the created tasks in
    /// order, with what the call's dependencies cost, as [`Store::create_task`]
    /// answers it.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `Invalid` naming the position of the
    /// first task that breaks a rule, or `PossibleDuplicatesInCall` with
    /// every task the guard holds.
    async fn create_tasks(
        &self,
        project: &ProjectAccess,
        tasks: Vec<PlannedTask>,
    ) -> Result<Costed<Vec<TaskEntry>>, SyncError>;

    /// Files task `number` under the milestone `milestone` as `actor` at
    /// `at_ms`, and appends `task_milestone_set`. Setting the
    /// milestone the task has, closed or not, changes nothing, refuses
    /// nothing, and appends nothing. A closed task may change its milestone
    /// too.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `TaskNotFound`, or `Invalid` naming
    /// `milestone` by [`crate::domain::milestone::check_filing`].
    async fn set_task_milestone(
        &self,
        project: &ProjectAccess,
        number: u64,
        milestone: u64,
        actor: &Account,
        at_ms: u64,
    ) -> Result<TaskEntry, SyncError>;

    /// Changes what task `number` depends on by `change`, as `actor` with
    /// the `session` label at `at_ms`, under the project's lock: decided by
    /// [`crate::domain::dependency::plan`], then, over the dependencies of
    /// the open tasks the added ones reach, read under the same lock, by
    /// [`crate::domain::dependency::check_cycle`]. It removes before it
    /// adds and appends one `task_dependency_removed` or
    /// `task_dependency_added` naming the task per dependency, in that
    /// order, each by ascending number; a change that leaves the task as it
    /// was appends nothing. It answers what the added dependencies cost, as
    /// [`Store::create_task`] answers it.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `TaskNotFound`, `TaskClosed`,
    /// `Invalid` naming `add` or `remove`, or `DependencyCycle`.
    async fn change_task_dependencies(
        &self,
        project: &ProjectAccess,
        number: u64,
        change: DependencyChange,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<Costed<TaskEntry>, SyncError>;

    /// Changes the links of task `number` by `change`, as `actor` with the
    /// `session` label at `at_ms`, under the project's lock, as decided by
    /// [`crate::domain::link::plan`]. It removes before it adds and appends
    /// one `task_link_removed` per removed target, then one
    /// `task_link_added` per relabeled link and per added link, each in the
    /// call's order; an added link is ordered by its event's `seq`. A change
    /// that leaves the task as it was appends nothing.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `TaskNotFound`, `TaskClosed`, or
    /// `Invalid` naming `add` or `remove`.
    async fn change_task_links(
        &self,
        project: &ProjectAccess,
        number: u64,
        change: LinkChange,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<TaskEntry, SyncError>;

    /// Corrects the title, brief, acceptance criteria, or human-input
    /// forecast of task `number` as `request` asks, as `actor` with the
    /// `session` label at `at_ms`, under the project's lock, as decided by
    /// [`ag_sync_types::edit::Request::decide`], appending one `task_edited`
    /// when it changes the title, brief, or criteria, then one
    /// `task_human_input_set` when it changes the forecast, and last
    /// `time_box_passed` when the time box the edit leaves has passed, by
    /// [`crate::domain::time_box::due`]. A forecast stores `at_ms` as the
    /// time it was set. A person's recorded input never changes with it, and
    /// a standing decision's is withdrawn, appending `human_input_withdrawn`,
    /// when it is [`ag_sync_types::decision::outdated`]. The project's
    /// decision of the new topic then answers a task without a recorded
    /// input.
    ///
    /// The `task_human_input_set` ends the recorded decision that settled the
    /// forecast unless
    /// [`ag_sync_types::decision_record::stays_settled`] still holds.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `TaskNotFound`, or `Invalid` for a
    /// change of a closed task's brief, acceptance criteria, or forecast. A
    /// change of the criteria alone leaves the task's vector as it is.
    async fn edit_task(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: EditRequest,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<Edited, SyncError>;

    /// Corrects the kind of open task `number` to `change`, as `actor` with
    /// the `session` label at `at_ms`, under the project's lock, appending
    /// `task_kind_changed`. A task already of that kind, found where it says,
    /// changes nothing and appends nothing.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `TaskNotFound`, or `TaskClosed`.
    async fn change_task_kind(
        &self,
        project: &ProjectAccess,
        number: u64,
        change: KindChange,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<TaskEntry, SyncError>;

    /// Makes task `number`, in any state, name the repository of the
    /// project's list that `requested` names, by
    /// [`crate::domain::repository::named`], as `actor` with the `session`
    /// label at `at_ms`, under the project's lock, appending
    /// `task_repository_set`. Naming the repository the task names changes
    /// nothing and appends nothing.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `TaskNotFound`, or `Invalid` naming
    /// `repository`.
    async fn set_task_repository(
        &self,
        project: &ProjectAccess,
        number: u64,
        requested: &str,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<TaskEntry, SyncError>;

    /// Changes the project's repositories by `add` and `remove` for the
    /// asking account, as `actor` with the `session` label at `at_ms`,
    /// under the project's lock, as [`crate::domain::repository::plan`]
    /// decides over the open tasks that name a repository. It appends one
    /// `project_repository_removed` per removed and then one
    /// `project_repository_added` per added repository, naming neither a
    /// task nor a milestone; a change that leaves the list as it was
    /// appends nothing. Returns the project.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `NotOwner`, or `Invalid` naming `add`
    /// or `remove`.
    async fn change_repositories(
        &self,
        project: &ProjectAccess,
        (add, remove): (&[String], &[String]),
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<Project, SyncError>;

    /// Returns the project's standing decisions, ordered by topic as
    /// [`ag_sync_types::human_input::Topic::ALL`] lists them, in one read.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn decisions(&self, project: &ProjectAccess) -> Result<Vec<StandingDecision>, SyncError>;

    /// Sets the standing decision of `topic` to `text` as `actor` at
    /// `at_ms`, under the project's lock, as
    /// [`crate::domain::decision::set`] decides, replacing the one before
    /// and appending `decision_set`, naming neither a task nor a
    /// milestone. Setting the text the project keeps changes nothing and
    /// appends nothing. Returns the decision the project keeps.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `NotOwner`, `AlwaysAsks`, or
    /// `Invalid` naming `text`.
    async fn set_decision(
        &self,
        project: &ProjectAccess,
        (topic, text): (Topic, &str),
        actor: &Account,
        at_ms: u64,
    ) -> Result<StandingDecision, SyncError>;

    /// Revokes the standing decision of `topic` as `actor` at `at_ms`,
    /// under the project's lock, as [`crate::domain::decision::revoke`]
    /// decides: it deletes the decision and appends `decision_revoked`,
    /// naming neither a task nor a milestone. Revoking a topic that has
    /// none changes nothing and appends nothing.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `NotOwner`, or `AlwaysAsks`.
    async fn revoke_decision(
        &self,
        project: &ProjectAccess,
        topic: Topic,
        actor: &Account,
        at_ms: u64,
    ) -> Result<(), SyncError>;

    /// Sets whether agents decide in the project to `on` as `actor` at
    /// `at_ms`, under the project's lock, as
    /// [`crate::domain::decision_record::agents_decide`] decides, and appends
    /// `agents_decide_set`, naming neither a task nor a milestone. Setting
    /// what the project has changes nothing and appends nothing. Returns the
    /// project.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound` or `NotOwner`.
    async fn set_agents_decide(
        &self,
        project: &ProjectAccess,
        on: bool,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Project, SyncError>;

    /// Records an agent's `decision` on task `number` as `actor` at `at_ms`,
    /// under the project's lock, when `proof` is the hash of the task's live
    /// claim by [`crate::domain::claim::check_proof`] and
    /// [`crate::domain::decision_record::agent`] allows it. It appends
    /// `decision_recorded`, which names the decision, with the claim's session
    /// label, and counts as the claim's activity. A decision about the
    /// forecast settles it and ends the agent's decision that settled it
    /// before; the task's recorded input stays empty. Returns the decision.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `TaskNotFound`, `TaskClosed`,
    /// `NotYourClaim`, `NotDecidable`, or `Invalid` naming the field.
    async fn record_agent_decision(
        &self,
        project: &ProjectAccess,
        number: u64,
        proof: SecretHash,
        decision: AgentDecision,
        actor: &Account,
        at_ms: u64,
    ) -> Result<DecisionRecord, SyncError>;

    /// Returns the project's recorded decisions that `query` asks for, the
    /// latest first, in one read.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn decision_records(
        &self,
        project: &ProjectAccess,
        query: DecisionQuery,
    ) -> Result<Vec<DecisionRecord>, SyncError>;

    /// Returns the project's live decisions of agents that `query` asks for,
    /// the latest first, each with its task's title, in one read. Logins
    /// compare without letter case.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn recent_agent_decisions(
        &self,
        project: &ProjectAccess,
        query: RecentQuery<'_>,
    ) -> Result<RecentDecisions, SyncError>;

    /// Returns the project's live decisions of agents that `query` asks for,
    /// the oldest first, each with its task's title, in one read.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn digest_decisions(
        &self,
        project: &ProjectAccess,
        query: DigestQuery,
    ) -> Result<DigestDecisions, SyncError>;

    /// Records the rule `draft` as `actor` at `at_ms`, under the project's
    /// lock, as [`crate::domain::decision_record::rule`] decides, ends the
    /// rule it replaces, and appends `rule_set`, which names the rule and
    /// neither a task nor a milestone. A rule settles no forecast. Returns the
    /// rule.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `NotOwner`, `Invalid` naming the field,
    /// or `LimitReached` for one live rule too many.
    async fn set_rule(
        &self,
        project: &ProjectAccess,
        draft: RuleDraft,
        actor: &Account,
        at_ms: u64,
    ) -> Result<DecisionRecord, SyncError>;

    /// Ends the live rule `seq` as `actor` at `at_ms`, under the project's
    /// lock, as [`crate::domain::decision_record::revoke`] decides, and
    /// appends `rule_revoked`, naming neither a task nor a milestone. The rule
    /// stays readable. Returns it as it ended.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `NotOwner`, or `Invalid` for a `seq`
    /// that names no live rule.
    async fn revoke_rule(
        &self,
        project: &ProjectAccess,
        seq: u64,
        actor: &Account,
        at_ms: u64,
    ) -> Result<DecisionRecord, SyncError>;

    /// Returns at most `limit` live recorded decisions of every project whose
    /// vector is missing or made by a model other than `model`, after `after`
    /// in the order of [`Position`]. Like [`Store::pending_embeddings`] it is
    /// the embedder's read, which names no account.
    ///
    /// # Errors
    ///
    /// Fails only as [`SyncError::Internal`].
    async fn pending_decision_embeddings(
        &self,
        model: &str,
        after: Option<&Position>,
        limit: usize,
    ) -> Result<Vec<PendingDecision>, SyncError>;

    /// Stores `vector`, made by `model`, as the vector of the question of the
    /// recorded decision `pending` names, replacing the one before, when the
    /// decision is still live, and returns whether it did. Appends no event.
    ///
    /// # Errors
    ///
    /// Fails only as [`SyncError::Internal`].
    async fn store_decision_embedding(
        &self,
        pending: &PendingDecision,
        model: &str,
        vector: &[f32],
    ) -> Result<bool, SyncError>;

    /// Returns the live recorded decisions a question is compared with, as
    /// `query` asks: every rule, and the newest others up to its limit, each
    /// with the vector its model made, the latest first, in one read.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn earlier_decisions(
        &self,
        project: &ProjectAccess,
        query: EarlierQuery<'_>,
    ) -> Result<Vec<Compared>, SyncError>;

    /// Returns the project's review schedules, ordered by lens as
    /// [`ag_sync_types::review::Lens::ALL`] lists them, in one read. A member
    /// may read them.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn review_schedules(
        &self,
        project: &ProjectAccess,
    ) -> Result<Vec<ReviewSchedule>, SyncError>;

    /// Sets the review schedule of its lens as `actor` at `at_ms`, under the
    /// project's lock, as [`crate::domain::review::set`] decides, replacing
    /// the one before and appending `review_schedule_set`, which names the
    /// schedule's milestone. The time the next review is due is the one the
    /// replaced schedule held, and none for a new schedule, which is due at
    /// once. Setting the schedule the project keeps changes nothing and
    /// appends nothing. Returns the schedule the project keeps.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `NotOwner`, `Invalid` naming the
    /// field, `MilestoneNotFound`, or `MilestoneClosed`.
    async fn set_review_schedule(
        &self,
        project: &ProjectAccess,
        schedule: &Schedule,
        actor: &Account,
        at_ms: u64,
    ) -> Result<ReviewSchedule, SyncError>;

    /// Removes the review schedule of `lens` as `actor` at `at_ms`, under the
    /// project's lock, as [`crate::domain::review::remove`] decides: it
    /// deletes the schedule and appends `review_schedule_removed`, which
    /// names the milestone that was its home. Removing a lens that has none
    /// changes nothing and appends nothing.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound` or `NotOwner`.
    async fn remove_review_schedule(
        &self,
        project: &ProjectAccess,
        lens: Lens,
        actor: &Account,
        at_ms: u64,
    ) -> Result<(), SyncError>;

    /// Applies the preset as `actor` at `at_ms`, under the project's lock, as
    /// [`crate::domain::review::apply_preset`] decides: it adds the agreed
    /// schedule of each lens the project keeps none of, with `milestone` as
    /// its home, and appends one `review_schedule_set` for each. A lens the
    /// project scheduled keeps its schedule. Returns every schedule the
    /// project keeps, ordered by lens.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `NotOwner`, `MilestoneNotFound`, or
    /// `MilestoneClosed`.
    async fn apply_review_preset(
        &self,
        project: &ProjectAccess,
        milestone: u64,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Vec<ReviewSchedule>, SyncError>;

    /// Returns the latest records of the project's `lens`, newest first, at
    /// most `limit`.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound` for a project the caller is no member
    /// of.
    async fn review_records(
        &self,
        project: &ProjectAccess,
        lens: Lens,
        limit: usize,
    ) -> Result<Vec<ReviewRecord>, SyncError>;

    /// Returns where each lens that has a record stands: its latest record,
    /// and which tasks of its findings are still open, in the order of
    /// [`ag_sync_types::review::Lens::ALL`].
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound` for a project the caller is no member
    /// of.
    async fn review_standing(&self, project: &ProjectAccess) -> Result<Vec<Standing>, SyncError>;

    /// Returns at most `limit` enabled review schedules of every project
    /// that are due at `now_ms`, as [`ag_sync_types::review::is_due`] decides
    /// without a change of dependencies, the one never scheduled first and
    /// then by when each is due, project key, and lens, each with the lens's
    /// last finished review. Called with the end of time it lists the
    /// schedules in the order they come due. It is the review worker's read,
    /// which names no account: no tool or route reaches it.
    ///
    /// # Errors
    ///
    /// Fails only as [`SyncError::Internal`].
    async fn due_reviews(&self, now_ms: u64, limit: usize) -> Result<Vec<Due>, SyncError>;

    /// Files the review of `lens` as the project's owner at `now_ms`, under
    /// the project's lock, as [`crate::domain::review::skip`] decides: when
    /// the project keeps an enabled schedule of the lens that is due, no
    /// review of it is open, and its home milestone is open, it creates the
    /// task [`crate::domain::review::new_task`] describes with `request`'s
    /// text, a `review` task in the home milestone, appending
    /// `task_created`. A due schedule moves its next review on, to
    /// [`ag_sync_types::review::next_due`] from `now_ms`, whether it filed a
    /// task or not, so a project that stood still for long files one review
    /// and a lens under review files no second. The board lens files no
    /// task. Two callers of one due schedule file one task. It is the review
    /// worker's write, which names no account: no tool or route reaches it.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, or `Invalid` naming `brief` for text
    /// outside its limits.
    async fn file_due_review(
        &self,
        project: &ProjectAccess,
        lens: Lens,
        request: &Request,
        now_ms: u64,
    ) -> Result<Outcome, SyncError>;

    /// Returns the project's schedule of `lens`, enabled or not, with the
    /// lens's last finished review, or none when the project keeps no
    /// schedule of it. It is the read that a member's request for a review
    /// builds its brief from.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn lens_review(
        &self,
        project: &ProjectAccess,
        lens: Lens,
    ) -> Result<Option<Due>, SyncError>;

    /// Files the review of `lens` for the member `requester` at `now_ms`,
    /// before it is due, under the project's lock, as
    /// [`crate::domain::review::check_request`] decides: when the project
    /// keeps an enabled schedule of the lens, no review of it is open, and
    /// its home milestone is open, it creates the task
    /// [`crate::domain::review::new_requested_task`] describes with
    /// `request`'s text, a `review` task in the home milestone created by the
    /// project's owner, appending `task_created` with who asked and why, and
    /// moves the schedule's next review to
    /// [`ag_sync_types::review::next_due`] from `now_ms`. With a review of
    /// the lens open it files nothing and names that review. Any member may
    /// ask.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, with `Invalid` naming `lens` for the
    /// board lens and for a lens without an enabled schedule, or naming
    /// `brief` for text outside its limits, with `MilestoneNotFound`, and
    /// with `MilestoneClosed` for a home milestone that is done or canceled.
    async fn file_requested_review(
        &self,
        project: &ProjectAccess,
        lens: Lens,
        requester: &Requester,
        request: &Request,
        now_ms: u64,
    ) -> Result<Requested, SyncError>;

    /// Takes the oldest `submitted` idea of every project, by submission
    /// time, then project key, then identifier, for a planner run at
    /// `at_ms`: under its project's lock it moves the idea to `planning`,
    /// as [`crate::domain::idea::begin_planning`] decides, and appends no
    /// event. Returns it with its project, or nothing when no idea waits.
    /// Of two takers of one idea, one takes it. It is the planner's read,
    /// which names no account: no tool or route reaches it.
    ///
    /// # Errors
    ///
    /// Fails only as [`SyncError::Internal`].
    async fn take_idea(&self, at_ms: u64) -> Result<Option<TakenIdea>, SyncError>;

    /// Recovers, at `now_ms`, the ideas that a stopped run left `planning`:
    /// each idea whose `planning` began at `updated_at_ms`, with
    /// `updated_at_ms` plus `lease_ms` not after `now_ms`
    /// ([`crate::domain::idea::held`] is the opposite), oldest first. Under
    /// its project's lock, and after reading it again there, as
    /// [`crate::domain::idea::recover`] decides over the runs that took
    /// it, it moves the idea back to `submitted`, appending nothing, or,
    /// once [`crate::domain::idea::MAX_RUNS`] runs took it, to `failed`,
    /// appending `idea_failed` as [`Store::fail_idea`] does. An idea that
    /// another run took meanwhile is left alone, and of two recoverers of
    /// one idea, one recovers it. Names no account, like
    /// [`Store::take_idea`]. Returns how many ideas it did each to, and
    /// when the earliest lease among the ideas still `planning` ends.
    ///
    /// # Errors
    ///
    /// Fails only as [`SyncError::Internal`].
    async fn recover_ideas(&self, now_ms: u64, lease_ms: u64) -> Result<Recovered, SyncError>;

    /// Stores `proposal` for the `planning` idea `id` of the project at
    /// `at_ms`, under the project's lock, as
    /// [`crate::domain::idea::propose`] decides: it moves the idea to
    /// `proposed` and appends `idea_proposed` as the idea's submitter with
    /// the session label `planner`. The store keeps the proposal as given;
    /// the planner checks it first. Returns whether it did: `false`
    /// changes nothing and appends nothing, for an idea that is missing, not
    /// `planning`, or taken by another run than the one that took it at
    /// `run_ms`, the `at_ms` of its [`Store::take_idea`], so that a run a
    /// recovery ended cannot end the run that replaced it.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn propose_idea(
        &self,
        project: &ProjectAccess,
        id: &IdeaId,
        run_ms: u64,
        proposal: &Proposal,
        at_ms: u64,
    ) -> Result<bool, SyncError>;

    /// Ends the `planning` idea `id` of the project as failed for `reason`
    /// at `at_ms`, under the project's lock, as
    /// [`crate::domain::idea::fail`] decides: it moves the idea to
    /// `failed` with the reason as one cleaned line of at most 300
    /// characters and appends `idea_failed` as the idea's submitter with
    /// the session label `planner`. Returns whether it did: `false`
    /// changes nothing and appends nothing, for an idea that is missing, not
    /// `planning`, or taken by another run than the one that took it at
    /// `run_ms`, the `at_ms` of its [`Store::take_idea`], so that a run a
    /// recovery ended cannot end the run that replaced it.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn fail_idea(
        &self,
        project: &ProjectAccess,
        id: &IdeaId,
        run_ms: u64,
        reason: &str,
        at_ms: u64,
    ) -> Result<bool, SyncError>;

    /// Applies the proposal of the `proposed` idea `id` for the owner, as
    /// `actor` at `at_ms`, under the project's lock, in one transaction: as
    /// [`crate::domain::idea::accept`] decides it, it creates the new
    /// milestone as [`Store::create_milestone`] does or takes the open one
    /// named, files every task of `acceptance` under it and creates them as
    /// [`Store::create_tasks`] does, with its duplicate guard, appends
    /// `idea_accepted` naming the idea, the milestone, and the tasks, and
    /// stores the applied proposal with the state `accepted`. A refusal
    /// undoes all of it. The tasks' creator is the actor.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `NotOwner`, `IdeaNotFound`,
    /// `IdeaNotProposed`, and every refusal of the creations.
    async fn accept_idea(
        &self,
        project: &ProjectAccess,
        id: &IdeaId,
        acceptance: Acceptance,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Accepted, SyncError>;

    /// Turns the proposal of the `proposed` idea `id` down for the owner, as
    /// `actor` at `at_ms`, under the project's lock, as
    /// [`crate::domain::idea::reject`] decides: it moves the idea to
    /// `rejected` with the proposal as it was and appends `idea_rejected`
    /// with the cleaned reason. Returns the idea.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `NotOwner`, `IdeaNotFound`,
    /// `IdeaNotProposed`, or `Invalid` naming `reason`.
    async fn reject_idea(
        &self,
        project: &ProjectAccess,
        id: &IdeaId,
        reason: &str,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Idea, SyncError>;

    /// Returns, in one read, what [`Proposal::check`] compares a proposal
    /// with: the project's repositories, what each of its tasks and
    /// milestones is stored as, its open tasks and the dependencies between
    /// them, and the numbers its next task and milestone take.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn proposal_snapshot(&self, project: &ProjectAccess) -> Result<Snapshot, SyncError>;

    /// Takes the idea `text` for the project as `submitter` at `at_ms`,
    /// under the project's lock, as [`crate::domain::idea::submit`] decides
    /// over the ideas the project took on that UTC day, whatever became of
    /// them: it stores the idea `id` as `submitted` and appends
    /// `idea_submitted`, naming neither a task nor a milestone, with the
    /// identifier as its body. Returns the idea.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `Invalid` naming `text`, or
    /// `IdeaLimit` for the 21st idea of the day.
    async fn submit_idea(
        &self,
        project: &ProjectAccess,
        id: &IdeaId,
        text: &str,
        submitter: &Account,
        at_ms: u64,
    ) -> Result<Idea, SyncError>;

    /// Returns the idea `id` of the project, in one read, its text cleaned
    /// again.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound` or `IdeaNotFound`, also for an
    /// identifier of another project.
    async fn idea(&self, project: &ProjectAccess, id: &IdeaId) -> Result<Idea, SyncError>;

    /// Returns at most `limit` ideas of the project, the latest submitted
    /// first and then by identifier descending, in one read, their text
    /// cleaned again.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn ideas(&self, project: &ProjectAccess, limit: usize) -> Result<Vec<Idea>, SyncError>;

    /// Blocks or unblocks open task `number` as `request` asks, as `actor`
    /// with the `session` label at `at_ms`, under the project's lock, as
    /// decided by [`ag_sync_types::block::Request::decide`], appending
    /// `task_blocked` or `task_unblocked`. It returns the task and whether
    /// the request changed it; one that leaves it as it was appends nothing.
    ///
    /// A change that waits on a member is decided by
    /// [`crate::domain::block_wait::check`] first: the account must still be a
    /// member, and the actor counts the other open tasks that wait on it and
    /// whose latest `task_blocked` event is the actor's, by login in any
    /// letter case.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `TaskNotFound`, or `TaskClosed`, and
    /// as [`crate::domain::block_wait::check`] does.
    async fn set_task_blocked(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: BlockRequest,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<(TaskEntry, bool), SyncError>;

    /// Records `answer` as `actor`'s to task `number` at `at_ms`, under the
    /// project's lock, when [`crate::domain::decision_change::plan`] allows
    /// the asking member it. It appends `human_input_recorded` with the
    /// answer's session label, which names a decision of the person's own that
    /// ends the one it replaces. An answer to the task's forecast becomes the
    /// task's recorded input, which that decision then settles. It changes no
    /// claim, block, or forecast.
    ///
    /// A change of what an agent decided on a done task also files
    /// [`crate::domain::decision_change::follow_up`], created by `actor`, and
    /// first reopens the task's milestone when it is closed, appending
    /// `milestone_reopened`.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound` or `TaskNotFound`, and then as
    /// [`crate::domain::decision_change::plan`] does, changing nothing.
    async fn record_human_input(
        &self,
        project: &ProjectAccess,
        number: u64,
        answer: &PersonAnswer,
        actor: &Account,
        at_ms: u64,
    ) -> Result<AnswerRecorded, SyncError>;

    /// Returns every milestone of the project, by number, without counts.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn milestones(&self, project: &ProjectAccess) -> Result<Vec<Milestone>, SyncError>;

    /// Returns milestone `number` with the counts of all its tasks at
    /// `staleness`, at most `task_limit` of its tasks, its open ones first,
    /// with how many it left out, the milestones it depends on and those
    /// that depend on it, and its latest `event_limit` events.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound` or `MilestoneNotFound`.
    async fn milestone(
        &self,
        project: &ProjectAccess,
        number: u64,
        limits: MilestoneLimits,
        staleness: Staleness,
    ) -> Result<MilestoneView, SyncError>;

    /// Creates an open milestone numbered next in the project and appends
    /// `milestone_created`. Its dependencies, decided by
    /// [`crate::domain::milestone::plan_new_dependencies`], are stored in
    /// the same step and append no event of their own.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, or `Invalid` naming `depends_on`.
    async fn create_milestone(
        &self,
        project: &ProjectAccess,
        milestone: NewMilestone,
    ) -> Result<Milestone, SyncError>;

    /// Applies `edit` to open milestone `number` as `actor` at `at_ms`,
    /// appending `milestone_edited` when its title, goal, or acceptance
    /// criteria change.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `MilestoneNotFound`, or
    /// `MilestoneClosed` by [`crate::domain::milestone::check_open`].
    async fn edit_milestone(
        &self,
        project: &ProjectAccess,
        number: u64,
        edit: MilestoneEdit,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Milestone, SyncError>;

    /// Moves open milestone `number` according to `placement` under the
    /// project's lock as `actor` with `session` at `at_ms`, shifting the
    /// affected range in one step and appending `milestone_moved`, or
    /// appending nothing when it is already in that place.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `MilestoneNotFound`,
    /// `MilestoneClosed`, or `Invalid` naming `before` or `after`.
    async fn move_milestone(
        &self,
        project: &ProjectAccess,
        number: u64,
        placement: Placement,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<Milestone, SyncError>;

    /// Changes what milestone `number` depends on by `change`, as `actor`
    /// with the `session` label at `at_ms`, under the project's lock:
    /// decided by [`crate::domain::milestone::plan_dependencies`], then,
    /// over every milestone of the project, read under the same lock, by
    /// [`crate::domain::milestone::check_cycle`]. It removes before it adds
    /// and appends one `milestone_dependency_removed` or
    /// `milestone_dependency_added` naming the milestone per dependency, in
    /// that order, each by ascending number; a change that leaves the
    /// milestone as it was appends nothing.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `MilestoneNotFound`,
    /// `MilestoneClosed`, `Invalid` naming `add` or `remove`, or
    /// `DependencyCycle`.
    async fn change_milestone_dependencies(
        &self,
        project: &ProjectAccess,
        number: u64,
        change: DependencyChange,
        actor: &Account,
        session: Option<String>,
        at_ms: u64,
    ) -> Result<Milestone, SyncError>;

    /// Closes open milestone `number` as `status` as `actor` at `at_ms`,
    /// leaving its tasks as they are, and appends `milestone_done` or
    /// `milestone_canceled`. Closing it as done with `criteria_met` naming
    /// each of its acceptance criteria confirms them, by
    /// [`crate::domain::milestone::confirms_closure`].
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `MilestoneNotFound`,
    /// `MilestoneClosed`, or `Invalid` for an open `status`, by
    /// [`crate::domain::milestone::closure`], and for `criteria_met` that
    /// the rules refuse, changing nothing.
    async fn close_milestone(
        &self,
        project: &ProjectAccess,
        number: u64,
        (status, criteria_met): (MilestoneStatus, Option<&[u64]>),
        actor: &Account,
        at_ms: u64,
    ) -> Result<Milestone, SyncError>;

    /// Opens closed milestone `number` again as `actor` at `at_ms` and
    /// appends `milestone_reopened`.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `MilestoneNotFound`, or
    /// `MilestoneOpen` by [`crate::domain::milestone::check_closed`].
    async fn reopen_milestone(
        &self,
        project: &ProjectAccess,
        number: u64,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Milestone, SyncError>;

    /// Gives task `number` the claim `request` asks for, as
    /// [`crate::domain::claim::decide`] and then
    /// [`crate::domain::claim::check_settled`] allow, the latter over the
    /// project's held tasks and the automatic release that left the task
    /// unclaimed, both read in the same step, ending a live claim on a
    /// takeover, and appends `task_claimed` or `claim_taken_over`. A request
    /// that names a worker is first checked by
    /// [`crate::domain::claim::check_worker`] against the names of the
    /// account's workers, and sets whether the project keeps a `takeover`
    /// standing decision, both read in the same step. When the new holder's
    /// task has a time box that has passed, by
    /// [`crate::domain::time_box::due`], it then appends `time_box_passed`.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `Invalid` naming `worker`,
    /// `TaskNotFound`, `TaskClosed`, `TaskHeld`, `HumanInputRequired`, or
    /// `UnsettledClaims`.
    async fn claim_task(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: ClaimRequest,
    ) -> Result<Claimed, SyncError>;

    /// Appends `note_added` with `note` as `actor`, when `proof` is the
    /// hash of the task's live claim by [`crate::domain::claim::check_proof`],
    /// and counts it as the claim's activity at `at_ms`. In the same step it
    /// changes until when the claim is marked held, as the note's
    /// [`crate::domain::claim::HeldChange`] says; a claim that ends, by a
    /// release or a takeover too, takes its mark with it. When the task's
    /// time box has passed, by [`crate::domain::time_box::due`], it then
    /// appends `time_box_passed` in the same step. Returns the note's `seq`
    /// and what it found passed.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `TaskNotFound`, `TaskClosed`, or
    /// `NotYourClaim`.
    async fn add_note(
        &self,
        project: &ProjectAccess,
        number: u64,
        proof: SecretHash,
        actor: &Account,
        note: Note,
        at_ms: u64,
    ) -> Result<Noted, SyncError>;

    /// Marks task `number` done with `finish` as `actor` when `proof` is
    /// the hash of its live claim, ends the claim, and appends
    /// `task_finished` with the summary. A review's `finish` also creates the
    /// owner's decisions for its proposals, stores its record, and appends
    /// `review_recorded`, in the same step. A `finish` whose `criteria_met`
    /// names each of the task's acceptance criteria confirms them, by
    /// [`crate::domain::task::Finish::confirms`]. When that leaves its
    /// milestone no open task, the same step settles the milestone, as
    /// [`crate::domain::milestone::automatic_closure`] decides, and answers
    /// it. A close appends `milestone_done` or `milestone_canceled` with
    /// [`crate::domain::milestone::AUTOMATIC_CLOSE_BODY`] as `actor`, and
    /// queues the owner's milestone-closed notice. A closing check is
    /// [`crate::domain::closing_check::new_task`]'s, created as the project's
    /// owner, whom [`crate::domain::pull_request::actor`] names.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `TaskNotFound`, `TaskClosed`, or
    /// `NotYourClaim`, `Invalid` for `criteria_met` that the rules refuse, and
    /// as [`crate::domain::decision_change::check_followed`] does, changing
    /// nothing.
    async fn finish_task(
        &self,
        project: &ProjectAccess,
        number: u64,
        proof: SecretHash,
        actor: &Account,
        finish: Finish,
        at_ms: u64,
    ) -> Result<ClosedTask, SyncError>;

    /// Returns the open tasks that link `pull_request`, in the projects that
    /// list its repository and whose owner is one of the accounts `owners`,
    /// by project key and then number. It is the read of a host that
    /// receives the events of its accounts' pull requests, and names no
    /// member: no tool or route reaches it.
    ///
    /// # Errors
    ///
    /// Fails only as [`SyncError::Internal`].
    async fn linked_tasks(
        &self,
        pull_request: &ClosedPullRequest,
        owners: &[u64],
    ) -> Result<Vec<LinkedTask>, SyncError>;

    /// Does to task `number` what `pull_request` does to it by
    /// [`ClosedPullRequest::decide`], under the project's lock, and returns
    /// what it did. A project that does not list the pull request's
    /// repository is left alone.
    ///
    /// A finish closes the task as [`Store::finish_task`] does, its criteria
    /// unconfirmed: it ends the claim, appends `task_finished` with the
    /// summary, and settles a milestone it leaves no open task. A note appends
    /// `note_added` and changes neither the claim nor its last activity.
    /// Both act as [`crate::domain::pull_request::actor`] names, without a
    /// session label.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, also for a project whose owner
    /// changed since [`Store::linked_tasks`] named it, or `TaskNotFound`.
    async fn apply_pull_request(
        &self,
        project: &ProjectAccess,
        number: u64,
        pull_request: &ClosedPullRequest,
        at_ms: u64,
    ) -> Result<Applied, SyncError>;

    /// Counts `at_ms` as the activity of task `number`'s live claim, when
    /// `proof` is the hash of that claim by
    /// [`crate::domain::claim::check_proof`]. It changes nothing else and
    /// appends no event.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `TaskNotFound`, `TaskClosed`, or
    /// `NotYourClaim`.
    async fn report_activity(
        &self,
        project: &ProjectAccess,
        number: u64,
        proof: SecretHash,
        at_ms: u64,
    ) -> Result<(), SyncError>;

    /// Ends task `number`'s live claim as `actor`, and appends
    /// `claim_released` with the holder's note, if any.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound` or `TaskNotFound`; for the holder,
    /// with `TaskClosed` or `NotYourClaim` by
    /// [`crate::domain::claim::check_proof`]; for an administrator, with
    /// `TaskUnclaimed` by [`crate::domain::claim::check_held`].
    async fn release_task(
        &self,
        project: &ProjectAccess,
        number: u64,
        releaser: Releaser,
        actor: &Account,
        at_ms: u64,
    ) -> Result<TaskEntry, SyncError>;

    /// Cancels open task `number` as `actor`, keeps the reason of
    /// `cancellation` as the task's summary, ends its live claim, clears its
    /// block, and appends `task_canceled` with the reason as its body and
    /// the cancellation's session label. Like [`Store::finish_task`], it
    /// settles the task's milestone in the same step when that leaves it no
    /// open task, as [`Store::finish_task`] does.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `TaskNotFound`, or `TaskClosed`.
    async fn cancel_task(
        &self,
        project: &ProjectAccess,
        number: u64,
        cancellation: &Cancellation,
        actor: &Account,
        at_ms: u64,
    ) -> Result<ClosedTask, SyncError>;

    /// Starts `work` in the project `project` names, : in one change under the
    /// project's lock, it decides by [`crate::domain::work::decide`] over the
    /// project's tasks and milestones and claims the task that decision names,
    /// appending `task_claimed` or `claim_taken_over`, or creates the task
    /// under the milestone the decision names with the claim, appending
    /// `task_created` and `task_claimed`. The task records the session's
    /// repository when [`crate::domain::repository::of_session`] finds it
    /// in the project's list: a created task names it, and a claimed one
    /// that names none comes to name it, appending `task_repository_set`. A
    /// takeover is decided with whether the project keeps a `takeover`
    /// standing decision, read in the same step. The account's claims to
    /// settle never refuse it.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, with `TaskInProgress`, with
    /// `MilestoneRequired`, and for a takeover with `Invalid`, `TaskClosed`,
    /// or `TaskHeld` when only the missing decision refuses it.
    async fn start_work(&self, project: &ProjectAccess, work: Work) -> Result<Started, SyncError>;

    /// Returns the members of the project and, when the asking account is
    /// its owner, its invitations pending at `now_ms`; for any other member
    /// none.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn members(&self, project: &ProjectAccess, now_ms: u64) -> Result<Members, SyncError>;

    /// Returns the logins the project's current members are known by, in no
    /// order: those of the roster, of the member's stored tokens, of the
    /// project's tasks it holds, and of the tasks it created there. A member
    /// row keeps only an identifier, so a member with none of these is known
    /// by no login, and one whose login changed is known by several.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn member_logins(&self, project: &ProjectAccess) -> Result<Vec<KnownLogin>, SyncError>;

    /// Invites `invitation.invitee` to the project for the asking account,
    /// under the invitee's account lock and then the project's lock, as
    /// [`crate::domain::member::check_invite`] decides over the members, the
    /// invitations pending at `invitation.invited_at_ms`, after deleting the
    /// project's expired ones, and how many of other projects the invitee
    /// holds pending then. An invitee with a pending invitation keeps its
    /// identifier and takes the new times and inviter. Returns the stored
    /// invitation.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `NotOwner`, `AlreadyMember`, or
    /// `LimitReached`.
    async fn invite(
        &self,
        project: &ProjectAccess,
        invitation: Invitation,
    ) -> Result<Invitation, SyncError>;

    /// Ends the project's invitation `id` pending at `now_ms`, under the
    /// project's lock, for its owner.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `NotOwner`, or `InvitationNotFound`.
    async fn revoke_invitation(
        &self,
        project: &ProjectAccess,
        id: &InvitationId,
        now_ms: u64,
    ) -> Result<(), SyncError>;

    /// Returns the invitations of the account `invitee` pending at
    /// `now_ms`, each with its project, oldest first.
    async fn invitations(&self, invitee: u64, now_ms: u64) -> Result<Vec<Received>, SyncError>;

    /// Accepts the invitation `id` of the account `invitee` pending at
    /// `now_ms`: under its project's lock, as
    /// [`crate::domain::member::check_member_room`] decides, it ends the
    /// invitation and makes the invitee a `member`, added by the owner that
    /// invited it at `now_ms`, in one step. Returns the project it joined.
    ///
    /// # Errors
    ///
    /// Refuses with `InvitationNotFound` or `LimitReached`.
    async fn accept_invitation(
        &self,
        invitee: u64,
        id: &InvitationId,
        now_ms: u64,
    ) -> Result<Project, SyncError>;

    /// Ends the invitation `id` of the account `invitee` pending at
    /// `now_ms`, and changes nothing else.
    ///
    /// # Errors
    ///
    /// Refuses with `InvitationNotFound`.
    async fn decline_invitation(
        &self,
        invitee: u64,
        id: &InvitationId,
        now_ms: u64,
    ) -> Result<(), SyncError>;

    /// Makes the account `departing` stop being a member of the project, as
    /// [`crate::domain::member::check_removal`] decides for the asking
    /// account: in one change under the project's lock, it ends each live
    /// claim `departing` holds there, by ascending task number, appending
    /// `claim_released` as `actor` at `at_ms` with no session and the
    /// departure's note. Then it changes each block that waits on
    /// `departing`, by ascending task number, as
    /// [`ag_sync_types::block::depart`] decides, appending its event the same
    /// way, and deletes the member row. Tasks, notes, events, and ended
    /// claims stay. Returns how it departed.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `NotOwner`, `MemberNotFound`, or
    /// `OwnerCannotLeave`.
    async fn remove_member(
        &self,
        project: &ProjectAccess,
        departing: u64,
        actor: &Account,
        at_ms: u64,
    ) -> Result<Departure, SyncError>;

    /// Hands ownership of the project to its member `heir`, as
    /// [`crate::domain::member::check_transfer`] decides for the asking
    /// account: in one change under the project's lock, the asking owner
    /// becomes a `member`, `heir` the `owner`, and the project's owner
    /// `heir`. Appends no event.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `NotOwner`, `MemberNotFound`, or
    /// `Invalid`.
    async fn transfer_ownership(&self, project: &ProjectAccess, heir: u64)
    -> Result<(), SyncError>;

    /// Returns every project with the `seq` of its latest event, by key. It
    /// is the notifier's read, which names no account: no tool or route
    /// reaches it.
    ///
    /// # Errors
    ///
    /// Fails only as [`SyncError::Internal`].
    async fn project_heads(&self) -> Result<Vec<ProjectHead>, SyncError>;

    /// Counts the onboarding funnel of the projects created in `window`, as
    /// `ag_sync_types::funnel` decides it, from every project's events
    /// whichever account owns it. It names no account and reads nothing but
    /// counts: no tool reaches it.
    ///
    /// # Errors
    ///
    /// Fails only as [`SyncError::Internal`].
    async fn onboarding_funnel(&self, window: Window) -> Result<OnboardingFunnel, SyncError>;

    /// Records the question notice `key` of the project as pending and due
    /// at `due_at_ms`, inserted at `now_ms`, unless the project already has
    /// one for the task and forecast time, and returns whether it did. A
    /// second insert of one key changes nothing, whatever the notice has
    /// become since, so a question is emailed at most once. Runs under the
    /// project's lock and appends no event.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, or `TaskNotFound` for a task the
    /// project lacks.
    async fn insert_notice(
        &self,
        project: &ProjectAccess,
        key: NoticeKey,
        due_at_ms: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError>;

    /// Returns at most `limit` pending notices of every project that are due
    /// at `now_ms`, the earliest `due_at_ms` first, then by project key,
    /// task number, and forecast time, each with its project. It is the
    /// notifier's read, which names no account: no tool or route reaches it.
    ///
    /// # Errors
    ///
    /// Fails only as [`SyncError::Internal`].
    async fn due_notices(&self, now_ms: u64, limit: usize) -> Result<Vec<DueNotice>, SyncError>;

    /// Ends the pending notice `key` of the project at `now_ms` as `ending`
    /// decides, counting the call the ending follows, and returns whether it
    /// did: `false` changes nothing, for a notice that does not exist or is
    /// not pending. Runs under the project's lock and appends no event.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn finish_notice(
        &self,
        project: &ProjectAccess,
        key: NoticeKey,
        ending: NoticeEnding,
        now_ms: u64,
    ) -> Result<bool, SyncError>;

    /// Keeps the pending notice `key` of the project pending after a failed
    /// attempt at `now_ms`, counting it and due again at `due_at_ms`, and
    /// returns whether it did: `false` changes nothing, for a notice that
    /// does not exist or is not pending. Runs under the project's lock and
    /// appends no event.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn reschedule_notice(
        &self,
        project: &ProjectAccess,
        key: NoticeKey,
        due_at_ms: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError>;

    /// Returns at most `limit` pending milestone-closed notices of every
    /// project that are due at `now_ms`, the earliest `due_at_ms` first, then
    /// by project key, milestone number, and close time, each with its
    /// project. Closing a milestone by itself queues one, due at once. Like
    /// [`Store::due_notices`], it is the notifier's read.
    ///
    /// # Errors
    ///
    /// Fails only as [`SyncError::Internal`].
    async fn due_closures(
        &self,
        now_ms: u64,
        limit: usize,
    ) -> Result<Vec<DueNotice<ClosureKey>>, SyncError>;

    /// Ends the pending milestone-closed notice `key` of the project at
    /// `now_ms` as `ending` decides, as [`Store::finish_notice`] does a
    /// question notice.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn finish_closure(
        &self,
        project: &ProjectAccess,
        key: ClosureKey,
        ending: NoticeEnding,
        now_ms: u64,
    ) -> Result<bool, SyncError>;

    /// Keeps the pending milestone-closed notice `key` of the project pending
    /// after a failed attempt at `now_ms`, due again at `due_at_ms`, as
    /// [`Store::reschedule_notice`] does a question notice.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn reschedule_closure(
        &self,
        project: &ProjectAccess,
        key: ClosureKey,
        due_at_ms: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError>;

    /// Records the stale-claim notice `key` of the project as pending and due
    /// at `due_at_ms`, inserted at `now_ms`, unless the project already has
    /// one for the task, quiet, and kind, and returns whether it
    /// did. A second insert of one key changes nothing, whatever the notice
    /// has become since, so a claim is told of at most once and reminded of
    /// at most once. Runs under the project's lock and appends no event.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, or `TaskNotFound` for a task the
    /// project lacks.
    async fn insert_stale_notice(
        &self,
        project: &ProjectAccess,
        key: StaleKey,
        due_at_ms: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError>;

    /// Returns at most `limit` pending stale-claim notices of every project
    /// that are due at `now_ms`, the earliest `due_at_ms` first, then by
    /// project key, task number, start of the quiet, and the first notice
    /// before the reminder, each with its project. Like [`Store::due_notices`],
    /// it is the notifier's read.
    ///
    /// # Errors
    ///
    /// Fails only as [`SyncError::Internal`].
    async fn due_stale_notices(
        &self,
        now_ms: u64,
        limit: usize,
    ) -> Result<Vec<DueNotice<StaleKey>>, SyncError>;

    /// Ends the pending stale-claim notice `key` of the project at `now_ms`
    /// as `ending` decides, as [`Store::finish_notice`] does a question
    /// notice.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn finish_stale_notice(
        &self,
        project: &ProjectAccess,
        key: StaleKey,
        ending: NoticeEnding,
        now_ms: u64,
    ) -> Result<bool, SyncError>;

    /// Keeps the pending stale-claim notice `key` of the project pending
    /// after a failed attempt at `now_ms`, due again at `due_at_ms`, as
    /// [`Store::reschedule_notice`] does a question notice.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn reschedule_stale_notice(
        &self,
        project: &ProjectAccess,
        key: StaleKey,
        due_at_ms: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError>;

    /// Returns how many notices of the project never arrived, as
    /// [`crate::domain::notice::undelivered`] counts them over its notices of
    /// every kind. A store that adds a kind adds it to this count.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn undelivered_notices(&self, project: &ProjectAccess) -> Result<u64, SyncError>;

    /// Returns the open tasks of the project whose block waits on the asking
    /// account, and those whose block that account, whose login is `login`,
    /// set to wait on another member, at most `limit` of each with how many
    /// more there are, as [`AccountWaits::of`] picks and orders them.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn account_waits(
        &self,
        project: &ProjectAccess,
        login: &str,
        limit: usize,
    ) -> Result<AccountWaits, SyncError>;

    /// Returns the live claims the asking account holds in the project beside
    /// task `handled`, at most `limit` with how many more there are, as
    /// [`OtherClaims::of`] picks and orders them. The session label it
    /// compares them with is that of the latest event of `handled` whose kind
    /// is one of [`crate::domain::claim::HANDLING_EVENTS`].
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn other_claims(
        &self,
        project: &ProjectAccess,
        handled: u64,
        staleness: Staleness,
        limit: usize,
    ) -> Result<OtherClaims, SyncError>;

    /// Returns at most `limit` open tasks of every project whose block has a
    /// `check_at` that Sync has yet to act on, whether it passed or not, the
    /// earliest first, then by project key and task number: each block that
    /// waits on a date, and each that waits on a member when the project has
    /// no wait notice for the task and date. It is the wait worker's read,
    /// which names no account: no tool or route reaches it.
    ///
    /// # Errors
    ///
    /// Fails only as [`SyncError::Internal`].
    async fn next_waits(&self, limit: usize) -> Result<Vec<NextWait>, SyncError>;

    /// Unblocks task `number` when its block waits on a date that passed at
    /// `now_ms`, under the project's lock, as
    /// [`crate::domain::wait::date_passed`] decides, and returns whether it
    /// did: `false` changes nothing, for a block that was cleared or changed
    /// first. It appends `task_unblocked` as the account that set the block,
    /// or the task's creator when no event says who did, with the session
    /// label [`crate::domain::wait::SESSION`].
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound` or `TaskNotFound`.
    async fn end_date_wait(
        &self,
        project: &ProjectAccess,
        number: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError>;

    /// Returns at most `limit` live claims of every project with when Sync next
    /// warns of its release or releases it, as
    /// [`crate::domain::claim::QuietClaim::next`] decides for claims that are
    /// stale after `stale_after_ms`, whether that time came or not, the
    /// earliest first, then by project key and task number. Like
    /// [`Store::next_waits`], it is the wait worker's read.
    ///
    /// # Errors
    ///
    /// Fails only as [`SyncError::Internal`].
    async fn next_claim_releases(
        &self,
        stale_after_ms: u64,
        limit: usize,
    ) -> Result<Vec<NextRelease>, SyncError>;

    /// Takes the step that is due at `staleness` on the live claim of task
    /// `number`, under the project's lock, as
    /// [`crate::domain::claim::QuietClaim::due`] decides, and returns it:
    /// `None` changes nothing, for a claim that ended, had activity, or was
    /// stepped by another process first. A warning appends `note_added` and is
    /// no activity of the claim. A release ends the claim, keeps the task's
    /// block, and appends `claim_released`. Both are recorded as the holder,
    /// with the session label [`crate::domain::claim::RELEASE_SESSION`].
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound` or `TaskNotFound`.
    async fn advance_claim_release(
        &self,
        project: &ProjectAccess,
        number: u64,
        staleness: Staleness,
    ) -> Result<Option<ReleaseStep>, SyncError>;

    /// Returns when Sync last warned that it releases a claim of each held
    /// task of the project, by task number, for the tasks it ever warned on.
    /// The warning may be of an earlier claim or quiet, which
    /// [`crate::domain::claim::QuietClaim`] tells apart.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn claim_warnings(
        &self,
        project: &ProjectAccess,
    ) -> Result<BTreeMap<u64, u64>, SyncError>;

    /// Returns the open milestones of the project that have no open task,
    /// without the homes of enabled review schedules, as [`EmptyMilestone`]
    /// describes each, by position, then by number.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn empty_milestones(
        &self,
        project: &ProjectAccess,
    ) -> Result<Vec<EmptyMilestone>, SyncError>;

    /// Returns at most `limit` milestones of every project that miss their
    /// closing check, with when Sync files it, whether that time came or not,
    /// as [`crate::domain::empty_milestone::earliest_checks`] orders them.
    /// Like [`Store::next_waits`], it is the wait worker's read.
    ///
    /// # Errors
    ///
    /// Fails only as [`SyncError::Internal`].
    async fn next_closing_checks(&self, limit: usize) -> Result<Vec<NextCheck>, SyncError>;

    /// Files the closing check that `milestone` of the project misses, under
    /// the project's lock, when [`EmptyMilestone::check_at_ms`] came by
    /// `now_ms`, and returns its number: `None` changes nothing, for a
    /// milestone that changed, closed, or got its check first. The check is
    /// the task [`crate::domain::closing_check::new_task`] describes, created
    /// as the project's owner. It never closes the milestone.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn file_closing_check(
        &self,
        project: &ProjectAccess,
        milestone: u64,
        now_ms: u64,
    ) -> Result<Option<u64>, SyncError>;

    /// Returns the open tasks of the project that an automatic release left
    /// unclaimed, by number, each with that release and its latest link: the
    /// latest event of the task's claims is one [`AutomaticRelease::of`] reads.
    /// A task whose claim its holder released, or that was claimed since, is
    /// not among them.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn released_tasks(
        &self,
        project: &ProjectAccess,
    ) -> Result<BTreeMap<u64, ReleasedTask>, SyncError>;

    /// Returns the tasks of the project that its open bugs follow up, by
    /// number, for [`crate::domain::repair::evidence`] to tell which of those
    /// bugs repair work that landed.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn followed_tasks(
        &self,
        project: &ProjectAccess,
    ) -> Result<BTreeMap<u64, Followed>, SyncError>;

    /// Records the wait notice `key` of the project as pending, inserted and
    /// due at `now_ms`, and returns whether it did: `false` changes nothing,
    /// for a block that no longer waits on that member until that date, as
    /// [`crate::domain::wait::awaited_block`] decides under the project's
    /// lock, and for a task and date the project already has a notice for,
    /// whoever it tells. Appends no event.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, or `TaskNotFound` for a task the
    /// project lacks.
    async fn insert_wait_notice(
        &self,
        project: &ProjectAccess,
        key: WaitKey,
        now_ms: u64,
    ) -> Result<bool, SyncError>;

    /// Returns at most `limit` pending wait notices of every project, due or
    /// not, the earliest `due_at_ms` first, then by project key, task number,
    /// and date, each with its project. Like [`Store::next_waits`], it is the
    /// wait worker's read.
    ///
    /// # Errors
    ///
    /// Fails only as [`SyncError::Internal`].
    async fn next_wait_notices(&self, limit: usize) -> Result<Vec<DueNotice<WaitKey>>, SyncError>;

    /// Ends, retries, or puts off the pending wait notice `key` of the project
    /// at `now_ms`, as [`crate::domain::notice::Notice::changed`] decides for
    /// `change`, and returns whether it did: `false` changes nothing, for a
    /// notice that does not exist or is not pending. Runs under the project's
    /// lock and appends no event.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn change_wait_notice(
        &self,
        project: &ProjectAccess,
        key: WaitKey,
        change: NoticeChange,
        now_ms: u64,
    ) -> Result<bool, SyncError>;

    /// Returns the wait notices of every project that the account
    /// `recipient_github_id` was sent after `after_ms`, the latest first,
    /// then by project key and task number: what
    /// [`crate::domain::wait::allowed_at`] counts. Like
    /// [`Store::next_waits`], it is the wait worker's read.
    ///
    /// # Errors
    ///
    /// Fails only as [`SyncError::Internal`].
    async fn sent_wait_notices(
        &self,
        recipient_github_id: u64,
        after_ms: u64,
    ) -> Result<Vec<SentWait>, SyncError>;

    /// Records the decision digest `key` of the project as pending and due at
    /// `due_at_ms`, inserted at `now_ms`, unless the project has one through
    /// that decision or a later one, in any status, and returns whether it
    /// did: a digest covers every decision before its last, so a process that
    /// read the decisions earlier and inserts later adds none. Runs under the
    /// project's lock and appends no event.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, or `Invalid` for a `through_seq` that
    /// names no recorded decision of the project.
    async fn insert_decision_digest(
        &self,
        project: &ProjectAccess,
        key: DigestKey,
        due_at_ms: u64,
        now_ms: u64,
    ) -> Result<bool, SyncError>;

    /// Returns every decision digest of the project, in every status, by the
    /// last decision each covers, ascending.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn decision_digests(
        &self,
        project: &ProjectAccess,
    ) -> Result<Vec<Notice<DigestKey>>, SyncError>;

    /// Returns at most `limit` pending decision digests of every project that
    /// are due at `now_ms`, the earliest `due_at_ms` first, then by project key
    /// and last decision, each with its project. Like [`Store::due_notices`],
    /// it is the notifier's read.
    ///
    /// # Errors
    ///
    /// Fails only as [`SyncError::Internal`].
    async fn due_decision_digests(
        &self,
        now_ms: u64,
        limit: usize,
    ) -> Result<Vec<DueNotice<DigestKey>>, SyncError>;

    /// Changes the pending decision digest `key` of the project at `now_ms` as
    /// `change` says, and returns whether it did: a missing or ended one stays
    /// as it is.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`.
    async fn change_decision_digest(
        &self,
        project: &ProjectAccess,
        key: DigestKey,
        change: NoticeChange,
        now_ms: u64,
    ) -> Result<bool, SyncError>;

    /// Stores `token`.
    async fn create_token(&self, token: NewToken) -> Result<Token, SyncError>;

    /// Returns the live tokens of the account `github_id`, newest first.
    async fn list_tokens(&self, github_id: u64) -> Result<Vec<Token>, SyncError>;

    /// Revokes the token `token_id` of the account `github_id`, which stops
    /// working at once. Revoking a token that does not exist succeeds.
    async fn revoke_token(&self, github_id: u64, token_id: &str) -> Result<(), SyncError>;

    /// Revokes every token of the account `github_id`, which stop working
    /// at once. An account without tokens succeeds.
    async fn revoke_all_tokens(&self, github_id: u64) -> Result<(), SyncError>;

    /// Returns the account of the live token whose hash is `hash`, and
    /// records `now_ms` as its last use when
    /// [`crate::domain::token::records_use`] says so, in the same step.
    async fn authenticate(
        &self,
        hash: SecretHash,
        now_ms: u64,
    ) -> Result<Option<AuthenticatedToken>, SyncError>;

    /// Adds a member to the roster at `now_ms` under the next identifier,
    /// which no member has held before, unless a member holds `login`
    /// already, whatever its letter case. `login` is valid as
    /// [`crate::domain::roster::login`] decides.
    ///
    /// # Errors
    ///
    /// Refuses with `Invalid` naming `login` for one that is taken.
    async fn add_roster_member(&self, login: &str, now_ms: u64) -> Result<RosterMember, SyncError>;

    /// Returns the roster, the earliest added first.
    async fn roster(&self) -> Result<Vec<RosterMember>, SyncError>;

    /// Removes the roster member `id` and revokes every token it holds, in
    /// one step, unless it still belongs to a project.
    ///
    /// # Errors
    ///
    /// Refuses with `MemberNotFound` for an identifier the roster lacks, and
    /// with `Invalid` for a member of a project.
    async fn remove_roster_member(&self, id: u64) -> Result<(), SyncError>;

    /// Stores `token`, as [`Store::create_token`] does, for the account of a
    /// roster member, which the roster must hold with the same identifier
    /// and login at that moment.
    ///
    /// # Errors
    ///
    /// Refuses with `MemberNotFound` for an account the roster lacks.
    async fn create_roster_token(&self, token: NewToken) -> Result<Token, SyncError>;

    /// Stores `report`, which [`crate::domain::worker::check`] accepted, as
    /// the latest of the worker of the account `github_id` that bears its
    /// name in any letter case, taken at `now_ms`, and returns what is
    /// stored. A report of a name the account holds replaces that worker's,
    /// spelling included; otherwise the worker is added. Runs as one step
    /// under the account, so simultaneous reports of new names cannot exceed
    /// the limit.
    ///
    /// # Errors
    ///
    /// Refuses with `LimitReached` when the report adds a worker beyond
    /// [`ag_sync_types::limit::WORKERS_MAX`].
    async fn report_worker(
        &self,
        github_id: u64,
        report: WorkerReport,
        now_ms: u64,
    ) -> Result<Reported, SyncError>;

    /// Returns the workers of the account `github_id`, by name without
    /// regard to letter case, whether or not they are online.
    async fn workers(&self, github_id: u64) -> Result<Vec<Reported>, SyncError>;

    /// Returns the live claims of the account `github_id` that name a
    /// worker, in the projects it is a member of, by project key and task
    /// number, stale ones included: what its workers run.
    async fn worker_claims(&self, github_id: u64) -> Result<Vec<WorkerClaim>, SyncError>;

    /// Removes the worker of the account `github_id` that bears `name` in
    /// any letter case, and only its record, unless it is online at `now_ms`
    /// by [`ag_sync_types::worker::is_online`]. The check and the removal
    /// are one step.
    ///
    /// # Errors
    ///
    /// Refuses with `WorkerOnline` for an online worker and with
    /// `WorkerNotFound` for a name the account has no worker of.
    async fn remove_worker(&self, github_id: u64, name: &str, now_ms: u64)
    -> Result<(), SyncError>;

    /// Takes `report` of one source of task `number` from `reporter` at
    /// `at_ms`, under the project's lock, as [`crate::domain::usage::report`]
    /// decides: it replaces the whole earlier report of the same account and
    /// source. The task may be open, done, or canceled, and held or not. It
    /// appends no event, counts as no claim's activity, and changes nothing
    /// else of the task. Returns the change with every report the task has.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `TaskNotFound`, `Invalid` naming the
    /// field, or `LimitReached` for a new source beyond
    /// [`ag_sync_types::limit::USAGE_SOURCES_MAX`].
    async fn report_usage(
        &self,
        project: &ProjectAccess,
        number: u64,
        report: UsageReport,
        reporter: &Account,
        at_ms: u64,
    ) -> Result<UsageChange, SyncError>;

    /// Removes the report of `source` by the account `reporter` on task
    /// `number`, under the project's lock, as
    /// [`crate::domain::usage::remove`] decides: an account removes its own,
    /// and the project's owner anyone's. Like a report, it leaves everything
    /// else of the task as it was; removing one that is not there changes
    /// nothing. Returns the change with every report the task has.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound`, `TaskNotFound`, or `NotOwner`.
    async fn remove_usage(
        &self,
        project: &ProjectAccess,
        number: u64,
        (reporter, source): (u64, &str),
    ) -> Result<UsageChange, SyncError>;

    /// Returns every report of task `number`'s usage, whoever sent it,
    /// ordered as [`UsageChange::sources`] is, in one read.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound` or `TaskNotFound`.
    async fn task_usage(
        &self,
        project: &ProjectAccess,
        number: u64,
    ) -> Result<Vec<SourceUsage>, SyncError>;

    /// Returns what every task of milestone `number`, open or closed,
    /// reported of its usage, as [`MilestoneUsage::of`] adds it up, in one
    /// read.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound` or `MilestoneNotFound`.
    async fn milestone_usage(
        &self,
        project: &ProjectAccess,
        number: u64,
    ) -> Result<MilestoneUsage, SyncError>;
}
