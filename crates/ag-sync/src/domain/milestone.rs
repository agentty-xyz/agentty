//! Milestones: a project's higher-level goals, which its tasks serve. A
//! milestone is open, done, or canceled; only an open one takes a new task
//! or a new title, goal, or acceptance criteria, and closing one changes none
//! of its tasks. [`work_order`] lists the open ones in rank order.
//!
//! [`closest`] decides which open milestone a task a start of work creates
//! is filed under, by the duplicate guard's word rules, so every store gives
//! the same answer.
//!
//! A milestone's dependencies are decided by the rules of
//! [`ag_sync_types::dependency`], worded for milestones, by
//! [`plan_dependencies`], [`plan_new_dependencies`], and [`check_cycle`],
//! whose search follows every dependency, whatever its milestone's status.

use std::cmp::Ordering;

use ag_sync_types::acceptance;
use ag_sync_types::dependency::{self, Change, Edge, Refused, Status, Subject};
use ag_sync_types::limit::{
    MILESTONE_GOAL_MAX_CHARS, MILESTONE_TITLE_MAX_CHARS, STATUS_GOAL_LINE_MAX_CHARS,
};
use ag_sync_types::milestone::{
    MovePlan, MoveRefused, Placement, plan_creation_position as shared_plan_creation_position,
    plan_move as shared_plan_move,
};
use ag_sync_types::model::{self, EventKind, MilestoneStatus};

use crate::domain::dependency::DependencyChange;
use crate::domain::refusal::Refusal;
use crate::domain::task::{Task, TaskEntry, TaskStatus};
use crate::domain::{guard, text};

/// Fewest words of a request's title that must match a milestone's words
/// for [`closest`] to choose it.
pub const MIN_MATCHED_WORDS: usize = 2;

/// A milestone as it is stored.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Milestone {
    /// What must be true for it to count as done, in order, at most
    /// [`ag_sync_types::limit::ACCEPTANCE_CRITERIA_MAX`].
    pub acceptance_criteria: Vec<String>,
    /// When it closed, in Unix epoch milliseconds, once it has.
    pub closed_at_ms: Option<u64>,
    /// When it was created, in Unix epoch milliseconds.
    pub created_at_ms: u64,
    /// The login of the account that created it.
    pub created_by: String,
    /// Whether the session that closed it as done confirmed its criteria;
    /// only a done milestone can be confirmed.
    pub criteria_confirmed: bool,
    /// The numbers of the milestones it depends on, ascending.
    pub depends_on: Vec<u64>,
    /// The earliest [`crate::domain::task::Task::first_claimed_at_ms`] of
    /// the tasks filed under it, read by a store; `None` when none of them
    /// was ever claimed.
    pub first_claimed_at_ms: Option<u64>,
    /// What it is for, in the owner's words.
    pub goal: String,
    /// Counts from 1 inside the project, apart from task numbers.
    pub number: u64,
    /// Dense 1-based rank within the project.
    pub position: u64,
    /// Where it stands.
    pub status: MilestoneStatus,
    /// What it is called.
    pub title: String,
    /// When the latest event that names it happened.
    pub updated_at_ms: u64,
}

impl Milestone {
    /// Returns the milestone as readers see it, its text cleaned again.
    pub fn to_api(&self) -> model::Milestone {
        model::Milestone {
            acceptance_criteria: self
                .acceptance_criteria
                .iter()
                .map(|criterion| ag_sync_types::text::line(criterion))
                .collect(),
            closed_at_ms: self.closed_at_ms,
            created_at_ms: self.created_at_ms,
            created_by: ag_sync_types::text::line(&self.created_by),
            criteria_confirmed: self.criteria_confirmed,
            depends_on: self.depends_on.clone(),
            first_claimed_at_ms: self.first_claimed_at_ms,
            goal: ag_sync_types::text::text(&self.goal),
            number: self.number,
            position: self.position,
            status: self.status,
            title: ag_sync_types::text::line(&self.title),
            updated_at_ms: self.updated_at_ms,
        }
    }

    /// Returns whether it is open.
    pub fn is_open(&self) -> bool {
        self.status == MilestoneStatus::Open
    }

