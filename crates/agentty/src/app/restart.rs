//! Restart into an installed update: availability and the running-work
//! check that gates it.

use std::collections::HashSet;

use crate::app::{App, UpdateStatus};
use crate::domain::session::Status;

/// Whether Agentty can restart into an installed update now.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum RestartReadiness {
    /// Turns or operations are running; restarting would interrupt them.
    Busy {
        /// Sessions with a running turn or operation, plus running project
        /// syncs.
        running: usize,
    },
    /// This is an `npx` run, which cannot be replaced in place.
    NpxRun {
        /// Newer version the next `npx` run fetches.
        version: String,
    },
    /// Nothing is running, so the installed `version` can start now.
    Ready {
        /// Version of the binary on disk.
        version: String,
    },
    /// No update is installed.
    Unavailable,
}

impl App {
    /// Returns the version a restart offers, when an update is installed or
    /// this `npx` run has a newer version.
    pub(crate) fn restart_offer_version(&self) -> Option<&str> {
        match self.update_status.as_ref()? {
            UpdateStatus::Complete { version } | UpdateStatus::NpxRun { version } => Some(version),
            UpdateStatus::Failed { .. } | UpdateStatus::InProgress { .. } => None,
        }
    }

    /// Returns whether a restart can run now.
    ///
    /// Running work blocks it: unfinished turns and operations of every
    /// project, as the store records them, sessions of the loaded project
    /// whose status shows work in flight, and project syncs. Sessions that
    /// wait for an answer, in `Question`, do not.
    pub(crate) async fn restart_readiness(&self) -> RestartReadiness {
        let version = match &self.update_status {
            Some(UpdateStatus::Complete { version }) => version.clone(),
            Some(UpdateStatus::NpxRun { version }) => {
                return RestartReadiness::NpxRun {
                    version: version.clone(),
                };
            }
            _ => return RestartReadiness::Unavailable,
        };
        let running = self.running_work_count().await;
        if running > 0 {
            return RestartReadiness::Busy { running };
        }

        RestartReadiness::Ready { version }
    }

    /// Records the user's confirmed restart for the runtime to perform after
    /// its loop stops.
    pub(crate) fn request_restart(&mut self) {
        self.restart_requested = true;
    }

    /// Returns whether a restart was confirmed.
    pub fn is_restart_requested(&self) -> bool {
        self.restart_requested
    }

    /// Counts sessions with a running turn or operation, plus running
    /// project syncs.
    ///
    /// A store that cannot list operations leaves the loaded sessions'
    /// statuses as the check.
    async fn running_work_count(&self) -> usize {
        let mut running_sessions = self
            .services
            .db()
            .operations()
            .load_unfinished_session_operations()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|operation| operation.session_id)
            .collect::<HashSet<_>>();
        running_sessions.extend(
            self.sessions
                .sessions()
                .iter()
                .filter(|session| {
                    matches!(
                        session.status,
                        Status::InProgress
                            | Status::AgentReview
                            | Status::Queued
                            | Status::Rebasing
                            | Status::Merging
                    )
                })
                .map(|session| session.id.to_string()),
        );
        let running_syncs = self
            .project_sync_statuses
            .values()
            .filter(|status| status.is_running())
            .count();

        running_sessions.len() + running_syncs
    }
}

#[cfg(test)]
#[path = "restart_test.rs"]
mod tests;
