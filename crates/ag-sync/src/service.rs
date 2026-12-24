//! The application service: every use case of an API and the MCP
//! tools, from validated input through the store to the answer. It reads
//! time and randomness through injected ports and knows nothing of HTTP or
//! MCP.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use ag_sync_types::block::WaitInput;
use ag_sync_types::checkpoint::OpenGraph;
use ag_sync_types::decision_change::PersonAnswer;
use ag_sync_types::decision_record::{AgentDecision, DecisionBasis, DecisionRecord, RuleDraft};
use ag_sync_types::dependency::{Edge, Status};
use ag_sync_types::edit::Request as EditRequest;
use ag_sync_types::funnel::OnboardingFunnel;
use ag_sync_types::health::BoardHealth;
use ag_sync_types::human_input::{Forecast, Level, Topic, answers_forecast};
use ag_sync_types::idea::{Idea, IdeaState};
use ag_sync_types::limit::{
    BOARD_CLOSED_TASKS, BOARD_EVENTS, CREATE_TASKS_MAX, IDEAS_LISTED_MAX, NOTE_MAX_CHARS,
    OTHER_CLAIMS_LISTED, OWNER_QUEUE_TASKS, PLANNING_HORIZON, PROJECT_LIST_OPEN_MILESTONES,
    REVIEW_REASON_MAX_CHARS, RULES_MAX, SESSION_MAX_CHARS, WORKER_PROJECTS_READ_MAX,
};
use ag_sync_types::milestone::MilestoneRank;
use ag_sync_types::model::{
    self, Blocked, Board, DoneWork, MilestoneDetail, MilestoneStatus, MilestoneSummary,
    OwnerQueueTask, Parallel, ProjectStatus, Roadmap, RoadmapScope, SpikeOutcome, StatusMilestone,
    TaskCounts, TaskDetail, TaskState, TaskSummary,
};
use ag_sync_types::owner_queue::{self, Candidate, Rank, Runway};
use ag_sync_types::person_input::Findings;
use ag_sync_types::proposal::{ProposedMilestone, ProposedTask};
use ag_sync_types::review::{Lens, Report, ReviewRecord, ReviewSchedule, Severity};
use ag_sync_types::roadmap::{self, LaneMilestone, OpenRead, RoadmapLimits, RoadmapRead, Unmet};
use ag_sync_types::spike::{Draft as SpikeDraft, Edit as SpikeEdit};
use ag_sync_types::timing::TaskTiming;
use ag_sync_types::usage::UsageReport;
use ag_sync_types::worker::{self as worker_rule, Worker, WorkerReport};
use tokio::sync::Notify;

use crate::access::AccessTokens;
use crate::body::{
    CancelTask, ChangeMilestoneDependencies, ChangeProjectRepositories, ChangeTaskDependencies,
    ChangeTaskKind, ChangeTaskLinks, CloseMilestone, CreateMcpToken, CreateMilestone,
    CreateProject, CreateTask, CreateToken, CreatedMcpToken, CreatedToken, EditMilestone,
    FiledFollowUp, FinishTask, InvitationList, InviteMember, MilestoneList, MilestoneTitle,
    MoveMilestone, ProjectInvitation, ProjectList, ProjectMembers, ProjectSummary,
    RecordHumanInput, ReleaseClaim, ReportActivity, SetTaskBlocked, SetTaskMilestone,
    SetTaskRepository, StartWork, StartedWork, TaskAction, TaskContext, TaskContextDependency,
    TokenList, WorkerNext, WorkerReported, WorkerTask, WorkerUnsettled,
};
use crate::clock::Clock;
use crate::domain::account::Account;
use crate::domain::automatic_release::{AutomaticRelease, ReleasedTask};
use crate::domain::block_wait::{self, KnownLogin, Named};
use crate::domain::claim::{
    self, ClaimRelease, ClaimRequest, HeldChange, Note, OtherClaims, QuietClaim,
};
use crate::domain::decision_change::{self, DecisionChange};
use crate::domain::decision_record::{self, DecisionQuery, RecentDecisions, RecentQuery};
use crate::domain::dependency::{Cost, DependencyChange};
use crate::domain::earlier_decision::{self, EarlierQuery};
use crate::domain::empty_milestone::Why;
use crate::domain::event::Event;
use crate::domain::idea::IdeaId;
use crate::domain::link::{self, LinkChange};
use crate::domain::member::{self, Invitation, InvitationId};
use crate::domain::milestone::{self, Milestone, MilestoneDraft, MilestoneEdit};
use crate::domain::project::{Project, ProjectAccess, ProjectKey};
use crate::domain::pull_request::{Applied, AppliedCounts, ClosedPullRequest, LinkedTask};
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::related::{self, Related};
use crate::domain::repair::{self, Repair};
use crate::domain::review::{Requested, Requester, Standing};
use crate::domain::roster::same_login;
use crate::domain::search::{self, Scope, SearchQuery, Semantic};
use crate::domain::secret::{self, SecretHash};
use crate::domain::started::{self, StartedMilestones};
use crate::domain::task::{self, Cancellation, Draft, Finish, Staleness, TaskEntry, clean_link};
use crate::domain::time_box::Passed;
use crate::domain::token::{AuthenticatedToken, NewToken, Token};
use crate::domain::usage::{self, UsageChange};
use crate::domain::wait::PersonWaits;
use crate::domain::work::{self, Work};
use crate::domain::{
    decision, funnel, guard, onboarding, review, roadmap as domain_roadmap, text, worker,
};
use crate::embedding::Source;
use crate::embedding::query::{Queries, TIME_LIMIT as QUERY_TIME_LIMIT, Unavailable};
use crate::entropy::Entropy;
use crate::planner::{EveryProject, PlanningScope};
use crate::store::{
    Acceptance, Costed, Counts, EmptiedMilestone, Filing, MilestoneEntry, MilestoneLimits,
    NewMilestone, NewTask, Overview, PlannedTask, Releaser, ReviewFound, Seed, StatusLimits, Store,
    TaskView,
};
use crate::{body, health, review_schedule};

/// What idea answers call the model ideas go to, until a host names it.
pub const DEFAULT_PLANNER_MODEL: &str = "the planner's model";

/// Rows of each group of open tasks a project's context answers.
pub const CONTEXT_GROUP_ROWS: usize = 50;

/// Finished spikes of open milestones a project's context lists.
pub const CONTEXT_SPIKE_OUTCOMES: usize = 5;

/// Closed tasks a project's context answers.
pub const CONTEXT_CLOSED_TASKS: usize = 10;

/// Events a task or a milestone answers over MCP: the latest ones.
pub const TASK_EVENTS: usize = 20;

/// Decisions of agents that a task answers over MCP besides the one that
/// settles its forecast, the latest first.
pub const TASK_DECISIONS: usize = 5;

/// Decisions of agents a project's context lists.
pub const CONTEXT_DECISIONS: usize = 5;

/// How many days back a project's context lists decisions of agents.
pub const CONTEXT_DECISION_DAYS: u64 = 7;

/// Most of the owner's rules a project's context shows.
pub const CONTEXT_RULES: usize = 10;

/// Most characters the owner's rules take in a project's context, with what
/// introduces them and the count of the rest.
pub const CONTEXT_RULES_CHARS: usize = 3_000;

/// Decisions of people and agents that a listing for the owner answers.
pub const RECORDED_DECISIONS: usize = 50;

/// Most sources of a task's usage that `get_task` lists, the latest reports
/// first.
pub const USAGE_SOURCES_SHOWN: usize = 10;

/// An identifier that no GitHub account has: the reporter of a report that is
/// not there, so that the store still decides who may ask for its removal.
const NO_ACCOUNT: u64 = 0;

/// Milestones with no open task a project's context answers.
pub const CONTEXT_EMPTY_MILESTONES: usize = 10;

/// Open milestones a project's context answers.
pub const CONTEXT_MILESTONES: usize = 50;

/// Tasks of each group, open and closed, a milestone answers over MCP.
pub const MILESTONE_GROUP_ROWS: usize = 50;

/// Events a change listing answers when the caller names no limit.
pub const DEFAULT_CHANGES: usize = 50;

/// Most events one change listing answers.
pub const MAX_CHANGES: usize = 200;

/// How the tasks ready to take are ordered in a project's context.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum ReadyOrder {
    /// By number, because no task waits on another.
    #[default]
    Number,
    /// By number, because the project has more open tasks than a roadmap
    /// reads, so what waits on what is not derived.
    TooMany,
    /// The task that starts the longest chain first, then by how many tasks
    /// wait on each, then by number.
    Chain {
        /// Whether the longest chain passes an open checkpoint, so it takes
        /// at least `length` tasks.
        at_least: bool,
        /// How many tasks the longest chain takes.
        length: u64,
        /// How many open tasks wait on each task that some task waits on.
        holds_up: BTreeMap<u64, u64>,
        /// The ready task that starts the longest chain.
        start: u64,
    },
}

/// How much of a project's open work can run at once, as its context
/// reads it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum ParallelWork {
    /// Not derived, because the project has more open tasks than a roadmap
    /// reads.
    #[default]
    Unread,
    /// No open task waits on another task, so no roadmap was read.
    Independent {
        /// How many open tasks the project holds.
        open: u64,
    },
    /// What the roadmap of the whole project derives, read because some
    /// task waits on another.
    Derived {
        /// Whether the longest chain passes an open checkpoint, so it takes
        /// at least the length the figures give.
        at_least: bool,
        /// The figures.
        figures: Parallel,
    },
}

/// An open spike as a project's context lists it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OpenSpike {
    /// How many whole hours its time box lasts, from its first claim.
    pub time_box_hours: u64,
    /// The spike, whose time box end is
    /// [`TaskSummary::time_box_ends_at_ms`] once it was claimed.
    pub task: TaskSummary,
}

/// A finished spike as a project's context lists it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpikeFinding {
    /// How many tasks follow the spike up.
    pub follow_ups: u64,
    /// The spike, done, with its outcome.
    pub task: TaskSummary,
}

/// One lens as a project's context lists it: how its latest review went and
/// when the next is due.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LensHealth {
    /// When the next review is due, in milliseconds since the Unix epoch;
    /// none for a lens whose schedule is off, or that has none.
    pub due_at_ms: Option<u64>,
    /// The lens.
    pub lens: Lens,
    /// Its latest record and the tasks of its findings still open; none
    /// before its first review.
    pub standing: Option<Standing>,
}

/// A block that waits on a member, as a project's context lists it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WaitRow {
    /// Why the task is blocked, on whom it waits, and when to look again.
    pub blocked: Blocked,
    /// The login of the account that set the block.
    pub blocked_by: String,
    /// The blocked task, whose [`TaskSummary::blocked`] is left out, since
    /// `blocked` holds the block.
    pub task: TaskSummary,
}

/// The blocks that wait on the asking account or on others, as a project's
/// context lists them.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WaitRows {
    /// Blocks that `rows` leaves out.
    pub more: usize,
    /// The blocks, the earliest check date first, then by task number, at
    /// most [`CONTEXT_GROUP_ROWS`].
    pub rows: Vec<WaitRow>,
}

/// A project's context, for an agent about to start work.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Context {
    /// The decisions agents made in the last [`CONTEXT_DECISION_DAYS`] days
    /// that still stand, at most [`CONTEXT_DECISIONS`]: about every task for
    /// the project's owner, and for another account about those it created.
    pub agent_decisions: RecentDecisions,
    /// The project's board, with its owner queue, its open groups cut to
    /// [`CONTEXT_GROUP_ROWS`],
    /// its unclaimed tasks to those ready to take, its closed tasks to
    /// [`CONTEXT_CLOSED_TASKS`], and its milestones to the open ones, at
    /// most [`CONTEXT_MILESTONES`], without events.
    pub board: Board,
    /// The project's standing decisions, ordered by topic, which a session
    /// reads to know which questions are answered.
    pub decisions: Vec<model::StandingDecision>,
    /// The open milestones that have no open task and are the home of no
    /// enabled review schedule, by position, at most
    /// [`CONTEXT_EMPTY_MILESTONES`].
    pub empty_milestones: Vec<EmptyMilestoneRow>,
    /// The ready repairs that come before all other ready work, the oldest
    /// first, at most [`REPAIRS_FIRST_MAX`](ag_sync_types::limit::REPAIRS_FIRST_MAX),
    /// one whose claim Sync released included: the tasks ready to take and the
    /// work to resume leave them out.
    pub fix_first: Vec<Repair>,
    /// How the board reads, derived by Sync alone from the state this
    /// context holds.
    pub health: BoardHealth,
    /// The login of the account that created each task of the board's owner
    /// queue, by task number, which splits the queue by who asks.
    pub queue_creators: BTreeMap<u64, String>,
    /// Tasks other members created that the owner queue's cut left out.
    pub queue_more_others: usize,
    /// Tasks the account that asks created that the owner queue's cut left
    /// out; the queue lists those first, so it left out none of them while
    /// it lists a task another member created.
    pub queue_more_own: usize,
    /// Open tasks that are blocked, with a reason or by a canceled
    /// dependency, held or not, by number, at most [`CONTEXT_GROUP_ROWS`];
    /// the board's groups leave them out.
    pub blocked: Vec<TaskSummary>,
    /// Blocked tasks that `blocked` leaves out.
    pub more_blocked: usize,
    /// Held tasks left out of the board.
    pub more_in_progress: usize,
    /// The live rules the project's owner approved as guidance, the latest
    /// approved first.
    pub rules: Vec<DecisionRecord>,
    /// The asking account's own stale tasks, ordered like the tasks ready
    /// to take, at most [`CONTEXT_GROUP_ROWS`]: the board's held tasks leave
    /// them out, and the account may take each over.
    pub resume: Vec<TaskSummary>,
    /// Stale tasks of the asking account that `resume` leaves out.
    pub more_resume: usize,
    /// Every milestone of the project by number, with what it is stored as,
    /// which names the state of each milestone the open ones depend on or
    /// are needed by.
    pub milestone_statuses: BTreeMap<u64, MilestoneStatus>,
    /// Open milestones left out of the board.
    pub more_milestones: usize,
    /// The milestones that depend on each milestone, by number, for those
    /// that any depends on.
    pub needed_by: BTreeMap<u64, Vec<u64>>,
    /// Milestones with no open task that `empty_milestones` leaves out.
    pub more_empty_milestones: usize,
    /// Tasks past the planning horizon that `past_horizon` leaves out.
    pub more_past_horizon: usize,
    /// Checkpoints ready to plan that `ready_to_plan` leaves out.
    pub more_ready_to_plan: usize,
    /// Tasks ready to take left out of the board.
    pub more_unclaimed: usize,
    /// Tasks waiting on other tasks that `waiting` leaves out.
    pub more_waiting: usize,
    /// How many of the open tasks are bugs.
    pub open_bugs: usize,
    /// How much of the open work can run at once.
    pub parallel: ParallelWork,
    /// Open tasks that are no checkpoint and are more than
    /// [`PLANNING_HORIZON`] open tasks deep, by number, at most
    /// [`CONTEXT_GROUP_ROWS`]: planned before the horizon was enforced.
    pub past_horizon: Vec<TaskSummary>,
    /// Unclaimed checkpoints that wait on nothing, by number, at most
    /// [`CONTEXT_GROUP_ROWS`]; the board's unclaimed tasks leave them out.
    pub ready_to_plan: Vec<TaskSummary>,
    /// The time Sync took before it read, in milliseconds since the epoch.
    pub read_at_ms: u64,
    /// How the tasks ready to take are ordered, and by what.
    pub ready: ReadyOrder,
    /// The moment before which Sync does not release the claim of each stale
    /// task, by task number, in Unix epoch milliseconds; empty for a host that
    /// releases none.
    pub release_not_before_ms: BTreeMap<u64, u64>,
    /// The work to resume: the tasks whose abandoned claim Sync released.
    pub released: ReleasedWork,
    /// What the unanswered questions that stop work leave to do, whoever
    /// created them.
    pub runway: Runway,
    /// How each lens other than the board stands, in the order of the lenses:
    /// those with an enabled schedule or a record.
    pub reviews: Vec<LensHealth>,
    /// The forecast of the question that blocks soonest, in words, when one
    /// stops work.
    pub runway_what: Option<String>,
    /// The latest [`CONTEXT_SPIKE_OUTCOMES`] finished spikes of open
    /// milestones, the latest first.
    pub spike_findings: Vec<SpikeFinding>,
    /// Open spikes, held or not, by number, at most [`CONTEXT_GROUP_ROWS`];
    /// the groups of open tasks list them too.
    pub spikes: Vec<OpenSpike>,
    /// Open spikes that `spikes` leaves out.
    pub more_spikes: usize,
    /// Unclaimed tasks that wait on an unmet dependency, by number, at most
    /// [`CONTEXT_GROUP_ROWS`].
    pub waiting: Vec<TaskSummary>,
    /// The blocks the asking account set that wait on another member.
    pub waits_on_others: WaitRows,
    /// The blocks that wait on the asking account, whoever set them.
    pub waits_on_own: WaitRows,
}

/// An open milestone with no open task, as a project's context lists it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EmptyMilestoneRow {
    /// The login of the account that created it, when closing it is up to that
    /// account or the project's owner and the asking account is neither.
    pub decided_by: Option<String>,
    /// Its number.
    pub number: u64,
    /// Its title, cleaned.
    pub title: String,
    /// Why it is open.
    pub why: Why,
}

/// The tasks whose abandoned claim Sync released, as a project's context
/// lists them.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ReleasedWork {
    /// Tasks that `tasks` leaves out.
    pub more: usize,
    /// The release of each such task, by task number, those that are blocked
    /// or wait on others included.
    pub releases: BTreeMap<u64, ReleasedTask>,
    /// Those that wait on nothing, checkpoints included, each with its latest
    /// link, ordered like the tasks ready to take, at most
    /// [`CONTEXT_GROUP_ROWS`]: the tasks ready to take and the checkpoints
    /// ready to plan leave them out.
    pub tasks: Vec<TaskSummary>,
}

impl ReleasedWork {
    /// Takes the tasks `releases` names out of `groups`, the tasks a context
    /// lists as ready, and orders them by `order` and `ranks`.
    fn taken_from(
        groups: [&mut Vec<TaskSummary>; 2],
        releases: BTreeMap<u64, ReleasedTask>,
        (order, ranks): (&ReadyOrder, &BTreeMap<u64, MilestoneRank>),
    ) -> Self {
        let mut tasks: Vec<TaskSummary> = groups
            .into_iter()
            .flat_map(|group| take_released(group, &releases))
            .collect();
        sort_ready(&mut tasks, order, ranks);

        Self {
            more: cut_group(&mut tasks),
            releases,
            tasks,
        }
    }
}

/// An answer with the time Sync took before it read what it holds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Timed<T> {
    /// The time Sync took before it read, in milliseconds since the epoch.
    pub read_at_ms: u64,
    /// The value.
    pub value: T,
}

/// A person's answer that a task keeps, with what it changed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AnsweredTask {
    /// The answer as the decision it is recorded as.
    pub answer: DecisionRecord,
    /// The decision of an agent, or the earlier change of one, that the answer
    /// changed; `None` for any other answer.
    pub changed: Option<DecisionRecord>,
    /// The task with every event.
    pub detail: TaskDetail,
    /// The task Sync filed when the answer changed a decision on done work.
    pub follow_up: Option<FiledFollowUp>,
}

/// What was decided on a task: the live decisions that agents made, none of
/// which is a person's answer, and what a person changed of them. Each applies
/// to that task only.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TaskDecisions {
    /// The decision that holds the task's recorded input, which names the
    /// session that recorded it. A standing decision's answer has none, and
    /// neither has one older than the record of answers.
    pub answer: Option<DecisionRecord>,
    /// The decisions of agents that a person changed, each with the person's
    /// latest answer.
    pub changes: Vec<DecisionChange>,
    /// How many of the others `others` leaves out.
    pub more: usize,
    /// Those that settle nothing, the latest first, at most
    /// [`TASK_DECISIONS`].
    pub others: Vec<DecisionRecord>,
    /// The one that settles the task's forecast, if an agent's does.
    pub settling: Option<DecisionRecord>,
}

/// A task as an agent reads it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskRead {
    /// What agents decided on it.
    pub decisions: TaskDecisions,
    /// The task with its latest [`TASK_EVENTS`] events.
    pub detail: TaskDetail,
    /// Its times over its whole history; an open task's run to the read.
    pub timing: TaskTiming,
}

/// A milestone as an agent reads it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MilestoneRead {
    /// The longest chain of its open work, as the numbers of its steps, at
    /// most the roadmap answers; empty when it is no more than one task.
    pub chain: Vec<u64>,
    /// How many tasks the longest chain takes, those `chain` leaves out
    /// counted.
    pub chain_length: u64,
    /// Whether the longest chain passes an open checkpoint, so it takes at
    /// least `chain_length` tasks; `false` without a chain.
    pub chain_passes_checkpoint: bool,
    /// How many of its open tasks are blocked, with a reason or by a
    /// canceled dependency, from the roadmap of the milestone; 0 when the
    /// project has more open tasks than a roadmap reads.
    pub blocked: u64,
    /// Its closed tasks, most recently changed first, at most
    /// [`MILESTONE_GROUP_ROWS`].
    pub closed: Vec<TaskSummary>,
    /// The pairs of the tasks of `open` that no dependency orders and whose
    /// ideas may conflict, as [`related::conflicting_pairs`] picks them;
    /// none under overflow.
    pub conflicts: related::Pairs,
    /// The milestone with its counts and its latest [`TASK_EVENTS`] events;
    /// its `tasks` are empty.
    pub detail: MilestoneDetail,
    /// Closed tasks left out.
    pub more_closed: usize,
    /// Open tasks left out.
    pub more_open: usize,
    /// Its open tasks, by number, at most [`MILESTONE_GROUP_ROWS`].
    pub open: Vec<TaskSummary>,
    /// How much of its open work can run at once, from the roadmap of the
    /// milestone; `None` when the project has more open tasks than a
    /// roadmap reads.
    pub parallel: Option<Parallel>,
    /// The time Sync took before it read, in milliseconds since the epoch.
    pub read_at_ms: u64,
}

/// What a search answers: the matches, and why they are ranked by word match
/// alone when they are.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SearchAnswer {
    /// The hits, best first.
    pub hits: Vec<SearchHit>,
    /// Why the query had no vector, so meaning did not rank the matches.
    pub word_match_only: Option<Unavailable>,
}

/// The review a task was filed from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FiledFrom {
    /// The lens the review looked through.
    pub lens: Lens,
    /// How serious the review recorded the finding; none until the review
    /// finished.
    pub severity: Option<Severity>,
}

/// A search match.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SearchHit {
    /// The first line of the task's brief.
    pub brief_line: String,
    /// Whether its meaning is close to the query's.
    pub close: bool,
    /// The review the task follows up, when it does: a task filed from a
    /// review.
    pub filed_from: Option<FiledFrom>,
    /// The first line of a finished spike's findings, its summary; none for
    /// any other task.
    pub findings_line: Option<String>,
    /// How many of the counted words match its title.
    pub in_title: usize,
    /// How many of the counted words match its title, brief, or summary;
    /// none when only its meaning is close.
    pub matched: usize,
    /// The task.
    pub task: TaskSummary,
    /// How many words of the query counted: the ones the project's titles
    /// do not all share.
    pub words: usize,
}

