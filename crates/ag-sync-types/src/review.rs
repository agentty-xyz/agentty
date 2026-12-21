//! The rules of a project health review, which Sync's stores and its
//! readers both decide by: the lenses a project is reviewed through, the
//! schedule of each, when a review is due, what its record holds, and what
//! finishing one needs.
//!
//! Sync schedules a review and an agent carries it out. A review never
//! lands: it has no pull request, and what it finds goes further only as
//! tasks, bugs, and spikes filed inside existing milestones, or as proposals
//! the owner decides.

use serde::{Deserialize, Serialize};

use crate::limit::{
    REPOSITORY_MAX_CHARS, REVIEW_COMMIT_MAX_CHARS, REVIEW_COMMITS_MAX, REVIEW_EVERY_DAYS_MAX,
    REVIEW_EVERY_DAYS_MIN, REVIEW_FINDINGS_MAX, REVIEW_SCOPE_MAX_CHARS, REVIEW_STILL_OPEN_MAX,
    TIME_BOX_MAX_HOURS, TIME_BOX_MIN_HOURS, TITLE_MAX_CHARS,
};
use crate::link::is_pull_request;
use crate::model::TaskKind;
use crate::text;

/// One day, in milliseconds.
const DAY_MS: u64 = 24 * 60 * 60 * 1_000;

/// What a review looks at: one aspect of the project's health.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Lens {
    /// The state of the board itself: stale claims, block age, unanswered
    /// questions, milestone drift, and chains. Sync computes it without an
    /// agent.
    Board,
    /// Vulnerabilities, advisories, secrets, and dependency changes.
    Security,
    /// The structure of the code and its boundaries.
    Structure,
    /// Documentation and the instructions agents read.
    Docs,
    /// Design decisions: whether the standing ones still hold.
    Design,
    /// Delivery health: CI minutes, flakes, build time, and coverage.
    Delivery,
}

impl Lens {
    /// Every lens, in the order a status lists them.
    pub const ALL: [Self; 6] = [
        Self::Board,
        Self::Security,
        Self::Structure,
        Self::Docs,
        Self::Design,
        Self::Delivery,
    ];

    /// Returns the lens's name, as it is serialized.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Board => "board",
            Self::Security => "security",
            Self::Structure => "structure",
            Self::Docs => "docs",
            Self::Design => "design",
            Self::Delivery => "delivery",
        }
    }

    /// Returns the lens `name` names, as [`Lens::as_str`] spells it.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|lens| lens.as_str() == name)
    }

    /// Returns the scope template a project starts the lens with: one line
    /// that says what its review reads.
    pub fn default_scope(self) -> &'static str {
        match self {
            Self::Board => {
                "Stale claims, block age, unanswered questions, milestone drift, chains."
            }
            Self::Security => {
                "Advisories, vulnerable or unmaintained dependencies, secrets, and unsafe code."
            }
            Self::Structure => "Module boundaries, dependency direction, duplication, and size.",
            Self::Docs => "Documents and agent instructions that no longer match the code.",
            Self::Design => "Standing design decisions and whether the code still follows them.",
            Self::Delivery => "CI minutes, flaky tests, build time, and coverage.",
        }
    }
}

/// How often and how a lens is reviewed in one project.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Schedule {
    /// Whether Sync files reviews of the lens.
    pub enabled: bool,
    /// Days between reviews, from [`REVIEW_EVERY_DAYS_MIN`] to
    /// [`REVIEW_EVERY_DAYS_MAX`], counted from the last review.
    pub every_days: u64,
    /// The lens this schedule is for; a project holds one for each lens at
    /// most.
    pub lens: Lens,
    /// The milestone that holds the review tasks and is the fallback
    /// destination of findings that name none: its number.
    pub milestone: u64,
    /// When the next review is due, in milliseconds since the Unix epoch;
    /// left out until a review has been scheduled, which [`is_due`] reads as
    /// due at once. A Sync older than the field leaves it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_due_at_ms: Option<u64>,
    /// Whether a large change of the project's dependencies makes a review
    /// due before its time.
    #[serde(default)]
    pub on_dependency_change: bool,
    /// What the review reads and looks for, a template of at most
    /// [`REVIEW_SCOPE_MAX_CHARS`] characters; may be empty.
    #[serde(default)]
    pub scope: String,
    /// How many whole hours a review may take, as a task's time box.
    pub time_box_hours: u64,
}

/// The schedule of a lens as a project keeps it: the schedule, with who last
/// set it and when.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ReviewSchedule {
    /// The schedule.
    pub schedule: Schedule,
    /// The GitHub login of the account that last set it.
    pub updated_by: String,
    /// When it was last changed, in milliseconds since the Unix epoch.
    pub updated_at_ms: u64,
}

