//! Agentty's rules for recording a session's provider exchanges, which a
//! user turns on with [`EXCHANGE_DIRECTORY_ENV`]: where the recording may
//! go, and how a turn tells the user that nothing is recorded.
//!
//! A recording holds prompts and is written outside the command sandbox, so
//! its directory must lie where a session's commands can neither read nor
//! write: outside the worktree and Agentty's data, hidden from commands,
//! and unknown to them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use ag_contracts::TurnNotice;
use ag_harness::provider::EXCHANGE_DIRECTORY_ENV;

/// Reasons no exchange is recorded that no turn has shown yet. A recording
/// is one per process and ends on another thread, so the next notices a
/// turn takes carry them.
static PENDING: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Whether this process already reported a refused directory.
static HAS_REFUSED: AtomicBool = AtomicBool::new(false);

/// Returns the directory `environment` asks exchanges to be recorded to, or
/// `None` when it names none or a relative path, which records nothing.
pub(crate) fn directory(environment: &BTreeMap<String, String>) -> Option<PathBuf> {
    environment
        .get(EXCHANGE_DIRECTORY_ENV)
        .map(PathBuf::from)
        .filter(|directory| directory.is_absolute())
}

/// Takes the recording directory out of `environment` when it lies inside
/// one of the `reserved` directories, which a session's commands can write
/// or Agentty keeps to itself, or holds one of them, and reports that once.
/// A directory that stays is created for the user alone, so the command
/// sandbox can hide it before anything is recorded.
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
    if reserved.iter().any(overlaps) {
        environment.remove(EXCHANGE_DIRECTORY_ENV);
        if !HAS_REFUSED.swap(true, Ordering::Relaxed) {
            report(&format!(
                "Provider exchanges are not recorded: `{}`, which {EXCHANGE_DIRECTORY_ENV} names, \
                 overlaps the session's worktree or Agentty's data. Name a directory outside both.",
                directory.display()
            ));
        }

        return;
    }
    let mut builder = tokio::fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    // A directory that cannot be created is reported by the recording.
    let _ = builder.create(&directory).await;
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