/// A claim granted to a session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GrantedClaim {
    /// The secret the session proves the claim with. It is answered once.
    pub claim_id: String,
    /// What agents decided on the task.
    pub decisions: TaskDecisions,
    /// The decisions of other tasks, and the rules, whose question is similar
    /// to the task's open one, as [`earlier_decision::similar`] picks them;
    /// empty when nothing is open or the store did not answer.
    pub earlier: Vec<DecisionRecord>,
    /// The other started milestones whose work can start now, when the claim
    /// is the first in its milestone; empty otherwise.
    pub others_started: StartedMilestones,
    /// The automatic release that had left the task unclaimed, if one had.
    pub released: Option<AutomaticRelease>,
    /// The holder a takeover replaced.
    pub replaced: Option<model::Holder>,
    /// The time box the claim found passed, which it recorded.
    pub passed: Option<Passed>,
    /// The task, now held.
    pub task: TaskSummary,
    /// The tasks it depends on that are not done, by number. They never
    /// refuse the claim.
    pub waits_on: Vec<TaskSummary>,
}

/// A decision an agent recorded.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecordedDecision {
    /// The decision, as the project keeps it.
    pub decision: DecisionRecord,
    /// The decisions of other tasks, and the rules, whose question is similar,
    /// as [`earlier_decision::similar`] picks them; empty when the store did
    /// not answer.
    pub earlier: Vec<DecisionRecord>,
}

/// A note added to a task.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NoteAdded {
    /// What the note did to the time its claim is marked held until.
    pub held: HeldChange,
    /// The time box the note found passed, which it recorded.
    pub passed: Option<Passed>,
    /// The `seq` of the note's event.
    pub seq: u64,
    /// Whether the note names a pull request while the task links none.
    pub unlinked_pull_request: bool,
}

/// A task after an edit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EditedTask {
    /// The task with every event.
    pub detail: TaskDetail,
    /// The time box the edit left passed and found so, which it recorded.
    pub passed: Option<Passed>,
    /// What the task's criteria and forecast ask of a person that they should
    /// have said or split off; empty unless the edit set criteria or a
    /// forecast.
    pub person_findings: Findings,
    /// The topic of the standing decision whose answer the edit withdrew.
    pub withdrawn: Option<Topic>,
}

/// A task an agent finished, and what finishing it left.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FinishedWork {
    /// What a person changed of agents' decisions on it, which its session said
    /// that the work follows.
    pub followed: Vec<DecisionChange>,
    /// For a checkpoint, the open tasks that depend on it, by number, at
    /// most [`TASK_DEPENDENTS`](ag_sync_types::limit::TASK_DEPENDENTS), with
    /// what they wait on after its finish; empty for any other task.
    pub dependents: Vec<TaskSummary>,
    /// For a checkpoint or a spike, the tasks it produced, the open ones
    /// first, at most [`TASK_FOLLOW_UPS`](ag_sync_types::limit::TASK_FOLLOW_UPS);
    /// empty for any other task.
    pub produced: Vec<TaskSummary>,
    /// The tasks that depend on it, of the first
    /// [`TASK_DEPENDENTS`](ag_sync_types::limit::TASK_DEPENDENTS), that no
    /// session holds and that wait on nothing now, by number.
    pub ready: Vec<TaskSummary>,
    /// For a review, the record its finish stored.
    pub review: Option<ReviewRecord>,
    /// What became of its milestone, when it was the last open task there.
    pub settled: Option<SettledMilestone>,
    /// The tasks it depends on that were not done when it finished, by
    /// number.
    pub still_open: Vec<TaskSummary>,
    /// The finished task.
    pub task: model::Task,
}

/// A task that was canceled, and what canceling it left.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CanceledTask {
    /// The canceled task with every event.
    pub detail: TaskDetail,
    /// What became of its milestone, when it was the last open task there.
    pub settled: Option<SettledMilestone>,
}

/// A milestone whose last open task closed, as Sync settled it by itself.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SettledMilestone {
    /// The number of the closing check Sync filed under it, if it did.
    /// Without one, a milestone that is still open waits for its owner to
    /// decide.
    pub check: Option<u64>,
    /// The milestone as it stands now: closed, or still open.
    pub milestone: model::Milestone,
}

impl SettledMilestone {
    /// Returns `settled` as readers see it.
    fn of(settled: &EmptiedMilestone) -> Self {
        Self {
            check: settled.check,
            milestone: settled.milestone.to_api(),
        }
    }
}

/// What an agent asks to create.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskRequest {
    /// What must be true for it to count as done.
    pub acceptance_criteria: Vec<String>,
    /// The brief.
    pub brief: String,
    /// Whether to claim the new task at once.
    pub claim: bool,
    /// The numbers of the tasks it depends on.
    pub depends_on: Vec<u64>,
    /// The number of the done or canceled task it follows up.
    pub follows_up: Option<u64>,
    /// Where the bug was found, for a bug.
    pub found_in: Option<model::TaskLink>,
    /// The input it needs from a person, which a task or a bug names.
    pub human_input: Option<Forecast>,
    /// What it is for: ordinary work, a bug, a checkpoint, or a spike.
    pub kind: model::TaskKind,
    /// Its links, in order.
    pub links: Vec<model::TaskLink>,
    /// The number of the open milestone to file it under.
    pub milestone: u64,
    /// The numbers of open tasks the caller judged to be other work.
    pub not_duplicates: Vec<u64>,
    /// The repository of the project's list its work is done in.
    pub repository: Option<String>,
    /// The label of the asking session.
    pub session: Option<String>,
    /// The experiment of a spike, which only a spike names.
    pub spike: SpikeDraft,
    /// The title.
    pub title: String,
    /// The name of the caller's worker the claim is for, which only a
    /// request that claims names.
    pub worker: Option<String>,
}

/// A task of the plan an agent files with `create_tasks`: a request
/// without a claim, whose milestone and session are the call's.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlannedRequest {
    /// The positions, counted from 1, of the earlier tasks of the call it
    /// depends on.
    pub depends_on_new: Vec<u64>,
    /// The request.
    pub request: TaskRequest,
}

/// A task an agent created.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CreatedTask {
    /// The new claim's secret, when the agent claimed the task.
    pub claim_id: Option<String>,
    /// What its dependencies cost, by
    /// [`crate::domain::dependency::costs`].
    pub costs: Vec<Cost>,
    /// The tasks it depends on, by number, as they were when it was
    /// created.
    pub dependencies: Vec<TaskSummary>,
    /// The other started milestones whose work can start now, when the agent
    /// claimed the task and the claim is the first in its milestone; empty
    /// otherwise.
    pub others_started: StartedMilestones,
    /// What its criteria and forecast ask of a person that they should have
    /// said or split off.
    pub person_findings: Findings,
    /// The open tasks that no task dependency orders with it and whose idea may
    /// conflict with its, as [`related::possibly_related`] picks them.
    pub related: Vec<Related>,
    /// The earlier findings that bear on it, as [`related::prior_findings`]
    /// picks them: the finished spikes of any milestone, what earlier
    /// experiments found out that its work may build on or must not repeat,
    /// and, for a task that follows up a review, the tasks earlier reviews
    /// filed, whatever their state.
    pub prior_findings: Vec<related::Prior>,
    /// The created task.
    pub task: TaskSummary,
    /// How many open tasks that can run beside it were compared with it by
    /// title alone, because the meaning of one of the two could not be
    /// compared: no model embedded it in time, the store did not answer, or
    /// the open task has no vector yet.
    pub unchecked: usize,
}

/// A task whose dependencies an agent changed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EditedDependencies {
    /// What the added dependencies cost, by
    /// [`crate::domain::dependency::costs`].
    pub costs: Vec<Cost>,
    /// The task with what it now depends on.
    pub detail: TaskDetail,
}

/// Returns the request `create_tasks` would take for the task `task` of a
/// proposal, filed under the milestone `milestone`.
fn planned_request(task: &ProposedTask, milestone: u64) -> PlannedRequest {
    PlannedRequest {
        depends_on_new: task.depends_on_new.clone(),
        request: TaskRequest {
            acceptance_criteria: task.acceptance_criteria.clone(),
            brief: task.brief.clone(),
            claim: false,
            depends_on: task.depends_on.clone(),
            follows_up: None,
            found_in: None,
            human_input: task.human_input.clone(),
            kind: task.kind,
            links: task.links.clone(),
            milestone,
            not_duplicates: Vec::new(),
            repository: task.repository.clone(),
            session: None,
            spike: SpikeDraft::default(),
            title: task.title.clone(),
            worker: None,
        },
    }
}

/// Returns `listing`, the open tasks listed for the created task `task`, as
/// the answer of an accept carries it.
fn possibly_related(task: u64, listing: related::Listing) -> body::PossiblyRelated {
    body::PossiblyRelated {
        related: listing
            .related
            .into_iter()
            .map(|related| body::RelatedTask {
                number: related.number,
                reason: match related.reason {
                    related::Reason::CloseInMeaning => body::RelatedReason::CloseInMeaning,
                    related::Reason::SharesWords(words) => body::RelatedReason::SharesWords(words),
                },
                title: related.title,
            })
            .collect(),
        task,
        unchecked: listing.unchecked,
    }
}

/// Returns what each of `entries`, created in one call from `planned` in
/// its order, leaves out of its related list: what its request settled,
/// and, should the open dependencies not be read, the rest of the call.
fn settled_call<'entry>(
    entries: &'entry [TaskEntry],
    planned: &[PlannedRequest],
) -> Vec<Settled<'entry>> {
    let call: BTreeSet<u64> = entries.iter().map(|entry| entry.task.number).collect();

    entries
        .iter()
        .zip(planned)
        .map(|(entry, item)| {
            let request = &item.request;
            let mut excluded = BTreeSet::from_iter(request.not_duplicates.iter().copied());
            excluded.extend(&request.depends_on);
            excluded.extend(request.follows_up);

            Settled {
                call: call.clone(),
                entry,
                excluded,
            }
        })
        .collect()
}

/// A created task and the tasks the duplicate guard and the request already
/// settled, which its related list leaves out.
struct Settled<'entry> {
    /// The other tasks of its call, which its list leaves out only when the
    /// dependencies of the open tasks cannot be read.
    call: BTreeSet<u64>,
    entry: &'entry TaskEntry,
    excluded: BTreeSet<u64>,
}

/// The open tasks a created task is listed against, read once for a
/// creation.
struct Neighbors {
    /// The words too common to the project to tell titles apart.
    common: BTreeSet<String>,
    /// The dependencies between the open tasks, or `None` when they could
    /// not be read.
    graph: Option<OpenGraph>,
    /// The open tasks, with the vector each has of the model, if any.
    open: Vec<related::Open>,
    /// The earlier findings, with the vector each has of the model, if any:
    /// the finished spikes, then the tasks earlier reviews filed that are
    /// no finished spike.
    finished: Vec<related::Finished>,
    /// The review tasks of the project, whatever their state.
    reviews: BTreeSet<u64>,
    /// How many of [`Self::finished`], from its start, are finished spikes.
    spikes: usize,
    /// Whether the open tasks' vectors were read, so meaning compares.
    vectors_read: bool,
}

impl Neighbors {
    /// Returns the neighbors of a creation from `overview`, the open tasks
    /// and their dependencies, and `embedded`, the open tasks' vectors,
    /// each `None` when the store did not answer, with `call`, the vectors
    /// the call's own tasks were embedded as. Without the overview, the open
    /// tasks are the embedded ones and the graph is unknown. `finished` are
    /// the project's finished spikes, none when the store did not answer, and
    /// `found` what earlier reviews filed, none when it did not either.
    fn new(
        overview: Option<Overview>,
        embedded: Option<Vec<related::Embedded>>,
        call: BTreeMap<u64, Vec<f32>>,
        (mut finished, found): (Vec<related::Finished>, ReviewFound),
    ) -> Self {
        let spike_count = finished.len();
        let spike_numbers: BTreeSet<u64> = finished.iter().map(|spike| spike.number).collect();
        finished.extend(
            found
                .found
                .into_iter()
                .filter(|task| !spike_numbers.contains(&task.number))
                .map(related::Filed::finished),
        );
        let vectors_read = embedded.is_some();
        let embedded = embedded.unwrap_or_default();
        let (titles, graph): (Vec<(u64, String)>, _) = match overview {
            Some(overview) => (
                overview
                    .open
                    .iter()
                    .map(|entry| (entry.task.number, entry.task.title.clone()))
                    .collect(),
                Some(open_graph(&overview.open, &overview.unmet)),
            ),
            None => (
                embedded
                    .iter()
                    .map(|task| (task.number, task.title.clone()))
                    .collect(),
                None,
            ),
        };
        let mut vectors_of: BTreeMap<u64, Vec<f32>> = embedded
            .into_iter()
            .map(|task| (task.number, task.vector))
            .collect();
        vectors_of.extend(call);

        Self {
            common: guard::common_words(titles.iter().map(|(_, title)| title.as_str())),
            finished,
            graph,
            reviews: found.reviews,
            spikes: spike_count,
            open: titles
                .into_iter()
                .map(|(number, title)| related::Open {
                    vector: vectors_of.remove(&number),
                    number,
                    title,
                })
                .collect(),
            vectors_read,
        }
    }

    /// Returns the open tasks listed for `settled`, a created task embedded
    /// as `vector`, and how many candidates were compared by title alone:
    /// all of them when it has no vector or the open tasks' vectors were not
    /// read. The list leaves out the task itself, what the request settled,
    /// and the open tasks ordered with it, or, when the dependencies could
    /// not be read, the rest of its call. It also lists the finished spikes
    /// that bear on it, and, when it follows up a review, the tasks earlier
    /// reviews filed, leaving out only what the request settled.
    fn list(&self, settled: Settled<'_>, vector: Option<&[f32]>) -> related::Listing {
        let number = settled.entry.task.number;
        let mut excluded = settled.excluded;
        excluded.insert(number);
        let earlier = if settled
            .entry
            .task
            .follows_up
            .is_some_and(|followed| self.reviews.contains(&followed))
        {
            &self.finished[..]
        } else {
            &self.finished[..self.spikes]
        };
        let prior = related::prior_findings(
            related::Subject {
                title: &settled.entry.task.title,
                vector,
            },
            earlier,
            &excluded,
            &self.common,
        );
        match &self.graph {
            Some(graph) => excluded.extend(related::ordered_with(graph, number)),
            None => excluded.extend(settled.call),
        }
        let subject = related::Subject {
            title: &settled.entry.task.title,
            vector: vector.filter(|_| self.vectors_read),
        };

        related::Listing {
            prior,
            ..related::possibly_related(subject, &self.open, &excluded, &self.common)
        }
    }
}

/// The use cases of Sync over a store, a clock, and a random source.
pub struct SyncService {
    /// Whether agents create projects over MCP; off until
    /// [`Self::with_agent_projects`].
    agent_projects: bool,
    /// Whether Sync releases claims, whose date the context then names; off
    /// until [`Self::with_claim_release`].
    claim_release: ClaimRelease,
    clock: Arc<dyn Clock>,
    /// Wakes the embedder after a write that may change a task's text or
    /// records a decision.
    embedding_wake: Arc<Notify>,
    entropy: Arc<dyn Entropy>,
    /// Wakes the question notifier after a write; none until
    /// [`Self::with_notice_wake`].
    notice_wake: Option<Arc<Notify>>,
    /// The model ideas go to, which the idea answers name; a general name
    /// until [`Self::with_planner_model`].
    planner_model: String,
    /// Wakes the planning worker after an idea is submitted; none until
    /// [`Self::with_planner_wake`].
    planner_wake: Option<Arc<Notify>>,
    /// Which projects plan when a planner runs; every project until
    /// [`Self::with_planning_scope`].
    planning_scope: Arc<dyn PlanningScope>,
    /// Embeds the query of a search; off until [`Self::with_queries`].
    queries: Arc<Queries>,
    stale_after_ms: u64,
    store: Arc<dyn Store>,
    /// Wakes the wait worker after a write; none until
    /// [`Self::with_wait_wake`].
    wait_wake: Option<Arc<Notify>>,
}

impl SyncService {
    /// Returns the service over `store`, reading the time from `clock` and
    /// secrets from `entropy`; a claim quiet for longer than
    /// `stale_after_ms` reads as stale. Every write that may change a task's
    /// title, brief, or summary, or records a decision, notifies
    /// `embedding_wake` once it succeeds.
    pub fn new(
        store: Arc<dyn Store>,
        clock: Arc<dyn Clock>,
        entropy: Arc<dyn Entropy>,
        stale_after_ms: u64,
        embedding_wake: Arc<Notify>,
    ) -> Self {
        Self {
            agent_projects: false,
            claim_release: ClaimRelease::Off,
            clock,
            embedding_wake,
            entropy,
            notice_wake: None,
            planner_model: DEFAULT_PLANNER_MODEL.to_owned(),
            planner_wake: None,
            planning_scope: Arc::new(EveryProject),
            queries: Arc::new(Queries::off(QUERY_TIME_LIMIT)),
            stale_after_ms,
            store,
            wait_wake: None,
        }
    }

    /// Returns the service whose MCP server offers `create_project` when
    /// `enabled`, so that an agent creates projects for its account within
    /// the limits of [`Self::create_project_for_agent`]. It is off by
    /// default, because a project cannot be deleted.
    #[must_use]
    pub fn with_agent_projects(self, enabled: bool) -> Self {
        Self {
            agent_projects: enabled,
            ..self
        }
    }

    /// Returns whether agents create projects over MCP.
    pub fn agents_create_projects(&self) -> bool {
        self.agent_projects
    }

    /// Returns the service naming, when `claim_release` is on, the date before
    /// which each stale claim of a project's context is not released. The
    /// service releases none itself: give the same value to the wait worker
    /// ([`crate::wait_notices::Worker::with_claim_release`]).
    #[must_use]
    pub fn with_claim_release(self, claim_release: ClaimRelease) -> Self {
        Self {
            claim_release,
            ..self
        }
    }

    /// Returns the service waking the question notifier through
    /// `notice_wake`, when there is one, after each write an API
    /// or MCP endpoint makes.
    #[must_use]
    pub fn with_notice_wake(self, notice_wake: Option<Arc<Notify>>) -> Self {
        Self {
            notice_wake,
            ..self
        }
    }

    /// Returns the service waking the wait worker
    /// ([`crate::wait_notices::Worker`]) through `wait_wake`, when there is
    /// one, after each write an API or MCP endpoint makes. Each worker needs a
    /// wake of its own: a wake reaches one of its waiters.
    #[must_use]
    pub fn with_wait_wake(self, wait_wake: Option<Arc<Notify>>) -> Self {
        Self { wait_wake, ..self }
    }

    /// Returns the service whose idea answers name `planner_model`.
    #[must_use]
    pub fn with_planner_model(self, planner_model: impl Into<String>) -> Self {
        Self {
            planner_model: planner_model.into(),
            ..self
        }
    }

    /// Returns the model ideas go to.
    #[must_use]
    pub fn planner_model(&self) -> &str {
        &self.planner_model
    }

    /// Returns the service waking the planning worker through
    /// `planner_wake`, when there is one, after each idea it takes.
    #[must_use]
    pub fn with_planner_wake(self, planner_wake: Option<Arc<Notify>>) -> Self {
        Self {
            planner_wake,
            ..self
        }
    }

    /// Returns the service whose projects plan only where `scope` allows it,
    /// and only while a planner runs ([`Self::with_planner_wake`]). Give the
    /// planning worker the same scope
    /// ([`crate::planner::worker::Worker::with_scope`]).
    #[must_use]
    pub fn with_planning_scope(self, scope: Arc<dyn PlanningScope>) -> Self {
        Self {
            planning_scope: scope,
            ..self
        }
    }

    /// Returns whether a planner runs, which the address that names no
    /// project answers by.
    pub fn planner_runs(&self) -> bool {
        self.planner_wake.is_some()
    }

    /// Returns whether the project `project` names plans its ideas: a planner
    /// runs and the host's scope allows the project. A project that does not
    /// plan takes no idea, shows none, and lists no idea tool.
    pub fn plans(&self, project: &ProjectAccess) -> bool {
        self.planner_runs() && self.planning_scope.plans(&project.project)
    }

    /// Refuses a project that does not plan, before anything about its ideas
    /// is read or written.
    fn require_planning(&self, project: &ProjectAccess) -> Result<(), Refusal> {
        if self.plans(project) {
            Ok(())
        } else {
            Err(Refusal::PlanningOff)
        }
    }

    /// Wakes the question notifier and the wait worker, each when there is
    /// one.
    pub fn wake_notices(&self) {
        for wake in self.notice_wake.iter().chain(&self.wait_wake) {
            wake.notify_one();
        }
    }

    /// Returns the service with searches embedding their query through
    /// `queries`.
    #[must_use]
    pub fn with_queries(self, queries: Arc<Queries>) -> Self {
        Self { queries, ..self }
    }

