//! Store copy of each session's queued chat prompts, so a restart or a crash
//! keeps the prompts that were not sent yet.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::Mutex as AsyncMutex;
use tracing::warn;

use crate::app::service::AppServices;
use crate::app::spawn;
use crate::domain::session::{QueuedMessage, SessionHandles, SessionId};
use crate::domain::turn_prompt::TurnPrompt;
use crate::infra::db::AppRepositories;

/// Writes one session's queued prompts to the store after they change.
///
/// Each save writes the whole queue as it is when the save runs. Saves of
/// one session run one at a time and read the queue only once they hold the
/// session's save lock, so the save that finishes last always writes the
/// latest queue, whatever order the saves started in.
#[derive(Clone)]
pub(super) struct QueuedMessageStore {
    db: AppRepositories,
    queued_messages: Arc<Mutex<VecDeque<QueuedMessage>>>,
    save_lock: Arc<AsyncMutex<()>>,
    session_id: SessionId,
}

impl QueuedMessageStore {
    /// Creates the store copy of one session's queue, written under the
    /// session's `save_lock`.
    pub(super) fn new(
        db: &AppRepositories,
        session_id: &str,
        queued_messages: &Arc<Mutex<VecDeque<QueuedMessage>>>,
        save_lock: &Arc<AsyncMutex<()>>,
    ) -> Self {
        Self {
            db: db.clone(),
            queued_messages: Arc::clone(queued_messages),
            save_lock: Arc::clone(save_lock),
            session_id: SessionId::from(session_id),
        }
    }

    /// Creates the store copy of the queue in `handles`.
    pub(super) fn for_handles(
        db: &AppRepositories,
        session_id: &str,
        handles: &SessionHandles,
    ) -> Self {
        Self::new(
            db,
            session_id,
            &handles.queued_messages,
            &handles.queued_message_save_lock,
        )
    }

    /// Writes the queue as it is now. A failed write is logged, and the next
    /// change writes the whole queue again.
    pub(super) async fn save(&self) {
        let _save_guard = self.save_lock.lock().await;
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

        if let Err(error) = self
            .db
            .pending_inputs()
            .replace_queued_messages(&self.session_id, &prompts)
            .await
        {
            warn!(
                session_id = %self.session_id,
                %error,
                "failed to save queued chat prompts"
            );
        }
    }

    /// Saves in a background task for synchronous callers. Graceful shutdown
    /// waits for the task.
    pub(super) fn spawn_save(self, services: &AppServices) {
        services.track_cleanup_task(spawn::spawn_detached(async move { self.save().await }));
    }

    /// Returns the saved queued prompts of `session_id`, oldest first.
    ///
    /// A failed read or an unreadable prompt restores nothing for it, so a
    /// damaged entry cannot block loading the session.
    pub(super) async fn load(db: &AppRepositories, session_id: &str) -> Vec<TurnPrompt> {
        db.pending_inputs()
            .load_queued_messages(session_id)
            .await
            .unwrap_or_default()
            .iter()
            .filter_map(|prompt| serde_json::from_str(prompt).ok())
            .collect()
    }
}

#[cfg(test)]
#[path = "queued_message_store_test.rs"]
mod tests;