/// Orders `schedules` by lens, as [`Lens::ALL`] lists the lenses, which is
/// how every read answers them.
pub fn sort(schedules: &mut [ReviewSchedule]) {
    schedules.sort_by_key(|kept| {
        Lens::ALL
            .iter()
            .position(|lens| *lens == kept.schedule.lens)
    });
}

/// A lens at its agreed cadence, before a project gives it a milestone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Preset {
    /// Days between reviews.
    pub every_days: u64,
    /// The lens.
    pub lens: Lens,
    /// Whether a large change of dependencies makes a review due.
    pub on_dependency_change: bool,
    /// How many whole hours a review may take.
    pub time_box_hours: u64,
}

impl Preset {
    /// Returns the enabled schedule of this preset whose reviews are filed in
    /// `milestone`, with the lens's default scope and no review scheduled
    /// yet.
    pub fn schedule(self, milestone: u64) -> Schedule {
        Schedule {
            enabled: true,
            every_days: self.every_days,
            lens: self.lens,
            milestone,
            next_due_at_ms: None,
            on_dependency_change: self.on_dependency_change,
            scope: self.lens.default_scope().to_owned(),
            time_box_hours: self.time_box_hours,
        }
    }
}

/// Returns the six lenses a project starts with, in [`Lens::ALL`]'s order:
/// the board daily, security every 14 days and on a large dependency change,
/// structure and docs monthly, and design and delivery quarterly.
///
/// The board is computed by Sync itself, so its time box is the shortest.
pub fn preset() -> [Preset; 6] {
    Lens::ALL.map(Lens::preset)
}

impl Lens {
    /// Returns the cadence a project starts the lens with.
    pub fn preset(self) -> Preset {
        let (every_days, on_dependency_change, time_box_hours) = match self {
            Self::Board => (1, false, 1),
            Self::Security => (14, true, 4),
            Self::Structure => (30, false, 3),
            Self::Docs => (30, false, 2),
            Self::Design => (90, false, 3),
            Self::Delivery => (90, false, 2),
        };

        Preset {
            every_days,
            lens: self,
            on_dependency_change,
            time_box_hours,
        }
    }
}

/// What an owner changes of a lens's schedule: each field left out keeps the
/// schedule's value, or for a lens with no schedule yet, the lens's
/// [`Lens::preset`].
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ScheduleEdit {
    /// Whether Sync files reviews of the lens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Days between reviews.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub every_days: Option<u64>,
    /// The number of the milestone that holds the review tasks; required
    /// for a lens with no schedule yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub milestone: Option<u64>,
    /// Whether a large change of dependencies makes a review due.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_dependency_change: Option<bool>,
    /// What the review reads and looks for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// How many whole hours a review may take.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_box_hours: Option<u64>,
}

impl ScheduleEdit {
    /// Returns the schedule of `lens` after the edit, on a project whose
    /// schedule of the lens is `current`. It is not checked: [`check_schedule`]
    /// does that.
    ///
    /// # Errors
    ///
    /// Returns the refusal's text, which names `milestone` first, for a lens
    /// with no schedule and no milestone to hold its reviews.
    pub fn apply(&self, lens: Lens, current: Option<&Schedule>) -> Result<Schedule, String> {
        let base = match (current, self.milestone) {
            (Some(current), _) => current.clone(),
            (None, Some(milestone)) => lens.preset().schedule(milestone),
            (None, None) => {
                return Err(format!(
                    "milestone must be set: the {} lens has no schedule yet, so name the \
                     milestone that holds its reviews",
                    lens.as_str()
                ));
            }
        };

        Ok(Schedule {
            enabled: self.enabled.unwrap_or(base.enabled),
            every_days: self.every_days.unwrap_or(base.every_days),
            milestone: self.milestone.unwrap_or(base.milestone),
            on_dependency_change: self
                .on_dependency_change
                .unwrap_or(base.on_dependency_change),
            scope: self.scope.clone().unwrap_or(base.scope),
            time_box_hours: self.time_box_hours.unwrap_or(base.time_box_hours),
            ..base
        })
    }
}

