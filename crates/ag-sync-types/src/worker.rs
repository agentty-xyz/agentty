//! A worker: one machine's harness that reports its resources to Sync, in a
//! pool of the account's machines, and the rules every reader computes alike:
//! how many tasks it may take now and whether it still reports.
//!
//! The harness measures; Sync keeps the latest report. Which tasks a worker
//! runs is never reported: Sync derives it from the claims, and passes the
//! count to [`free_slots`].

use serde::{Deserialize, Serialize};

use crate::limit::{DISK_FLOOR_GB, WORKER_OFFLINE_AFTER_MS};

/// How much pressure a machine's memory is under, as its harness measures it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryPressure {
    /// Memory is plentiful.
    Normal,
    /// Memory is getting short; the machine still takes work.
    Warn,
    /// Memory is short enough that more work would swap or be killed, so the
    /// machine takes no more.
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

/// What a harness reports of its machine.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WorkerReport {
    /// Free disk, in gigabytes, at most
    /// [`WORKER_DISK_GB_MAX`](crate::limit::WORKER_DISK_GB_MAX).
    pub free_disk_gb: u64,
    /// Most tasks the machine runs at once, 1 to
    /// [`WORKER_SLOTS_MAX`](crate::limit::WORKER_SLOTS_MAX).
    pub max_slots: u32,
    /// How much pressure the memory is under.
    pub memory_pressure: MemoryPressure,
    /// What the machine is called, unique among the account's workers
    /// whatever the letter case.
    pub name: String,
    /// The pool the machine belongs to.
    pub pool: String,
    /// The repositories checked out on the machine, as `owner/name`, at most
    /// [`PROJECT_REPOSITORIES_MAX`](crate::limit::PROJECT_REPOSITORIES_MAX).
    #[serde(default)]
    pub repositories: Vec<String>,
}

/// A worker as Sync answers it: its latest report and what follows from it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Worker {
    /// How many more tasks it takes now, by [`free_slots`].
    pub free_slots: u32,
    /// Whether it reported recently enough, by [`is_online`].
    pub online: bool,
    /// When Sync took the report, in Unix epoch milliseconds.
    pub reported_at_ms: u64,
    /// The latest report.
    #[serde(flatten)]
    pub report: WorkerReport,
}

/// Why a worker has no free slot.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NoSlots {
    /// Every slot runs a task.
    Busy,
    /// Free disk is below [`DISK_FLOOR_GB`].
    Disk,
    /// Memory pressure is critical.
    Memory,
}

/// Returns why `report`'s worker takes no task while it runs `running`, or
/// none when it has a free slot. A full disk or memory is named before busy
/// slots, because it stays after a task ends.
#[must_use]
pub fn no_slots(report: &WorkerReport, running: u32) -> Option<NoSlots> {
    if report.memory_pressure == MemoryPressure::Critical {
        Some(NoSlots::Memory)
    } else if report.free_disk_gb < DISK_FLOOR_GB {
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

/// Returns whether a worker whose latest report came at `reported_at_ms` is
/// online at `now_ms`: it reported less than [`WORKER_OFFLINE_AFTER_MS`]
/// ago, or its report is in the future.
#[must_use]
pub fn is_online(reported_at_ms: u64, now_ms: u64) -> bool {
    now_ms.saturating_sub(reported_at_ms) < WORKER_OFFLINE_AFTER_MS
}

#[cfg(test)]
#[path = "worker_test.rs"]
mod tests;
