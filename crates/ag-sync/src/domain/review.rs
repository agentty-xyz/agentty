//! A project's review schedules. The shapes and limits live in
//! [`ag_sync_types::review`], which every store shares; these functions call
//! them, map their refusals, and add what only Sync decides: which role is
//! the owner's, which milestone may be a schedule's home, and when a change
//! is no change, and when a due schedule files a review task.

use ag_sync_types::human_input::Forecast;
use ag_sync_types::model::{MemberRole, TaskKind};
use ag_sync_types::review::{self, Lens, ReviewSchedule, ReviewTask, Schedule};

use crate::domain::account::Account;
use crate::domain::milestone::{self, Milestone};
use crate::domain::project::ProjectId;
use crate::domain::refusal::Refusal;
use crate::domain::task::{Draft, KindChange, Staleness, TaskEntry};
use crate::store::NewTask;

/// The label of the session a review task is filed as, which its events
/// carry.
pub const SESSION: &str = "review schedule";

/// The review of a lens a project finished last.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Reviewed {
    /// When it finished, in Unix epoch milliseconds.
    pub at_ms: u64,
    /// The `seq` of the event that finished it.
    pub seq: u64,
    /// Its task's number.
    pub task: u64,
}

/// A schedule that is due, with what the review it files needs of the
/// project: which project, and where the lens's last review ended.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Due {
    /// The lens's last finished review, or none before the first.
    pub last: Option<Reviewed>,
    /// The project that keeps the schedule.
    pub project: ProjectId,
    /// The schedule that is due.
    pub schedule: Schedule,
}

/// What the worker hands a store to file the review of a due schedule: the
/// text it built from what the project did since the lens's last review.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Request {
    /// The task's brief, which [`Draft::new`] limits.
    pub brief: String,
    /// The `seq` after which changes belong to the review.
    pub since_seq: u64,
    /// The time after which changes belong to the review, in Unix epoch
    /// milliseconds.
    pub since_ms: u64,
}

/// What filing the review of a lens did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Outcome {
    /// Sync computes the board lens itself, so it filed no task.
    Computed,
    /// It filed this review task.
    Filed(Box<TaskEntry>),
    /// The home milestone of the schedule is done or canceled, so there is
    /// nowhere to file the task.
    HomeClosed,
    /// The project keeps no enabled schedule of the lens that is due.
    NotDue,
    /// A review of the lens is open, so it filed no second one.
    OpenReview,
}

/// What setting a schedule stores, and the body of its `review_schedule_set`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Set {
    /// The event's body: the lens's name. `None` when the project keeps that
    /// schedule already, which changes nothing and appends nothing.
    pub body: Option<String>,
    /// The schedule the project keeps after the change.
    pub schedule: ReviewSchedule,
}

/// What removing a schedule deletes, and the body of its
/// `review_schedule_removed`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Removal {
    /// The event's body: the lens's name.
    pub body: String,
    /// The milestone that was the schedule's home, which the event names.
    pub milestone: u64,
}

/// Returns the lens `name` names, as [`Lens::as_str`] spells it.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `lens` and the six lenses when `name`
/// is none of them.
pub fn lens(name: &str) -> Result<Lens, Refusal> {
    Lens::parse(name).ok_or_else(|| {
        let names: Vec<&str> = Lens::ALL.into_iter().map(Lens::as_str).collect();

        Refusal::invalid(format!("lens must be one of {}", names.join(", ")))
    })
}

/// Decides setting the schedule `schedule` as `actor`, whose role in the
/// project is `role`, at `at_ms`, on a project whose schedule of that lens
/// is `current` and whose milestone of the schedule's number is `home`.
///
/// The schedule keeps the time its next review is due: the one `current`
/// holds, or none for a lens the project did not schedule, which is due at
/// once. The owner never sets it.
///
/// # Errors
///
/// Refuses with [`Refusal::NotOwner`] for any role but the owner's, with
/// [`Refusal::Invalid`] naming the field for a schedule outside its limits,
/// with [`Refusal::MilestoneNotFound`] when `home` is none, and with
/// [`Refusal::MilestoneClosed`] when it is done or canceled.
pub fn set(
    role: MemberRole,
    (schedule, home): (&Schedule, Option<&Milestone>),
    current: Option<&ReviewSchedule>,
    (actor, at_ms): (&Account, u64),
) -> Result<Set, Refusal> {
    check_owner(role)?;
    let checked = review::check_schedule(schedule).map_err(Refusal::invalid)?;
    check_home(checked.milestone, home)?;
    let schedule = Schedule {
        next_due_at_ms: current.and_then(|kept| kept.schedule.next_due_at_ms),
        ..checked
    };
    if let Some(kept) = current.filter(|kept| kept.schedule == schedule) {
        return Ok(Set {
            body: None,
            schedule: kept.clone(),
        });
    }
    let body = schedule.lens.as_str().to_owned();

    Ok(Set {
        body: Some(body),
        schedule: ReviewSchedule {
            schedule,
            updated_at_ms: at_ms,
            updated_by: actor.github_login.clone(),
        },
    })
}

