//! A project's review schedules. The shapes and limits live in
//! [`ag_sync_types::review`], which every store shares; these functions call
//! them, map their refusals, and add what only Sync decides: which role is
//! the owner's, which milestone may be a schedule's home, and when a change
//! is no change, and when a due schedule files a review task.

use std::collections::{BTreeMap, BTreeSet};

use ag_sync_types::health::BoardHealth;
use ag_sync_types::human_input::{Forecast, Kind, Level, When};
use ag_sync_types::limit::REVIEW_STILL_OPEN_MAX;
use ag_sync_types::model::{MemberRole, TaskKind};
use ag_sync_types::review::{
    self, Lens, Outcome as FindingOutcome, Report, ReviewRecord, ReviewSchedule, ReviewTask,
    Schedule,
};

use crate::domain::account::Account;
use crate::domain::milestone::{self, Milestone};
use crate::domain::project::ProjectId;
use crate::domain::refusal::Refusal;
use crate::domain::task::{self, Draft, KindChange, Staleness, Task, TaskEntry, TaskStatus};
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
    /// How the board reads, which the board lens records; none for any other
    /// lens.
    pub board: Option<BoardHealth>,
    /// The task's brief, which [`Draft::new`] limits.
    pub brief: String,
    /// The `seq` after which changes belong to the review.
    pub since_seq: u64,
    /// The time after which changes belong to the review, in Unix epoch
    /// milliseconds.
    pub since_ms: u64,
}

/// Where a lens stands: its latest record, and which tasks of its findings
/// are still open.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Standing {
    /// The lens's latest record.
    pub latest: ReviewRecord,
    /// The lens.
    pub lens: Lens,
    /// The tasks that the findings of the lens's records name and that are
    /// still open, ascending.
    pub open: Vec<u64>,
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

/// What a member's request for an early review did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Requested {
    /// It filed this review task.
    Filed(Box<TaskEntry>),
    /// A review of the lens is open, so it filed no second one: this task is
    /// the open review.
    Open(u64),
}

/// The member who asks for a review before its time.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Requester {
    /// The account that asks, which the task's event names.
    pub account: Account,
    /// Why the review is asked for now, cleaned and within its limit.
    pub reason: String,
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

/// Checks that a member may ask for the review of `lens` while the project
/// keeps the schedule `current` of it, and returns that schedule.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `lens` for the board lens, which Sync
/// computes itself, and for a lens without an enabled schedule.
pub fn check_lens(lens: Lens, current: Option<&Schedule>) -> Result<&Schedule, Refusal> {
    if lens == Lens::Board {
        return Err(Refusal::invalid(
            "lens board is computed by Sync and takes no review to ask for",
        ));
    }

    current.filter(|schedule| schedule.enabled).ok_or_else(|| {
        Refusal::invalid(format!(
            "lens {} has no enabled review schedule, so no review is asked for; the project's \
             owner sets one",
            lens.as_str()
        ))
    })
}

/// Decides whether a member may ask now for the review of `lens`, when the
/// project keeps the schedule `current` of it, a review of it is open as
/// task `open_review`, and its `home` milestone is the one the schedule
/// names. Returns the open review when one stands in the way, or `None` when
/// a review is to be filed.
///
/// # Errors
///
/// Refuses as [`check_lens`] does, with [`Refusal::MilestoneNotFound`] when
/// `home` is none and with [`Refusal::MilestoneClosed`] when it is done or
/// canceled.
pub fn check_request(
    lens: Lens,
    current: Option<&Schedule>,
    open_review: Option<u64>,
    home: Option<&Milestone>,
) -> Result<Option<Requested>, Refusal> {
    let schedule = check_lens(lens, current)?;
    if let Some(number) = open_review {
        return Ok(Some(Requested::Open(number)));
    }
    check_home(schedule.milestone, home)?;

    Ok(None)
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
    build((kept, owner), None, request, now_ms)
}

/// Returns the review task that `kept` files at `now_ms` for the member
/// `requester`, who asked for it before its time. The owner creates it as
/// for a due schedule, so what the review proposes reaches the owner; its
/// `task_created` names the member and the reason.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming the field for a brief outside its
/// limits.
pub fn new_requested_task(
    (kept, owner): (&ReviewSchedule, u64),
    requester: &Requester,
    request: &Request,
    now_ms: u64,
) -> Result<NewTask, Refusal> {
    let body = task::requested_body(&requester.account.github_login, &requester.reason);

    build((kept, owner), Some(body), request, now_ms)
}