    /// Returns the onboarding funnel of the projects created in the window
    /// `query` names, whichever accounts own them: counts only.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn onboarding_funnel(
        &self,
        query: Option<&str>,
    ) -> Result<OnboardingFunnel, SyncError> {
        let window = funnel::query(query)?;

        self.store.onboarding_funnel(window).await
    }

    /// Returns every project the account `github_id` is a member of, whoever
    /// owns it, with its task counts.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn list_projects(&self, github_id: u64) -> Result<ProjectList, SyncError> {
        let projects = self
            .store
            .list_projects(github_id, self.staleness())
            .await?;

        Ok(ProjectList {
            projects: projects
                .into_iter()
                .map(|listed| ProjectSummary {
                    counts: counts_api(listed.counts),
                    open_bugs: Some(listed.counts.open_bugs),
                    open_milestones: Some(
                        milestone::listed(listed.open_milestones, PROJECT_LIST_OPEN_MILESTONES)
                            .into_iter()
                            .map(|open| MilestoneTitle {
                                number: open.number,
                                title: open.title,
                            })
                            .collect(),
                    ),
                    owner_queue_count: Some(listed.counts.owner_queue),
                    project: listed.project.to_api(),
                })
                .collect(),
        })
    }

    /// Creates the project `request` describes for the account `owner` and
    /// seeds its onboarding milestone and tasks.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn create_project(
        &self,
        owner: u64,
        request: &CreateProject,
    ) -> Result<model::Project, SyncError> {
        let (project, seed) = self.onboarded(owner, request)?;
        let created = self.store.create_project(project, seed).await?.to_api();
        self.embedding_wake.notify_one();

        Ok(created)
    }

    /// Creates the project `request` describes for the account of its
    /// actor, which an agent acts for, as
    /// [`create_project`](Self::create_project) does but within the limits
    /// of what an agent creates: the account owns fewer than
    /// [`AGENT_PROJECTS_OWNED_MAX`](ag_sync_types::limit::AGENT_PROJECTS_OWNED_MAX)
    /// projects and created fewer than
    /// [`AGENT_PROJECTS_PER_DAY`](ag_sync_types::limit::AGENT_PROJECTS_PER_DAY)
    /// this UTC day, in any way.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store,
    /// `LimitReached` past a limit among them, or an internal failure of
    /// the store.
    pub async fn create_project_for_agent(
        &self,
        request: &CreateProject,
    ) -> Result<model::Project, SyncError> {
        let (project, seed) = self.onboarded(request.actor.github_id, request)?;
        let created = self
            .store
            .create_project_in_quota(project, seed)
            .await?
            .to_api();
        self.embedding_wake.notify_one();

        Ok(created)
    }

    /// Returns the project `request` describes for the account `owner`,
    /// created now, with its onboarding milestone and tasks.
    fn onboarded(&self, owner: u64, request: &CreateProject) -> Result<(Project, Seed), SyncError> {
        let creator = Account::from_actor(&request.actor)?;
        let staleness = self.staleness();
        let project = Project::new(owner, request, staleness.now_ms)?;
        let seed = onboarding::seed(&project, &creator, staleness)?;

        Ok((project, seed))
    }

    /// Returns the board of the project `project` names.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn board(&self, project: &ProjectAccess) -> Result<Board, SyncError> {
        let staleness = self.staleness();
        let overview = self
            .store
            .overview(project, BOARD_CLOSED_TASKS, BOARD_EVENTS, staleness)
            .await?;
        let waits = milestone_waits(&overview.milestones);
        let (in_progress, unclaimed): (Vec<TaskSummary>, Vec<TaskSummary>) =
            waiting_summaries(&overview.open, staleness, &overview.unmet)
                .into_iter()
                .map(|summary| with_milestone_waits(summary, &waits))
                .partition(|summary| summary.state != TaskState::Unclaimed);
        let queued = overview
            .open
            .iter()
            .any(|entry| entry.task.waits_on_a_person(overview.project.agents_decide));
        let order = if queued && has_waiting_tasks(&overview.unmet) {
            self.ready_order(project, RoadmapLimits::ANSWER).await?.0
        } else {
            ReadyOrder::Number
        };
        let ranks = milestone_ranks(&overview);
        let queue = owner_queue(
            &overview,
            staleness,
            queue_holds_up(&order, overview.open.len(), RoadmapLimits::ANSWER),
            (&ranks, &queue_runway(&overview, &ranks)),
            None,
        );

        Ok(Board {
            closed: waiting_summaries(&overview.closed, staleness, &overview.unmet),
            events: overview.events.iter().map(Event::to_api).collect(),
            in_progress,
            latest_seq: overview.latest_seq,
            milestones: overview.milestones.iter().map(milestone_summary).collect(),
            owner_queue_more: count(queue.left_out()),
            owner_queue: queue.rows,
            project: overview.project.to_api(),
            unclaimed,
        })
    }

    /// Returns the roadmap of the project `project` names, for
    /// the scope and done work `query` names, by [`roadmap::build`] within the
    /// answer's limits, with the time and the stale threshold it was read
    /// at.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn roadmap(
        &self,
        project: &ProjectAccess,
        query: Option<&str>,
    ) -> Result<Roadmap, SyncError> {
        let asked = domain_roadmap::query(query)?;
        let staleness = self.staleness();
        let read = self
            .store
            .roadmap(
                project,
                asked.scope,
                asked.done,
                RoadmapLimits::ANSWER,
                staleness,
            )
            .await?;

        Ok(roadmap::build(
            read,
            asked.scope,
            asked.done,
            RoadmapLimits::ANSWER,
            domain_roadmap::read_time(staleness),
        ))
    }

    /// Returns how the board of `project` reads now, which the daily record of
    /// the board lens keeps.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn board_health(&self, project: &ProjectAccess) -> Result<BoardHealth, SyncError> {
        self.board_health_at(project, self.staleness()).await
    }

    /// Returns the status of the project `project` names: its
    /// counts, its milestones, its blocked, stale, and in-progress tasks, and
    /// its latest done tasks, with the time and the stale threshold it was read
    /// at.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn status(&self, project: &ProjectAccess) -> Result<ProjectStatus, SyncError> {
        let staleness = self.staleness();
        let status = self
            .store
            .status(project, StatusLimits::ANSWER, staleness)
            .await?;
        let health = self.board_health_at(project, staleness).await?;

        Ok(ProjectStatus {
            active: summaries(&status.active, staleness),
            activity: Some(status.activity),
            blocked: Some(summaries(&status.blocked, staleness)),
            counts: counts_api(status.counts),
            open_bugs: Some(status.counts.open_bugs),
            forecast: Some(status.forecast),
            health: Some(health),
            finished: status.finished.iter().map(TaskEntry::to_finished).collect(),
            milestones: status
                .milestones
                .iter()
                .map(|entry| StatusMilestone {
                    closed_at_ms: entry.milestone.closed_at_ms,
                    counts: counts_api(entry.counts),
                    goal_line: entry.milestone.goal_line(),
                    number: entry.milestone.number,
                    status: entry.milestone.status,
                    title: ag_sync_types::text::line(&entry.milestone.title),
                })
                .collect(),
            more_milestones: status.more_milestones,
            project: status.project.to_api(),
            read_at_ms: staleness.now_ms,
            stale: summaries(&status.stale, staleness),
            stale_after_ms: self.stale_after_ms,
            timing: Some(status.timing),
        })
    }

    /// Returns every milestone of the project `project` names.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn list_milestones(
        &self,
        project: &ProjectAccess,
    ) -> Result<MilestoneList, SyncError> {
        let milestones = self.store.milestones(project).await?;

        Ok(MilestoneList {
            milestones: milestones.iter().map(Milestone::to_api).collect(),
        })
    }

    /// Creates the milestone `request` describes in the project `project`
    /// names.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn create_milestone_for(
        &self,
        project: &ProjectAccess,
        request: &CreateMilestone,
    ) -> Result<MilestoneDetail, SyncError> {
        let creator = Account::from_actor(&request.actor)?;
        let created = self
            .create_milestone(
                project,
                &creator,
                (&request.title, &request.goal, &request.acceptance_criteria),
                &request.depends_on,
                (request.before, request.after),
            )
            .await?;

        self.milestone_detail(project, created.number, MilestoneLimits::ANSWER)
            .await
    }

    /// Returns milestone `number` of the project `project`
    /// names with every task and event, and with what its tasks reported of
    /// their usage.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn milestone(
        &self,
        project: &ProjectAccess,
        number: u64,
    ) -> Result<MilestoneDetail, SyncError> {
        self.milestone_detail_with_usage(project, number, MilestoneLimits::ANSWER)
            .await
    }

    /// Changes what `request` names of milestone `number` of the project
    /// `project` names.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn edit_milestone_for(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: &EditMilestone,
    ) -> Result<MilestoneDetail, SyncError> {
        let actor = Account::from_actor(&request.actor)?;
        self.edit_milestone(
            project,
            &actor,
            number,
            (
                request.title.as_deref(),
                request.goal.as_deref(),
                request.acceptance_criteria.as_deref(),
            ),
        )
        .await?;

        self.milestone_detail(project, number, MilestoneLimits::ANSWER)
            .await
    }

    /// Moves open milestone `number` of `project` according to `request`.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn move_milestone_for(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: &MoveMilestone,
    ) -> Result<MilestoneDetail, SyncError> {
        let actor = Account::from_actor(&request.actor)?;
        self.move_milestone(
            project,
            &actor,
            number,
            (request.before, request.after),
            request.session.as_deref(),
        )
        .await?;

        self.milestone_detail(project, number, MilestoneLimits::ANSWER)
            .await
    }

    /// Changes what milestone `number` of the project `project`
    /// names depends on, as `request` names.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn change_milestone_dependencies_for(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: &ChangeMilestoneDependencies,
    ) -> Result<MilestoneDetail, SyncError> {
        let actor = Account::from_actor(&request.actor)?;
        let session =
            text::optional_line("session", request.session.as_deref(), SESSION_MAX_CHARS)?;
        let change = DependencyChange {
            add: request.add.clone(),
            remove: request.remove.clone(),
        };
        self.store
            .change_milestone_dependencies(
                project,
                number,
                change,
                &actor,
                session,
                self.clock.now_ms(),
            )
            .await?;

        self.milestone_detail(project, number, MilestoneLimits::ANSWER)
            .await
    }

    /// Closes milestone `number` of the project `project`
    /// names as `request.status`.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn close_milestone_for(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: &CloseMilestone,
    ) -> Result<MilestoneDetail, SyncError> {
        let actor = Account::from_actor(&request.actor)?;
        self.close_milestone(
            project,
            &actor,
            number,
            request.status,
            request.criteria_met.as_deref(),
        )
        .await?;

        self.milestone_detail(project, number, MilestoneLimits::ANSWER)
            .await
    }

    /// Opens milestone `number` of the project `project` names
    /// again.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn reopen_milestone_for(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: &TaskAction,
    ) -> Result<MilestoneDetail, SyncError> {
        let actor = Account::from_actor(&request.actor)?;
        self.reopen_milestone(project, &actor, number).await?;

        self.milestone_detail(project, number, MilestoneLimits::ANSWER)
            .await
    }

    /// Files task `number` of the project `project` names under
    /// `request.milestone`.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn set_task_milestone_for(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: &SetTaskMilestone,
    ) -> Result<TaskDetail, SyncError> {
        let actor = Account::from_actor(&request.actor)?;
        self.store
            .set_task_milestone(
                project,
                number,
                request.milestone,
                &actor,
                self.clock.now_ms(),
            )
            .await?;

        self.detail(project, number, None).await
    }

    /// Changes what task `number` of the project `project`
    /// names depends on, as `request` names, with or without a claim.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn change_task_dependencies_for(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: &ChangeTaskDependencies,
    ) -> Result<TaskDetail, SyncError> {
        let actor = Account::from_actor(&request.actor)?;
        let session =
            text::optional_line("session", request.session.as_deref(), SESSION_MAX_CHARS)?;
        let change = DependencyChange {
            add: request.add.clone(),
            remove: request.remove.clone(),
        };
        self.store
            .change_task_dependencies(
                project,
                number,
                change,
                &actor,
                session,
                self.clock.now_ms(),
            )
            .await?;

        self.detail(project, number, None).await
    }

    /// Changes the links of task `number` of the project `project`
    /// names, as `request` names, with or without a claim.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn change_task_links_for(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: &ChangeTaskLinks,
    ) -> Result<TaskDetail, SyncError> {
        let actor = Account::from_actor(&request.actor)?;
        let change = LinkChange {
            add: request.add.clone(),
            remove: request.remove.clone(),
        };

        self.change_task_links(project, &actor, number, change, request.session.as_deref())
            .await
    }

    /// Corrects the kind of task `number` of the project `project`
    /// names, as `request` names, with or without a claim.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn change_task_kind_for(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: &ChangeTaskKind,
    ) -> Result<TaskDetail, SyncError> {
        let actor = Account::from_actor(&request.actor)?;

        self.change_task_kind(
            project,
            &actor,
            number,
            (request.kind, request.found_in.as_ref()),
            request.session.as_deref(),
        )
        .await
    }

    /// Corrects the title, brief, acceptance criteria, human-input forecast,
    /// or spike fields of task `number` of `project` to those given, as
    /// `actor`, whose session is labeled `session`, with or without a claim,
    /// and returns the task with every event and the time box the edit
    /// found passed. It is an agent's correction, which never moves a
    /// forecast that only a person answers out of that set before a person
    /// answered it.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn edit_task(
        &self,
        project: &ProjectAccess,
        actor: &Account,
        number: u64,
        (title, brief, criteria): (Option<&str>, Option<&str>, Option<&[String]>),
        (human_input, spike): (Option<Forecast>, Option<SpikeEdit>),
        session: Option<&str>,
    ) -> Result<EditedTask, SyncError> {
        let forecast_given = human_input.is_some();
        let request = EditRequest::new(title, brief, criteria, human_input, spike)
            .map_err(Refusal::Invalid)?
            .keeping_person_only();
        let session = text::optional_line("session", session, SESSION_MAX_CHARS)?;
        let edited = self
            .store
            .edit_task(
                project,
                number,
                request,
                actor,
                session,
                self.clock.now_ms(),
            )
            .await?;
        self.embedding_wake.notify_one();
        let detail = self.detail(project, number, None).await?;
        let person_findings = if criteria.is_some() || forecast_given {
            let task = &detail.task;
            let forecast = task.human_input.as_ref().map(model::HumanInput::forecast);
            let mut findings = Findings::new(&task.acceptance_criteria, forecast.as_ref());
            if is_answered(task) {
                findings.unforecast.clear();
            }

            findings
        } else {
            Findings::default()
        };

        Ok(EditedTask {
            detail,
            passed: edited.passed,
            person_findings,
            withdrawn: edited.withdrawn,
        })
    }

    /// Corrects the kind of task `number` of `project` to `kind`, found
    /// where it says, as `actor`, whose session is labeled `session`, with
    /// or without a claim, and returns the task with every event.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn change_task_kind(
        &self,
        project: &ProjectAccess,
        actor: &Account,
        number: u64,
        (kind, found_in): (model::TaskKind, Option<&model::TaskLink>),
        session: Option<&str>,
    ) -> Result<TaskDetail, SyncError> {
        let change = task::check_kind(kind, found_in)?;
        let session = text::optional_line("session", session, SESSION_MAX_CHARS)?;
        self.store
            .change_task_kind(project, number, change, actor, session, self.clock.now_ms())
            .await?;

        self.detail(project, number, None).await
    }

    /// Makes task `number` of the project `project` names name the
    /// repository `request` names, with or without a claim.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn set_task_repository_for(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: &SetTaskRepository,
    ) -> Result<TaskDetail, SyncError> {
        let actor = Account::from_actor(&request.actor)?;

        self.set_task_repository(
            project,
            &actor,
            number,
            (&request.repository, request.session.as_deref()),
        )
        .await
    }

    /// Makes task `number` of `project`, in any state, name the repository
    /// of the project's list `repository` names, as `actor`, whose session
    /// is labeled `session`, with or without a claim, and returns the task
    /// with every event.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn set_task_repository(
        &self,
        project: &ProjectAccess,
        actor: &Account,
        number: u64,
        (repository, session): (&str, Option<&str>),
    ) -> Result<TaskDetail, SyncError> {
        let session = text::optional_line("session", session, SESSION_MAX_CHARS)?;
        self.store
            .set_task_repository(
                project,
                number,
                repository,
                actor,
                session,
                self.clock.now_ms(),
            )
            .await?;

        self.detail(project, number, None).await
    }

    /// Changes the repositories of the project `project` names as
    /// `request` names, for its owner.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn change_repositories_for(
        &self,
        project: &ProjectAccess,
        request: &ChangeProjectRepositories,
    ) -> Result<model::Project, SyncError> {
        let actor = Account::from_actor(&request.actor)?;

        self.change_repositories(
            project,
            &actor,
            (&request.add, &request.remove),
            request.session.as_deref(),
        )
        .await
    }

    /// Changes the repositories of `project` by `add` and `remove` as
    /// `actor`, its owner, whose session is labeled `session`, and returns
    /// the project.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn change_repositories(
        &self,
        project: &ProjectAccess,
        actor: &Account,
        (add, remove): (&[String], &[String]),
        session: Option<&str>,
    ) -> Result<model::Project, SyncError> {
        let session = text::optional_line("session", session, SESSION_MAX_CHARS)?;
        let changed = self
            .store
            .change_repositories(project, (add, remove), actor, session, self.clock.now_ms())
            .await?;

        Ok(changed.to_api())
    }

    /// Returns the standing decisions of the project `project` names,
    /// ordered by topic.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn decisions(
        &self,
        project: &ProjectAccess,
    ) -> Result<body::StandingDecisions, SyncError> {
        Ok(body::StandingDecisions {
            decisions: self.store.decisions(project).await?,
        })
    }

    /// Sets the standing decision of the topic `topic` names, for the
    /// project `project` names, as `request` asks, for its owner, and
    /// returns the decision the project keeps.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn set_decision(
        &self,
        project: &ProjectAccess,
        topic: &str,
        request: &body::SetStandingDecision,
    ) -> Result<model::StandingDecision, SyncError> {
        let topic = decision::topic(topic)?;
        let actor = Account::from_actor(&request.actor)?;

        self.store
            .set_decision(project, (topic, &request.text), &actor, self.clock.now_ms())
            .await
    }

    /// Revokes the standing decision of the topic `topic` names, for the
    /// project `project` names, as `request` asks, for its owner.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn revoke_decision(
        &self,
        project: &ProjectAccess,
        topic: &str,
        request: &TaskAction,
    ) -> Result<(), SyncError> {
        let topic = decision::topic(topic)?;
        let actor = Account::from_actor(&request.actor)?;

        self.store
            .revoke_decision(project, topic, &actor, self.clock.now_ms())
            .await
    }

    /// Sets whether agents decide in the project `project` names, as `request`
    /// asks, for its owner, and returns the project.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn set_agents_decide(
        &self,
        project: &ProjectAccess,
        request: &body::SetAgentsDecide,
    ) -> Result<model::Project, SyncError> {
        let actor = Account::from_actor(&request.actor)?;
        let project = self
            .store
            .set_agents_decide(project, request.agents_decide, &actor, self.clock.now_ms())
            .await?;

        Ok(project.to_api())
    }

    /// Returns the latest [`RECORDED_DECISIONS`] decisions of people and agents
    /// that still stand in the project `project` names, the latest first, for
    /// its owner to make a rule of one. Every member may read them.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: [`Refusal::ProjectNotFound`] for an account that
    /// is no member, or an internal failure of the store.
    pub async fn recorded_decisions(
        &self,
        project: &ProjectAccess,
    ) -> Result<body::RecordedDecisions, SyncError> {
        let query = DecisionQuery {
            basis: None,
            limit: RECORDED_DECISIONS + RULES_MAX,
            live: true,
            task: None,
        };
        let mut decisions = self.store.decision_records(project, query).await?;
        decisions.retain(|decision| decision.basis != DecisionBasis::Rule);
        decisions.truncate(RECORDED_DECISIONS);

        Ok(body::RecordedDecisions { decisions })
    }

    /// Returns the live rules of the project `project` names, the latest
    /// approved first. Every member may read them.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: [`Refusal::ProjectNotFound`] for an account that
    /// is no member, or an internal failure of the store.
    pub async fn rules(&self, project: &ProjectAccess) -> Result<body::Rules, SyncError> {
        let query = DecisionQuery {
            basis: Some(DecisionBasis::Rule),
            limit: RULES_MAX,
            live: true,
            task: None,
        };

        Ok(body::Rules {
            rules: self.store.decision_records(project, query).await?,
        })
    }

    /// Approves a rule for the project `project` names, as `request` asks, for
    /// its owner, and ends the rule it replaces. Returns the rule the project
    /// keeps, which agents read as guidance and which answers nothing by
    /// itself. No MCP tool calls this: an agent holds its user's token, so it
    /// could approve a text of its own.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: [`Refusal::NotOwner`] for any member but the
    /// owner; [`Refusal::Invalid`] naming `question` or `text` for one outside
    /// its limits, `source` for one that names no decision of the project or
    /// one whose topic a person always answers, and `replaces` for one that
    /// names no live rule; [`Refusal::LimitReached`] for one more than
    /// [`RULES_MAX`] live rules; another refusal by the store; or an internal
    /// failure of the store.
    pub async fn set_rule(
        &self,
        project: &ProjectAccess,
        request: &body::SetRule,
    ) -> Result<body::RuleApproved, SyncError> {
        let actor = Account::from_actor(&request.actor)?;
        let draft = RuleDraft {
            question: request.question.clone(),
            replaces: request.replaces,
            source: request.source,
            text: request.text.clone(),
        };
        let rule = self
            .store
            .set_rule(project, draft, &actor, self.clock.now_ms())
            .await?;
        self.embedding_wake.notify_one();

        Ok(body::RuleApproved {
            standing_topic: rule.standing_topic(),
            rule,
        })
    }

    /// Revokes the live rule `seq` of the project `project` names, as `request`
    /// asks, for its owner, and returns it as it ended. It stays in the
    /// project's history.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: [`Refusal::NotOwner`] for any member but the
    /// owner, [`Refusal::Invalid`] naming `rule` for a `seq` of no live rule,
    /// another refusal by the store, or an internal failure of the store.
    pub async fn revoke_rule(
        &self,
        project: &ProjectAccess,
        seq: u64,
        request: &TaskAction,
    ) -> Result<DecisionRecord, SyncError> {
        let actor = Account::from_actor(&request.actor)?;

        self.store
            .revoke_rule(project, seq, &actor, self.clock.now_ms())
            .await
    }

    /// Returns the review schedules of the project `project` names, ordered
    /// by lens.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn review_schedules(
        &self,
        project: &ProjectAccess,
    ) -> Result<body::ReviewSchedules, SyncError> {
        Ok(body::ReviewSchedules {
            schedules: self.store.review_schedules(project).await?,
        })
    }

    /// Sets the review schedule of the lens `lens` names, for the project
    /// `project` names, as `request` asks, for its owner, and returns the
    /// schedule the project keeps. A field `request` leaves out keeps the
    /// schedule's value, or the lens's preset for a lens with no schedule.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn set_review_schedule(
        &self,
        project: &ProjectAccess,
        lens: &str,
        request: &body::SetReviewSchedule,
    ) -> Result<ReviewSchedule, SyncError> {
        let lens = review::lens(lens)?;
        let actor = Account::from_actor(&request.actor)?;
        let current = self
            .store
            .review_schedules(project)
            .await?
            .into_iter()
            .find(|kept| kept.schedule.lens == lens);
        let schedule = request
            .edit
            .apply(lens, current.as_ref().map(|kept| &kept.schedule))
            .map_err(Refusal::invalid)?;

        self.store
            .set_review_schedule(project, &schedule, &actor, self.clock.now_ms())
            .await
    }

    /// Removes the review schedule of the lens `lens` names, for the project
    /// `project` names, as `request` asks, for its owner.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn remove_review_schedule(
        &self,
        project: &ProjectAccess,
        lens: &str,
        request: &TaskAction,
    ) -> Result<(), SyncError> {
        let lens = review::lens(lens)?;
        let actor = Account::from_actor(&request.actor)?;

        self.store
            .remove_review_schedule(project, lens, &actor, self.clock.now_ms())
            .await
    }

    /// Adds the preset schedule of each lens the project `project` names
    /// keeps none of, as `request` asks, for its owner, and returns every
    /// schedule the project keeps.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn apply_review_preset(
        &self,
        project: &ProjectAccess,
        request: &body::ApplyReviewPreset,
    ) -> Result<body::ReviewSchedules, SyncError> {
        let actor = Account::from_actor(&request.actor)?;

        Ok(body::ReviewSchedules {
            schedules: self
                .store
                .apply_review_preset(project, request.milestone, &actor, self.clock.now_ms())
                .await?,
        })
    }

    /// Asks, as `caller`, for the review of the lens `lens` names in the
    /// project `project` names before it is due, for `reason`: it files the
    /// lens's review at once, its brief carrying the reason and the changes
    /// since the lens's last review, and moves the lens's schedule on. A
    /// review of the lens that is open files nothing and is named instead.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn request_review(
        &self,
        project: &ProjectAccess,
        lens: &str,
        reason: &str,
        caller: &Account,
    ) -> Result<Requested, SyncError> {
        let lens = review::lens(lens)?;
        let requester = Requester {
            account: caller.clone(),
            reason: text::line("reason", reason, REVIEW_REASON_MAX_CHARS)?,
        };
        let due = self.store.lens_review(project, lens).await?;
        review::check_lens(lens, due.as_ref().map(|due| &due.schedule))?;
        let due = due.ok_or(Refusal::ProjectNotFound)?;
        let now_ms = self.clock.now_ms();
        let request =
            review_schedule::brief(&*self.store, now_ms, project, (&due, Some(&requester))).await?;
        let outcome = self
            .store
            .file_requested_review(project, lens, &requester, &request, now_ms)
            .await?;
        if matches!(outcome, Requested::Filed(_)) {
            self.embedding_wake.notify_one();
        }

        Ok(outcome)
    }

    /// Blocks or unblocks task `number` of the project `project`
    /// names, as `request` names, with or without a claim. A request names no
    /// wait, so its reason replaces any block with an outside wait without a
    /// date.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn set_task_blocked_for(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: &SetTaskBlocked,
    ) -> Result<TaskDetail, SyncError> {
        let actor = Account::from_actor(&request.actor)?;
        let (detail, _) = self
            .set_task_blocked(
                project,
                &actor,
                number,
                (request.reason.as_deref(), request.note.as_deref()),
                Named::default(),
                request.session.as_deref(),
            )
            .await?;

        Ok(detail)
    }

    /// Records the input of `request`'s person for task `number` of the
    /// project `project` names, which the task page sends, and returns the
    /// task with every event.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn record_human_input_for(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: &RecordHumanInput,
    ) -> Result<TaskDetail, SyncError> {
        let actor = Account::from_actor(&request.actor)?;

        let answer = PersonAnswer {
            decision: None,
            session: None,
            text: request.text.clone(),
        };

        Ok(self
            .record_answer(project, number, &answer, &actor)
            .await?
            .detail)
    }

    /// Changes what an agent decided on task `number` of the project `project`
    /// names, open or closed, to the answer of `request`'s person, which a
    /// page sends, and returns the answer, the follow-up Sync filed when the
    /// task was done, and the task with every event.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: [`Refusal::Invalid`] naming `decision` for one
    /// that no agent made on the task or that no longer stands, and naming
    /// `text` for one outside its limits or that repeats the decision;
    /// [`Refusal::NotDecisionChanger`] for a member that is neither the
    /// project's owner nor the task's creator; another refusal by the store;
    /// or an internal failure of the store.
    pub async fn change_decision_for(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: &body::ChangeDecision,
    ) -> Result<body::DecisionChanged, SyncError> {
        let actor = Account::from_actor(&request.actor)?;
        let answer = PersonAnswer {
            decision: Some(request.decision),
            session: None,
            text: request.text.clone(),
        };
        let changed = self.record_answer(project, number, &answer, &actor).await?;

        Ok(body::DecisionChanged {
            answer: changed.answer,
            follow_up: changed.follow_up,
            task: changed.detail,
        })
    }

    /// Records `answer` as the MCP tool `record_input` does for a session of
    /// `actor`: to task `number`'s forecast or in place of what an agent
    /// decided on it, for the project `project` names. A session that gives no
    /// label is recorded as [`decision_change::UNLABELED_SESSION`], so that its
    /// answer never reads as one that a page took.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: [`Refusal::Invalid`] naming `session` for a label
    /// [`claim::session_label`] refuses, another refusal by the rules or the
    /// store, or an internal failure of the store.
    pub async fn record_input(
        &self,
        project: &ProjectAccess,
        number: u64,
        answer: &PersonAnswer,
        actor: &Account,
    ) -> Result<AnsweredTask, SyncError> {
        let label = claim::session_label(answer.session.as_deref())?;
        let answer = PersonAnswer {
            session: label.or_else(|| Some(decision_change::UNLABELED_SESSION.to_owned())),
            ..answer.clone()
        };

        self.record_answer(project, number, &answer, actor).await
    }

    /// Records `answer`, whose session label is checked, as `actor`'s to task
    /// `number`, and returns it with the task.
    async fn record_answer(
        &self,
        project: &ProjectAccess,
        number: u64,
        answer: &PersonAnswer,
        actor: &Account,
    ) -> Result<AnsweredTask, SyncError> {
        let recorded = self
            .store
            .record_human_input(project, number, answer, actor, self.clock.now_ms())
            .await?;
        self.embedding_wake.notify_one();

        Ok(AnsweredTask {
            answer: recorded.answer,
            changed: recorded.changed,
            detail: self.detail(project, number, None).await?,
            follow_up: recorded.follow_up,
        })
    }

    /// Takes the idea `text` for the project `project` names as `submitter`,
    /// as the MCP tool `submit_idea` does, and returns it `submitted`. It
    /// calls no model; it wakes the planning worker, which does.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: [`Refusal::PlanningOff`] for a project that does
    /// not plan, a refusal by the rules or the store, or an internal failure
    /// of the store.
    pub async fn submit_idea(
        &self,
        project: &ProjectAccess,
        text: &str,
        submitter: &Account,
    ) -> Result<Idea, SyncError> {
        self.require_planning(project)?;
        let id = IdeaId::issue(self.entropy.as_ref())?;
        let taken = self
            .store
            .submit_idea(project, &id, text, submitter, self.clock.now_ms())
            .await?;
        self.planner_wake.iter().for_each(|wake| wake.notify_one());

        Ok(taken)
    }

    /// Returns the idea `id` of the project `project` names, as the MCP tool
    /// `get_idea` does; an `id` of no idea's shape names none.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: [`Refusal::PlanningOff`] for a project that does
    /// not plan, a refusal by the rules or the store, or an internal failure
    /// of the store.
    pub async fn idea(&self, project: &ProjectAccess, id: &str) -> Result<Idea, SyncError> {
        self.require_planning(project)?;
        let id = IdeaId::parse(id).ok_or(Refusal::IdeaNotFound)?;

        self.store.idea(project, &id).await
    }

    /// Takes the idea `request` carries for the project `project` names, as
    /// the route `POST /projects/{key}/ideas` does, and returns its
    /// identifier. It calls no model.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: [`Refusal::PlanningOff`] for a project that does
    /// not plan, a refusal by the rules or the store, or an internal failure
    /// of the store.
    pub async fn submit_idea_for(
        &self,
        project: &ProjectAccess,
        request: &body::SubmitIdea,
    ) -> Result<body::IdeaTaken, SyncError> {
        let submitter = Account::from_actor(&request.actor)?;
        let idea = self.submit_idea(project, &request.text, &submitter).await?;

        Ok(body::IdeaTaken { id: idea.id })
    }

    /// Returns the latest ideas of the project `project` names, at most
    /// [`IDEAS_LISTED_MAX`].
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: [`Refusal::PlanningOff`] for a project that does
    /// not plan, a refusal by the rules or the store, or an internal failure
    /// of the store.
    pub async fn ideas(&self, project: &ProjectAccess) -> Result<body::Ideas, SyncError> {
        self.require_planning(project)?;
        Ok(body::Ideas {
            ideas: self.store.ideas(project, IDEAS_LISTED_MAX).await?,
        })
    }

    /// Applies the proposal of the idea `id` of the project `project` names
    /// for its owner, as the route `POST /projects/{key}/ideas/{id}/accept`
    /// does, and returns the accepted idea, the milestone, and the tasks it
    /// created. The proposal is `request`'s edited one when it carries one,
    /// the stored one otherwise; either is checked by
    /// [`ag_sync_types::proposal::Proposal::check`] against the project as it
    /// is now, and then created by the same functions `create_milestone` and
    /// `create_tasks` use, in one store transaction. Each created task is
    /// answered with the open tasks that may conflict with it, as
    /// `create_tasks` lists them after the transaction, which never fails the
    /// accept.
    ///
    /// # Errors
    ///
    /// Refuses with [`Refusal::PlanningOff`] for a project that does not plan,
    /// [`Refusal::NotOwner`] for a member that is not the project's owner,
    /// [`Refusal::IdeaNotFound`],
    /// [`Refusal::IdeaNotProposed`], [`Refusal::Invalid`] with the first rule
    /// the proposal breaks, and every refusal of the creations, such as the
    /// duplicate guard's.
    pub async fn accept_idea_for(
        &self,
        project: &ProjectAccess,
        id: &str,
        request: &body::AcceptIdea,
    ) -> Result<body::IdeaAccepted, SyncError> {
        self.require_planning(project)?;
        Self::require_owner(project)?;
        let id = IdeaId::parse(id).ok_or(Refusal::IdeaNotFound)?;
        let owner = Account::from_actor(&request.actor)?;
        let stored = self.store.idea(project, &id).await?;
        if stored.state != IdeaState::Proposed {
            return Err(Refusal::IdeaNotProposed.into());
        }
        let proposal = request
            .proposal
            .clone()
            .or(stored.proposal)
            .ok_or(Refusal::IdeaNotProposed)?;
        let snapshot = self.store.proposal_snapshot(project).await?;
        proposal.check(&snapshot).map_err(Refusal::invalid)?;
        let (filing, number) = match &proposal.milestone {
            ProposedMilestone::Existing(number) => (Filing::Existing(*number), *number),
            ProposedMilestone::New(new) => (
                Filing::New(self.new_milestone(
                    &owner,
                    (&new.title, &new.goal, &new.acceptance_criteria),
                    &new.depends_on,
                    (None, None),
                )?),
                snapshot.next_milestone,
            ),
        };
        let requests: Vec<PlannedRequest> = proposal
            .tasks
            .iter()
            .map(|task| planned_request(task, number))
            .collect();
        let acceptance = Acceptance {
            milestone: filing,
            tasks: Self::plan_tasks(&owner, &requests, self.staleness())?,
            proposal,
        };
        let accepted = self
            .store
            .accept_idea(project, &id, acceptance, &owner, self.clock.now_ms())
            .await?;
        self.embedding_wake.notify_one();
        let related = self
            .related(project, settled_call(&accepted.tasks, &requests))
            .await;

        Ok(body::IdeaAccepted {
            idea: accepted.idea,
            milestone: accepted.milestone,
            related: accepted
                .tasks
                .iter()
                .zip(related)
                .map(|(entry, listing)| possibly_related(entry.task.number, listing))
                .collect(),
            tasks: accepted
                .tasks
                .iter()
                .map(|entry| entry.task.number)
                .collect(),
        })
    }

    /// Turns the proposal of the idea `id` of the project `project` names
    /// down for its owner, as the route `POST
    /// /projects/{key}/ideas/{id}/reject` does, and returns the rejected idea.
    ///
    /// # Errors
    ///
    /// Refuses with [`Refusal::PlanningOff`] for a project that does not plan,
    /// [`Refusal::NotOwner`] for a member that is not the project's owner,
    /// [`Refusal::IdeaNotFound`],
    /// [`Refusal::IdeaNotProposed`], and [`Refusal::Invalid`] naming `reason`.
    pub async fn reject_idea_for(
        &self,
        project: &ProjectAccess,
        id: &str,
        request: &body::RejectIdea,
    ) -> Result<Idea, SyncError> {
        self.require_planning(project)?;
        Self::require_owner(project)?;
        let id = IdeaId::parse(id).ok_or(Refusal::IdeaNotFound)?;
        let owner = Account::from_actor(&request.actor)?;

        self.store
            .reject_idea(project, &id, &request.reason, &owner, self.clock.now_ms())
            .await
    }

    /// Refuses a member that is not the owner of the project `project`
    /// names, before anything else about a decision is read.
    fn require_owner(project: &ProjectAccess) -> Result<(), Refusal> {
        if project.project.owner == project.member {
            Ok(())
        } else {
            Err(Refusal::NotOwner)
        }
    }

    /// Blocks task `number` of `project` for `reason` on what `named` says,
    /// or unblocks it with `note` when there is no reason, as `actor`, whose
    /// session is labeled `session`, with or without a claim. It returns the
    /// task with every event, its block as the write left it, and whether the
    /// request changed it.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, such as a
    /// login that names no current member, a wait on a task, or more waits on
    /// one member than [`crate::domain::block_wait::check`] lets one account
    /// set, or an internal failure of the store.
    pub async fn set_task_blocked(
        &self,
        project: &ProjectAccess,
        actor: &Account,
        number: u64,
        (reason, note): (Option<&str>, Option<&str>),
        named: Named<'_>,
        session: Option<&str>,
    ) -> Result<(TaskDetail, bool), SyncError> {
        let now_ms = self.clock.now_ms();
        let member = match named.member {
            Some(login) => {
                let mut known = self.store.member_logins(project).await?;
                known.push(KnownLogin {
                    account: actor.clone(),
                    seen_at_ms: now_ms,
                });

                Some(block_wait::member(login, &known)?)
            }
            None => None,
        };
        let input = WaitInput {
            check_at_ms: named.check_at.map(block_wait::check_at).transpose()?,
            member: member.as_ref(),
            waits_on: named.waits_on,
        };
        let request = task::block_request(reason, note, &input, now_ms)?;
        let session = text::optional_line("session", session, SESSION_MAX_CHARS)?;
        let (written, changed) = self
            .store
            .set_task_blocked(project, number, request, actor, session, now_ms)
            .await?;
        let mut detail = self.detail(project, number, None).await?;
        // The answer is the write's: a change made since, such as an unblock
        // or a close, does not turn "blocked" into a reason that is gone.
        detail.task.blocked = written.task.blocked.as_ref().map(task::clean_blocked);

        Ok((detail, changed))
    }

    /// Changes the links of task `number` of `project` as `actor`, whose
    /// session is labeled `session`, with or without a claim, and returns
    /// the task with every event.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn change_task_links(
        &self,
        project: &ProjectAccess,
        actor: &Account,
        number: u64,
        change: LinkChange,
        session: Option<&str>,
    ) -> Result<TaskDetail, SyncError> {
        let session = text::optional_line("session", session, SESSION_MAX_CHARS)?;
        self.store
            .change_task_links(project, number, change, actor, session, self.clock.now_ms())
            .await?;

        self.detail(project, number, None).await
    }

    /// Creates an unclaimed task in the project `project`
    /// names for an administrator, without the duplicate guard.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn create_task_as_administrator(
        &self,
        project: &ProjectAccess,
        request: &CreateTask,
    ) -> Result<TaskDetail, SyncError> {
        let creator = Account::from_actor(&request.actor)?;
        let draft = Draft::new(&request.title, &request.brief, request.milestone)?
            .with_criteria(&request.acceptance_criteria)?
            .with_human_input(request.human_input.as_ref())?;
        let task = NewTask {
            body: None,
            claim: None,
            creator,
            depends_on: request.depends_on.clone(),
            draft,
            follows_up: request.follows_up,
            guard: None,
            kind: task::check_filing(
                request.kind,
                request.found_in.as_ref(),
                &request.spike.clone().unwrap_or_default(),
                (&request.acceptance_criteria, request.human_input.as_ref()),
            )?,
            links: link::new_links(&request.links)?,
            repository: request.repository.clone(),
            session: claim::session_label(request.session.as_deref())?,
            staleness: self.staleness(),
        };
        let entry = self.store.create_task(project, task).await?.value;
        self.embedding_wake.notify_one();

        self.detail(project, entry.task.number, None).await
    }

    /// Returns task `number` of the project `project` names
    /// with every event.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn task_detail(
        &self,
        project: &ProjectAccess,
        number: u64,
    ) -> Result<TaskDetail, SyncError> {
        self.read_detail(project, number, None).await
    }

    /// Cancels task `number` of the project `project` names for `request`'s
    /// reason, for an administrator.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn cancel_task(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: &CancelTask,
    ) -> Result<TaskDetail, SyncError> {
        let actor = Account::from_actor(&request.actor)?;

        let canceled = self
            .cancel_open_task(project, &actor, number, (&request.reason, None))
            .await?;

        Ok(canceled.detail)
    }

    /// Cancels open task `number` of `project` as `actor` for `reason`, whose
    /// session is labeled `session`, with or without a claim, and returns the
    /// task with every event and what became of its milestone, when it was the
    /// last open task there.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn cancel_open_task(
        &self,
        project: &ProjectAccess,
        actor: &Account,
        number: u64,
        (reason, session): (&str, Option<&str>),
    ) -> Result<CanceledTask, SyncError> {
        let cancellation = Cancellation::new(reason, session)?;
        let closed = self
            .store
            .cancel_task(project, number, &cancellation, actor, self.clock.now_ms())
            .await?;
        self.embedding_wake.notify_one();

        Ok(CanceledTask {
            detail: self.detail(project, number, None).await?,
            settled: closed.settled.as_ref().map(SettledMilestone::of),
        })
    }

    /// Ends the live claim of task `number` of the project `project`
    /// names for an administrator, whoever holds it.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn release_task_as_administrator(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: &TaskAction,
    ) -> Result<TaskDetail, SyncError> {
        let actor = Account::from_actor(&request.actor)?;
        self.store
            .release_task(
                project,
                number,
                Releaser::Administrator,
                &actor,
                self.clock.now_ms(),
            )
            .await?;

        self.detail(project, number, None).await
    }

    /// Starts the work `request` describes in the project `project` names, and
    /// answers the new claim's `claim_id` once.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn start_work(
        &self,
        project: &ProjectAccess,
        request: &StartWork,
    ) -> Result<StartedWork, SyncError> {
        let staleness = self.staleness();
        let claim_id = secret::claim_id(self.entropy.as_ref())?;
        let work = Work::new(request, SecretHash::of(&claim_id), staleness)?;
        let started = match self.store.start_work(project, work).await {
            Ok(started) => started,
            Err(error) => return Err(self.with_gated_work(project, error).await),
        };
        self.embedding_wake.notify_one();
        let number = started.entry.task.number;
        let full_task = started.entry.to_api(staleness);
        let dependencies = started
            .dependencies
            .iter()
            .map(|dependency| {
                let dependency_task = dependency.to_api(staleness);
                TaskContextDependency {
                    number: dependency_task.number,
                    state: dependency_task.state,
                    title: dependency_task.title,
                }
            })
            .collect();
        let task_context = Some(TaskContext {
            acceptance_criteria: full_task.acceptance_criteria,
            brief: full_task.brief,
            depends_on: dependencies,
            human_input_recorded: full_task.human_input_recorded,
            links: started.links.iter().map(clean_link).collect(),
        });

        Ok(StartedWork {
            claim_id,
            created: started.created,
            in_progress: work::others_in_progress(&started.open, number, staleness)
                .into_iter()
                .map(|summary| {
                    let unmet = started.unmet.get(&summary.number);
                    task::waiting(summary, unmet)
                })
                .collect(),
            milestone: started.milestone.to_api(),
            project: started.project.to_api(),
            task: started.entry.to_waiting_summary(staleness, &started.unmet),
            task_context,
        })
    }

    /// Records activity on the claim of task `number` of the project `project`
    /// names that `request.claim_id` proves.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn report_activity(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: &ReportActivity,
    ) -> Result<(), SyncError> {
        self.store
            .report_activity(
                project,
                number,
                claim_proof(&request.claim_id),
                self.clock.now_ms(),
            )
            .await
    }

    /// Finishes task `number` of the project `project` names
    /// for the holder of the claim `request.claim_id` proves.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn finish_claimed_task(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: &FinishTask,
    ) -> Result<TaskDetail, SyncError> {
        let actor = Account::from_actor(&request.actor)?;
        if let Err(error) = self
            .finish_reviewed(
                project,
                &actor,
                number,
                &request.claim_id,
                (
                    &request.summary,
                    request.result_url.as_deref(),
                    false,
                    request.outcome,
                ),
                (
                    request.criteria_met.as_deref(),
                    request.review.clone(),
                    request.work_follows_change,
                ),
            )
            .await
        {
            return Err(self.with_gated_work(project, error).await);
        }

        self.detail(project, number, None).await
    }

    /// Ends the claim of task `number` of the project `project`
    /// names that `request.claim_id` proves, leaving the task unclaimed.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn release_claim(
        &self,
        project: &ProjectAccess,
        number: u64,
        request: &ReleaseClaim,
    ) -> Result<TaskDetail, SyncError> {
        let actor = Account::from_actor(&request.actor)?;
        self.release_task(project, &actor, number, &request.claim_id, None)
            .await?;

        self.detail(project, number, None).await
    }

    /// Returns the members of the project `project` names and, for its
    /// owner, its pending invitations.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn members(&self, project: &ProjectAccess) -> Result<ProjectMembers, SyncError> {
        Ok(self
            .store
            .members(project, self.clock.now_ms())
            .await?
            .to_api())
    }

    /// Invites the account `request` names to the project `project` names,
    /// for its owner, the asking account.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn invite(
        &self,
        project: &ProjectAccess,
        request: &InviteMember,
    ) -> Result<ProjectInvitation, SyncError> {
        member::check_invitee(request.github_id)?;
        let id = InvitationId::issue(self.entropy.as_ref())?;
        let invitation =
            Invitation::new(id, request.github_id, project.member, self.clock.now_ms());

        Ok(self.store.invite(project, invitation).await?.to_api())
    }

    /// Revokes the pending invitation `id` of the project `project` names,
    /// for its owner.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn revoke_invitation(
        &self,
        project: &ProjectAccess,
        id: &str,
    ) -> Result<(), SyncError> {
        let id = invitation_id(id)?;

        self.store
            .revoke_invitation(project, &id, self.clock.now_ms())
            .await
    }

    /// Removes the member `member`, a GitHub identifier, from the project
    /// `project` names, for its owner, as `request.actor`.
    ///
    /// # Errors
    ///
    /// Refuses with `MemberNotFound` for a `member` that is not a GitHub
    /// identifier, and as [`Store::remove_member`] does.
    pub async fn remove_member(
        &self,
        project: &ProjectAccess,
        member: &str,
        request: &TaskAction,
    ) -> Result<(), SyncError> {
        let actor = Account::from_actor(&request.actor)?;
        let departing = member_id(member)?;
        self.store
            .remove_member(project, departing, &actor, self.clock.now_ms())
            .await?;
        tracing::info!(member = project.member, departing, "Sync member removed");

        Ok(())
    }

    /// Makes the asking account leave the project `project` names, as
    /// `request.actor`.
    ///
    /// # Errors
    ///
    /// Refuses as [`Store::remove_member`] does.
    pub async fn leave_project(
        &self,
        project: &ProjectAccess,
        request: &TaskAction,
    ) -> Result<(), SyncError> {
        let actor = Account::from_actor(&request.actor)?;
        self.store
            .remove_member(project, project.member, &actor, self.clock.now_ms())
            .await?;
        tracing::info!(member = project.member, "Sync member left");

        Ok(())
    }

    /// Hands ownership of the project `project` names to its member
    /// `member`, a GitHub identifier, for its owner.
    ///
    /// # Errors
    ///
    /// Refuses with `MemberNotFound` for a `member` that is not a GitHub
    /// identifier, and as [`Store::transfer_ownership`] does.
    pub async fn transfer_ownership(
        &self,
        project: &ProjectAccess,
        member: &str,
    ) -> Result<(), SyncError> {
        let heir = member_id(member)?;
        self.store.transfer_ownership(project, heir).await?;
        tracing::info!(member = project.member, heir, "Sync ownership handed on");

        Ok(())
    }

    /// Returns the pending invitations of the account `github_id`.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn invitations(&self, github_id: u64) -> Result<InvitationList, SyncError> {
        let received = self
            .store
            .invitations(github_id, self.clock.now_ms())
            .await?;

        Ok(InvitationList {
            invitations: received.iter().map(member::Received::to_api).collect(),
        })
    }

    /// Accepts the pending invitation `id` of the account `github_id`, and
    /// returns the project it joined.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn accept_invitation(
        &self,
        github_id: u64,
        id: &str,
    ) -> Result<model::Project, SyncError> {
        let id = invitation_id(id)?;
        let project = self
            .store
            .accept_invitation(github_id, &id, self.clock.now_ms())
            .await?;

        Ok(project.to_api())
    }

    /// Declines the pending invitation `id` of the account `github_id`.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn decline_invitation(&self, github_id: u64, id: &str) -> Result<(), SyncError> {
        let id = invitation_id(id)?;

        self.store
            .decline_invitation(github_id, &id, self.clock.now_ms())
            .await
    }

    /// Returns the live tokens of the account `github_id`.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn list_tokens(&self, github_id: u64) -> Result<TokenList, SyncError> {
        let tokens = self.store.list_tokens(github_id).await?;

        Ok(TokenList {
            tokens: tokens.iter().map(Token::to_api).collect(),
        })
    }

    /// Creates a token for the account `github_id` and answers it once.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn create_token(
        &self,
        github_id: u64,
        request: &CreateToken,
    ) -> Result<CreatedToken, SyncError> {
        let account = Account::new(github_id, &request.github_login, "github_login")?;
        let id = secret::token_id(self.entropy.as_ref())?;
        let token = Token::new(account, id, &request.name, self.clock.now_ms())?;
        let (stored, secret) = self.store_issued_token(token).await?;

        Ok(CreatedToken {
            summary: stored.to_api(),
            token: secret,
        })
    }

    /// Mints an ephemeral, project-scoped MCP token for `project`, expiring
    /// in one hour and omitted from personal token listings.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn create_mcp_token(
        &self,
        project: &ProjectAccess,
        request: &CreateMcpToken,
    ) -> Result<CreatedMcpToken, SyncError> {
        let account = Account::new(project.member, &request.github_login, "github_login")?;
        let id = secret::token_id(self.entropy.as_ref())?;
        let token = Token::ephemeral(
            account,
            id,
            project.project.key.clone(),
            self.clock.now_ms(),
        );
        let (stored, secret) = self.store_issued_token(token).await?;

        Ok(CreatedMcpToken {
            expires_at_ms: stored.expires_at_ms.unwrap_or_default(),
            token: secret,
        })
    }

    /// Generates a secret for `token`, hashes it, and persists the record.
    async fn store_issued_token(&self, token: Token) -> Result<(Token, String), SyncError> {
        let secret = secret::token(self.entropy.as_ref())?;
        let stored = self
            .store
            .create_token(NewToken {
                hash: SecretHash::of(&secret),
                token,
            })
            .await?;

        Ok((stored, secret))
    }

    /// Takes the report of a worker of the account `github_id`, which
    /// replaces the account's worker of that name, and answers it with the
    /// workers of its pool, each with the tasks its live claims hold, and the
    /// one task it takes next while its fresh claims use their slots, by
    /// [`SyncService::next_for_worker`].
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: `Invalid` naming the first malformed field,
    /// `LimitReached` for a name beyond the account's
    /// [`WORKERS_MAX`](ag_sync_types::limit::WORKERS_MAX) workers, or an
    /// internal failure of the store.
    pub async fn report_worker(
        &self,
        github_id: u64,
        report: WorkerReport,
    ) -> Result<WorkerReported, SyncError> {
        let report = worker::check(report)?;
        let staleness = self.staleness();
        let stored = self
            .store
            .report_worker(github_id, report, staleness.now_ms)
            .await?;
        let claims = self.store.worker_claims(github_id).await?;
        let pool = self
            .store
            .workers(github_id)
            .await?
            .iter()
            .filter(|other| other.report.pool.eq_ignore_ascii_case(&stored.report.pool))
            .map(|other| other.view(staleness, &claims))
            .collect();
        let worker = stored.view(staleness, &claims);
        let next = self
            .next_for_worker(
                github_id,
                &stored.report,
                worker_rule::slots_used(&worker.running),
            )
            .await?;

        Ok(WorkerReported { next, pool, worker })
    }

    /// Returns what the worker of `report`, of the account `github_id`,
    /// takes next while it runs `running` tasks. Without a free slot it reads
    /// no project and answers why. Otherwise it reads the account's projects
    /// by key that list a repository the worker has, at most
    /// [`WORKER_PROJECTS_READ_MAX`], and answers the first task of a
    /// project's ready tasks, the repairs that come first, then those whose
    /// abandoned claim Sync released, then the others, each in the order its
    /// context lists them, that the worker
    /// takes by [`worker_rule::takes`]. It skips a project where the
    /// worker has claims to settle first, by [`claim::unsettled`], and names
    /// those claims when no other project has a task.
    async fn next_for_worker(
        &self,
        github_id: u64,
        report: &WorkerReport,
        running: u32,
    ) -> Result<WorkerNext, SyncError> {
        if let Some(reason) = worker_rule::no_slots(report, running) {
            return Ok(WorkerNext::NoSlots(reason));
        }
        let projects = self.store.member_projects(github_id).await?;
        let served = projects
            .into_iter()
            .filter(|project| worker_rule::serves(report, &project.repositories))
            .take(WORKER_PROJECTS_READ_MAX);
        let mut settle = Vec::new();
        for project in served {
            let access = ProjectAccess {
                member: github_id,
                project: project.id,
            };
            let staleness = self.staleness();
            let overview = self.store.overview(&access, 0, 0, staleness).await?;
            let unsettled =
                claim::unsettled(&overview.open, github_id, Some(&report.name), staleness);
            if let Some(unsettled) = unsettled {
                settle.push(WorkerUnsettled {
                    project: access.project.key.as_str().to_owned(),
                    unsettled,
                });
                continue;
            }
            let ReadyTasks {
                fix_first,
                mut tasks,
                ..
            } = self
                .ready_tasks(&access, &overview, staleness, RoadmapLimits::ANSWER)
                .await?;
            let releases = self.store.released_tasks(&access).await?;
            if let Some(task) = fix_first
                .into_iter()
                .map(|repair| repair.task)
                .chain(take_released(&mut tasks, &releases))
                .chain(tasks)
                .find(|task| worker_rule::takes(report, task))
            {
                return Ok(WorkerNext::Take(WorkerTask {
                    number: task.number,
                    project: access.project.key.as_str().to_owned(),
                    repository: task.repository.unwrap_or_default(),
                    title: task.title,
                }));
            }
        }

        Ok(if settle.is_empty() {
            WorkerNext::NothingReady
        } else {
            WorkerNext::Settle(settle)
        })
    }

    /// Returns the workers of the account `github_id`, by name, each with
    /// the tasks its live claims hold, with the time Sync took before it
    /// read them.
    ///
    /// # Errors
    ///
    /// Returns an internal failure of the store.
    pub async fn workers(&self, github_id: u64) -> Result<Timed<Vec<Worker>>, SyncError> {
        let staleness = self.staleness();
        let claims = self.store.worker_claims(github_id).await?;
        let value = self
            .store
            .workers(github_id)
            .await?
            .iter()
            .map(|reported| reported.view(staleness, &claims))
            .collect();

        Ok(Timed {
            read_at_ms: staleness.now_ms,
            value,
        })
    }

    /// Removes the worker `name` of the account `github_id`, and only its
    /// record, unless it is online.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: `WorkerOnline` for a worker that still
    /// reports, `WorkerNotFound` for a name the account has no worker of, or
    /// an internal failure of the store.
    pub async fn remove_worker(&self, github_id: u64, name: &str) -> Result<(), SyncError> {
        self.store
            .remove_worker(github_id, name, self.clock.now_ms())
            .await
    }

    /// Revokes the token `token_id` of the account `github_id`.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn revoke_token(&self, github_id: u64, token_id: &str) -> Result<(), SyncError> {
        self.store.revoke_token(github_id, token_id).await
    }

    /// Revokes every token of the account `github_id`.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn revoke_all_tokens(&self, github_id: u64) -> Result<(), SyncError> {
        self.store.revoke_all_tokens(github_id).await
    }

    /// Returns the account and optional project scope of the live token
    /// `token`, recording its use.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn authenticate(&self, token: &str) -> Result<Option<AuthenticatedToken>, SyncError> {
        if !secret::is_token_shaped(token) {
            return Ok(None);
        }

        self.store
            .authenticate(SecretHash::of(token), self.clock.now_ms())
            .await
    }

    /// Returns the account a signed access token acts for while it lives,
    /// as `tokens` verifies it at the service's time, or `None` for any
    /// token that is not one. It names no project, and the store is not
    /// asked.
    pub fn authenticate_access_token(
        &self,
        tokens: &dyn AccessTokens,
        token: &str,
    ) -> Option<AuthenticatedToken> {
        let identity = tokens.verify(token, self.clock.now_ms() / 1_000)?;
        let account = Account::new(identity.github_id, &identity.login, "token").ok()?;

        Some(AuthenticatedToken {
            account,
            project_key: None,
        })
    }

    /// Returns the one project with `key` when the account `member` is one
    /// of its members, owned or joined, as that account asks for it: the
    /// one way a surface turns a key into the project every later call
    /// names, and checks the membership of again.
    ///
    /// # Errors
    ///
    /// Refuses with `ProjectNotFound` when `key` is not a valid key, names
    /// no project, or names one the account is not a member of: one answer
    /// for all three.
    pub async fn project_access(&self, member: u64, key: &str) -> Result<ProjectAccess, SyncError> {
        let key = ProjectKey::parse(key).map_err(|_| Refusal::ProjectNotFound)?;
        let project = self
            .store
            .find_project(member, &key)
            .await?
            .ok_or(Refusal::ProjectNotFound)?;

        Ok(ProjectAccess {
            member,
            project: project.id,
        })
    }

    /// Returns every project the account `member` is a member of, owned or
    /// joined, by key: what a call on the address that names no project
    /// chooses among.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn member_projects(&self, member: u64) -> Result<Vec<Project>, SyncError> {
        self.store.member_projects(member).await
    }

    /// Returns the keys of every project the account `member` is a member
    /// of, owned or joined, in order.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn project_keys(&self, member: u64) -> Result<Vec<String>, SyncError> {
        let projects = self.member_projects(member).await?;

        Ok(projects
            .into_iter()
            .map(|project| project.id.key.as_str().to_owned())
            .collect())
    }

    /// Returns the project's context for an agent about to start work, whose
    /// owner queue lists the tasks that the account `login` created first.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn context(
        &self,
        project: &ProjectAccess,
        login: &str,
    ) -> Result<Context, SyncError> {
        self.context_within(project, login, RoadmapLimits::ANSWER)
            .await
    }

    /// Returns the project's context for the account `login`, ordering what
    /// is ready to take by what a roadmap within `limits` derives.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn context_within(
        &self,
        project: &ProjectAccess,
        login: &str,
        limits: RoadmapLimits,
    ) -> Result<Context, SyncError> {
        let staleness = self.staleness();
        let overview = self
            .store
            .overview(project, CONTEXT_CLOSED_TASKS, 0, staleness)
            .await?;
        let OpenGroups {
            mut blocked,
            mut in_progress,
            mut resume,
            ready: _,
            mut ready_to_plan,
            mut waiting,
        } = open_groups(&overview, staleness, Some(login));
        let (past_horizon, more_past_horizon) = past_horizon(&overview, staleness);
        let ReadyTasks {
            fix_first,
            order,
            parallel,
            ranks,
            tasks: mut unclaimed,
        } = self
            .ready_tasks(project, &overview, staleness, limits)
            .await?;
        sort_ready(&mut resume, &order, &ranks);
        let left = self.store.released_tasks(project).await?;
        let ready = [&mut ready_to_plan, &mut unclaimed];
        let released = ReleasedWork::taken_from(ready, left, (&order, &ranks));
        let runway = queue_runway(&overview, &ranks);
        let queue = owner_queue(
            &overview,
            staleness,
            queue_holds_up(&order, overview.open.len(), limits),
            (&ranks, &runway),
            Some(login),
        );
        let [more_blocked, more_in_progress, more_waiting] =
            [&mut blocked, &mut in_progress, &mut waiting].map(cut_group);
        let [more_ready_to_plan, more_resume, more_unclaimed] =
            [&mut ready_to_plan, &mut resume, &mut unclaimed].map(cut_group);
        let (milestones, more_milestones) = context_milestones(&overview);
        let (spikes, more_spikes, spike_findings) =
            self.spike_groups(project, &overview, staleness).await?;
        let (waits_on_own, waits_on_others) = self
            .member_waits(project, login, &overview, staleness)
            .await?;
        let (schedules, undelivered) = self.health_reads(project).await?;
        let (empty, more_empty) = self.empty_milestones(project, login).await?;

        Ok(Context {
            agent_decisions: self.agent_decisions(project, login, staleness).await?,
            queue_creators: queue_creators(&overview, &queue.rows),
            board: context_board(
                (&overview, staleness),
                (in_progress, unclaimed),
                milestones,
                (count(queue.left_out()), queue.rows),
            ),
            blocked,
            decisions: self.store.decisions(project).await?,
            empty_milestones: empty,
            fix_first,
            health: health::of(&overview, staleness, &parallel, &schedules, undelivered),
            milestone_statuses: milestone_statuses(&overview),
            more_blocked,
            more_empty_milestones: more_empty,
            more_in_progress,
            more_milestones,
            more_resume,
            more_spikes,
            needed_by: needed_by(&overview.milestones),
            more_past_horizon,
            more_ready_to_plan,
            more_unclaimed,
            more_waiting,
            open_bugs: open_bugs(&overview),
            parallel,
            past_horizon,
            read_at_ms: staleness.now_ms,
            queue_more_others: queue.left_out_others,
            queue_more_own: queue.left_out_own,
            ready_to_plan,
            ready: order,
            release_not_before_ms: self.release_dates(project, &overview, staleness).await?,
            released,
            resume,
            reviews: self.lens_health(project, &schedules).await?,
            rules: self.rules(project).await?.rules,
            runway_what: soonest_question(&overview, &runway),
            runway,
            spike_findings,
            spikes,
            waiting,
            waits_on_others,
            waits_on_own,
        })
    }

    /// Returns the live decisions agents made in `project` in the last
    /// [`CONTEXT_DECISION_DAYS`] days, as the account `login` reads them: about
    /// every task for the project's owner, and else about those it created.
    async fn agent_decisions(
        &self,
        project: &ProjectAccess,
        login: &str,
        staleness: Staleness,
    ) -> Result<RecentDecisions, SyncError> {
        let owner = project.member == project.project.owner;
        let days_ms = CONTEXT_DECISION_DAYS * 24 * 60 * 60 * 1_000;
        let query = RecentQuery {
            creator: (!owner).then_some(login),
            limit: CONTEXT_DECISIONS,
            since_ms: staleness.now_ms.saturating_sub(days_ms),
        };

        self.store.recent_agent_decisions(project, query).await
    }

    /// Returns the open milestones of `project` that have no open task as the
    /// account `login` reads them, at most [`CONTEXT_EMPTY_MILESTONES`], and
    /// how many more there are.
    async fn empty_milestones(
        &self,
        project: &ProjectAccess,
        login: &str,
    ) -> Result<(Vec<EmptyMilestoneRow>, usize), SyncError> {
        let owner = project.member == project.project.owner;
        let empty = self.store.empty_milestones(project).await?;
        let more = empty.len().saturating_sub(CONTEXT_EMPTY_MILESTONES);
        let rows = empty
            .into_iter()
            .take(CONTEXT_EMPTY_MILESTONES)
            .map(|milestone| EmptyMilestoneRow {
                decided_by: (!owner && !milestone.created_by.eq_ignore_ascii_case(login))
                    .then(|| ag_sync_types::text::line(&milestone.created_by)),
                number: milestone.number,
                title: ag_sync_types::text::line(&milestone.title),
                why: milestone.why(),
            })
            .collect();

        Ok((rows, more))
    }

    /// Returns the blocks of `project`'s `overview` that wait on the asking
    /// account, then those that account, whose login is `login`, set to wait
    /// on another member.
    async fn member_waits(
        &self,
        project: &ProjectAccess,
        login: &str,
        overview: &Overview,
        staleness: Staleness,
    ) -> Result<(WaitRows, WaitRows), SyncError> {
        let waits = self
            .store
            .account_waits(project, login, CONTEXT_GROUP_ROWS)
            .await?;

        Ok((
            wait_rows(overview, staleness, waits.on_account),
            wait_rows(overview, staleness, waits.on_others),
        ))
    }

    /// Returns the moment before which Sync does not release the claim of each
    /// stale task of `project`'s `overview`, by task number; none when Sync
    /// releases no claim.
    async fn release_dates(
        &self,
        project: &ProjectAccess,
        overview: &Overview,
        staleness: Staleness,
    ) -> Result<BTreeMap<u64, u64>, SyncError> {
        if self.claim_release == ClaimRelease::Off {
            return Ok(BTreeMap::new());
        }
        let warnings = self.store.claim_warnings(project).await?;

        Ok(overview
            .open
            .iter()
            .filter(|entry| entry.state(staleness) == TaskState::Stale)
            .filter_map(|entry| {
                let number = entry.task.number;
                let warned_at_ms = warnings.get(&number).copied();
                let quiet = QuietClaim::of(entry, warned_at_ms, staleness.stale_after_ms)?;

                Some((number, quiet.not_before_ms(staleness.now_ms)))
            })
            .collect())
    }

    /// Returns how the board of `project` reads at `staleness`.
    async fn board_health_at(
        &self,
        project: &ProjectAccess,
        staleness: Staleness,
    ) -> Result<BoardHealth, SyncError> {
        let overview = self.store.overview(project, 0, 0, staleness).await?;
        let (_, parallel) = self
            .parallel_work(project, &overview, RoadmapLimits::ANSWER)
            .await?;
        let (schedules, undelivered) = self.health_reads(project).await?;

        Ok(health::of(
            &overview,
            staleness,
            &parallel,
            &schedules,
            undelivered,
        ))
    }

    /// Returns what board health reads of `project` beside its overview: its
    /// review schedules, and how many of its notices never arrived.
    async fn health_reads(
        &self,
        project: &ProjectAccess,
    ) -> Result<(Vec<ReviewSchedule>, u64), SyncError> {
        let schedules = self.store.review_schedules(project).await?;
        let undelivered = self.store.undelivered_notices(project).await?;

        Ok((schedules, undelivered))
    }

    /// Returns how each lens other than the board stands in `project`: the
    /// lenses with an enabled schedule of `schedules` or a record, in the
    /// order of the lenses.
    async fn lens_health(
        &self,
        project: &ProjectAccess,
        schedules: &[ReviewSchedule],
    ) -> Result<Vec<LensHealth>, SyncError> {
        let mut standing = self.store.review_standing(project).await?;

        Ok(Lens::ALL
            .into_iter()
            .filter(|lens| *lens != Lens::Board)
            .filter_map(|lens| {
                let due_at_ms = schedules
                    .iter()
                    .find(|kept| kept.schedule.lens == lens && kept.schedule.enabled)
                    .map(|kept| kept.schedule.next_due_at_ms.unwrap_or_default());
                let standing = standing
                    .iter()
                    .position(|found| found.lens == lens)
                    .map(|position| standing.swap_remove(position));

                (due_at_ms.is_some() || standing.is_some()).then_some(LensHealth {
                    due_at_ms,
                    lens,
                    standing,
                })
            })
            .collect())
    }

    /// Returns the open spikes of `project`'s `overview`, cut to
    /// [`CONTEXT_GROUP_ROWS`] with how many the cut left out, and its
    /// latest [`CONTEXT_SPIKE_OUTCOMES`] finished spikes of open milestones.
    async fn spike_groups(
        &self,
        project: &ProjectAccess,
        overview: &Overview,
        staleness: Staleness,
    ) -> Result<(Vec<OpenSpike>, usize, Vec<SpikeFinding>), SyncError> {
        let findings = self
            .store
            .recent_spike_outcomes(project, CONTEXT_SPIKE_OUTCOMES)
            .await?
            .into_iter()
            .map(|spike| SpikeFinding {
                follow_ups: spike.follow_ups,
                task: spike.entry.to_summary(staleness),
            })
            .collect();
        let mut spikes = open_spikes(overview, staleness);
        let more = spikes.len().saturating_sub(CONTEXT_GROUP_ROWS);
        spikes.truncate(CONTEXT_GROUP_ROWS);

        Ok((spikes, more, findings))
    }

    /// Returns the tasks ready to take of `project`, read from its
    /// `overview` at `staleness`, with the order they follow: the unclaimed
    /// tasks that are neither blocked nor waiting nor checkpoints, none cut,
    /// sorted by the [`MilestoneRank`] of their milestones, then by
    /// [`ReadyOrder`], apart from the repairs that come before them by
    /// [`repair::take_first`], with how much of the open work can run at once.
    /// The second read that derives both is skipped when no open task waits on
    /// another, and how much can run at once is not given when the project
    /// has more open tasks than `limits` lets a roadmap read.
    async fn ready_tasks(
        &self,
        project: &ProjectAccess,
        overview: &Overview,
        staleness: Staleness,
        limits: RoadmapLimits,
    ) -> Result<ReadyTasks, SyncError> {
        let (order, parallel) = self.parallel_work(project, overview, limits).await?;
        let ranks = milestone_ranks(overview);
        let OpenGroups {
            in_progress: held,
            ready: mut tasks,
            ..
        } = open_groups(overview, staleness, None);
        let followed = self.store.followed_tasks(project).await?;
        let evidence = repair::evidence(&overview.open, &followed);
        let fix_first = repair::take_first(&evidence, &held, &mut tasks);
        sort_ready(&mut tasks, &order, &ranks);

        Ok(ReadyTasks {
            fix_first,
            order,
            parallel,
            ranks,
            tasks,
        })
    }

    /// Returns how the tasks ready to take of `project` are ordered and how
    /// much of its open work can run at once, read from its `overview`: by a
    /// second read, a roadmap of the whole project, only when some open task
    /// waits on another, and not given when the project has more open tasks
    /// than `limits` lets a roadmap read.
    async fn parallel_work(
        &self,
        project: &ProjectAccess,
        overview: &Overview,
        limits: RoadmapLimits,
    ) -> Result<(ReadyOrder, ParallelWork), SyncError> {
        if has_waiting_tasks(&overview.unmet) {
            self.ready_order(project, limits).await
        } else if overview.open.len() > limits.open_tasks {
            Ok((ReadyOrder::Number, ParallelWork::Unread))
        } else {
            Ok((
                ReadyOrder::Number,
                ParallelWork::Independent {
                    open: count(overview.open.len()),
                },
            ))
        }
    }

    /// Returns how the tasks ready to take of `project` are ordered, by a
    /// second read, a roadmap of the whole project within `limits`: by the
    /// longest chain and what waits on each task, with how much of the open
    /// work can run at once, which the same read derives. A caller whose own
    /// read shows no task waiting on another skips it.
    async fn ready_order(
        &self,
        project: &ProjectAccess,
        limits: RoadmapLimits,
    ) -> Result<(ReadyOrder, ParallelWork), SyncError> {
        let roadmap = self
            .whole_roadmap(project, RoadmapScope::All, limits)
            .await?;
        let Some(figures) = roadmap.parallel.filter(|_| !roadmap.overflow) else {
            return Ok((ReadyOrder::TooMany, ParallelWork::Unread));
        };
        let at_least = roadmap.chain_passes_checkpoint;
        let chain = roadmap.chain.first().filter(|_| roadmap.chain_length > 1);
        let order = chain.map_or(ReadyOrder::Number, |step| ReadyOrder::Chain {
            at_least,
            holds_up: roadmap
                .tasks
                .iter()
                .filter(|task| task.holds_up > 0)
                .map(|task| (task.number, task.holds_up))
                .collect(),
            length: roadmap.chain_length,
            start: step.number,
        });

        Ok((order, ParallelWork::Derived { at_least, figures }))
    }

    /// Returns the roadmap of `scope` over every open task of `project` that
    /// `limits` lets a roadmap read, folding done work away.
    async fn whole_roadmap(
        &self,
        project: &ProjectAccess,
        scope: RoadmapScope,
        limits: RoadmapLimits,
    ) -> Result<Roadmap, SyncError> {
        let staleness = self.staleness();
        let read = self
            .whole_roadmap_read(project, scope, limits, staleness)
            .await?;

        Ok(build_whole_roadmap(read, scope, limits, staleness))
    }

    /// Returns what a store reads for the roadmap of `scope` over every open
    /// task of `project` that `limits` lets a roadmap read, at `staleness`,
    /// folding done work away, for [`build_whole_roadmap`] to build.
    async fn whole_roadmap_read(
        &self,
        project: &ProjectAccess,
        scope: RoadmapScope,
        limits: RoadmapLimits,
        staleness: Staleness,
    ) -> Result<RoadmapRead, SyncError> {
        self.store
            .roadmap(
                project,
                scope,
                Some(DoneWork::Fold),
                whole_limits(limits),
                staleness,
            )
            .await
    }

    /// Returns the pairs of `shown`, the open tasks of a milestone its read
    /// shows, that no dependency path of `read` orders and whose ideas may
    /// conflict, by [`related::conflicting_pairs`], so that every paired
    /// task is listed with its title. Meaning compares by the vectors the
    /// store keeps of the model that embeds, when it has loaded and the
    /// store answers; the model embeds nothing for it. Fewer than two shown
    /// tasks, or a project past the roadmap's limit, read nothing more and
    /// have none.
    async fn milestone_conflicts(
        &self,
        project: &ProjectAccess,
        shown: &[TaskSummary],
        read: &RoadmapRead,
    ) -> related::Pairs {
        let OpenRead::Tasks(open) = &read.open else {
            return related::Pairs::default();
        };
        if shown.len() < 2 {
            return related::Pairs::default();
        }
        let mut tasks: Vec<related::Open> = shown
            .iter()
            .map(|task| related::Open {
                number: task.number,
                title: task.title.clone(),
                vector: None,
            })
            .collect();
        let follows_up: BTreeMap<u64, u64> = shown
            .iter()
            .filter_map(|task| Some((task.number, task.follows_up?)))
            .collect();
        if let Ok(model) = self.queries.model() {
            match self.store.open_embeddings(project, &model).await {
                Ok(embedded) => {
                    let mut vectors: BTreeMap<u64, Vec<f32>> = embedded
                        .into_iter()
                        .map(|task| (task.number, task.vector))
                        .collect();
                    for task in &mut tasks {
                        task.vector = vectors.remove(&task.number);
                    }
                }
                Err(_) => {
                    tracing::warn!("possibly conflicting pairs compared by title: no vectors");
                }
            }
        }
        let graph = OpenGraph {
            edges: read
                .dependencies
                .iter()
                .filter(|dependency| dependency.status == Status::Open)
                .map(|dependency| Edge {
                    depends_on: dependency.depends_on,
                    task: dependency.task,
                })
                .collect(),
            tasks: open.iter().map(|task| task.number).collect(),
        };
        let common = guard::common_words(open.iter().map(|task| task.title.as_str()));

        related::conflicting_pairs(&tasks, &follows_up, &graph, &common)
    }

    /// Returns milestone `number` as an agent reads it: its open and closed
    /// tasks, at most [`MILESTONE_GROUP_ROWS`] of each, and its latest
    /// [`TASK_EVENTS`] events.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn read_milestone(
        &self,
        project: &ProjectAccess,
        number: u64,
    ) -> Result<MilestoneRead, SyncError> {
        let read_at_ms = self.clock.now_ms();
        let limits = MilestoneLimits {
            events: TASK_EVENTS,
            tasks: MILESTONE_GROUP_ROWS,
            closed_tasks: MILESTONE_GROUP_ROWS,
        };
        let mut detail = self
            .milestone_detail_with_usage(project, number, limits)
            .await?;
        let (mut open, mut closed): (Vec<TaskSummary>, Vec<TaskSummary>) =
            std::mem::take(&mut detail.tasks)
                .into_iter()
                .partition(|task| !matches!(task.state, TaskState::Done | TaskState::Canceled));
        open.truncate(MILESTONE_GROUP_ROWS);
        closed.truncate(MILESTONE_GROUP_ROWS);
        let left_out = |all: u64, shown: &[TaskSummary]| {
            usize::try_from(all)
                .unwrap_or(usize::MAX)
                .saturating_sub(shown.len())
        };
        let more_open = left_out(detail.counts.open(), &open);
        let more_closed = left_out(detail.counts.closed, &closed);
        let scope = RoadmapScope::Milestone(number);
        let staleness = self.staleness();
        let read = self
            .whole_roadmap_read(project, scope, RoadmapLimits::ANSWER, staleness)
            .await?;
        let conflicts = self.milestone_conflicts(project, &open, &read).await;
        let roadmap = build_whole_roadmap(read, scope, RoadmapLimits::ANSWER, staleness);
        let (chain, chain_length, chain_passes_checkpoint) = if roadmap.chain_length > 1 {
            (
                roadmap.chain.iter().map(|step| step.number).collect(),
                roadmap.chain_length,
                roadmap.chain_passes_checkpoint,
            )
        } else {
            (Vec::new(), 0, false)
        };

        Ok(MilestoneRead {
            blocked: roadmap.counts.map_or(0, |counts| counts.blocked),
            chain,
            chain_length,
            chain_passes_checkpoint,
            closed,
            conflicts,
            detail,
            more_closed,
            more_open,
            open,
            parallel: roadmap.parallel,
            read_at_ms,
        })
    }

    /// Creates an open milestone titled, with the goal and the acceptance
    /// criteria of `text`, depending on the milestones `depends_on` names,
    /// placed according to `(before, after)`, in `project` as `caller`.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn create_milestone(
        &self,
        project: &ProjectAccess,
        caller: &Account,
        (title, goal, criteria): (&str, &str, &[String]),
        depends_on: &[u64],
        placement: (Option<u64>, Option<u64>),
    ) -> Result<model::Milestone, SyncError> {
        let milestone =
            self.new_milestone(caller, (title, goal, criteria), depends_on, placement)?;
        let created = self.store.create_milestone(project, milestone).await?;

        Ok(created.to_api())
    }

    /// Returns the milestone [`SyncService::create_milestone`] creates for
    /// the same arguments, and the owner's accept of a proposal, which
    /// creates one the same way.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] for a title, goal, or criteria outside
    /// their limits and for a placement that names both neighbors or none
    /// that exists.
    fn new_milestone(
        &self,
        caller: &Account,
        (title, goal, criteria): (&str, &str, &[String]),
        depends_on: &[u64],
        (before, after): (Option<u64>, Option<u64>),
    ) -> Result<NewMilestone, Refusal> {
        Ok(NewMilestone {
            at_ms: self.clock.now_ms(),
            creator: caller.clone(),
            depends_on: depends_on.to_vec(),
            draft: MilestoneDraft::new(title, goal)?.with_criteria(criteria)?,
            placement: milestone::plan_placement(before, after)?,
        })
    }

    /// Changes what milestone `number` depends on by `change`, as `caller`
    /// with the `session` label, and returns the milestone with what it
    /// depends on and what depends on it, without tasks or events.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] naming `add` or `remove` when the change
    /// names no milestone at all, and every refusal of the store's change.
    pub async fn edit_milestone_dependencies(
        &self,
        project: &ProjectAccess,
        caller: &Account,
        number: u64,
        (change, session): (DependencyChange, Option<&str>),
    ) -> Result<MilestoneDetail, SyncError> {
        if change.add.is_empty() && change.remove.is_empty() {
            return Err(Refusal::invalid("add or remove must name at least one milestone").into());
        }
        let session = claim::session_label(session)?;
        self.store
            .change_milestone_dependencies(
                project,
                number,
                change,
                caller,
                session,
                self.clock.now_ms(),
            )
            .await?;

        self.milestone_detail(
            project,
            number,
            MilestoneLimits {
                events: 0,
                tasks: 0,
                closed_tasks: 0,
            },
        )
        .await
    }

    /// Replaces the `title`, the `goal`, the acceptance criteria, or
    /// several, of open milestone `number` as `caller`.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn edit_milestone(
        &self,
        project: &ProjectAccess,
        caller: &Account,
        number: u64,
        text: (Option<&str>, Option<&str>, Option<&[String]>),
    ) -> Result<model::Milestone, SyncError> {
        let edit = MilestoneEdit::new(text)?;
        let edited = self
            .store
            .edit_milestone(project, number, edit, caller, self.clock.now_ms())
            .await?;

        Ok(edited.to_api())
    }

    /// Moves open milestone `number` of `project` before or after another open
    /// milestone as `caller` with `session`, returning the moved milestone and
    /// the project's open milestones in ranked position order.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn move_milestone(
        &self,
        project: &ProjectAccess,
        caller: &Account,
        number: u64,
        (before, after): (Option<u64>, Option<u64>),
        session: Option<&str>,
    ) -> Result<(model::Milestone, Vec<model::Milestone>), SyncError> {
        let placement = milestone::require_placement(before, after)?;
        let session = claim::session_label(session)?;
        let moved = self
            .store
            .move_milestone(
                project,
                number,
                placement,
                caller,
                session,
                self.clock.now_ms(),
            )
            .await?;
        let mut open: Vec<Milestone> = self
            .store
            .milestones(project)
            .await?
            .into_iter()
            .filter(Milestone::is_open)
            .collect();
        open.sort_by_key(|milestone| milestone.position);

        Ok((moved.to_api(), open.iter().map(Milestone::to_api).collect()))
    }

    /// Closes open milestone `number` as `status` as `caller`, confirming
    /// its acceptance criteria when `criteria_met` names each of them.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn close_milestone(
        &self,
        project: &ProjectAccess,
        caller: &Account,
        number: u64,
        status: MilestoneStatus,
        criteria_met: Option<&[u64]>,
    ) -> Result<model::Milestone, SyncError> {
        let closed = self
            .store
            .close_milestone(
                project,
                number,
                (status, criteria_met),
                caller,
                self.clock.now_ms(),
            )
            .await?;

        Ok(closed.to_api())
    }

    /// Opens closed milestone `number` again as `caller`.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn reopen_milestone(
        &self,
        project: &ProjectAccess,
        caller: &Account,
        number: u64,
    ) -> Result<model::Milestone, SyncError> {
        let reopened = self
            .store
            .reopen_milestone(project, number, caller, self.clock.now_ms())
            .await?;

        Ok(reopened.to_api())
    }

    /// Files task `number` under the open milestone `milestone` as `caller`,
    /// and returns the task with its milestone.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn set_task_milestone(
        &self,
        project: &ProjectAccess,
        caller: &Account,
        number: u64,
        milestone: u64,
    ) -> Result<TaskDetail, SyncError> {
        self.store
            .set_task_milestone(project, number, milestone, caller, self.clock.now_ms())
            .await?;

        self.detail(project, number, Some(0)).await
    }

    /// Returns the project's tasks of `kind`, or of every kind, that match
    /// `query` in `scope`, by its words and by its meaning. A query that no
    /// model embedded within [`QUERY_TIME_LIMIT`], because none is on, it is
    /// loading, busy, or failing, ranks by its words alone, and the answer
    /// says why.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn search(
        &self,
        project: &ProjectAccess,
        query: &str,
        (scope, kind, repository): (Scope, Option<model::TaskKind>, Option<&str>),
        limit: Option<u64>,
    ) -> Result<Timed<SearchAnswer>, SyncError> {
        let repository = repository
            .map(crate::domain::repository::check)
            .transpose()?;
        let mut search = SearchQuery {
            kind,
            repository,
            ..SearchQuery::new(query, scope, limit)?
        };
        let word_match_only = match self.queries.embed(query).await {
            Ok(semantic) => {
                search.semantic = Some(semantic);
                None
            }
            Err(unavailable) => {
                if matches!(unavailable, Unavailable::TimedOut | Unavailable::Failed) {
                    tracing::warn!(reason = unavailable.reason(), "search ranked by word match");
                }
                Some(unavailable)
            }
        };
        let staleness = self.staleness();
        let searched = self.store.search(project, &search).await?;
        // A store that cannot say which matches a review filed leaves the mark
        // out.
        let filed = if searched.found.is_empty() {
            None
        } else {
            self.store.review_found(project, None).await.ok()
        };
        let filed_from = |number: u64| {
            filed
                .as_ref()?
                .found
                .iter()
                .find(|task| task.number == number)
                .map(|task| FiledFrom {
                    lens: task.lens,
                    severity: task.severity,
                })
        };

        Ok(Timed {
            read_at_ms: staleness.now_ms,
            value: SearchAnswer {
                hits: searched
                    .found
                    .iter()
                    .map(|found| SearchHit {
                        brief_line: text::first_line(&found.entry.task.brief).to_owned(),
                        close: found.close,
                        filed_from: filed_from(found.entry.task.number),
                        findings_line: found
                            .entry
                            .task
                            .spike_outcome
                            .and(found.entry.task.summary.as_deref())
                            .map(|findings| text::first_line(findings).to_owned()),
                        in_title: found.in_title,
                        matched: found.matched,
                        task: found.entry.to_summary(staleness),
                        words: searched.words,
                    })
                    .collect(),
                word_match_only,
            },
        })
    }

    /// Returns task `number` with its latest [`TASK_EVENTS`] events and its
    /// times over its whole history.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn task(
        &self,
        project: &ProjectAccess,
        number: u64,
    ) -> Result<Timed<TaskRead>, SyncError> {
        let read_at_ms = self.clock.now_ms();
        let view = self.store.task(project, number, Some(TASK_EVENTS)).await?;
        let timing = view.timing(read_at_ms);
        let decisions = self.task_decisions(project, &view.entry.task).await?;
        let detail = self.detail_of(project, view).await?;
        let detail = self.with_usage(project, detail).await?;

        Ok(Timed {
            read_at_ms,
            value: TaskRead {
                decisions,
                detail,
                timing,
            },
        })
    }

    /// Returns the live decisions that agents made on `task`, which a claim
    /// just took. The claim committed and its `claim_id` is answered once, so
    /// a store that does not answer leaves them out instead of failing;
    /// [`SyncService::task`] reads them again.
    async fn claimed_decisions(&self, project: &ProjectAccess, task: &task::Task) -> TaskDecisions {
        self.task_decisions(project, task)
            .await
            .unwrap_or_else(|_| {
                tracing::warn!("a claim's decisions are left out: the store did not answer");

                TaskDecisions::default()
            })
    }

    /// Returns what was decided on `task`: the live decisions of agents, and
    /// what a person answered and changed.
    async fn task_decisions(
        &self,
        project: &ProjectAccess,
        task: &task::Task,
    ) -> Result<TaskDecisions, SyncError> {
        let records = self
            .store
            .decision_records(project, DecisionQuery::about(task.number))
            .await?;
        let changes = decision_change::changes(&records);
        let recorded = task
            .human_input_recorded
            .as_ref()
            .filter(|recorded| recorded.topic.is_none());
        let answer = recorded.and_then(|recorded| {
            records
                .iter()
                .find(|record| {
                    record.basis == DecisionBasis::Person
                        && (record.at_ms, &record.choice) == (recorded.at_ms, &recorded.text)
                })
                .cloned()
        });
        let (mut settling, mut others): (Vec<_>, Vec<_>) = records
            .into_iter()
            .filter(|record| record.basis == DecisionBasis::Agent && record.ended_seq.is_none())
            .partition(|decision| Some(decision.seq) == task.decided_seq);
        let more = others.len().saturating_sub(TASK_DECISIONS);
        others.truncate(TASK_DECISIONS);

        Ok(TaskDecisions {
            answer,
            changes,
            more,
            others,
            settling: settling.pop(),
        })
    }

    /// Takes `report` of one source of task `number`'s usage from `caller`, in
    /// place of the source's earlier one, whatever the task's state and
    /// whoever holds it.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn report_usage(
        &self,
        project: &ProjectAccess,
        caller: &Account,
        number: u64,
        report: UsageReport,
    ) -> Result<UsageChange, SyncError> {
        self.store
            .report_usage(project, number, report, caller, self.clock.now_ms())
            .await
    }

    /// Removes the report of `source` on task `number` as `caller`: its own,
    /// or, for the project's owner, the one of the account whose login is
    /// `reporter`, with or without a leading `@`. Removing a report that is not
    /// there changes nothing.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: `NotOwner` for another account's `reporter`
    /// unless the owner asks, whether or not it reported, another refusal by
    /// the store, or an internal failure of the store.
    pub async fn remove_usage(
        &self,
        project: &ProjectAccess,
        caller: &Account,
        number: u64,
        (reporter, source): (&str, &str),
    ) -> Result<UsageChange, SyncError> {
        let reporter = reporter.strip_prefix('@').unwrap_or(reporter);
        let account = if same_login(reporter, &caller.github_login) {
            caller.github_id
        } else {
            let held = self.store.task_usage(project, number).await?;

            usage::reporter(&held, source, reporter).unwrap_or(NO_ACCOUNT)
        };

        self.store
            .remove_usage(project, number, (account, source))
            .await
    }

    /// Creates the task `request` asks for as `caller`, behind the duplicate
    /// guard, and claims it when asked to.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn create_task(
        &self,
        project: &ProjectAccess,
        caller: &Account,
        request: &TaskRequest,
    ) -> Result<CreatedTask, SyncError> {
        task::require_criteria(request.kind, &request.acceptance_criteria)?;
        task::require_human_input(request.kind, request.human_input.as_ref())?;
        let draft = Draft::new(&request.title, &request.brief, request.milestone)?
            .with_criteria(&request.acceptance_criteria)?
            .with_human_input(request.human_input.as_ref())?;
        task::check_claimable(request.claim, draft.human_input.as_ref())?;
        claim::check_worker_claims(request.claim, request.worker.as_deref())?;
        let staleness = self.staleness();
        let (claim, claim_id) = if request.claim {
            let (claim, claim_id) =
                self.claim_request(caller, request.session.as_deref(), staleness, false)?;

            (
                Some(claim.for_worker(request.worker.as_deref())),
                Some(claim_id),
            )
        } else {
            (None, None)
        };
        let task = NewTask {
            body: None,
            claim,
            creator: caller.clone(),
            depends_on: request.depends_on.clone(),
            draft,
            follows_up: request.follows_up,
            guard: Some(request.not_duplicates.clone()),
            kind: task::check_filing(
                request.kind,
                request.found_in.as_ref(),
                &request.spike,
                (&request.acceptance_criteria, request.human_input.as_ref()),
            )?,
            links: link::new_links(&request.links)?,
            repository: request.repository.clone(),
            session: claim::session_label(request.session.as_deref())?,
            staleness,
        };
        let milestones = if request.claim {
            self.milestones_before(project).await
        } else {
            Vec::new()
        };
        let Costed {
            costs,
            value: entry,
        } = self.store.create_task(project, task).await?;
        self.embedding_wake.notify_one();
        let mut settled = BTreeSet::from_iter(request.not_duplicates.iter().copied());
        settled.extend(&request.depends_on);
        settled.extend(request.follows_up);
        let mut related = self
            .related(
                project,
                vec![Settled {
                    call: BTreeSet::new(),
                    entry: &entry,
                    excluded: settled,
                }],
            )
            .await;
        let dependencies = if request.depends_on.is_empty() {
            Vec::new()
        } else {
            let view = self.store.task(project, entry.task.number, Some(0)).await?;

            summaries(&view.dependencies, staleness)
        };
        let listing = related.pop().unwrap_or_default();
        let others_started = self
            .others_started(project, &milestones, entry.task.milestone)
            .await;

        Ok(CreatedTask {
            claim_id,
            costs,
            dependencies,
            others_started,
            person_findings: Findings::new(
                &request.acceptance_criteria,
                request.human_input.as_ref(),
            ),
            prior_findings: listing.prior,
            related: listing.related,
            task: entry.to_summary(staleness),
            unchecked: listing.unchecked,
        })
    }

    /// Creates the tasks of `planned` as `caller`, in order and all or
    /// none, each behind its own duplicate guard and unclaimed, and answers
    /// each with what it depends on.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] naming `tasks` for an empty call or one
    /// of more than [`CREATE_TASKS_MAX`] tasks, naming a task's position for
    /// a value outside its limits, and naming both positions of two tasks
    /// with one title, and every refusal of the store's creation.
    pub async fn create_tasks(
        &self,
        project: &ProjectAccess,
        caller: &Account,
        planned: &[PlannedRequest],
    ) -> Result<Vec<CreatedTask>, SyncError> {
        let staleness = self.staleness();
        let tasks = Self::plan_tasks(caller, planned, staleness)?;
        let Costed {
            costs,
            value: entries,
        } = self.store.create_tasks(project, tasks).await?;
        self.embedding_wake.notify_one();
        let mut related = self
            .related(project, settled_call(&entries, planned))
            .await
            .into_iter();
        let mut created = Vec::with_capacity(entries.len());
        for (entry, item) in entries.into_iter().zip(planned) {
            let dependencies =
                if item.request.depends_on.is_empty() && item.depends_on_new.is_empty() {
                    Vec::new()
                } else {
                    let view = self.store.task(project, entry.task.number, Some(0)).await?;

                    summaries(&view.dependencies, staleness)
                };
            let listing = related.next().unwrap_or_default();
            created.push(CreatedTask {
                claim_id: None,
                costs: costs
                    .iter()
                    .filter(|cost| cost.edge().task == entry.task.number)
                    .copied()
                    .collect(),
                dependencies,
                others_started: StartedMilestones::default(),
                person_findings: Findings::new(
                    &item.request.acceptance_criteria,
                    item.request.human_input.as_ref(),
                ),
                prior_findings: listing.prior,
                related: listing.related,
                task: entry.to_summary(staleness),
                unchecked: listing.unchecked,
            });
        }

        Ok(created)
    }

    /// Returns the tasks of the call `planned` as
    /// [`SyncService::create_tasks`] creates them as `caller`, unclaimed,
    /// each behind its own duplicate guard, and the owner's accept of a
    /// proposal, which creates its tasks the same way.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] naming `tasks` for an empty call or one
    /// of more than [`CREATE_TASKS_MAX`] tasks, naming a task's position for
    /// a value outside its limits, and naming both positions of two tasks
    /// with one title.
    fn plan_tasks(
        caller: &Account,
        planned: &[PlannedRequest],
        staleness: Staleness,
    ) -> Result<Vec<PlannedTask>, SyncError> {
        if planned.is_empty() || planned.len() > CREATE_TASKS_MAX {
            return Err(Refusal::invalid(format!(
                "tasks must name 1 to {CREATE_TASKS_MAX} tasks; file a larger plan in its order \
                 across calls"
            ))
            .into());
        }
        let mut tasks = Vec::with_capacity(planned.len());
        for (item, position) in planned.iter().zip(1..) {
            let request = &item.request;
            let at = |refusal: Refusal| refusal.at(position);
            task::require_criteria(request.kind, &request.acceptance_criteria).map_err(at)?;
            task::require_human_input(request.kind, request.human_input.as_ref()).map_err(at)?;
            tasks.push(PlannedTask {
                depends_on_new: item.depends_on_new.clone(),
                task: NewTask {
                    body: None,
                    claim: None,
                    creator: caller.clone(),
                    depends_on: request.depends_on.clone(),
                    draft: Draft::new(&request.title, &request.brief, request.milestone)
                        .and_then(|draft| draft.with_criteria(&request.acceptance_criteria))
                        .and_then(|draft| draft.with_human_input(request.human_input.as_ref()))
                        .map_err(at)?,
                    follows_up: request.follows_up,
                    guard: Some(request.not_duplicates.clone()),
                    kind: task::check_filing(
                        request.kind,
                        request.found_in.as_ref(),
                        &request.spike,
                        (&request.acceptance_criteria, request.human_input.as_ref()),
                    )
                    .map_err(at)?,
                    links: link::new_links(&request.links).map_err(at)?,
                    repository: request.repository.clone(),
                    session: claim::session_label(request.session.as_deref())?,
                    staleness,
                },
            });
        }
        let titles: Vec<&str> = tasks
            .iter()
            .map(|planned| planned.task.draft.title.as_str())
            .collect();
        guard::check_siblings(&titles)?;

        Ok(tasks)
    }

    /// Returns, for each of `created`, the open tasks of the project that no
    /// dependency orders with it and whose idea may conflict with its, as
    /// [`related::possibly_related`] picks them, and how many were compared
    /// by title alone. It runs after the creation committed, outside the
    /// project's lock, and is never a reason to fail it: the texts share the
    /// query time limit, a model that is off, loading, busy, slow, or failing
    /// leaves titles alone to compare, and open dependencies that cannot be
    /// read leave out only what the request settled and the rest of the
    /// call.
    async fn related(
        &self,
        project: &ProjectAccess,
        created: Vec<Settled<'_>>,
    ) -> Vec<related::Listing> {
        let texts: Vec<String> = created
            .iter()
            .map(|settled| {
                Source {
                    acceptance_criteria: settled.entry.task.acceptance_criteria.clone(),
                    brief: settled.entry.task.brief.clone(),
                    summary: None,
                    title: settled.entry.task.title.clone(),
                }
                .text()
            })
            .collect();
        let vectors = self.queries.embed_all(&texts).await;
        if vectors
            .iter()
            .any(|vector| matches!(vector, Err(Unavailable::TimedOut | Unavailable::Failed)))
        {
            tracing::warn!("possibly related tasks compared by title: the model did not answer");
        }
        let neighbors = self.neighbors(project, &created, &vectors).await;

        created
            .into_iter()
            .zip(&vectors)
            .map(|(settled, vector)| {
                neighbors.list(
                    settled,
                    vector.as_ref().ok().map(|semantic| &semantic.vector[..]),
                )
            })
            .collect()
    }

    /// Reads the open tasks that `created`, with their `vectors`, are
    /// listed against: each with its vector of the model, if the store
    /// answers, where a task of the call has its own vector, and the
    /// dependencies between them, if the store answers.
    async fn neighbors(
        &self,
        project: &ProjectAccess,
        created: &[Settled<'_>],
        vectors: &[Result<Semantic, Unavailable>],
    ) -> Neighbors {
        let model = vectors
            .iter()
            .find_map(|vector| vector.as_ref().ok().map(|semantic| semantic.model.as_str()));
        let embedded = match model {
            Some(model) => self.store.open_embeddings(project, model).await.ok(),
            None => None,
        };
        if model.is_some() && embedded.is_none() {
            tracing::warn!("possibly related tasks compared by title: the store did not answer");
        }
        let call = created
            .iter()
            .zip(vectors)
            .filter_map(|(settled, vector)| {
                let semantic = vector.as_ref().ok()?;

                Some((settled.entry.task.number, semantic.vector.clone()))
            })
            .collect();
        let overview = self
            .store
            .overview(project, 0, 0, self.staleness())
            .await
            .ok();
        if overview.is_none() {
            tracing::warn!("possibly related tasks leave out the whole call: no open dependencies");
        }

        let finished = self.store.finished_spikes(project, model).await.ok();
        if finished.is_none() {
            tracing::warn!("prior findings are left out: the store did not answer");
        }
        let found = self.store.review_found(project, model).await.ok();
        if found.is_none() {
            tracing::warn!("earlier review findings are left out: the store did not answer");
        }

        Neighbors::new(
            overview,
            embedded,
            call,
            (finished.unwrap_or_default(), found.unwrap_or_default()),
        )
    }

    /// Changes what task `number` depends on by `change` as `caller`,
    /// labeled `session`, and returns the task with what it now depends on
    /// and what the added dependencies cost.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] naming `add` or `remove` when the change
    /// names no task at all, and every refusal of the store's change.
    pub async fn edit_task_dependencies(
        &self,
        project: &ProjectAccess,
        caller: &Account,
        number: u64,
        (change, session): (DependencyChange, Option<&str>),
    ) -> Result<EditedDependencies, SyncError> {
        if change.add.is_empty() && change.remove.is_empty() {
            return Err(Refusal::invalid("add or remove must name at least one task").into());
        }
        let session = claim::session_label(session)?;
        let changed = self
            .store
            .change_task_dependencies(
                project,
                number,
                change,
                caller,
                session,
                self.clock.now_ms(),
            )
            .await?;

        Ok(EditedDependencies {
            costs: changed.costs,
            detail: self.detail(project, number, Some(0)).await?,
        })
    }

    /// Claims task `number` for `caller`'s session labeled `session`, for
    /// its worker `worker` when it names one, ending a live claim when
    /// `takeover` asks for it and the rules allow it.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, `Invalid`
    /// naming `worker` among them, or an internal failure of the store.
    pub async fn claim_task(
        &self,
        project: &ProjectAccess,
        caller: &Account,
        number: u64,
        session: Option<&str>,
        takeover: bool,
        worker: Option<&str>,
    ) -> Result<GrantedClaim, SyncError> {
        let staleness = self.staleness();
        let (request, claim_id) = self.claim_request(caller, session, staleness, takeover)?;
        let request = request.for_worker(worker);
        let milestones = self.milestones_before(project).await;
        let claimed = self.store.claim_task(project, number, request).await?;
        let detail = self.detail(project, number, Some(0)).await?;
        let others_started = self
            .others_started(project, &milestones, claimed.entry.task.milestone)
            .await;
        let decisions = self.claimed_decisions(project, &claimed.entry.task).await;
        let earlier = match claimed.entry.task.open_question() {
            Some(question) => self.earlier_decisions(project, number, question).await,
            None => Vec::new(),
        };

        Ok(GrantedClaim {
            claim_id,
            decisions,
            earlier,
            others_started,
            passed: claimed.passed,
            released: claimed.released,
            replaced: claimed.replaced.as_ref().map(|hold| hold.to_api(staleness)),
            task: claimed.entry.to_summary(staleness),
            waits_on: unmet_dependencies(detail.dependencies),
        })
    }

    /// Returns the milestones of `project` before a claim, which
    /// [`SyncService::others_started`] tells its first claim by; none when
    /// the store does not answer, since the claim itself must not fail for a
    /// reminder.
    async fn milestones_before(&self, project: &ProjectAccess) -> Vec<Milestone> {
        self.store.milestones(project).await.unwrap_or_default()
    }

    /// Returns the started milestones besides `milestone` when a claim was
    /// its first: when `before`, the milestones read before the claim, holds
    /// it as not started. Any other claim gets none.
    async fn others_started(
        &self,
        project: &ProjectAccess,
        before: &[Milestone],
        milestone: u64,
    ) -> StartedMilestones {
        if started::is_first_claim(before, milestone) {
            self.started_milestones(project, milestone).await
        } else {
            StartedMilestones::default()
        }
    }

    /// Returns the open milestones of `project` besides `besides` that are
    /// started and have a task that can start now, as [`started::others`]
    /// picks them. They are a reminder that follows a write that committed,
    /// so a store that does not answer leaves them out instead of failing.
    pub async fn started_milestones(
        &self,
        project: &ProjectAccess,
        besides: u64,
    ) -> StartedMilestones {
        let staleness = self.staleness();
        let Ok(overview) = self.store.overview(project, 0, 0, staleness).await else {
            tracing::warn!("started milestones are left out: the store did not answer");

            return StartedMilestones::default();
        };
        let groups = open_groups(&overview, staleness, None);
        let mut can_start: BTreeMap<u64, u64> = BTreeMap::new();
        for task in groups.ready.iter().chain(&groups.ready_to_plan) {
            *can_start.entry(task.milestone).or_default() += 1;
        }

        started::others(
            overview.milestones.iter().map(|entry| {
                let number = entry.milestone.number;

                (
                    &entry.milestone,
                    counts_api(entry.counts).open(),
                    can_start.get(&number).copied().unwrap_or_default(),
                )
            }),
            besides,
        )
    }

    /// Adds a note to task `number` with the claim `claim_id`, and returns the
    /// event's `seq`, what the note did to the claim's mark, the time box it
    /// found passed, and whether it names a pull request while the task links
    /// none. `note` is its text and, when the note changes until when the claim
    /// is held on purpose, that time, as [`Note::with_held_until`] reads it.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn add_note(
        &self,
        project: &ProjectAccess,
        caller: &Account,
        number: u64,
        claim_id: &str,
        (note, held_until): (&str, Option<&str>),
    ) -> Result<NoteAdded, SyncError> {
        let now_ms = self.clock.now_ms();
        let note = Note::with_held_until(note, held_until, now_ms)?;
        let held = note.held;
        // Read before the write, so that a failed read leaves no note behind
        // that a retry would add again.
        let unlinked_pull_request = link::names_pull_request(&note.text) && {
            let view = self.store.task(project, number, Some(0)).await?;

            ag_sync_types::link::pull_request(&view.links).is_none()
        };
        let noted = self
            .store
            .add_note(project, number, claim_proof(claim_id), caller, note, now_ms)
            .await?;

        Ok(NoteAdded {
            held,
            passed: noted.passed,
            seq: noted.seq,
            unlinked_pull_request,
        })
    }

    /// Records `decision` on task `number` with the claim `claim_id`, as the
    /// choice of the agent that holds it, and returns it as the project keeps
    /// it, with the earlier decisions on similar questions. `topic` is what the
    /// agent says the question is about: one that a
    /// person always answers refuses the decision, whatever topic the task's
    /// forecast names.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn record_decision(
        &self,
        project: &ProjectAccess,
        caller: &Account,
        number: u64,
        claim_id: &str,
        (decision, topic): (AgentDecision, Option<Topic>),
    ) -> Result<RecordedDecision, SyncError> {
        decision_record::check_topic(topic)?;
        let decision = self
            .store
            .record_agent_decision(
                project,
                number,
                claim_proof(claim_id),
                decision,
                caller,
                self.clock.now_ms(),
            )
            .await?;
        self.embedding_wake.notify_one();
        let earlier = self
            .earlier_decisions(project, number, &decision.question)
            .await;

        Ok(RecordedDecision { decision, earlier })
    }

    /// Returns the live decisions of `project` whose question is similar to
    /// `question` of task `task`, as [`earlier_decision::similar`] picks them,
    /// without the task's own. It runs after a claim or a decision committed
    /// and never fails it: a store that does not answer leaves the list out,
    /// and a model that is off, loading, busy, slow, or failing leaves shared
    /// words to compare. The model embeds the question only when there is a
    /// decision to compare it with.
    async fn earlier_decisions(
        &self,
        project: &ProjectAccess,
        task: u64,
        question: &str,
    ) -> Vec<DecisionRecord> {
        let model = self.queries.model().ok();
        let query = EarlierQuery::new(task, model.as_deref(), self.clock.now_ms());
        let Ok(compared) = self.store.earlier_decisions(project, query).await else {
            tracing::warn!("earlier decisions are left out: the store did not answer");

            return Vec::new();
        };
        if compared.is_empty() {
            return Vec::new();
        }
        let embedded = self.queries.embed(question).await;
        if matches!(embedded, Err(Unavailable::TimedOut | Unavailable::Failed)) {
            tracing::warn!("earlier decisions compared by words: the model did not answer");
        }
        let vector = embedded.ok().map(|semantic| semantic.vector);

        earlier_decision::similar(question, vector.as_deref(), compared)
    }

    /// Finishes task `number` with the claim `claim_id`, and says what it
    /// left: the tasks that depend on it that are now ready to take, of the
    /// first [`TASK_DEPENDENTS`](ag_sync_types::limit::TASK_DEPENDENTS), and
    /// the tasks it depends on that were still open. Naming each of its
    /// acceptance criteria in `criteria_met` confirms them. A spike is
    /// finished with the outcome of its experiment, the last of `finish`,
    /// which no other kind takes.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn finish_task(
        &self,
        project: &ProjectAccess,
        caller: &Account,
        number: u64,
        claim_id: &str,
        finish: (&str, Option<&str>, bool, Option<SpikeOutcome>),
        criteria_met: Option<&[u64]>,
    ) -> Result<FinishedWork, SyncError> {
        self.finish_reviewed(
            project,
            caller,
            number,
            claim_id,
            finish,
            (criteria_met, None, false),
        )
        .await
    }

    /// Finishes task `number` as [`Self::finish_task`] does, and for a
    /// review with `review`, what it found: the report it needs, which no
    /// other kind takes. Finishing a review stores its record, and each of
    /// its proposals becomes a decision of the project's owner. A task on which
    /// a person changed what an agent decided is finished only with
    /// `work_follows_change`.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn finish_reviewed(
        &self,
        project: &ProjectAccess,
        caller: &Account,
        number: u64,
        claim_id: &str,
        finish: (&str, Option<&str>, bool, Option<SpikeOutcome>),
        (criteria_met, review, work_follows_change): (Option<&[u64]>, Option<Report>, bool),
    ) -> Result<FinishedWork, SyncError> {
        let (summary, result_url, nothing_needed, outcome) = finish;
        let finish = Finish {
            nothing_needed,
            criteria_met: criteria_met.map(<[u64]>::to_vec),
            work_follows_change,
            ..Finish::new(summary, result_url)?
                .with_outcome(outcome)
                .with_review(review)
        };
        let now_ms = self.clock.now_ms();
        let closed = self
            .store
            .finish_task(
                project,
                number,
                claim_proof(claim_id),
                caller,
                finish,
                now_ms,
            )
            .await?;
        self.embedding_wake.notify_one();
        let followed = if work_follows_change {
            decision_change::changes(
                &self
                    .store
                    .decision_records(project, DecisionQuery::about(number))
                    .await?,
            )
        } else {
            Vec::new()
        };
        let detail = self.detail(project, number, Some(0)).await?;
        let dependents = detail.dependents.unwrap_or_default();
        let (produced, open_dependents) = if detail.task.kind == model::TaskKind::Spike {
            (detail.follow_ups.unwrap_or_default(), Vec::new())
        } else if detail.task.kind == model::TaskKind::Checkpoint {
            (
                detail.follow_ups.unwrap_or_default(),
                dependents
                    .iter()
                    .filter(|dependent| {
                        !matches!(dependent.state, TaskState::Done | TaskState::Canceled)
                    })
                    .cloned()
                    .collect(),
            )
        } else {
            (Vec::new(), Vec::new())
        };

        let review = match detail.task.review {
            Some(kept) => self
                .store
                .review_records(project, kept.lens, 1)
                .await?
                .into_iter()
                .find(|record| record.task == Some(number)),
            None => None,
        };

        Ok(FinishedWork {
            followed,
            dependents: open_dependents,
            produced,
            review,
            ready: dependents
                .into_iter()
                .filter(|dependent| {
                    dependent.state == TaskState::Unclaimed && waits_on_nothing(dependent)
                })
                .collect(),
            settled: closed.settled.as_ref().map(SettledMilestone::of),
            still_open: unmet_dependencies(detail.dependencies),
            task: detail.task,
        })
    }

    /// Finishes, or leaves a note on, each open task that links
    /// `pull_request`, as [`ClosedPullRequest::decide`] says, and counts what
    /// it did. It is for a host that receives the events of pull requests:
    /// without one, nothing calls it and an agent finishes its own tasks.
    ///
    /// It reaches only the projects that list the pull request's repository
    /// and whose owner is one of `accounts`, so the host names there the
    /// accounts the event speaks for. The event may come more than once, and
    /// may be sent again after a failure: a task already finished or noted
    /// is left alone. It wakes the workers its changes concern, so the host
    /// need not call [`Self::wake_notices`].
    ///
    /// # Errors
    ///
    /// Returns the internal failure of the store, with the tasks before it
    /// already changed.
    pub async fn pull_request_closed(
        &self,
        pull_request: &ClosedPullRequest,
        accounts: &[u64],
    ) -> Result<AppliedCounts, SyncError> {
        let linked = self.store.linked_tasks(pull_request, accounts).await?;

        self.apply_pull_request(pull_request, linked).await
    }

    /// Applies `pull_request` to each task of `linked`, waking the embedder
    /// after a finish and the notice workers after any change. A project
    /// handed to another owner since the read counts its task as unchanged.
    async fn apply_pull_request(
        &self,
        pull_request: &ClosedPullRequest,
        linked: Vec<LinkedTask>,
    ) -> Result<AppliedCounts, SyncError> {
        let mut counts = AppliedCounts::default();
        for LinkedTask { number, project } in linked {
            let access = ProjectAccess {
                member: project.owner,
                project,
            };
            let applied = match self
                .store
                .apply_pull_request(&access, number, pull_request, self.clock.now_ms())
                .await
            {
                Err(SyncError::Refused(Refusal::ProjectNotFound)) => Applied::Unchanged,
                answered => answered?,
            };
            counts.count(applied);
            if applied == Applied::Finished {
                self.embedding_wake.notify_one();
            }
            if applied != Applied::Unchanged {
                self.wake_notices();
            }
        }

        Ok(counts)
    }

    /// Ends the claim `claim_id` on task `number` without finishing, with
    /// an optional `note` on where the work stopped.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn release_task(
        &self,
        project: &ProjectAccess,
        caller: &Account,
        number: u64,
        claim_id: &str,
        note: Option<&str>,
    ) -> Result<TaskSummary, SyncError> {
        let note = note
            .map(|note| text::text("note", note, 0, NOTE_MAX_CHARS))
            .transpose()?
            .filter(|note| !note.is_empty());
        let releaser = Releaser::Holder {
            note,
            proof: claim_proof(claim_id),
        };
        let entry = self
            .store
            .release_task(project, number, releaser, caller, self.clock.now_ms())
            .await?;

        Ok(entry.to_summary(self.staleness()))
    }

    /// Returns the claims the asking account holds in the project beside task
    /// `handled`, which it just claimed, finished, or released, at most
    /// [`OTHER_CLAIMS_LISTED`] with how many more there are: those of the
    /// session that handled it first, then the stale ones.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn other_claims(
        &self,
        project: &ProjectAccess,
        handled: u64,
    ) -> Result<OtherClaims, SyncError> {
        self.store
            .other_claims(project, handled, self.staleness(), OTHER_CLAIMS_LISTED)
            .await
    }

    /// Returns at most `limit` of the project's events after `after`, and
    /// the latest `seq`.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: a refusal by the rules or the store, or an
    /// internal failure of the store.
    pub async fn changes(
        &self,
        project: &ProjectAccess,
        after: u64,
        limit: Option<u64>,
    ) -> Result<(Vec<model::Event>, u64), SyncError> {
        let limit = search::bounded_limit("limit", limit, DEFAULT_CHANGES, MAX_CHANGES)?;
        let changes = self.store.changes(project, after, limit).await?;

        Ok((
            changes.events.iter().map(Event::to_api).collect(),
            changes.latest_seq,
        ))
    }

    /// Returns the stale threshold in milliseconds.
    pub fn stale_after_ms(&self) -> u64 {
        self.stale_after_ms
    }

    /// Returns the current time with the stale threshold.
    fn staleness(&self) -> Staleness {
        Staleness {
            now_ms: self.clock.now_ms(),
            stale_after_ms: self.stale_after_ms,
        }
    }

    /// Returns `error`, and for a refusal by a `required` forecast, the gated
    /// task with its milestone, which an API's answer carries and
    /// the tools do not need. A task that cannot be read leaves the refusal
    /// as it is.
    async fn with_gated_work(&self, project: &ProjectAccess, error: SyncError) -> SyncError {
        let SyncError::Refused(Refusal::HumanInputRequired(mut gated)) = error else {
            return error;
        };
        let read = self.store.task(project, gated.number, Some(0)).await;
        gated.work = read.ok().map(|view| {
            (
                view.entry.to_summary(self.staleness()),
                view.milestone.to_api(),
            )
        });

        SyncError::Refused(Refusal::HumanInputRequired(gated))
    }

    /// Returns a claim request for `caller`'s session and its new
    /// `claim_id`.
    fn claim_request(
        &self,
        caller: &Account,
        session: Option<&str>,
        staleness: Staleness,
        takeover: bool,
    ) -> Result<(ClaimRequest, String), SyncError> {
        let claim_id = secret::claim_id(self.entropy.as_ref())?;
        let request = ClaimRequest::new(
            caller.clone(),
            SecretHash::of(&claim_id),
            session,
            staleness,
            takeover,
        )?;

        Ok((request, claim_id))
    }

    /// Returns what [`SyncService::detail`] does, with every report of the
    /// task's usage.
    async fn read_detail(
        &self,
        project: &ProjectAccess,
        number: u64,
        event_limit: Option<usize>,
    ) -> Result<TaskDetail, SyncError> {
        let detail = self.detail(project, number, event_limit).await?;

        self.with_usage(project, detail).await
    }

    /// Returns `detail`, read from `project`, with every report of the task's
    /// usage.
    async fn with_usage(
        &self,
        project: &ProjectAccess,
        detail: TaskDetail,
    ) -> Result<TaskDetail, SyncError> {
        let usage = self.store.task_usage(project, detail.task.number).await?;

        Ok(TaskDetail {
            usage: Some(usage),
            ..detail
        })
    }

    /// Returns task `number` of `project` as readers see it, with its
    /// latest `event_limit` events or all of them, and without its usage.
    async fn detail(
        &self,
        project: &ProjectAccess,
        number: u64,
        event_limit: Option<usize>,
    ) -> Result<TaskDetail, SyncError> {
        let view = self.store.task(project, number, event_limit).await?;

        self.detail_of(project, view).await
    }

    /// Returns the task `view` holds, read from `project`, as readers see it,
    /// without its usage.
    async fn detail_of(
        &self,
        project: &ProjectAccess,
        view: TaskView,
    ) -> Result<TaskDetail, SyncError> {
        let staleness = self.staleness();
        let lanes: Vec<LaneMilestone> = self
            .store
            .milestones(project)
            .await?
            .iter()
            .map(domain_roadmap::lane_milestone)
            .collect();
        let waits = ag_sync_types::milestone::waits_on(&lanes);
        let waiting = |entries: &[TaskEntry]| -> Vec<TaskSummary> {
            waiting_summaries(entries, staleness, &view.unmet)
                .into_iter()
                .map(|summary| with_milestone_waits(summary, &waits))
                .collect()
        };

        Ok(TaskDetail {
            dependencies: Some(waiting(&view.dependencies)),
            dependents: Some(waiting(&view.dependents)),
            events: view.events.iter().map(Event::to_api).collect(),
            follow_ups: Some(summaries(&view.follow_ups, staleness)),
            follows_up: view
                .follows_up
                .as_ref()
                .map(|entry| entry.to_summary(staleness)),
            holder: view.entry.hold.as_ref().map(|hold| hold.to_api(staleness)),
            milestone: view.milestone.to_api(),
            more_dependents: view.more_dependents,
            more_follow_ups: view.more_follow_ups,
            task: with_task_milestone_waits(
                model::Task {
                    depends_on: Some(view.depends_on),
                    links: Some(view.links.iter().map(clean_link).collect()),
                    ..view.entry.to_api(staleness)
                },
                &waits,
            ),
            usage: None,
        })
    }

    /// Returns what [`SyncService::milestone_detail`] does, with what all the
    /// milestone's tasks reported of their usage.
    ///
    /// The usage is a second read, as a task's is: a task filed or moved
    /// between the two shows in one of them only, until the next read.
    async fn milestone_detail_with_usage(
        &self,
        project: &ProjectAccess,
        number: u64,
        limits: MilestoneLimits,
    ) -> Result<MilestoneDetail, SyncError> {
        let detail = self.milestone_detail(project, number, limits).await?;
        let usage = self.store.milestone_usage(project, number).await?;

        Ok(MilestoneDetail {
            usage: Some(usage),
            ..detail
        })
    }

    /// Returns milestone `number` of `project` as readers see it, with its
    /// tasks and latest events within `limits`, and without its usage.
    async fn milestone_detail(
        &self,
        project: &ProjectAccess,
        number: u64,
        limits: MilestoneLimits,
    ) -> Result<MilestoneDetail, SyncError> {
        let staleness = self.staleness();
        let view = self
            .store
            .milestone(project, number, limits, staleness)
            .await?;

        let waits: Vec<u64> = view
            .dependencies
            .iter()
            .filter(|dependency| dependency.is_open())
            .map(|dependency| dependency.number)
            .collect();
        let waits = BTreeMap::from([(number, waits)]);

        Ok(MilestoneDetail {
            counts: counts_api(view.entry.counts),
            dependencies: view.dependencies.iter().map(Milestone::to_api).collect(),
            dependents: view.dependents.iter().map(Milestone::to_api).collect(),
            events: view.events.iter().map(Event::to_api).collect(),
            milestone: view.entry.milestone.to_api(),
            more_tasks: view.more_tasks,
            tasks: waiting_summaries(&view.tasks, staleness, &view.unmet)
                .into_iter()
                .map(|summary| with_milestone_waits(summary, &waits))
                .collect(),
            usage: None,
        })
    }
}

