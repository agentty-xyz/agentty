//! Store copy of each session's queued chat prompts, so a restart or a crash
//! keeps the prompts that were not sent yet.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::{Mutex as AsyncMutex, mpsc};
use tracing::warn;

use crate::app::service::AppServices;
use crate::app::{AppEvent, spawn};
use crate::domain::session::{QueuedMessage, QueuedMessageSaveState, SessionHandles, SessionId};
use crate::domain::turn_prompt::TurnPrompt;
use crate::infra::db::AppRepositories;

/// Session notice shown when queued prompts could not be saved.
pub(super) const QUEUE_SAVE_FAILED_NOTICE: &str = "[Queue Warning] Queued messages could not be \
                                                   saved, so a restart may lose them or send one \
                                                   again.";

/// Session notice shown when stored queued prompts could not be read.
pub(super) const QUEUE_UNREAD_NOTICE: &str =
    "[Queue Warning] Queued messages saved by an earlier run could not be read. They stay stored, \
     and new queued messages are not saved until Agentty restarts.";

/// Writes one session's queued prompts to the store after they change.
///
/// Each save writes the whole queue as it is when the save runs. Saves of
/// one session run one at a time and read the queue only once they hold the
/// session's save lock, so the save that finishes last always writes the
/// latest queue, whatever order the saves started in.
#[derive(Clone)]
pub(super) struct QueuedMessageStore {
    app_event_tx: mpsc::UnboundedSender<AppEvent>,
    db: AppRepositories,
    queued_messages: Arc<Mutex<VecDeque<QueuedMessage>>>,
    save_lock: Arc<AsyncMutex<QueuedMessageSaveState>>,
    session_id: SessionId,
}

impl QueuedMessageStore {
    /// Creates the store copy of one session's queue, written under the
    /// session's `save_lock`. Failures reach the user through
    /// `app_event_tx`.
    pub(super) fn new(
        db: &AppRepositories,
        app_event_tx: &mpsc::UnboundedSender<AppEvent>,
        session_id: &str,
        queued_messages: &Arc<Mutex<VecDeque<QueuedMessage>>>,
        save_lock: &Arc<AsyncMutex<QueuedMessageSaveState>>,
    ) -> Self {
        Self {
            app_event_tx: app_event_tx.clone(),
            db: db.clone(),
            queued_messages: Arc::clone(queued_messages),
            save_lock: Arc::clone(save_lock),
            session_id: SessionId::from(session_id),
        }
    }

    /// Creates the store copy of the queue in `handles`.
    pub(super) fn for_handles(
        services: &AppServices,
        session_id: &str,
        handles: &SessionHandles,
    ) -> Self {
        Self::new(
            services.db(),
            &services.event_sender(),
            session_id,
            &handles.queued_messages,
            &handles.queued_message_save_lock,
        )
    }

    /// Writes the queue as it is now.
    ///
    /// A failed write is retried once. When the retry fails too, the
    /// session shows a notice, once until a write succeeds again, and the
    /// next change writes the whole queue again. While the stored prompts
    /// are unread, nothing is written, so they are not overwritten, and the
    /// first skipped write tells the user.
    pub(super) async fn save(&self) {
        let mut state = self.save_lock.lock().await;
        if state.is_unread {
            self.warn_once(&mut state, QUEUE_UNREAD_NOTICE);

            return;
        }

        // Sync critical section (read-only serialization, no `.await`);
        // `std::sync::Mutex` is the correct choice per CLAUDE.md §"Mutex
        // Selection".
        let prompts = self
            .queued_messages
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter_map(|message| serde_json::to_string(message.prompt()).ok())
            .collect::<Vec<_>>();

        let mut result = self.write(&prompts).await;
        if result.is_err() {
            result = self.write(&prompts).await;
        }
        match result {
            Ok(()) => state.is_warned = false,
            Err(error) => {
                warn!(
                    session_id = %self.session_id,
                    %error,
                    "failed to save queued chat prompts"
                );
                self.warn_once(&mut state, QUEUE_SAVE_FAILED_NOTICE);
            }
        }
    }

    /// Saves in a background task for synchronous callers. Graceful shutdown
    /// waits for the task.
    pub(super) fn spawn_save(self, services: &AppServices) {
        services.track_cleanup_task(spawn::spawn_detached(async move { self.save().await }));
    }

    /// Returns the saved queued prompts of `session_id`, oldest first, or
    /// `None` when they could not be read.
    ///
    /// An unreadable prompt restores nothing for it, so a damaged entry
    /// cannot block loading the session.
    pub(super) async fn load(db: &AppRepositories, session_id: &str) -> Option<Vec<TurnPrompt>> {
        match db.pending_inputs().load_queued_messages(session_id).await {
            Ok(prompts) => Some(
                prompts
                    .iter()
                    .filter_map(|prompt| serde_json::from_str(prompt).ok())
                    .collect(),
            ),
            Err(error) => {
                warn!(session_id, %error, "failed to load queued chat prompts");

                None
            }
        }
    }

    /// Replaces the stored queue with `prompts`.
    async fn write(&self, prompts: &[String]) -> Result<(), ag_store::DbError> {
        self.db
            .pending_inputs()
            .replace_queued_messages(&self.session_id, prompts)
            .await
    }

    /// Shows `notice` in the session's transcript unless the user was
    /// already warned since the last successful write.
    fn warn_once(&self, state: &mut QueuedMessageSaveState, notice: &str) {
        if state.is_warned {
            return;
        }

        state.is_warned = true;
        let _ = self
            .app_event_tx
            .send(AppEvent::SessionWorkflowNoticeWritten {
                notice: notice.to_string(),
                session_id: self.session_id.clone(),
            });
    }
}

#[cfg(test)]
#[path = "queued_message_store_test.rs"]
mod tests;