/// Returns the review task `kept` files at `now_ms` as the project's owner,
/// `owner`, with the text of `request` and `body` as the body of its
/// `task_created`.
fn build(
    (kept, owner): (&ReviewSchedule, u64),
    body: Option<String>,
    request: &Request,
    now_ms: u64,
) -> Result<NewTask, Refusal> {
    let schedule = &kept.schedule;
    let title = format!("{} review", capitalized(schedule.lens));
    let draft = Draft::new(&title, &request.brief, schedule.milestone)?
        .with_human_input(Some(&Forecast::none()))?;

    Ok(NewTask {
        body,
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
            research: None,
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

/// What a store reads of the project to check the report of a finished
/// review against.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Facts {
    /// The milestones the proposals concern, each as the project keeps it.
    pub milestones: BTreeMap<u64, Milestone>,
    /// The tasks that follow up the review, each with what it is stored as.
    pub produced: Vec<(u64, TaskStatus)>,
    /// What each task the report names as still open is stored as, when the
    /// project has it.
    pub statuses: BTreeMap<u64, TaskStatus>,
}

/// What a store reads of the project to check a report, as
/// [`needs`] lists it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Needs {
    /// The milestones the proposals concern.
    pub milestones: BTreeSet<u64>,
    /// The tasks the report names as still open.
    pub tasks: BTreeSet<u64>,
}

/// Returns what `report` names that [`Facts`] holds.
pub fn needs(report: &Report) -> Needs {
    Needs {
        milestones: report
            .proposals
            .iter()
            .filter_map(|proposal| proposal.milestone)
            .collect(),
        tasks: report
            .findings
            .iter()
            .filter_map(|finding| match finding.outcome {
                FindingOutcome::StillOpen(task) => Some(task),
                FindingOutcome::Filed(_) | FindingOutcome::Proposed(_) => None,
            })
            .collect(),
    }
}

/// What finishing a review does beyond closing its task: the lens it
/// reviewed and the decisions it asks the owner for.
#[derive(Clone, Debug)]
pub struct Plan {
    /// The lens the review looked through.
    pub lens: Lens,
    /// The checkpoints to create, one for each proposal, in its order.
    pub proposals: Vec<NewTask>,
}

/// Checks `report`, the cleaned report of `review`, against `facts` and
/// plans what finishing the review does at `now_ms`.
///
/// # Errors
///
/// Returns the refusals of [`check_facts`], and [`Refusal::Invalid`] for a
/// review that records no lens or no creator.
pub fn plan(review: &Task, report: &Report, facts: &Facts, now_ms: u64) -> Result<Plan, Refusal> {
    let lens = review
        .review
        .map(|kept| kept.lens)
        .ok_or_else(|| Refusal::invalid("review must name a lens"))?;
    check_facts(review.number, report, facts)?;

    Ok(Plan {
        lens,
        proposals: proposal_tasks(review, lens, report, now_ms)?,
    })
}

/// Checks the report of review `number` against `facts`: each finding it
/// files names a task that follows up the review and is open, or done when the
/// finding was fixed during the review, each it reports as still open names an
/// open task, and each proposal concerns an open milestone.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `review.findings` for a task the
/// finding names that is not as it needs, and the refusal of
/// [`milestone::check_filing`] for a milestone a proposal concerns.
fn check_facts(number: u64, report: &Report, facts: &Facts) -> Result<(), Refusal> {
    for (finding, position) in report.findings.iter().zip(1..) {
        match finding.outcome {
            FindingOutcome::Filed(task) => {
                let carried = facts
                    .produced
                    .iter()
                    .any(|(produced, status)| *produced == task && *status != TaskStatus::Canceled);
                if !carried {
                    return Err(Refusal::invalid(format!(
                        "review.findings: finding {position} is filed as #{task}, which must \
                         follow up review #{number} and be open or done: file it with \
                         follows_up={number} while you hold the review"
                    )));
                }
            }
            FindingOutcome::StillOpen(task) => {
                if facts.statuses.get(&task) != Some(&TaskStatus::Open) {
                    return Err(Refusal::invalid(format!(
                        "review.findings: finding {position} is still open as #{task}, which must \
                         be an open task of this project"
                    )));
                }
            }
            FindingOutcome::Proposed(_) => {}
        }
    }
    for proposal in &report.proposals {
        if let Some(concerned) = proposal.milestone {
            milestone::check_filing(concerned, facts.milestones.get(&concerned))?;
        }
    }

    Ok(())
}

/// Returns the checkpoints that `report`, checked and cleaned, asks the
/// owner to decide, in the order of its proposals: one for each, created at
/// `now_ms` by `review`'s creator, the owner, following the review up, in the
/// milestone it concerns, or for a new milestone in the review's own.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `review` for a review that records no
/// creator, and for text outside the limits of a task.
fn proposal_tasks(
    review: &Task,
    lens: Lens,
    report: &Report,
    now_ms: u64,
) -> Result<Vec<NewTask>, Refusal> {
    let creator = Account {
        github_id: review
            .created_by_github_id
            .ok_or_else(|| Refusal::invalid("review has no creator to decide as"))?,
        github_login: review.created_by.clone(),
    };

    report
        .proposals
        .iter()
        .map(|proposal| {
            let brief = format!(
                "Proposed by review #{} of the {} lens: {}.\n\n{}",
                review.number,
                lens.as_str(),
                proposal.kind.as_str().replace('_', " "),
                proposal.text
            );
            let draft = Draft::new(
                &proposal.title,
                &brief,
                proposal.milestone.unwrap_or(review.milestone),
            )?
            .with_human_input(Some(&Forecast {
                kind: Some(Kind::Decision),
                level: Level::Required,
                what: Some(proposal.kind.question().to_owned()),
                topic: None,
                when: Some(When::BeforeStart),
            }))?;

            Ok(NewTask {
                body: None,
                claim: None,
                creator: creator.clone(),
                depends_on: Vec::new(),
                draft,
                follows_up: Some(review.number),
                guard: None,
                kind: KindChange {
                    found_in: None,
                    kind: TaskKind::Checkpoint,
                    review: None,
                    research: None,
                },
                links: Vec::new(),
                repository: None,
                session: Some(SESSION.to_owned()),
                staleness: Staleness {
                    now_ms,
                    stale_after_ms: 0,
                },
            })
        })
        .collect()
}

/// Returns the tasks of `earlier` findings that this `report` leaves open:
/// each one it did not report again, ascending, at most
/// [`REVIEW_STILL_OPEN_MAX`].
pub fn still_open(earlier: &BTreeSet<u64>, report: &Report) -> Vec<u64> {
    let reported: BTreeSet<u64> = report
        .findings
        .iter()
        .filter_map(|finding| match finding.outcome {
            FindingOutcome::Filed(task) | FindingOutcome::StillOpen(task) => Some(task),
            FindingOutcome::Proposed(_) => None,
        })
        .collect();

    earlier
        .difference(&reported)
        .copied()
        .take(REVIEW_STILL_OPEN_MAX)
        .collect()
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