/// Returns `counts` as the API answers them.
fn counts_api(counts: Counts) -> TaskCounts {
    TaskCounts {
        canceled: counts.canceled,
        closed: counts.closed,
        done: counts.done,
        in_progress: counts.in_progress,
        stale: counts.stale,
        unclaimed: counts.unclaimed,
    }
}

/// Returns `entry` as a milestone list shows it.
fn milestone_summary(entry: &MilestoneEntry) -> MilestoneSummary {
    MilestoneSummary {
        counts: counts_api(entry.counts),
        milestone: entry.milestone.to_api(),
    }
}

/// Returns `entries`' milestones as the shared milestone rules read them.
fn lane_milestones(entries: &[MilestoneEntry]) -> Vec<LaneMilestone> {
    entries
        .iter()
        .map(|entry| domain_roadmap::lane_milestone(&entry.milestone))
        .collect()
}

/// Returns the open milestones each milestone of `entries` depends on, for
/// those that depend on any.
fn milestone_waits(entries: &[MilestoneEntry]) -> BTreeMap<u64, Vec<u64>> {
    ag_sync_types::milestone::waits_on(&lane_milestones(entries))
}

/// Returns the numbers of the milestones of `entries` that depend on each
/// milestone, ascending, for those that any depends on.
fn needed_by(entries: &[MilestoneEntry]) -> BTreeMap<u64, Vec<u64>> {
    let mut needed: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    for entry in entries {
        for depends_on in &entry.milestone.depends_on {
            needed
                .entry(*depends_on)
                .or_default()
                .push(entry.milestone.number);
        }
    }

    needed
}

