//! Restart into an installed update: availability and the running-work
//! check that gates it.

use std::collections::HashSet;

use crate::app::{App, UpdateStatus};
use crate::domain::session::Status;

/// Whether Agentty can restart into an installed update now.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum RestartReadiness {
    /// Turns, operations, or agent runs are running; restarting would
    /// interrupt them.
    Busy {
        /// Sessions with a running turn or operation, running project syncs,
        /// and isolated agent runs.
        running: usize,
    },
    /// Running work could not be checked, so a restart might interrupt it.
    Unchecked {
        /// Why the store could not list unfinished operations.
        error: String,
    },
    /// An update is installing; restarting would cut it short.
    Installing {
        /// Version being installed.
        version: String,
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
            UpdateStatus::Failed { .. }
            | UpdateStatus::InProgress { .. }
            | UpdateStatus::RestartManually { .. } => None,
        }
    }

    /// Returns whether a restart can run now.
    ///
    /// Running work blocks it: unfinished turns and operations of every
    /// project, as the store records them, sessions of the loaded project
    /// whose status shows work in flight, project syncs, and isolated agent
    /// runs. Sessions that wait for an answer, in `Question`, do not. A store
    /// that cannot list operations blocks it too.
    pub(crate) async fn restart_readiness(&self) -> RestartReadiness {
        let version = match &self.update_status {
            Some(UpdateStatus::Complete { version }) => version.clone(),
            Some(UpdateStatus::NpxRun { version }) => {
                return RestartReadiness::NpxRun {
                    version: version.clone(),
                };
            }
            Some(UpdateStatus::InProgress { version }) => {
                return RestartReadiness::Installing {
                    version: version.clone(),
                };
            }
            _ => return RestartReadiness::Unavailable,
        };
        let running = match self.running_work_count().await {
            Ok(running) => running,
            Err(error) => return RestartReadiness::Unchecked { error },
        };
        if running > 0 {
            return RestartReadiness::Busy { running };
        }

        RestartReadiness::Ready { version }
    }

    /// Records the user's confirmed restart for the runtime to perform after
    /// its loop stops, and stops new work first: the periodic update task
    /// stops, and session workers, graph drivers, and graph reply decisions
    /// take nothing new.
    ///
    /// Returns `false`, changing nothing, while the update task is
    /// installing, since the restart would cut the install short.
    pub(crate) fn request_restart(&mut self) -> bool {
        if !self.update_gate.close() {
            return false;
        }
        self.services.stop_accepting_work();

        true
    }

    /// Returns whether a restart was confirmed.
    pub fn is_restart_requested(&self) -> bool {
        self.update_gate.is_closed()
    }

    /// Counts sessions with a running turn or operation, running project
    /// syncs, and isolated agent runs in the worker, such as title or
    /// commit-message generation, reviews, and graph replies.
    ///
    /// # Errors
    /// Returns the store's error when it cannot list unfinished operations,
    /// since running work could then go unseen.
    async fn running_work_count(&self) -> Result<usize, String> {
        let mut running_sessions = self
            .services
            .db()
            .operations()
            .load_unfinished_session_operations()
            .await
            .map_err(|error| error.to_string())?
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

        Ok(running_sessions.len() + running_syncs + self.services.active_agent_runs())
    }
}

#[cfg(test)]
#[path = "restart_test.rs"]
mod tests;
