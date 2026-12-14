//! Workers: the machines of an account that report their resources, each in
//! a pool. The rules of a report and of the values it yields live in
//! [`ag_sync_types::worker`], which every reader shares; these functions
//! validate a report into a [`Refusal`] that names the field, and add what
//! only Sync decides: how many workers an account keeps and when one may be
//! removed.

use ag_sync_types::limit::{
    WORKER_CORES_MAX, WORKER_DISK_GB_MAX, WORKER_LOAD_MAX, WORKER_NAME_MAX_CHARS, WORKER_SLOTS_MAX,
    WORKERS_MAX,
};
use ag_sync_types::repository;
use ag_sync_types::worker::{self, RunningTask, Worker, WorkerReport};

use crate::domain::project::ProjectKey;
use crate::domain::refusal::Refusal;
use crate::domain::task::{Hold, Staleness};

/// The latest report of a worker, and when Sync took it.
#[derive(Clone, Debug, PartialEq)]
pub struct Reported {
    /// What the harness reported, validated.
    pub report: WorkerReport,
    /// When Sync took it, in Unix epoch milliseconds.
    pub reported_at_ms: u64,
}

impl Reported {
    /// Returns the worker as an answer shows it at `staleness`, with the
    /// tasks of `claims`, live claims of its account, that name it.
    pub fn view(&self, staleness: Staleness, claims: &[WorkerClaim]) -> Worker {
        let running: Vec<RunningTask> = claims
            .iter()
            .filter(|claim| {
                claim
                    .hold
                    .worker
                    .as_deref()
                    .is_some_and(|name| key(name) == key(&self.report.name))
            })
            .map(|claim| RunningTask {
                number: claim.number,
                project: claim.project.as_str().to_owned(),
                stale: staleness.is_stale(&claim.hold),
                title: claim.title.clone(),
            })
            .collect();

        Worker {
            free_slots: worker::free_slots(&self.report, worker::slots_used(&running)),
            online: worker::is_online(self.reported_at_ms, staleness.now_ms),
            reported_at_ms: self.reported_at_ms,
            report: self.report.clone(),
            running,
        }
    }
}

/// A live claim of an account that names one of its workers, with the task
/// it holds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkerClaim {
    /// The claim.
    pub hold: Hold,
    /// The task's number.
    pub number: u64,
    /// The key of the task's project.
    pub project: ProjectKey,
    /// The task's title.
    pub title: String,
}

/// Returns the key that holds one worker per account and name whatever the
/// letter case of the name.
pub fn key(name: &str) -> String {
    name.to_ascii_lowercase()
}

/// Returns `report` when each field is valid.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming the first field that is not: `name`
/// or `pool` unless 1 to [`WORKER_NAME_MAX_CHARS`] ASCII letters, digits,
/// `.`, `_`, and `-` other than `.` and `..`; `cores` unless 1 to
/// [`WORKER_CORES_MAX`]; a load average unless 0 to [`WORKER_LOAD_MAX`];
/// `disk_total_gb` or `disk_floor_gb` above [`WORKER_DISK_GB_MAX`];
/// `disk_free_gb` above `disk_total_gb`; `max_slots` unless 1 to
/// [`WORKER_SLOTS_MAX`]; `repositories` unless each names a repository, at most
/// as many as a project lists.
pub fn check(report: WorkerReport) -> Result<WorkerReport, Refusal> {
    identifier("name", &report.name)?;
    identifier("pool", &report.pool)?;
    if !(1..=WORKER_CORES_MAX).contains(&report.cores) {
        return Err(Refusal::invalid(format!(
            "cores must be 1 to {WORKER_CORES_MAX}"
        )));
    }
    for (field, load) in [
        ("load_1m", report.load_1m),
        ("load_5m", report.load_5m),
        ("load_15m", report.load_15m),
    ] {
        if !(0.0..=f64::from(WORKER_LOAD_MAX)).contains(&load) {
            return Err(Refusal::invalid(format!(
                "{field} must be 0 to {WORKER_LOAD_MAX}"
            )));
        }
    }
    if report.disk_total_gb > WORKER_DISK_GB_MAX {
        return Err(Refusal::invalid(format!(
            "disk_total_gb must be at most {WORKER_DISK_GB_MAX}"
        )));
    }
    if report.disk_free_gb > report.disk_total_gb {
        return Err(Refusal::invalid(
            "disk_free_gb must be at most disk_total_gb",
        ));
    }
    if report
        .disk_floor_gb
        .is_some_and(|floor| floor > WORKER_DISK_GB_MAX)
    {
        return Err(Refusal::invalid(format!(
            "disk_floor_gb must be at most {WORKER_DISK_GB_MAX}"
        )));
    }
    if !(1..=WORKER_SLOTS_MAX).contains(&report.max_slots) {
        return Err(Refusal::invalid(format!(
            "max_slots must be 1 to {WORKER_SLOTS_MAX}"
        )));
    }
    let repositories =
        repository::collapsed("repositories", &report.repositories).map_err(Refusal::Invalid)?;

    Ok(WorkerReport {
        repositories,
        ..report
    })
}

/// Returns an error unless `value`, the field `field`, is 1 to
/// [`WORKER_NAME_MAX_CHARS`] ASCII letters, digits, `.`, `_`, and `-`, and
/// not `.` or `..`, which a URL path cannot carry as one segment.
pub(crate) fn identifier(field: &str, value: &str) -> Result<(), Refusal> {
    let allowed = |character: char| character.is_ascii_alphanumeric() || "._-".contains(character);
    if value.is_empty()
        || value.len() > WORKER_NAME_MAX_CHARS
        || !value.chars().all(allowed)
        || matches!(value, "." | "..")
    {
        return Err(Refusal::invalid(format!(
            "{field} must be 1 to {WORKER_NAME_MAX_CHARS} ASCII letters, digits, '.', '_', and \
             '-', other than '.' and '..'"
        )));
    }

    Ok(())
}

/// Decides whether an account that keeps `held` workers takes one more.
///
/// # Errors
///
/// Refuses with [`Refusal::LimitReached`] when it keeps [`WORKERS_MAX`].
pub fn check_room(held: usize) -> Result<(), Refusal> {
    if held >= WORKERS_MAX {
        return Err(Refusal::LimitReached(format!(
            "The account has {WORKERS_MAX} workers, its limit; remove an offline one first"
        )));
    }

    Ok(())
}

/// Decides whether the worker `reported` may be removed at `now_ms`.
///
/// # Errors
///
/// Refuses with [`Refusal::WorkerOnline`] while the worker is online.
pub fn check_removal(reported: &Reported, now_ms: u64) -> Result<(), Refusal> {
    if worker::is_online(reported.reported_at_ms, now_ms) {
        return Err(Refusal::WorkerOnline(reported.report.name.clone()));
    }

    Ok(())
}

#[cfg(test)]
#[path = "worker_test.rs"]
mod tests;