/// Returns `summary` saying which open milestones it waits on by `waits`,
/// what each milestone waits on: none for a closed task, and an empty list
/// for an open task whose milestone waits on nothing.
fn with_milestone_waits(summary: TaskSummary, waits: &BTreeMap<u64, Vec<u64>>) -> TaskSummary {
    if matches!(summary.state, TaskState::Done | TaskState::Canceled) {
        return summary;
    }

    TaskSummary {
        waits_on_milestones: Some(waits.get(&summary.milestone).cloned().unwrap_or_default()),
        ..summary
    }
}

/// Returns the whole `task` saying which open milestones it waits on by
/// `waits`, as [`with_milestone_waits`] does for a list row.
fn with_task_milestone_waits(task: model::Task, waits: &BTreeMap<u64, Vec<u64>>) -> model::Task {
    if matches!(task.state, TaskState::Done | TaskState::Canceled) {
        return task;
    }

    model::Task {
        waits_on_milestones: Some(waits.get(&task.milestone).cloned().unwrap_or_default()),
        ..task
    }
}

/// Returns `entries` as list rows.
fn summaries(entries: &[TaskEntry], staleness: Staleness) -> Vec<TaskSummary> {
    entries
        .iter()
        .map(|entry| entry.to_summary(staleness))
        .collect()
}

