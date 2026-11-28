//! The trajectory page of a harness session: opening it on the session's
//! durable transcript, read through the worker's runtime configuration, and
//! closing it back to the session view.

use super::App;
use crate::domain::trajectory::Trajectory;
use crate::presentation::app_mode::{AppMode, ConfirmationViewMode};
use crate::presentation::trajectory::TrajectoryPanel;

impl App {
    /// Opens the trajectory page for the session `restore` returns to,
    /// loading its settled harness turns; a failed read opens the page with
    /// the reason instead.
    pub(crate) async fn open_trajectory(&mut self, restore: ConfirmationViewMode) {
        let trajectory = self
            .services
            .task_run_factory()
            .session_transcripts()
            .load(restore.session_id.to_string())
            .await
            .map(Trajectory::new)
            .map_err(|error| error.to_string());
        self.mode = AppMode::Trajectory(Box::new(TrajectoryPanel::new(trajectory, restore)));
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