/// Checks `schedule` and returns it with its scope cleaned as multi-line
/// text.
///
/// # Errors
///
/// Returns the refusal's text, which names the field first, for `every_days`
/// outside [`REVIEW_EVERY_DAYS_MIN`] to [`REVIEW_EVERY_DAYS_MAX`],
/// `time_box_hours` outside [`TIME_BOX_MIN_HOURS`] to [`TIME_BOX_MAX_HOURS`],
/// a `scope` longer than [`REVIEW_SCOPE_MAX_CHARS`] once cleaned, and a
/// `milestone` of 0.
pub fn check_schedule(schedule: &Schedule) -> Result<Schedule, String> {
    if !(REVIEW_EVERY_DAYS_MIN..=REVIEW_EVERY_DAYS_MAX).contains(&schedule.every_days) {
        return Err(format!(
            "every_days must be {REVIEW_EVERY_DAYS_MIN} to {REVIEW_EVERY_DAYS_MAX} whole days"
        ));
    }
    if !(TIME_BOX_MIN_HOURS..=TIME_BOX_MAX_HOURS).contains(&schedule.time_box_hours) {
        return Err(format!(
            "time_box_hours must be {TIME_BOX_MIN_HOURS} to {TIME_BOX_MAX_HOURS} whole hours"
        ));
    }
    if schedule.milestone == 0 {
        return Err("milestone must name a milestone: its number, from 1".to_owned());
    }
    let scope = text::bounded(
        "scope",
        text::text(&schedule.scope),
        0,
        REVIEW_SCOPE_MAX_CHARS,
    )?;

    Ok(Schedule {
        scope,
        ..schedule.clone()
    })
}

/// Returns whether a review of `schedule` is due at `now_ms`: it is enabled
/// and either its time came, or it was never scheduled, or
/// `dependencies_changed` says the project's dependencies changed enough and
/// the schedule reviews on that.
pub fn is_due(schedule: &Schedule, now_ms: u64, dependencies_changed: bool) -> bool {
    schedule.enabled
        && (schedule
            .next_due_at_ms
            .is_none_or(|next_due_at_ms| next_due_at_ms <= now_ms)
            || (schedule.on_dependency_change && dependencies_changed))
}

/// Returns when the review after the one recorded at `reviewed_at_ms` is
/// due, `every_days` later, in milliseconds since the Unix epoch, saturating
/// at the largest time.
///
/// It counts from the review itself, never from the time the last one was
/// due, so a late review never leaves a backlog to catch up on: however many
/// periods passed, one review is due next.
pub fn next_due(reviewed_at_ms: u64, every_days: u64) -> u64 {
    reviewed_at_ms.saturating_add(every_days.saturating_mul(DAY_MS))
}

/// How serious a finding is. A vulnerability is always [`Severity::High`].
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Needs work soon: a vulnerability, a broken guarantee, or a fault that
    /// grows.
    High,
    /// Worth planning.
    Medium,
    /// Worth doing when it is cheap.
    Low,
}

impl Severity {
    /// Every severity, most serious first.
    pub const ALL: [Self; 3] = [Self::High, Self::Medium, Self::Low];

    /// Returns the severity's name, as it is serialized.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
        }
    }

    /// Returns the severity `name` names, as [`Severity::as_str`] spells it.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|severity| severity.as_str() == name)
    }
}

/// What came of a finding; each names the task that carries it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// The review filed a task, bug, or spike for it: its number.
    Filed(u64),
    /// It was found by an earlier review and is still open: the number of the
    /// task filed then.
    StillOpen(u64),
    /// It needs the owner's decision, such as a new milestone: the number of
    /// the task that holds the proposal.
    Proposed(u64),
}

/// One thing a review found.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Finding {
    /// What came of it.
    pub outcome: Outcome,
    /// How serious it is.
    pub severity: Severity,
    /// What it is, one line of at most
    /// [`TITLE_MAX_CHARS`] characters.
    pub title: String,
}

/// The commit of a repository a review read.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Commit {
    /// The commit's hash, at most [`REVIEW_COMMIT_MAX_CHARS`] characters.
    pub commit: String,
    /// The repository, as `owner/name`.
    pub repository: String,
}

/// What a finished review leaves behind: the per-lens record that a status
/// and a trend read.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ReviewRecord {
    /// When the review was recorded, in milliseconds since the Unix epoch.
    pub at_ms: u64,
    /// Whether the review found nothing: it holds no finding. A lens with
    /// nothing wrong is recorded too.
    pub clean: bool,
    /// The commits the review read, at most [`REVIEW_COMMITS_MAX`]; left
    /// out when it read none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commits: Vec<Commit>,
    /// What it found, at most [`REVIEW_FINDINGS_MAX`]; left out for a clean
    /// review.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<Finding>,
    /// The lens it reviewed.
    pub lens: Lens,
    /// The tasks of earlier findings that are still open and that this
    /// review did not report again, at most [`REVIEW_STILL_OPEN_MAX`]; left
    /// out when there is none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub still_open: Vec<u64>,
    /// The review task that made the record.
    pub task: u64,
}

