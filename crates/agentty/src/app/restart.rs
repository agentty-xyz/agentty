//! Restart into an installed update: availability, the running-work check
//! that gates it, and the restart that waits for running work to end.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use crate::app::session::SessionTaskService;
use crate::app::{App, UpdateStatus};
use crate::domain::session::Status;
use crate::infra::version;

/// Why new session work does not start while a restart waits.
pub(crate) const NEW_WORK_HELD_MESSAGE: &str =
    "Agentty restarts into the new version once running work ends, so nothing new starts now. \
     Press `R` in the session list to cancel the restart.";

/// What a session's chat says when a prompt the user sent waits in its
/// queue because a restart waits; the restart does not keep queued prompts.
pub(crate) const PROMPT_HELD_NOTICE: &str = "This prompt waits in the queue until Agentty \
                                             restarts into the new version once running work \
                                             ends, and the restart drops it. Press `R` in the \
                                             session list to cancel the restart and send it now.";

/// Shortest time between two checks of the running work a restart waits for.
const PENDING_CHECK_INTERVAL: Duration = Duration::from_secs(1);

/// Whether Agentty can restart into an installed update now.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum RestartReadiness {
    /// Turns, operations, agent runs, syncs, or an install are running;
    /// restarting would interrupt them.
    Busy {
        /// What is still running.
        running: RunningWork,
        /// Version a restart would run once they end: installed, or being
        /// installed.
        version: String,
    },
    /// Running work could not be checked, so a restart might interrupt it.
    Unchecked {
        /// Why the store could not list unfinished operations.
        error: String,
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

/// Work a restart would interrupt, as one check found it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct RunningWork {
    /// Isolated agent runs in the worker, such as title generation or
    /// reviews.
    pub(crate) agent_runs: usize,
    /// Version the update task is installing, if it is.
    pub(crate) install: Option<String>,
    /// Other sessions with an unfinished operation, such as a sync, a merge,
    /// or a turn of a project that is not loaded.
    pub(crate) operations: usize,
    /// Prompts waiting in loaded sessions' queues, which do not run and
    /// which the restart drops.
    pub(crate) queued_prompts: usize,
    /// Running project syncs.
    pub(crate) syncs: usize,
    /// Titles of the loaded project's sessions whose turn runs.
    pub(crate) turns: Vec<String>,
}

impl RunningWork {
    /// Returns whether nothing runs. Queued prompts do not run.
    pub(crate) fn is_idle(&self) -> bool {
        self.turns.is_empty()
            && self.operations == 0
            && self.agent_runs == 0
            && self.syncs == 0
            && self.install.is_none()
    }

    /// Describes what runs: turns by session title, then counts of the
    /// other work, such as `turns in "Fix login", 1 operation, the update
    /// install`.
    pub(crate) fn describe(&self) -> String {
        let mut parts = Vec::new();
        if !self.turns.is_empty() {
            let titles = self
                .turns
                .iter()
                .map(|title| format!("\"{title}\""))
                .collect::<Vec<_>>()
                .join(", ");
            let noun = if self.turns.len() == 1 {
                "the turn in"
            } else {
                "turns in"
            };
            parts.push(format!("{noun} {titles}"));
        }
        for (count, singular, plural) in [
            (self.operations, "session operation", "session operations"),
            (self.agent_runs, "background run", "background runs"),
            (self.syncs, "project sync", "project syncs"),
        ] {
            match count {
                0 => {}
                1 => parts.push(format!("1 {singular}")),
                count => parts.push(format!("{count} {plural}")),
            }
        }
        if let Some(version) = &self.install {
            parts.push(format!("the install of {version}"));
        }

        parts.join(", ")
    }

    /// Says what the restart does to queued prompts, such as `the restart
    /// drops 2 queued prompts`; `None` while none is queued.
    pub(crate) fn dropped_prompts(&self) -> Option<String> {
        match self.queued_prompts {
            0 => None,
            1 => Some("the restart drops 1 queued prompt".to_string()),
            count => Some(format!("the restart drops {count} queued prompts")),
        }
    }
}

/// A restart the user asked for once running work ends, while it waits.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PendingRestart {
    /// Version the restart runs, as the last check found it.
    pub(crate) version: String,
    /// What the restart waits for, as the last check found it.
    pub(crate) wait: PendingWait,
    /// When running work was last checked; `None` before the first check.
    checked_at: Option<Instant>,
}

impl PendingRestart {
    /// Starts waiting to restart into `version` once `running` ends.
    pub(crate) fn new(version: String, running: RunningWork) -> Self {
        Self {
            checked_at: None,
            version,
            wait: PendingWait::Running(running),
        }
    }

