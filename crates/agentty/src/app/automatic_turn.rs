//! Automatic orchestrator turns: turns the host starts without the user on
//! the settlement events of an orchestrated session that no turn claimed.
//!
//! The turn itself writes nothing: it runs read-only with its branch
//! effects withheld, makes at most three provider attempts, and runs only
//! with its own brief. The directives it may send, the ones in
//! [`AUTOMATIC_DIRECTIVE_KINDS`], do start work that writes: a graph it
//! starts or extends runs nodes that edit the session worktree, and a node
//! that does auto-commits and pushes a published branch. That work stays
//! within the session's pool, its bound on unsettled nodes, two structural
//! directives per response, and the cap on automatic turns in a row.
//!
//! A turn holds the events it shows from the moment it is queued. One that
//! fails, is stopped, or cannot start gives them to the user's next turn,
//! and no automatic turn starts on them again.

use std::sync::{Arc, Mutex};

use ag_protocol::GraphDirectiveKind;
use tokio::sync::mpsc;

use crate::app::service::SessionUpdateVersionMap;
use crate::app::session::SessionTaskService;
use crate::app::{App, AppEvent};
use crate::domain::session_message::SessionTranscript;
use crate::domain::transcript_notice::TranscriptNotice;
use crate::infra::db::{AppRepositories, AutomaticTurnRelease, DbError};

/// Directive kinds an automatic turn may send: the ones that start or
/// continue work within the pool. Accepting an output, canceling or
/// withdrawing a node, which discard work or planned work, and answering a
/// node stay with the user.
pub(crate) const AUTOMATIC_DIRECTIVE_KINDS: &[GraphDirectiveKind] = &[
    GraphDirectiveKind::StartGraph,
    GraphDirectiveKind::ExpandGraph,
    GraphDirectiveKind::ResumeGraph,
    GraphDirectiveKind::ExtendBudget,
];

/// Releases the automatic turn `batch_id` of `session_id`, which ended
/// before it persisted as `release` says, and says so in its chat: its
/// events show in the user's next turn and never start another automatic
/// turn.
pub(crate) async fn release_automatic_turn(
    db: &AppRepositories,
    transcript: &Arc<Mutex<SessionTranscript>>,
    app_event_tx: &mpsc::UnboundedSender<AppEvent>,
    session_update_versions: &SessionUpdateVersionMap,
    (session_id, batch_id): (&str, &str),
    release: AutomaticTurnRelease,
) {
    match db
        .session_orchestration()
        .release_automatic_turn(session_id, batch_id, release)
        .await
    {
        Ok(true) => {
            SessionTaskService::append_workflow_notice(
                transcript,
                db,
                app_event_tx,
                session_update_versions,
                session_id,
                &TranscriptNotice::AutomaticTurn.format(
                    "The automatic turn ended before it finished. Your next message's status \
                     shows the settlements it held.",
                ),
            )
            .await;
        }
        Ok(false) => {}
        Err(error) => tracing::warn!(%error, "an automatic turn could not be released"),
    }
}

impl App {
    /// Releases every automatic turn a previous run of the application
    /// left queued or running, so none runs late: its events go to the
    /// user's next turn.
    ///
    /// # Errors
    /// Returns an error when the release cannot be recorded, which fails
    /// startup like the other recoveries.
    pub(crate) async fn release_leftover_automatic_turns(
        repositories: &AppRepositories,
    ) -> Result<(), DbError> {
        repositories
            .session_orchestration()
            .release_unfinished_automatic_turns()
            .await
            .map(|_| ())
    }
}

#[cfg(test)]
#[path = "automatic_turn_test.rs"]
mod tests;