/// What a review task keeps of the review it carries out, beside the task
/// itself.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ReviewTask {
    /// The lens it reviews.
    pub lens: Lens,
    /// The event sequence after which changes belong to this review: the
    /// sequence of the last review of the lens.
    pub since_seq: u64,
    /// The time after which changes belong to this review, in milliseconds
    /// since the Unix epoch: the time of the last review of the lens.
    pub since_ms: u64,
    /// How many whole hours it may take, from [`TIME_BOX_MIN_HOURS`] to
    /// [`TIME_BOX_MAX_HOURS`].
    pub time_box_hours: u64,
}

/// Checks the finish of task `number` of kind `kind` with `record` and
/// `result_url`, and returns the record to keep, cleaned: a review needs a
/// record and leads to no pull request, and no other kind takes a record.
///
/// # Errors
///
/// Returns the refusal's text, which names the field first, for a review
/// without a `record` or with a `result_url` that names a pull request; a
/// `record` made for another task, with more findings, commits, or open
/// earlier findings than their limits, with a finding whose title is empty
/// or longer than its limit, a commit or repository that is empty or too
/// long, and a clean record that holds findings. For any other kind it
/// refuses a record.
pub fn check_finish(
    number: u64,
    kind: TaskKind,
    record: Option<&ReviewRecord>,
    result_url: Option<&str>,
) -> Result<Option<ReviewRecord>, String> {
    if kind != TaskKind::Review {
        return if record.is_some() {
            Err(format!(
                "record is for a review only, and #{number} is a {}: finish it without record",
                kind.as_str()
            ))
        } else {
            Ok(None)
        };
    }
    let record = record.ok_or_else(|| {
        format!(
            "record must be set to finish review #{number}: say what the review found, or that \
             the lens is clean"
        )
    })?;
    if result_url.is_some_and(is_pull_request) {
        return Err(format!(
            "result_url names a pull request, and review #{number} leads to none: give a report \
             or no result_url"
        ));
    }

    check_record(number, record).map(Some)
}

/// Checks `record` of review `number` and returns it cleaned.
///
/// # Errors
///
/// Returns the refusal's text, which names the field first, as
/// [`check_finish`] says.
fn check_record(number: u64, record: &ReviewRecord) -> Result<ReviewRecord, String> {
    if record.task != number {
        return Err(format!(
            "record.task must be {number}, the review that finishes, and it is {}",
            record.task
        ));
    }
    if record.clean && !record.findings.is_empty() {
        return Err(
            "record.clean must be false when the record lists findings: a clean review finds \
             nothing"
                .to_owned(),
        );
    }
    if !record.clean && record.findings.is_empty() {
        return Err(
            "record.clean must be true when the record lists no findings: record a clean lens as \
             clean"
                .to_owned(),
        );
    }
    check_count(
        "record.findings",
        record.findings.len(),
        REVIEW_FINDINGS_MAX,
    )?;
    check_count(
        "record.still_open",
        record.still_open.len(),
        REVIEW_STILL_OPEN_MAX,
    )?;
    check_count("record.commits", record.commits.len(), REVIEW_COMMITS_MAX)?;
    let findings = record
        .findings
        .iter()
        .zip(1..)
        .map(|(finding, position): (&Finding, u64)| {
            Ok(Finding {
                title: text::bounded(
                    &format!("record.findings: title of finding {position}"),
                    text::line(&finding.title),
                    1,
                    TITLE_MAX_CHARS,
                )?,
                ..finding.clone()
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let commits = record
        .commits
        .iter()
        .zip(1..)
        .map(|(commit, position): (&Commit, u64)| {
            Ok(Commit {
                commit: text::bounded(
                    &format!("record.commits: commit {position}"),
                    text::line(&commit.commit),
                    1,
                    REVIEW_COMMIT_MAX_CHARS,
                )?,
                repository: text::bounded(
                    &format!("record.commits: repository of commit {position}"),
                    text::line(&commit.repository),
                    1,
                    REPOSITORY_MAX_CHARS,
                )?,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;

    Ok(ReviewRecord {
        commits,
        findings,
        ..record.clone()
    })
}

/// Returns an error naming `field` when it lists more than `max` entries.
fn check_count(field: &str, count: usize, max: usize) -> Result<(), String> {
    if count > max {
        return Err(format!("{field} must list at most {max} entries"));
    }

    Ok(())
}

#[cfg(test)]
#[path = "review_test.rs"]
mod tests;