/// Returns the board of a project's context as `overview` holds it: the tasks
/// `in_progress` and `unclaimed`, the open `milestones`, and the rows of the
/// owner queue with how many it leaves out, without events.
fn context_board(
    (overview, staleness): (&Overview, Staleness),
    (in_progress, unclaimed): (Vec<TaskSummary>, Vec<TaskSummary>),
    milestones: Vec<MilestoneSummary>,
    (owner_queue_more, owner_queue): (u64, Vec<OwnerQueueTask>),
) -> Board {
    Board {
        closed: waiting_summaries(&overview.closed, staleness, &overview.unmet),
        events: Vec::new(),
        in_progress,
        latest_seq: overview.latest_seq,
        milestones,
        owner_queue,
        owner_queue_more,
        project: overview.project.to_api(),
        unclaimed,
    }
}

/// Returns `entries` as list rows that say what each waits on, by
/// `unmet`.
fn waiting_summaries(
    entries: &[TaskEntry],
    staleness: Staleness,
    unmet: &BTreeMap<u64, Unmet>,
) -> Vec<TaskSummary> {
    entries
        .iter()
        .map(|entry| entry.to_waiting_summary(staleness, unmet))
        .collect()
}

/// Returns the limits of a roadmap over every open task that `limits` lets
/// a roadmap read: as many tasks as open tasks.
fn whole_limits(limits: RoadmapLimits) -> RoadmapLimits {
    RoadmapLimits {
        tasks: limits.open_tasks,
        ..limits
    }
}