    /// Returns the first line of its goal, cleaned, cut to
    /// [`STATUS_GOAL_LINE_MAX_CHARS`] characters, the last of them `…` when
    /// it was longer.
    pub fn goal_line(&self) -> String {
        let goal = ag_sync_types::text::text(&self.goal);
        let line = ag_sync_types::text::line(text::first_line(&goal));
        if line.chars().count() <= STATUS_GOAL_LINE_MAX_CHARS {
            return line;
        }
        let kept: String = line.chars().take(STATUS_GOAL_LINE_MAX_CHARS - 1).collect();

        format!("{}…", kept.trim_end())
    }
}

/// Decides `change` of the dependencies of `milestone`, where `status`
/// answers what a number of the project is stored as, or `None` for one
/// that names no milestone: every rule but the cycle, which [`check_cycle`]
/// decides.
///
/// # Errors
///
/// Returns [`Refusal::MilestoneClosed`] for a closed milestone, and
/// [`Refusal::Invalid`] naming `add` or `remove` for any other rule the
/// change breaks.
pub fn plan_dependencies(
    milestone: &Milestone,
    change: &DependencyChange,
    status: impl Fn(u64) -> Option<MilestoneStatus>,
) -> Result<Change, Refusal> {
    dependency::plan(
        milestone.number,
        rule_status(milestone.status),
        &milestone.depends_on,
        &change.add,
        &change.remove,
        |number| status(number).map(rule_status),
    )
    .map_err(|refused| match refused {
        Refused::TaskClosed => Refusal::MilestoneClosed {
            number: milestone.number,
            status: milestone.status,
        },
        Refused::Invalid(invalid) => {
            Refusal::invalid(invalid.message_of(Subject::Milestone, "add"))
        }
    })
}

/// Decides the `depends_on` of the milestone about to be created as
/// `number`, where `status` answers what a number of the project is stored
/// as, or `None` for one that names no milestone, and returns the numbers it
/// depends on, ascending. A new milestone closes no cycle.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `depends_on` for any rule the numbers
/// break.
pub fn plan_new_dependencies(
    number: u64,
    depends_on: &[u64],
    status: impl Fn(u64) -> Option<MilestoneStatus>,
) -> Result<Vec<u64>, Refusal> {
    dependency::plan_new(number, depends_on, |other| status(other).map(rule_status))
        .map_err(|invalid| Refusal::invalid(invalid.message_of(Subject::Milestone, "depends_on")))
}

/// Refuses `change` of milestone `number` when one of its added
/// dependencies already depends on it, directly or through others, among
/// `milestones`, every milestone of the project. Every dependency is
/// followed, whatever its milestone's status, since a closed milestone can
/// reopen, so the project's milestones never hold a cycle.
///
/// # Errors
///
/// Returns [`Refusal::DependencyCycle`] with the cycle's text, which holds
/// milestone numbers only.
pub fn check_cycle(number: u64, change: &Change, milestones: &[Milestone]) -> Result<(), Refusal> {
    let edges: Vec<Edge> = milestones
        .iter()
        .flat_map(|milestone| {
            milestone.depends_on.iter().map(|depends_on| Edge {
                depends_on: *depends_on,
                task: milestone.number,
            })
        })
        .collect();
    match dependency::closes_cycle(number, &change.added, &edges, |_| true) {
        Some(cycle) => Err(Refusal::DependencyCycle(cycle.text_of(Subject::Milestone))),
        None => Ok(()),
    }
}

/// Returns the milestones of `milestones` that milestone `number` depends
/// on, and those that depend on it, each by number.
pub fn neighbors(number: u64, milestones: &[Milestone]) -> (Vec<Milestone>, Vec<Milestone>) {
    let depends_on = milestones
        .iter()
        .find(|milestone| milestone.number == number)
        .map_or_default(|milestone| milestone.depends_on.as_slice());
    let dependencies = milestones
        .iter()
        .filter(|milestone| depends_on.contains(&milestone.number))
        .cloned()
        .collect();
    let dependents = milestones
        .iter()
        .filter(|milestone| milestone.depends_on.contains(&number))
        .cloned()
        .collect();

    (dependencies, dependents)
}

/// Returns the body of a milestone dependency event: the other milestone,
/// as `M2`.
pub fn dependency_event_body(other: u64) -> String {
    Subject::Milestone.tag(other)
}

