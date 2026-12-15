//! A worker: one machine's harness that reports its resources to Sync, in a
//! pool of the account's machines, and the rules every reader computes alike:
//! how many tasks it may take now, which tasks it takes, and whether it still
//! reports.
//!
//! The harness measures; Sync keeps the latest report. Which tasks a worker
//! runs is never reported: Sync derives it from the live claims that name the
//! worker, and passes the count of those that are not stale, [`slots_used`],
//! to [`free_slots`].

use serde::{Deserialize, Serialize};

use crate::human_input::{self, When};
use crate::limit::{DISK_FLOOR_GB, WORKER_NAME_MAX_CHARS, WORKER_OFFLINE_AFTER_MS};
use crate::model::{TaskKind, TaskSummary};
use crate::repository;

/// How much pressure a machine's memory is under, as its harness measures it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryPressure {
    /// Memory is plentiful.
    Normal,
    /// Memory is getting short, so the machine takes no more work.
    Warn,
    /// Memory is short enough that more work would swap or be killed.
    Critical,
}

impl MemoryPressure {
    /// Returns the name a store keeps: the one the JSON form uses.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Warn => "warn",
            Self::Critical => "critical",
        }
    }

    /// Returns the pressure `text` names, as [`MemoryPressure::as_str`]
    /// spells it.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        [Self::Normal, Self::Warn, Self::Critical]
            .into_iter()
            .find(|pressure| pressure.as_str() == text)
    }
}

/// What a harness reports of its machine: what it has, what it uses, and
/// what it may take on.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct WorkerReport {
    /// Logical CPU cores, 1 to
    /// [`WORKER_CORES_MAX`](crate::limit::WORKER_CORES_MAX).
    pub cores: u32,
    /// Free disk, in gigabytes, below which the machine takes no task;
    /// [`DISK_FLOOR_GB`] when the report leaves it out. Read it with
    /// [`WorkerReport::floor_gb`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_floor_gb: Option<u64>,
    /// Free disk, in gigabytes, at most `disk_total_gb`.
    pub disk_free_gb: u64,
    /// Disk size, in gigabytes, at most
    /// [`WORKER_DISK_GB_MAX`](crate::limit::WORKER_DISK_GB_MAX).
    pub disk_total_gb: u64,
    /// Load average over the last minute, 0 to
    /// [`WORKER_LOAD_MAX`](crate::limit::WORKER_LOAD_MAX).
    pub load_1m: f64,
    /// Load average over the last 5 minutes, as `load_1m` is bounded.
    pub load_5m: f64,
    /// Load average over the last 15 minutes, as `load_1m` is bounded.
    pub load_15m: f64,
    /// Most tasks the machine runs at once, 1 to
    /// [`WORKER_SLOTS_MAX`](crate::limit::WORKER_SLOTS_MAX).
    pub max_slots: u32,
    /// How much pressure the memory is under.
    pub memory_pressure: MemoryPressure,
    /// What the machine is called, as [`is_name`] allows, unique among the
    /// account's workers whatever the letter case.
    pub name: String,
    /// The pool the machine belongs to, as [`is_name`] allows.
    pub pool: String,
    /// The repositories checked out on the machine, as `owner/name`, at most
    /// [`PROJECT_REPOSITORIES_MAX`](crate::limit::PROJECT_REPOSITORIES_MAX).
    #[serde(default)]
    pub repositories: Vec<String>,
}

impl WorkerReport {
    /// Returns the free disk, in gigabytes, below which the machine takes no
    /// task: the report's `disk_floor_gb`, or [`DISK_FLOOR_GB`].
    #[must_use]
    pub fn floor_gb(&self) -> u64 {
        self.disk_floor_gb.unwrap_or(DISK_FLOOR_GB)
    }
}

/// Returns whether `text` may name a worker or a pool: 1 to
/// [`WORKER_NAME_MAX_CHARS`] ASCII letters, digits, `.`, `_`, and `-`, not
/// made only of dots. A worker's name is a segment of the path that removes
/// it, and a URL path resolves `.` and `..` away, so a name of dots alone
/// could never be removed by its path.
#[must_use]
pub fn is_name(text: &str) -> bool {
    let allowed = |character: char| character.is_ascii_alphanumeric() || "._-".contains(character);

    (1..=WORKER_NAME_MAX_CHARS).contains(&text.len())
        && text.chars().all(allowed)
        && !text.chars().all(|character| character == '.')
}