/// Returns the roadmap of `scope` that `read`, read within
/// [`whole_limits`] of `limits` at `staleness`, holds, folding done work
/// away.
fn build_whole_roadmap(
    read: RoadmapRead,
    scope: RoadmapScope,
    limits: RoadmapLimits,
    staleness: Staleness,
) -> Roadmap {
    roadmap::build(
        read,
        scope,
        Some(DoneWork::Fold),
        whole_limits(limits),
        domain_roadmap::read_time(staleness),
    )
}

/// Returns the graph of the open tasks `open` and what each waits on by
/// `unmet`, which holds every open task the open tasks wait on.
fn open_graph(open: &[TaskEntry], unmet: &BTreeMap<u64, Unmet>) -> OpenGraph {
    OpenGraph {
        edges: unmet
            .iter()
            .flat_map(|(task, unmet)| {
                unmet.waits_on.iter().map(|depends_on| Edge {
                    depends_on: *depends_on,
                    task: *task,
                })
            })
            .collect(),
        tasks: open.iter().map(|entry| entry.task.number).collect(),
    }
}

/// Returns the open tasks of `overview` that are no checkpoint and are deeper
/// than [`PLANNING_HORIZON`], by number, with what each waits on, cut by
/// [`cut_group`], and how many the cut left out.
fn past_horizon(overview: &Overview, staleness: Staleness) -> (Vec<TaskSummary>, usize) {
    let depths = open_graph(&overview.open, &overview.unmet).depths();
    let past: Vec<TaskEntry> = overview
        .open
        .iter()
        .filter(|entry| {
            entry.task.kind != model::TaskKind::Checkpoint
                && depths.get(&entry.task.number).copied().unwrap_or_default() > PLANNING_HORIZON
        })
        .cloned()
        .collect();

    let mut past = waiting_summaries(&past, staleness, &overview.unmet);
    let more = cut_group(&mut past);

    (past, more)
}