/// Validates optional `before` and `after` milestone placement arguments.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] when both are given.
pub fn plan_placement(
    before: Option<u64>,
    after: Option<u64>,
) -> Result<Option<Placement>, Refusal> {
    Placement::from_options(before, after).map_err(Refusal::invalid)
}

/// Validates that exactly one of `before` or `after` is given for a move.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] when neither or both are given.
pub fn require_placement(before: Option<u64>, after: Option<u64>) -> Result<Placement, Refusal> {
    Placement::require_one(before, after).map_err(Refusal::invalid)
}

/// Decides the 1-based `position` of a newly created milestone given
/// `placement` and `existing` milestones of the project.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `before` or `after` when the target
/// does not name an open milestone of the project.
pub fn plan_creation_position(
    placement: Option<Placement>,
    existing: &[Milestone],
) -> Result<u64, Refusal> {
    shared_plan_creation_position(placement, &milestone_rows(existing)).map_err(Refusal::invalid)
}

/// Validates moving milestone `number` according to `placement` across
/// `existing`, returning `None` when the milestone is already in place.
///
/// # Errors
///
/// Returns [`Refusal::MilestoneNotFound`], [`Refusal::MilestoneClosed`], or
/// [`Refusal::Invalid`].
pub fn plan_move(
    number: u64,
    placement: Placement,
    existing: &[Milestone],
) -> Result<Option<MovePlan>, Refusal> {
    shared_plan_move(number, placement, &milestone_rows(existing)).map_err(
        |refused| match refused {
            MoveRefused::NotFound => Refusal::MilestoneNotFound(number),
            MoveRefused::Closed(status) => Refusal::MilestoneClosed { number, status },
            MoveRefused::Invalid(message) => Refusal::invalid(message),
        },
    )
}

/// Returns `(number, status, position)` triples for `existing` milestones.
fn milestone_rows(existing: &[Milestone]) -> Vec<(u64, MilestoneStatus, u64)> {
    existing
        .iter()
        .map(|milestone| (milestone.number, milestone.status, milestone.position))
        .collect()
}

/// Returns `status` as the shared dependency rules read it.
fn rule_status(status: MilestoneStatus) -> Status {
    match status {
        MilestoneStatus::Open => Status::Open,
        MilestoneStatus::Done => Status::Done,
        MilestoneStatus::Canceled => Status::Canceled,
    }
}

/// Returns the milestones a project's status lists, at most `limit` of
/// them, by the status order, with how many it left out.
pub fn shown_in_status(mut milestones: Vec<Milestone>, limit: usize) -> (Vec<Milestone>, u64) {
    milestones.sort_by(status_order);
    let left_out = milestones.len().saturating_sub(limit);
    milestones.truncate(limit);

    (milestones, u64::try_from(left_out).unwrap_or(u64::MAX))
}

/// Returns the open milestones `open` that the project list names: at most
/// `limit` of them, by [`work_order`].
pub fn listed(mut open: Vec<Milestone>, limit: usize) -> Vec<Milestone> {
    open.sort_by(work_order);
    open.truncate(limit);

    open
}

/// Orders open milestones as the work takes them: by `position`, then by
/// number.
pub fn work_order(left: &Milestone, right: &Milestone) -> Ordering {
    (left.position, left.number).cmp(&(right.position, right.number))
}

/// Orders milestones as a project's status lists them: the open ones by
/// [`work_order`], then the closed ones, the most recently closed first.
fn status_order(left: &Milestone, right: &Milestone) -> Ordering {
    match (left.closed_at_ms, right.closed_at_ms) {
        (None, None) => work_order(left, right),
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(left_at), Some(right_at)) => {
            right_at.cmp(&left_at).then(right.number.cmp(&left.number))
        }
    }
}

/// The validated text of a new milestone.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MilestoneDraft {
    /// Its acceptance criteria, cleaned and in their limits.
    pub acceptance_criteria: Vec<String>,
    /// What it is for.
    pub goal: String,
    /// What it is called.
    pub title: String,
}