/// A worker as Sync answers it: its latest report and what follows from it.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Worker {
    /// How many more tasks it takes now, by [`free_slots`].
    pub free_slots: u32,
    /// Whether it reported recently enough, by [`is_online`].
    pub online: bool,
    /// The latest report.
    pub report: WorkerReport,
    /// When Sync took the report, in Unix epoch milliseconds.
    pub reported_at_ms: u64,
    /// The tasks its live claims hold, by project key and number. Only the
    /// ones that are not stale use a slot.
    #[serde(default)]
    pub running: Vec<RunningTask>,
}

/// A task a worker runs: one of its account's live claims that names the
/// worker.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RunningTask {
    /// The task's number within its project.
    pub number: u64,
    /// The key of the task's project.
    pub project: String,
    /// Whether the claim has been quiet past the stale threshold. A stale
    /// task uses no slot.
    pub stale: bool,
    /// The task's title.
    pub title: String,
}

/// Returns how many of `running` use a slot: those that are not stale.
#[must_use]
pub fn slots_used(running: &[RunningTask]) -> u32 {
    let used = running.iter().filter(|task| !task.stale).count();

    u32::try_from(used).unwrap_or(u32::MAX)
}

/// Why a worker has no free slot.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NoSlots {
    /// Every slot runs a task.
    Busy,
    /// Free disk is below the report's floor, [`WorkerReport::floor_gb`].
    Disk,
    /// The load average over the last minute is at or above the cores.
    Load,
    /// Memory pressure is not `normal`.
    Memory,
}

/// Returns why `report`'s worker takes no task while it runs `running`, or
/// none when it has a free slot. A busy processor, memory, or disk is named
/// before busy slots, because it can stay after a task ends.
#[must_use]
pub fn no_slots(report: &WorkerReport, running: u32) -> Option<NoSlots> {
    if report.load_1m >= f64::from(report.cores) {
        Some(NoSlots::Load)
    } else if report.memory_pressure != MemoryPressure::Normal {
        Some(NoSlots::Memory)
    } else if report.disk_free_gb < report.floor_gb() {
        Some(NoSlots::Disk)
    } else if running >= report.max_slots {
        Some(NoSlots::Busy)
    } else {
        None
    }
}

/// Returns how many more tasks the worker of `report` takes while it runs
/// `running`: its slots less the running tasks, and none when [`no_slots`]
/// says why.
#[must_use]
pub fn free_slots(report: &WorkerReport, running: u32) -> u32 {
    match no_slots(report, running) {
        Some(_) => 0,
        None => report.max_slots - running,
    }
}

/// Returns whether the worker of `report` serves a project that lists
/// `repositories`: it has one of them checked out.
#[must_use]
pub fn serves(report: &WorkerReport, repositories: &[String]) -> bool {
    repositories
        .iter()
        .any(|listed| repository::find(&report.repositories, listed).is_some())
}

/// Returns whether the worker of `report` takes `task`, one of a project's
/// tasks ready to take: a task or a bug, not a checkpoint, done in a
/// repository the worker has checked out, whose forecast needs no person's
/// answer before it starts or while it runs. That is stricter than a claim,
/// which waits only for an answer due before the start, because a worker
/// runs unattended.
#[must_use]
pub fn takes(report: &WorkerReport, task: &TaskSummary) -> bool {
    task.kind != TaskKind::Checkpoint
        && task
            .repository
            .as_deref()
            .is_some_and(|name| repository::find(&report.repositories, name).is_some())
        && [When::BeforeStart, When::MidWork].into_iter().all(|when| {
            !human_input::gates(
                task.human_input.as_ref(),
                task.human_input_recorded.as_ref(),
                when,
            )
        })
}

/// Returns whether a worker whose latest report came at `reported_at_ms` is
/// online at `now_ms`: it reported at most [`WORKER_OFFLINE_AFTER_MS`] ago,
/// or its report is in the future.
#[must_use]
pub fn is_online(reported_at_ms: u64, now_ms: u64) -> bool {
    now_ms.saturating_sub(reported_at_ms) <= WORKER_OFFLINE_AFTER_MS
}

#[cfg(test)]
#[path = "worker_test.rs"]
mod tests;