    /// Returns whether running work is due for another check at `now`.
    pub(crate) fn is_check_due(&self, now: Instant) -> bool {
        self.checked_at.is_none_or(|checked_at| {
            now.saturating_duration_since(checked_at) >= PENDING_CHECK_INTERVAL
        })
    }

    /// Records what the restart waits for now, and the version it runs when
    /// the check found one, returning whether either changed.
    fn update(&mut self, version: Option<String>, wait: PendingWait) -> bool {
        let version = version.unwrap_or_else(|| self.version.clone());
        let changed = self.version != version || self.wait != wait;
        self.version = version;
        self.wait = wait;

        changed
    }

    /// Returns the status-bar notice of this restart, which says what it
    /// waits for, how many queued prompts it drops, and how to cancel it.
    pub(crate) fn notice(&self) -> String {
        let (waiting_for, dropped) = match &self.wait {
            PendingWait::Running(running) if running.is_idle() => {
                ("running work to end".to_string(), running.dropped_prompts())
            }
            PendingWait::Running(running) => (running.describe(), running.dropped_prompts()),
            PendingWait::Unchecked(error) => (
                format!("a check of running work, which failed: {error}"),
                None,
            ),
        };
        let dropped = dropped.map_or_default(|dropped| format!(", and {dropped}"));

        format!(
            "Restart into {} waits for {waiting_for} — new turns wait{dropped}; R cancels",
            self.version
        )
    }
}

/// What a pending restart waits for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PendingWait {
    /// This work still runs.
    Running(RunningWork),
    /// The last check of running work failed with this error; the restart
    /// waits and checks again.
    Unchecked(String),
}

/// What one check of a pending restart decided.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PendingRestartStep {
    /// No restart is pending, or it is not due for a check.
    Unchanged,
    /// The restart still waits; what it waits for may have changed.
    Waiting,
    /// Running work ended and the installed binary still reports the
    /// version: the restart is confirmed, and the runtime stops its loop.
    Restart,
    /// The restart was cancelled, for this reason.
    Cancelled(String),
}

