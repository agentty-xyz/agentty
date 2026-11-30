//! Automatic orchestrator turns: turns the host starts without the user on
//! the settlement events of an orchestrated session that no turn claimed.
//!
//! An automatic turn never edits files, commits, or pushes. It runs
//! read-only with its branch effects withheld, spends at most the
//! [`SessionOrchestration::AUTOMATIC_TURN_CALLS`] it allots from the
//! session's pool when it is queued, and may send only the directives in
//! [`AUTOMATIC_DIRECTIVE_KINDS`]. It holds the events it shows from the
//! moment it is queued, so a turn that fails or is stopped never starts
//! again on them: they go to the user's next turn instead.
//!
//! [`SessionOrchestration::AUTOMATIC_TURN_CALLS`]: crate::infra::db::SessionOrchestration::AUTOMATIC_TURN_CALLS

use std::sync::{Arc, Mutex};

use ag_protocol::GraphDirectiveKind;
use tokio::sync::mpsc;

use crate::app::AppEvent;
use crate::app::service::SessionUpdateVersionMap;
use crate::app::session::SessionTaskService;
use crate::domain::session_message::SessionTranscript;
use crate::domain::transcript_notice::TranscriptNotice;
use crate::infra::db::AppRepositories;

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
/// before it persisted, and says so in its chat: its events show in the
/// user's next turn and never start another automatic turn.
pub(crate) async fn release_automatic_turn(
    db: &AppRepositories,
    transcript: &Arc<Mutex<SessionTranscript>>,
    app_event_tx: &mpsc::UnboundedSender<AppEvent>,
    session_update_versions: &SessionUpdateVersionMap,
    session_id: &str,
    batch_id: &str,
) {
    match db
        .session_orchestration()
        .release_automatic_turn(session_id, batch_id)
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

#[cfg(test)]
#[path = "automatic_turn_test.rs"]
mod tests;
