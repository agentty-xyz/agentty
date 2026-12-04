//! Agentty's rules for recording a session's provider exchanges, which a
//! user turns on with [`EXCHANGE_DIRECTORY_ENV`]: where the recording may
//! go, and how a turn tells the user that nothing is recorded.
//!
//! A recording holds prompts and is written outside the command sandbox, so
//! its directory must lie where a session's commands can neither read nor
//! write: outside the worktree and Agentty's data, hidden from commands,
//! and unknown to them.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use ag_contracts::TurnNotice;
use ag_harness::provider::EXCHANGE_DIRECTORY_ENV;

/// Longest a process waits at its end for the recorded exchanges to be
/// written.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(5);

/// Reasons no exchange is recorded that no turn has shown yet. A recording
/// is one per process and ends on another thread, so the next notices a
/// turn takes carry them.
static PENDING: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Whether this process already reported a refused directory.
static HAS_REFUSED: AtomicBool = AtomicBool::new(false);

/// Whether this process stopped recording because a command sandbox could
/// not hide the directory.
static IS_OFF: AtomicBool = AtomicBool::new(false);

/// Why a directory named through `..` is refused.
const NAMED_THROUGH_PARENT: &str = "is named through `..`. Name the directory by its own path.";

/// Why a directory inside or around a reserved one is refused.
const OVERLAPS: &str =
    "overlaps the session's worktree or Agentty's data. Name a directory outside both.";

/// Why a directory the command sandbox refuses to hide is refused.
const NOT_HIDDEN: &str = "cannot be hidden from the session's commands. Name another directory.";

/// Returns the directory `environment` asks exchanges to be recorded to, or
/// `None` when it names none or a relative path, which records nothing, or
/// once [`turn_off`] ended recording for this process.
pub(crate) fn directory(environment: &BTreeMap<String, String>) -> Option<PathBuf> {
    environment
        .get(EXCHANGE_DIRECTORY_ENV)
        .map(PathBuf::from)
        .filter(|directory| directory.is_absolute() && !IS_OFF.load(Ordering::Relaxed))
}

/// Takes the recording directory out of `environment`, and reports that
/// once, when it is named through `..`, whose target only the file system
/// knows, or lies inside one of the `reserved` directories, which a
/// session's commands can write or Agentty keeps to itself, or holds one of
/// them. A directory that stays is created for the user alone, so the
/// command sandbox can hide it before anything is recorded.
pub(crate) async fn vet(environment: &mut BTreeMap<String, String>, reserved: &[&Path]) {
    let Some(directory) = directory(environment) else {
        return;
    };
    // An absolute path always resolves.
    let resolved = resolve(&directory).unwrap_or_default();
    let overlaps = |reserved: &&Path| {
        resolve(reserved).is_some_and(|reserved| {
            resolved.starts_with(&reserved) || reserved.starts_with(&resolved)
        })
    };
    let refusal = if directory
        .components()
        .any(|part| part == Component::ParentDir)
    {
        Some(NAMED_THROUGH_PARENT)
    } else {
        reserved.iter().any(overlaps).then_some(OVERLAPS)
    };
    if let Some(why) = refusal {
        environment.remove(EXCHANGE_DIRECTORY_ENV);
        refuse(&directory, why);

        return;
    }
    let mut builder = tokio::fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    // A directory that cannot be created is reported by the recording.
    let _ = builder.create(&directory).await;
}

/// Ends recording for this process because the command sandbox refuses to
/// hide `directory`, and reports that once: prompts are never recorded
/// where a session's commands could read them.
pub(crate) fn turn_off(directory: &Path) {
    IS_OFF.store(true, Ordering::Relaxed);
    refuse(directory, NOT_HIDDEN);
}

/// Reports that nothing is recorded to `directory` and `why`, unless this
/// process reported a refused directory before.
fn refuse(directory: &Path, why: &str) {
    let is_first = !HAS_REFUSED.swap(true, Ordering::Relaxed);
    let reason = format!(
        "Provider exchanges are not recorded: `{}`, which {EXCHANGE_DIRECTORY_ENV} names, {why}",
        directory.display()
    );
    is_first.then(|| report(&reason));
}

/// Waits, for a bounded time, until the exchanges recorded so far are
/// written. Their files are written by a thread of their own, so a process
/// calls this before it exits to keep its last exchange.
pub async fn flush_exchange_recordings() {
    let flush = || ag_harness::model::flush_exchange_recordings(FLUSH_TIMEOUT);
    let _ = tokio::task::spawn_blocking(flush).await;
}

/// Keeps `reason`, why no exchange is recorded, for the next turn to show.
pub(crate) fn report(reason: &str) {
    PENDING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(reason.to_string());
}

/// Returns the notices for the reasons reported since the last call.
pub(crate) fn take_notices() -> Vec<TurnNotice> {
    std::mem::take(&mut *PENDING.lock().unwrap_or_else(PoisonError::into_inner))
        .into_iter()
        .map(|reason| TurnNotice::ExchangeRecordingOff { reason })
        .collect()
}

/// Returns `path`, made absolute, with the links of its longest existing
/// ancestor resolved, so a path through a link is compared by where it
/// leads, or `None` for an empty path.
fn resolve(path: &Path) -> Option<PathBuf> {
    let path = std::path::absolute(path).ok()?;

    path.ancestors().find_map(|ancestor| {
        let resolved = std::fs::canonicalize(ancestor).ok()?;

        Some(resolved.join(path.strip_prefix(ancestor).ok()?))
    })
}

#[cfg(test)]
#[path = "exchange_recording_test.rs"]
mod tests;