impl App {
    /// Returns the status-bar notice of the restart: the pending restart and
    /// what it waits for, or why Agentty cancelled it.
    pub(crate) fn restart_notice(&self) -> Option<String> {
        self.restart_pending
            .as_ref()
            .map(PendingRestart::notice)
            .or_else(|| self.restart_cancel_notice.clone())
    }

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
    /// whose status shows work in flight, project syncs, isolated agent
    /// runs, and an update install. Sessions that wait for an answer, in
    /// `Question`, do not. A store that cannot list operations blocks it too.
    pub(crate) async fn restart_readiness(&self) -> RestartReadiness {
        let (version, install) = match &self.update_status {
            Some(UpdateStatus::Complete { version }) => (version.clone(), None),
            Some(UpdateStatus::NpxRun { version }) => {
                return RestartReadiness::NpxRun {
                    version: version.clone(),
                };
            }
            Some(UpdateStatus::InProgress { version }) => (version.clone(), Some(version.clone())),
            _ => return RestartReadiness::Unavailable,
        };
        let mut running = match self.running_work().await {
            Ok(running) => running,
            Err(error) => return RestartReadiness::Unchecked { error },
        };
        running.install = install;
        if !running.is_idle() {
            return RestartReadiness::Busy { running, version };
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

    /// Waits to restart into `version` once `running` ends: closes the gate
    /// on new session work, so queued prompts stay queued and nothing new
    /// starts, while running work goes on.
    pub(crate) fn start_pending_restart(&mut self, version: String, running: RunningWork) {
        self.services.hold_new_work();
        self.restart_cancel_notice = None;
        self.restart_pending = Some(PendingRestart::new(version, running));
        self.mark_dirty();
    }

    /// Cancels the pending restart and reopens the gate on new work, waking
    /// session workers so queued prompts start and looking at every session
    /// again, so automatic turns and reviews the hold deferred start.
    /// Returns whether one was pending.
    pub(crate) fn cancel_pending_restart(&mut self) -> bool {
        if self.restart_pending.take().is_none() {
            return false;
        }
        self.services.release_new_work();
        self.sessions.wake_session_workers();
        self.look_at_every_session();
        // Deferred reviews of sessions in projects that are not loaded start
        // from their own update.
        for session_id in &self.deferred_auto_review_session_ids {
            SessionTaskService::emit_session_updated(
                &self.services.event_sender(),
                &self.services.session_update_versions(),
                session_id,
            );
        }
        self.mark_dirty();

        true
    }

    /// Checks a pending restart when it is due at `now`: updates what it
    /// waits for, restarts once running work ended, as the idle restart
    /// does, or cancels it when the update is gone.
    ///
    /// Before restarting, the installed binary is run with `--version`
    /// again, since another command may have replaced or rolled back the
    /// update while the restart waited; a binary that no longer reports at
    /// least the version cancels the restart. A failed check of running work
    /// keeps the restart waiting and is shown; the user may cancel it. Work
    /// that never ends keeps it waiting, without a timeout.
    pub(crate) async fn advance_pending_restart(&mut self, now: Instant) -> PendingRestartStep {
        let Some(pending) = self.restart_pending.as_mut() else {
            return PendingRestartStep::Unchanged;
        };
        if !pending.is_check_due(now) {
            return PendingRestartStep::Unchanged;
        }
        pending.checked_at = Some(now);
        let step = match self.restart_readiness().await {
            RestartReadiness::Busy { running, version } => {
                self.update_pending_restart(Some(version), PendingWait::Running(running))
            }
            RestartReadiness::Unchecked { error } => {
                self.update_pending_restart(None, PendingWait::Unchecked(error))
            }
            RestartReadiness::Ready { version } => self.restart_when_still_installed(version).await,
            RestartReadiness::NpxRun { .. } | RestartReadiness::Unavailable => {
                PendingRestartStep::Cancelled(
                    "The installed update is no longer available, so Agentty did not restart."
                        .to_string(),
                )
            }
        };
        if let PendingRestartStep::Cancelled(reason) = &step {
            self.cancel_pending_restart();
            self.restart_cancel_notice = Some(reason.clone());
        }

        step
    }

    /// Records what the pending restart waits for now, and the version it
    /// runs when the check found one, redrawing when either changed.
    fn update_pending_restart(
        &mut self,
        version: Option<String>,
        wait: PendingWait,
    ) -> PendingRestartStep {
        let changed = self
            .restart_pending
            .as_mut()
            .is_some_and(|pending| pending.update(version, wait));
        if changed {
            self.needs_redraw = true;
        }

        PendingRestartStep::Waiting
    }

    /// Restarts into `version` once the installed binary still reports at
    /// least `version`, or cancels the restart when it does not. Keeps
    /// waiting while the update task holds its gate for a check or install.
    async fn restart_when_still_installed(&mut self, version: String) -> PendingRestartStep {
        let installed_version = self.version_task_runner.installed_version_tag().await;
        let is_installed = installed_version
            .as_deref()
            .is_some_and(|installed_version| {
                !version::is_newer_than_current_version(installed_version, &version)
            });
        if !is_installed {
            let found = installed_version.unwrap_or_else(|| "no version".to_string());

            return PendingRestartStep::Cancelled(format!(
                "The installed Agentty reports {found} instead of {version}, so it did not \
                 restart. Press R to try again once an update is installed."
            ));
        }
        if !self.request_restart() {
            return PendingRestartStep::Waiting;
        }

        PendingRestartStep::Restart
    }

    /// Lists sessions with a running turn or operation, running project
    /// syncs, and isolated agent runs in the worker, such as title or
    /// commit-message generation, reviews, and graph replies.
    ///
    /// # Errors
    /// Returns the store's error when it cannot list unfinished operations,
    /// since running work could then go unseen.
    async fn running_work(&self) -> Result<RunningWork, String> {
        let mut busy_sessions = self
            .services
            .db()
            .operations()
            .load_unfinished_session_operations()
            .await
            .map_err(|error| error.to_string())?
            .into_iter()
            .map(|operation| operation.session_id)
            .collect::<HashSet<_>>();
        let mut turns = Vec::new();
        let mut queued_prompts = 0;
        for session in self.sessions.sessions() {
            queued_prompts += session.queued_messages.len();
            match session.status {
                Status::InProgress | Status::AgentReview => {
                    busy_sessions.remove(session.id.as_str());
                    turns.push(session.display_title().to_string());
                }
                Status::Queued | Status::Rebasing | Status::Merging => {
                    busy_sessions.insert(session.id.to_string());
                }
                _ => {}
            }
        }
        let syncs = self
            .project_sync_statuses
            .values()
            .filter(|status| status.is_running())
            .count();

        Ok(RunningWork {
            agent_runs: self.services.active_agent_runs(),
            install: None,
            operations: busy_sessions.len(),
            queued_prompts,
            syncs,
            turns,
        })
    }
}

#[cfg(test)]
#[path = "restart_test.rs"]
mod tests;
