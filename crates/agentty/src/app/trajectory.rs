//! The trajectory page of a harness session: opening it while its durable
//! transcript is read in the background through the worker's runtime
//! configuration, showing the turns once the read completes, and closing it
//! back to the session view.
//!
//! The read can wait on the session database, which may settle expired turn
//! leases or apply migrations first, so it never runs on the foreground task.

use std::sync::atomic::{AtomicU64, Ordering};

use ag_contracts::TranscriptTurn;

use super::{App, AppEvent, spawn};
use crate::domain::trajectory::Trajectory;
use crate::presentation::app_mode::{AppMode, ConfirmationViewMode};
use crate::presentation::trajectory::TrajectoryPanel;

/// Source of distinct transcript-read identities, so a completion for a
/// page that was closed or reopened is ignored.
static NEXT_TRANSCRIPT_LOAD_ID: AtomicU64 = AtomicU64::new(1);

/// One completed background read of a session's settled harness turns.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TranscriptLoad {
    /// Read identity used to reject completions for a page that closed or
    /// reopened meanwhile.
    pub(crate) load_id: u64,
    /// Settled turns, oldest first, or a user-facing read failure.
    pub(crate) result: Result<Vec<TranscriptTurn>, String>,
}

impl App {
    /// Opens the trajectory page for the session `restore` returns to and
    /// starts reading its settled harness turns in the background; the page
    /// shows a loading state until [`AppEvent::SessionTranscriptLoaded`]
    /// arrives.
    pub(crate) fn open_trajectory(&mut self, restore: ConfirmationViewMode) {
        let load_id = NEXT_TRANSCRIPT_LOAD_ID.fetch_add(1, Ordering::Relaxed);
        let client = self.services.task_run_factory().session_transcripts();
        let event_tx = self.services.event_sender();
        let session_id = restore.session_id.to_string();
        spawn::spawn_detached(async move {
            let result = client
                .load(session_id)
                .await
                .map_err(|error| error.to_string());
            let _ = event_tx.send(AppEvent::SessionTranscriptLoaded(TranscriptLoad {
                load_id,
                result,
            }));
        });
        self.mode = AppMode::Trajectory(Box::new(TrajectoryPanel::loading(restore, load_id)));
    }

    /// Shows the turns `load` read on the open trajectory page, or why they
    /// could not be read; a stale read or another mode is left alone.
    pub(crate) fn apply_trajectory_loaded(&mut self, load: TranscriptLoad) {
        if let AppMode::Trajectory(panel) = &mut self.mode {
            panel.finish_loading(load.load_id, load.result.map(Trajectory::new));
        }
    }

    /// Closes the trajectory page back to the session view it opened from;
    /// other modes stay as they are.
    pub(crate) fn close_trajectory(&mut self) {
        self.mode = match std::mem::replace(&mut self.mode, AppMode::List) {
            AppMode::Trajectory(panel) => panel.into_mode(),
            mode => mode,
        };
    }
}

#[cfg(test)]
#[path = "trajectory_test.rs"]
mod tests;