impl MilestoneDraft {
    /// Returns the draft of a milestone titled `title` with `goal`.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] naming the first field outside its
    /// limits.
    pub fn new(title: &str, goal: &str) -> Result<Self, Refusal> {
        Ok(Self {
            acceptance_criteria: Vec::new(),
            goal: goal_text(goal)?,
            title: title_text(title)?,
        })
    }

    /// Returns the draft with `criteria` as its acceptance criteria.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] naming `acceptance_criteria` for a list
    /// the shared rules refuse.
    pub fn with_criteria(self, criteria: &[String]) -> Result<Self, Refusal> {
        Ok(Self {
            acceptance_criteria: text::criteria(criteria)?,
            ..self
        })
    }
}

/// A validated change to an open milestone: a new title, goal, or
/// acceptance criteria, at least one of them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MilestoneEdit {
    /// The whole new list, cleaned; an empty list clears them.
    pub acceptance_criteria: Option<Vec<String>>,
    /// The new goal, if it changes.
    pub goal: Option<String>,
    /// The new title, if it changes.
    pub title: Option<String>,
}

impl MilestoneEdit {
    /// Returns the change to `title`, `goal`, and `acceptance_criteria`,
    /// each when given.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] when none is given, or naming the first
    /// field outside its limits.
    pub fn new(
        (title, goal, acceptance_criteria): (Option<&str>, Option<&str>, Option<&[String]>),
    ) -> Result<Self, Refusal> {
        if title.is_none() && goal.is_none() && acceptance_criteria.is_none() {
            return Err(Refusal::invalid(
                "title, goal, or acceptance_criteria must be given: name what changes",
            ));
        }

        Ok(Self {
            acceptance_criteria: acceptance_criteria.map(text::criteria).transpose()?,
            goal: goal.map(goal_text).transpose()?,
            title: title.map(title_text).transpose()?,
        })
    }

    /// Returns the title, goal, and acceptance criteria `milestone` has
    /// after the change, or `None` when the change leaves all three as they
    /// are.
    pub fn apply(&self, milestone: &Milestone) -> Option<MilestoneText> {
        let text = MilestoneText {
            acceptance_criteria: self
                .acceptance_criteria
                .clone()
                .unwrap_or_else(|| milestone.acceptance_criteria.clone()),
            goal: self.goal.clone().unwrap_or_else(|| milestone.goal.clone()),
            title: self
                .title
                .clone()
                .unwrap_or_else(|| milestone.title.clone()),
        };

        (text.title != milestone.title
            || text.goal != milestone.goal
            || text.acceptance_criteria != milestone.acceptance_criteria)
            .then_some(text)
    }
}

/// The text of an open milestone after a change: what its `milestone_edited`
/// stores.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MilestoneText {
    /// The criteria, in order.
    pub acceptance_criteria: Vec<String>,
    /// The goal.
    pub goal: String,
    /// The title.
    pub title: String,
}

/// Checks that `milestone` is open, as changing its text or position and
/// closing it require.
///
/// # Errors
///
/// Returns [`Refusal::MilestoneClosed`] when it is done or canceled.
pub fn check_open(milestone: &Milestone) -> Result<(), Refusal> {
    if milestone.is_open() {
        return Ok(());
    }

    Err(Refusal::MilestoneClosed {
        number: milestone.number,
        status: milestone.status,
    })
}

/// Checks that `milestone` is closed, as reopening it requires.
///
/// # Errors
///
/// Returns [`Refusal::MilestoneOpen`] when it is open.
pub fn check_closed(milestone: &Milestone) -> Result<(), Refusal> {
    if milestone.is_open() {
        return Err(Refusal::MilestoneOpen(milestone.number));
    }

    Ok(())
}

/// Returns the kind of the event that closes a milestone as `status`.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `status` when it is open, which
/// closes nothing.
pub fn closure(status: MilestoneStatus) -> Result<EventKind, Refusal> {
    match status {
        MilestoneStatus::Done => Ok(EventKind::MilestoneDone),
        MilestoneStatus::Canceled => Ok(EventKind::MilestoneCanceled),
        MilestoneStatus::Open => Err(Refusal::invalid("status must be done or canceled")),
    }
}

/// The body of the event that records a milestone closing by itself, which
/// tells it from one a person or an agent closed.
pub const AUTOMATIC_CLOSE_BODY: &str = "Closed automatically: its last open task closed.";