/// Returns the ones of `dependencies` that are not done yet.
fn unmet_dependencies(dependencies: Option<Vec<TaskSummary>>) -> Vec<TaskSummary> {
    dependencies
        .unwrap_or_default()
        .into_iter()
        .filter(|dependency| dependency.state != TaskState::Done)
        .collect()
}

/// Returns whether some open task waits on another, so that a roadmap's read
/// derives what each holds up.
fn has_waiting_tasks(unmet: &BTreeMap<u64, Unmet>) -> bool {
    unmet.values().any(|unmet| !unmet.waits_on.is_empty())
}

/// Returns `number` as the count an answer carries.
fn count(number: usize) -> u64 {
    u64::try_from(number).unwrap_or(u64::MAX)
}

/// Returns what each task holds up for the owner queue, from `order`, or
/// `None` for a project with more open tasks than `limits` lets a roadmap
/// read, whose dependencies nothing read. A project with no task that waits
/// on another has none that holds any up.
fn queue_holds_up(
    order: &ReadyOrder,
    open: usize,
    limits: RoadmapLimits,
) -> Option<&BTreeMap<u64, u64>> {
    static NOTHING_WAITS: BTreeMap<u64, u64> = BTreeMap::new();
    if limits.overflows(count(open)) {
        return None;
    }

    match order {
        ReadyOrder::Chain { holds_up, .. } => Some(holds_up),
        ReadyOrder::Number | ReadyOrder::TooMany => Some(&NOTHING_WAITS),
    }
}

/// Returns the rank of every milestone of `overview`, by the shared rule.
fn milestone_ranks(overview: &Overview) -> BTreeMap<u64, MilestoneRank> {
    ag_sync_types::milestone::ranks(&lane_milestones(&overview.milestones))
}

/// Returns the rank of milestone `number` in `ranks`; one they lack counts
/// last.
fn rank_of(ranks: &BTreeMap<u64, MilestoneRank>, number: u64) -> MilestoneRank {
    ranks.get(&number).copied().unwrap_or(MilestoneRank::LAST)
}

/// Returns the runway of the project `overview` reads, from the effective
/// positions of its milestones.
pub fn runway_of(overview: &Overview) -> Runway {
    queue_runway(overview, &milestone_ranks(overview))
}

/// Returns the forecast, in words, of the question that blocks soonest, the
/// first gate of `runway`.
fn soonest_question(overview: &Overview, runway: &Runway) -> Option<String> {
    let gate = runway.gates.first()?;
    let entry = overview
        .open
        .iter()
        .find(|entry| entry.task.number == gate.question)?;

    entry
        .task
        .human_input
        .as_ref()
        .map(|input| input.forecast().words())
}

/// Returns the runway of `overview`'s open tasks, from what each waits on: a
/// task is stalled by a block, stored or a canceled dependency, and held by
/// a claim. `ranks` holds the effective position of each milestone.
fn queue_runway(overview: &Overview, ranks: &BTreeMap<u64, MilestoneRank>) -> Runway {
    let tasks: Vec<Candidate> = overview
        .open
        .iter()
        .map(|entry| Candidate {
            gate: owner_queue::gate_of(
                entry.task.human_input.as_ref(),
                entry.task.human_input_recorded.as_ref(),
            ),
            held: entry.hold.is_some(),
            number: entry.task.number,
            position: rank_of(ranks, entry.task.milestone).effective,
            stalled: entry.task.blocked.is_some()
                || overview
                    .unmet
                    .get(&entry.task.number)
                    .is_some_and(|unmet| !unmet.broken.is_empty()),
        })
        .collect();
    let edges: Vec<Edge> = overview
        .unmet
        .iter()
        .flat_map(|(task, unmet)| {
            unmet.waits_on.iter().map(|depends_on| Edge {
                depends_on: *depends_on,
                task: *task,
            })
        })
        .collect();

    owner_queue::runway(&tasks, &edges)
}

/// Returns the login of the account that created each task of `queue`, by
/// task number, as `overview` holds them.
fn queue_creators(overview: &Overview, queue: &[OwnerQueueTask]) -> BTreeMap<u64, String> {
    queue
        .iter()
        .filter_map(|row| {
            overview
                .open
                .iter()
                .find(|entry| entry.task.number == row.task.number)
        })
        .map(|entry| (entry.task.number, entry.task.created_by.clone()))
        .collect()
}

/// Returns whether the question of `task` has its answer, so that the person
/// its criteria name was asked already.
fn is_answered(task: &model::Task) -> bool {
    task.human_input
        .as_ref()
        .zip(task.human_input_recorded.as_ref())
        .is_some_and(|(forecast, recorded)| {
            forecast.level != Level::None && answers_forecast(recorded, forecast)
        })
}

/// Returns the open milestones of `overview` in work order, at most
/// [`CONTEXT_MILESTONES`], and how many more there are.
fn context_milestones(overview: &Overview) -> (Vec<MilestoneSummary>, usize) {
    let lanes = lane_milestones(&overview.milestones);
    let mut milestones: Vec<MilestoneSummary> = ag_sync_types::milestone::work_order(&lanes)
        .into_iter()
        .filter_map(|number| {
            overview
                .milestones
                .iter()
                .find(|entry| entry.milestone.number == number)
        })
        .map(milestone_summary)
        .collect();
    let more = milestones.len().saturating_sub(CONTEXT_MILESTONES);
    milestones.truncate(CONTEXT_MILESTONES);

    (milestones, more)
}

/// The owner queue cut to [`OWNER_QUEUE_TASKS`] rows, and how many tasks the
/// cut left out of each group.
struct QueueCut {
    /// Tasks other members created that the cut left out.
    left_out_others: usize,
    /// Tasks the asking account created that the cut left out.
    left_out_own: usize,
    /// The rows, the asking account's tasks first.
    rows: Vec<OwnerQueueTask>,
}

impl QueueCut {
    /// Returns how many tasks the cut left out.
    fn left_out(&self) -> usize {
        self.left_out_others + self.left_out_own
    }
}

/// Returns the owner queue of `overview`'s open tasks in the order of
/// [`Rank`], cut to [`OWNER_QUEUE_TASKS`] rows, and how many tasks it left
/// out of each group. The tasks that the account `caller` created come
/// first, so the cut leaves none of them out while it lists a task another
/// member created; `None` asks for no such group. A task's `holds_up` comes
/// from `holds_up`, and without it, which is no dependency read, the queue
/// orders by gate, effective position, level, and number alone and its rows
/// carry none. `ranks` holds the effective position of each milestone, and
/// the gates of `runway` come first. A row shows no block that only the
/// forecast's gate derives, since the forecast says it.
fn owner_queue(
    overview: &Overview,
    staleness: Staleness,
    holds_up: Option<&BTreeMap<u64, u64>>,
    (ranks, runway): (&BTreeMap<u64, MilestoneRank>, &Runway),
    caller: Option<&str>,
) -> QueueCut {
    let waits = milestone_waits(&overview.milestones);
    let is_own = |entry: &TaskEntry| {
        caller.is_some_and(|login| entry.task.created_by.eq_ignore_ascii_case(login))
    };
    let mut queued: Vec<(Rank, &TaskEntry, Option<u64>)> = overview
        .open
        .iter()
        .filter(|entry| entry.task.waits_on_a_person(overview.project.agents_decide))
        .filter_map(|entry| {
            let forecast = entry.task.human_input.as_ref()?;
            let held_up = holds_up.map(|holds_up| {
                holds_up
                    .get(&entry.task.number)
                    .copied()
                    .unwrap_or_default()
            });
            let position = rank_of(ranks, entry.task.milestone).effective;

            Some((
                Rank::of(
                    entry.task.number,
                    position,
                    held_up,
                    forecast,
                    runway.gate(entry.task.number),
                ),
                entry,
                held_up,
            ))
        })
        .collect();
    queued.sort_by_key(|(rank, entry, _)| (!is_own(entry), *rank));
    let own = queued.iter().filter(|(_, entry, _)| is_own(entry)).count();
    let left_out = queued.len().saturating_sub(OWNER_QUEUE_TASKS);
    let left_out_own = own.saturating_sub(OWNER_QUEUE_TASKS);
    queued.truncate(OWNER_QUEUE_TASKS);
    let rows = queued
        .into_iter()
        .map(|(_, entry, holds_up)| {
            let mut task =
                with_milestone_waits(entry.to_waiting_summary(staleness, &overview.unmet), &waits);
            task.blocked = entry.task.blocked.as_ref().map(task::clean_blocked);

            OwnerQueueTask { holds_up, task }
        })
        .collect();

    QueueCut {
        left_out_others: left_out - left_out_own,
        left_out_own,
        rows,
    }
}

/// Keeps the first [`CONTEXT_GROUP_ROWS`] of `rows`, and returns how many it
/// left out.
fn cut_group<T>(rows: &mut Vec<T>) -> usize {
    let left_out = rows.len().saturating_sub(CONTEXT_GROUP_ROWS);
    rows.truncate(CONTEXT_GROUP_ROWS);

    left_out
}

/// Returns what each milestone of `overview` is stored as, by number.
fn milestone_statuses(overview: &Overview) -> BTreeMap<u64, MilestoneStatus> {
    overview
        .milestones
        .iter()
        .map(|entry| (entry.milestone.number, entry.milestone.status))
        .collect()
}

/// Returns `waits` as the context of `overview` lists them, each with its
/// task. A task blocked since the overview was read is left out.
fn wait_rows(overview: &Overview, staleness: Staleness, waits: PersonWaits) -> WaitRows {
    let milestones = milestone_waits(&overview.milestones);
    let rows = waits
        .waits
        .into_iter()
        .filter_map(|wait| {
            let entry = overview
                .open
                .iter()
                .find(|entry| entry.task.number == wait.task)?;
            let mut task = with_milestone_waits(
                entry.to_waiting_summary(staleness, &overview.unmet),
                &milestones,
            );
            task.blocked = None;

            Some(WaitRow {
                blocked: task::clean_blocked(&wait.blocked),
                blocked_by: wait.blocked_by,
                task,
            })
        })
        .collect();

    WaitRows {
        more: waits.more,
        rows,
    }
}

/// Returns how many of the open tasks of `overview` are bugs.
fn open_bugs(overview: &Overview) -> usize {
    overview
        .open
        .iter()
        .filter(|entry| entry.task.kind == model::TaskKind::Bug)
        .count()
}

/// Returns the open spikes of `overview`, by number, each with what it waits
/// on and its time box.
fn open_spikes(overview: &Overview, staleness: Staleness) -> Vec<OpenSpike> {
    let waits = milestone_waits(&overview.milestones);

    overview
        .open
        .iter()
        .filter_map(|entry| {
            let spike = entry.task.spike.as_ref()?;

            Some(OpenSpike {
                task: with_milestone_waits(
                    entry.to_waiting_summary(staleness, &overview.unmet),
                    &waits,
                ),
                time_box_hours: spike.time_box_hours,
            })
        })
        .collect()
}

/// The open tasks of a project's overview, grouped as its context lists them,
/// each by number and none cut.
struct OpenGroups {
    /// Tasks blocked with a reason or by a canceled dependency.
    blocked: Vec<TaskSummary>,
    /// Tasks some session holds, but the stale ones of the asking account.
    in_progress: Vec<TaskSummary>,
    /// The stale tasks that the asking account holds, which it resumes.
    resume: Vec<TaskSummary>,
    /// Unclaimed tasks that wait on nothing and are no checkpoint.
    ready: Vec<TaskSummary>,
    /// Unclaimed checkpoints that wait on nothing.
    ready_to_plan: Vec<TaskSummary>,
    /// Unclaimed tasks that wait on a task or a milestone.
    waiting: Vec<TaskSummary>,
}

/// The tasks ready to take, ordered, with what ordered them.
struct ReadyTasks {
    /// The repairs that come before every other ready task, the oldest first.
    fix_first: Vec<Repair>,
    /// How the tasks are ordered.
    order: ReadyOrder,
    /// How much of the open work can run at once.
    parallel: ParallelWork,
    /// The rank of each milestone.
    ranks: BTreeMap<u64, MilestoneRank>,
    /// Every other task ready to take, none cut.
    tasks: Vec<TaskSummary>,
}

/// Returns the open tasks of `overview` in the groups its context lists.
/// The stale tasks that the account with the login `caller` holds are its
/// own group, `resume`, and not among the tasks in progress; `None` asks for
/// no such group.
fn open_groups(overview: &Overview, staleness: Staleness, caller: Option<&str>) -> OpenGroups {
    let waits = milestone_waits(&overview.milestones);
    let (blocked, open): (Vec<TaskSummary>, Vec<TaskSummary>) =
        waiting_summaries(&overview.open, staleness, &overview.unmet)
            .into_iter()
            .map(|summary| with_milestone_waits(summary, &waits))
            .partition(is_blocked);
    let (held, unclaimed): (Vec<TaskSummary>, Vec<TaskSummary>) = open
        .into_iter()
        .partition(|summary| summary.state != TaskState::Unclaimed);
    let (resume, in_progress): (Vec<TaskSummary>, Vec<TaskSummary>) =
        held.into_iter().partition(|summary| {
            summary.state == TaskState::Stale
                && caller.is_some_and(|login| {
                    summary
                        .holder
                        .as_ref()
                        .is_some_and(|holder| holder.github_login.eq_ignore_ascii_case(login))
                })
        });
    let (ready, waiting): (Vec<TaskSummary>, Vec<TaskSummary>) =
        unclaimed.into_iter().partition(waits_on_nothing);
    let (ready_to_plan, ready): (Vec<TaskSummary>, Vec<TaskSummary>) = ready
        .into_iter()
        .partition(|summary| summary.kind == model::TaskKind::Checkpoint);

    OpenGroups {
        blocked,
        in_progress,
        resume,
        ready,
        ready_to_plan,
        waiting,
    }
}

/// Sorts the ready `tasks` by the rank of their milestones in `ranks`, the
/// lowest first, then by `order`: the task that starts the longest chain
/// first, then by how many tasks wait on each, then by number. A task a
/// roadmap did not read holds up none, and one whose milestone `ranks` lacks
/// counts last.
fn sort_ready(tasks: &mut [TaskSummary], order: &ReadyOrder, ranks: &BTreeMap<u64, MilestoneRank>) {
    let (holds_up, start) = match order {
        ReadyOrder::Chain {
            holds_up, start, ..
        } => (Some(holds_up), Some(*start)),
        ReadyOrder::Number | ReadyOrder::TooMany => (None, None),
    };
    tasks.sort_by_key(|task| {
        (
            rank_of(ranks, task.milestone),
            Reverse(start == Some(task.number)),
            Reverse(
                holds_up
                    .and_then(|holds_up| holds_up.get(&task.number).copied())
                    .unwrap_or_default(),
            ),
            task.number,
        )
    });
}

/// Takes the tasks `releases` names out of `tasks`, whose rest keeps its
/// order, and returns them in that order, each with its latest link.
fn take_released(
    tasks: &mut Vec<TaskSummary>,
    releases: &BTreeMap<u64, ReleasedTask>,
) -> Vec<TaskSummary> {
    let mut taken = Vec::new();
    tasks.retain(|task| {
        let found = releases.get(&task.number);
        taken.extend(found.map(|found| TaskSummary {
            link: found.link.as_ref().map(clean_link),
            ..task.clone()
        }));

        found.is_none()
    });

    taken
}

/// Returns whether `summary` waits on no task and no milestone: it is ready
/// to take when no session holds it.
fn waits_on_nothing(summary: &TaskSummary) -> bool {
    summary.waits_on.as_ref().is_none_or(Vec::is_empty)
        && summary.broken.as_ref().is_none_or(Vec::is_empty)
        && summary
            .waits_on_milestones
            .as_ref()
            .is_none_or(Vec::is_empty)
}

/// Returns whether the open task `summary` is blocked on a roadmap: with a
/// reason, or by a canceled dependency.
fn is_blocked(summary: &TaskSummary) -> bool {
    summary.blocked.is_some()
        || summary
            .broken
            .as_ref()
            .is_some_and(|broken| !broken.is_empty())
}

/// Returns the proof a presented `claim_id` makes: its hash.
fn claim_proof(claim_id: &str) -> SecretHash {
    SecretHash::of(claim_id.trim())
}

#[cfg(test)]
#[path = "service_test_support_test.rs"]
pub(crate) mod test_support;

/// Returns `id` as an invitation identifier; any other shape names no
/// invitation.
fn invitation_id(id: &str) -> Result<InvitationId, Refusal> {
    InvitationId::parse(id).ok_or(Refusal::InvitationNotFound)
}

/// Returns `member` as a GitHub identifier, which fits an `i64` as the
/// store keeps it; any other value names no member.
fn member_id(member: &str) -> Result<u64, Refusal> {
    member
        .parse::<i64>()
        .ok()
        .and_then(|id| u64::try_from(id).ok())
        .ok_or(Refusal::MemberNotFound)
}

#[cfg(test)]
#[path = "service_test.rs"]
mod tests;

#[cfg(test)]
#[path = "service_decision_test.rs"]
mod decision_tests;

#[cfg(test)]
#[path = "service_rule_test.rs"]
mod rule_tests;

#[cfg(test)]
#[path = "service_earlier_test.rs"]
mod earlier_tests;

#[cfg(test)]
#[path = "service_edit_test.rs"]
mod edit_tests;

#[cfg(test)]
#[path = "service_pull_request_test.rs"]
mod pull_request_tests;

#[cfg(test)]
#[path = "service_review_test.rs"]
mod review_tests;

#[cfg(test)]
#[path = "service_spike_test.rs"]
mod spike_tests;

#[cfg(test)]
#[path = "service_started_test.rs"]
mod started_tests;

#[cfg(test)]
#[path = "service_worker_test.rs"]
mod worker_tests;
