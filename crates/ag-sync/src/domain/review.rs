//! A project's review schedules. The shapes and limits live in
//! [`ag_sync_types::review`], which every store shares; these functions call
//! them, map their refusals, and add what only Sync decides: which role is
//! the owner's, which milestone may be a schedule's home, and when a change
//! is no change.

use ag_sync_types::model::MemberRole;
use ag_sync_types::review::{self, Lens, ReviewSchedule, Schedule};

use crate::domain::account::Account;
use crate::domain::milestone::{self, Milestone};
use crate::domain::refusal::Refusal;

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