/// How a milestone closes by itself.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AutomaticClosure {
    /// Whether the milestone's acceptance criteria count as confirmed.
    pub criteria_confirmed: bool,
    /// The event that records the closure: `milestone_done` or
    /// `milestone_canceled`, as [`closure`] names it for `status`.
    pub kind: EventKind,
    /// `canceled` when all of its tasks were canceled, `done` otherwise.
    pub status: MilestoneStatus,
}

impl AutomaticClosure {
    /// Returns the closure as done, its criteria confirmed or not.
    fn done(criteria_confirmed: bool) -> Self {
        Self {
            criteria_confirmed,
            kind: EventKind::MilestoneDone,
            status: MilestoneStatus::Done,
        }
    }
}

/// What Sync does by itself with a milestone that a closing task leaves
/// without an open one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Settlement {
    /// It closes the milestone.
    Close(AutomaticClosure),
    /// It files a [`closing_check`](crate::domain::closing_check) and keeps
    /// the milestone open.
    FileCheck,
    /// It keeps the milestone open and files nothing: the owner decides.
    LeaveOpen,
}

/// Returns what becomes of `milestone` once `tasks`, every task of the
/// project as it stands after a task closed, leave none of its own open.
/// `check` is the number of the task that closed when it is a closing check.
/// A milestone that is closed already, has no task, or still has an open one
/// has nothing to settle, and neither does one that is the home of an enabled
/// review schedule (`scheduled`), which keeps taking review tasks.
///
/// A milestone whose tasks were all canceled closes as canceled, and one
/// without criteria as done. For one with criteria, its closing check
/// decides: it closes as done only when the check is done, confirmed its
/// criteria, and holds the milestone's, and stays open otherwise. Any other
/// task that closes last gets the milestone a closing check.
pub fn automatic_closure(
    milestone: &Milestone,
    tasks: &[Task],
    check: Option<u64>,
    scheduled: bool,
) -> Option<Settlement> {
    if scheduled || !milestone.is_open() {
        return None;
    }
    let own: Vec<&Task> = tasks
        .iter()
        .filter(|task| task.milestone == milestone.number)
        .collect();
    if own.is_empty() || own.iter().any(|task| task.status == TaskStatus::Open) {
        return None;
    }
    if own.iter().all(|task| task.status == TaskStatus::Canceled) {
        return Some(Settlement::Close(AutomaticClosure {
            criteria_confirmed: false,
            kind: EventKind::MilestoneCanceled,
            status: MilestoneStatus::Canceled,
        }));
    }
    if milestone.acceptance_criteria.is_empty() {
        return Some(Settlement::Close(AutomaticClosure::done(false)));
    }
    let Some(check) = check else {
        return Some(Settlement::FileCheck);
    };
    let confirmed = own.iter().any(|task| {
        task.number == check
            && task.status == TaskStatus::Done
            && task.criteria_confirmed
            && task.acceptance_criteria == milestone.acceptance_criteria
    });

    Some(if confirmed {
        Settlement::Close(AutomaticClosure::done(true))
    } else {
        Settlement::LeaveOpen
    })
}

/// Returns whether closing `milestone` as `status`, with the acceptance
/// criteria numbered in `criteria_met`, confirms them, by
/// [`acceptance::confirm_closure`].
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `criteria_met` for numbers the shared
/// rules refuse, and for any given with `canceled`, which closes nothing.
pub fn confirms_closure(
    milestone: &Milestone,
    status: MilestoneStatus,
    criteria_met: Option<&[u64]>,
) -> Result<bool, Refusal> {
    acceptance::confirm_closure(
        milestone.number,
        status,
        &milestone.acceptance_criteria,
        criteria_met,
    )
    .map_err(Refusal::Invalid)
}

/// Returns the milestone of `milestones` whose number is `number`, the one
/// a task is filed under.
///
/// # Errors
///
/// Returns [`Refusal::MilestoneNotFound`] when none is.
pub fn named(number: u64, milestones: &[Milestone]) -> Result<&Milestone, Refusal> {
    milestones
        .iter()
        .find(|milestone| milestone.number == number)
        .ok_or(Refusal::MilestoneNotFound(number))
}