/// Decides removing the schedule of a lens, which the project keeps as
/// `current`, as a member whose role in the project is `role`. Returns what
/// the removal says, or `None` when the project keeps none.
///
/// # Errors
///
/// Refuses with [`Refusal::NotOwner`] for any role but the owner's.
pub fn remove(
    role: MemberRole,
    current: Option<&ReviewSchedule>,
) -> Result<Option<Removal>, Refusal> {
    check_owner(role)?;

    Ok(current.map(|kept| Removal {
        body: kept.schedule.lens.as_str().to_owned(),
        milestone: kept.schedule.milestone,
    }))
}

/// Decides applying the preset as `actor`, whose role in the project is
/// `role`, at `at_ms`, on a project that keeps the schedules `current`, with
/// `home`, the milestone of the number `milestone`, as the home of each. It
/// returns the schedules to add: one for each lens the project keeps none of,
/// in the lenses' order. A lens the project scheduled keeps its schedule.
///
/// # Errors
///
/// Refuses with [`Refusal::NotOwner`] for any role but the owner's, with
/// [`Refusal::MilestoneNotFound`] when `home` is none, and with
/// [`Refusal::MilestoneClosed`] when it is done or canceled.
pub fn apply_preset(
    role: MemberRole,
    (milestone, home): (u64, Option<&Milestone>),
    current: &[ReviewSchedule],
    (actor, at_ms): (&Account, u64),
) -> Result<Vec<ReviewSchedule>, Refusal> {
    check_owner(role)?;
    check_home(milestone, home)?;

    Ok(review::preset()
        .into_iter()
        .filter(|preset| current.iter().all(|kept| kept.schedule.lens != preset.lens))
        .map(|preset| ReviewSchedule {
            schedule: preset.schedule(milestone),
            updated_at_ms: at_ms,
            updated_by: actor.github_login.clone(),
        })
        .collect())
}

/// Decides whether the project files no review of a lens at `now_ms`, when
/// it keeps the schedule `current`, whether a review of the lens is
/// `open_review`, and whose `home` milestone it names. Returns why not, or
/// `None` when it files one.
pub fn skip(
    current: Option<&ReviewSchedule>,
    open_review: bool,
    home: Option<&Milestone>,
    now_ms: u64,
) -> Option<Outcome> {
    let schedule = current
        .map(|kept| &kept.schedule)
        .filter(|schedule| review::is_due(schedule, now_ms, false));
    let Some(schedule) = schedule else {
        return Some(Outcome::NotDue);
    };
    if schedule.lens == Lens::Board {
        return Some(Outcome::Computed);
    }
    if open_review {
        return Some(Outcome::OpenReview);
    }

    home.is_none_or(|home| !home.is_open())
        .then_some(Outcome::HomeClosed)
}

/// Returns `kept` with its next review due `every_days` after `now_ms`: the
/// review is counted from now, never from when it was due, so one review is
/// filed however long the project stood still.
pub fn advance(kept: &ReviewSchedule, now_ms: u64) -> ReviewSchedule {
    ReviewSchedule {
        schedule: Schedule {
            next_due_at_ms: Some(review::next_due(now_ms, kept.schedule.every_days)),
            ..kept.schedule.clone()
        },
        ..kept.clone()
    }
}

/// Returns the review task that `kept` files at `now_ms` as the project's
/// owner, `owner`, with `request`'s text, in the schedule's home milestone.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming the field for a brief outside its
/// limits.
pub fn new_task(
    (kept, owner): (&ReviewSchedule, u64),
    request: &Request,
    now_ms: u64,
) -> Result<NewTask, Refusal> {
    let schedule = &kept.schedule;
    let title = format!("{} review", capitalized(schedule.lens));
    let draft = Draft::new(&title, &request.brief, schedule.milestone)?
        .with_human_input(Some(&Forecast::none()))?;

    Ok(NewTask {
        claim: None,
        creator: Account {
            github_id: owner,
            github_login: kept.updated_by.clone(),
        },
        depends_on: Vec::new(),
        draft,
        follows_up: None,
        guard: None,
        kind: KindChange {
            found_in: None,
            kind: TaskKind::Review,
            review: Some(ReviewTask {
                lens: schedule.lens,
                since_ms: request.since_ms,
                since_seq: request.since_seq,
                time_box_hours: schedule.time_box_hours,
            }),
            spike: None,
        },
        links: Vec::new(),
        repository: None,
        session: Some(SESSION.to_owned()),
        staleness: Staleness {
            now_ms,
            stale_after_ms: 0,
        },
    })
}

/// Returns the lens's name with its first letter in capitals.
fn capitalized(lens: Lens) -> String {
    let name = lens.as_str();
    let mut letters = name.chars();

    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

/// Returns whether `schedules` hold an enabled schedule whose home is
/// milestone `number`, which Sync never closes by itself.
pub fn is_home(schedules: &[ReviewSchedule], number: u64) -> bool {
    schedules
        .iter()
        .any(|kept| kept.schedule.enabled && kept.schedule.milestone == number)
}

/// Checks that `role` is the owner's.
fn check_owner(role: MemberRole) -> Result<(), Refusal> {
    if role == MemberRole::Owner {
        return Ok(());
    }

    Err(Refusal::NotOwner)
}

/// Checks that `home`, the milestone `number`, exists and is open.
fn check_home(number: u64, home: Option<&Milestone>) -> Result<(), Refusal> {
    milestone::check_open(home.ok_or(Refusal::MilestoneNotFound(number))?)
}

#[cfg(test)]
#[path = "review_test.rs"]
mod tests;