/// Checks that `number`, the milestone a request files a task under, names
/// `found`, an open milestone of the project.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `milestone` when there is no such
/// milestone or it is closed.
pub fn check_filing(number: u64, found: Option<&Milestone>) -> Result<(), Refusal> {
    ag_sync_types::milestone::check_filing(number, found.map(|milestone| milestone.status))
        .map_err(Refusal::invalid)
}

/// Returns the number of the open milestone of `milestones` that a task
/// titled `title` with `brief` serves best, if one is close enough.
///
/// Each open milestone's title and goal are compared with the title by the
/// duplicate guard's word rules. A milestone qualifies when at least
/// [`MIN_MATCHED_WORDS`] of the title's words match its words, and at least
/// half of them do. The one that matches the most of the title's words
/// wins; a tie goes to the one that matches more of the brief's words, then
/// to the one with fewer words of its own, then to the newer. The brief
/// never qualifies a milestone on its own, because a long brief would match
/// any goal.
pub fn closest<'milestone>(
    title: &str,
    brief: &str,
    milestones: impl IntoIterator<Item = &'milestone Milestone>,
) -> Option<u64> {
    let title_words = guard::words(title);
    let brief_words = guard::words(brief);

    milestones
        .into_iter()
        .filter(|milestone| milestone.is_open())
        .filter_map(|milestone| {
            let words = guard::words(&format!("{} {}", milestone.title, milestone.goal));
            let matched = guard::matching(&title_words, &words);
            let qualifies = matched >= MIN_MATCHED_WORDS && 2 * matched >= title_words.len();

            qualifies.then(|| Closeness {
                brief_matched: guard::matching(&brief_words, &words),
                number: milestone.number,
                own_words: words.len(),
                title_matched: matched,
            })
        })
        .min_by(Closeness::rank)
        .map(|closeness| closeness.number)
}

/// Returns the tasks of a milestone as a read answers them: the open ones
/// by number, then the closed ones, the most recently closed first, at most
/// `limit` together, with how many of the milestone's `total` tasks it leaves
/// out. Up to `closed_floor` closed tasks are kept even when the open ones
/// fill `limit`. `tasks` holds at least the ones it keeps.
pub fn shown_tasks(
    tasks: Vec<TaskEntry>,
    limit: usize,
    closed_floor: usize,
    total: usize,
) -> (Vec<TaskEntry>, u64) {
    let (mut open, mut closed): (Vec<TaskEntry>, Vec<TaskEntry>) = tasks
        .into_iter()
        .partition(|entry| entry.task.closed_at_ms.is_none());
    open.sort_by_key(|entry| entry.task.number);
    closed.sort_by(|left, right| {
        let (left, right) = (&left.task, &right.task);
        right
            .closed_at_ms
            .cmp(&left.closed_at_ms)
            .then(right.number.cmp(&left.number))
    });
    open.truncate(limit);
    closed.truncate(limit.saturating_sub(open.len()).max(closed_floor));
    open.append(&mut closed);
    let left_out = total.saturating_sub(open.len());

    (open, u64::try_from(left_out).unwrap_or(u64::MAX))
}

/// How close a qualifying milestone is to a request.
#[derive(Clone, Copy, Debug)]
struct Closeness {
    brief_matched: usize,
    number: u64,
    own_words: usize,
    title_matched: usize,
}

impl Closeness {
    /// Orders the closest first.
    fn rank(left: &Self, right: &Self) -> Ordering {
        right
            .title_matched
            .cmp(&left.title_matched)
            .then(right.brief_matched.cmp(&left.brief_matched))
            .then(left.own_words.cmp(&right.own_words))
            .then(right.number.cmp(&left.number))
    }
}

/// Returns a milestone's cleaned title.
fn title_text(title: &str) -> Result<String, Refusal> {
    text::line("title", title, MILESTONE_TITLE_MAX_CHARS)
}

/// Returns a milestone's cleaned goal.
fn goal_text(goal: &str) -> Result<String, Refusal> {
    text::text("goal", goal, 0, MILESTONE_GOAL_MAX_CHARS)
}

#[cfg(test)]
#[path = "milestone_test.rs"]
mod tests;
