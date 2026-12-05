//! Store copy of each session's unsent composer text, so a restart or a
//! crash keeps the draft and its cursor position.
//!
//! The foreground compares the composers with the store copy at most once
//! per [`COMPOSER_DRAFT_SAVE_INTERVAL`] and writes only the drafts that
//! changed, then once more when the event loop ends. Typing never waits for
//! a store write, and a crash loses at most the last interval of typing.
//! Pasted images stay out of the copy: a restored draft keeps their
//! placeholders as text only.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use tracing::warn;

use crate::app::App;
use crate::domain::input::InputState;
use crate::domain::session::SessionId;
use crate::presentation::app_mode::PromptModeSnapshot;
use crate::presentation::prompt::{PromptAttachmentState, PromptHistoryState};

/// Shortest time between two comparisons of the composers with the store.
pub(crate) const COMPOSER_DRAFT_SAVE_INTERVAL: Duration = Duration::from_secs(1);

/// One session's unsent composer text and cursor position in characters.
#[derive(Clone, Debug, Eq, PartialEq)]
struct ComposerDraft {
    cursor: usize,
    text: String,
}

impl ComposerDraft {
    /// Captures the text and cursor of `input`.
    fn from_input(input: &InputState) -> Self {
        Self {
            cursor: input.cursor,
            text: input.text().to_string(),
        }
    }
}

/// Composer drafts as last written to the store, and when the composers
/// were last compared with them.
#[derive(Default)]
pub(crate) struct ComposerDrafts {
    checked_at: Option<Instant>,
    saved: HashMap<SessionId, ComposerDraft>,
}

impl App {
    /// Restores the drafts an earlier run saved as composers that open with
    /// their session, cursor in place, the way leaving a composer with `q`
    /// keeps it.
    ///
    /// A failed read restores nothing, so a damaged store cannot block
    /// startup.
    pub(crate) async fn restore_composer_drafts(&mut self) {
        let rows = match self
            .services
            .db()
            .pending_inputs()
            .load_composer_drafts()
            .await
        {
            Ok(rows) => rows,
            Err(error) => {
                warn!(%error, "failed to load saved composer drafts");

                return;
            }
        };

        for row in rows {
            let session_id = SessionId::from(row.session_id);
            let mut input = InputState::with_text(row.text);
            input.cursor =
                usize::try_from(row.cursor).map_or(input.cursor, |cursor| cursor.min(input.cursor));
            self.composer_drafts
                .saved
                .insert(session_id.clone(), ComposerDraft::from_input(&input));
            self.prompt_progress.insert(
                session_id.clone(),
                PromptModeSnapshot {
                    at_mention_state: None,
                    attachment_state: PromptAttachmentState::default(),
                    history_state: PromptHistoryState::new(Vec::new()),
                    input,
                    scroll_offset: None,
                    session_id,
                    slash_state: self.prompt_slash_state(),
                },
            );
        }
    }

    /// Writes the drafts that changed, at most once per
    /// [`COMPOSER_DRAFT_SAVE_INTERVAL`].
    pub(crate) async fn save_composer_drafts(&mut self) {
        let now = self.services.clock().now_instant();
        if self
            .composer_drafts
            .checked_at
            .is_some_and(|checked_at| now.duration_since(checked_at) < COMPOSER_DRAFT_SAVE_INTERVAL)
        {
            return;
        }

        self.composer_drafts.checked_at = Some(now);
        self.flush_composer_drafts().await;
    }

    /// Writes every draft that differs from the store copy now.
    ///
    /// A changed draft is saved. A draft that is gone, because it was sent,
    /// emptied, or canceled, or because its session was deleted, is
    /// removed. A failed write is logged and not retried until the draft
    /// changes again.
    pub(crate) async fn flush_composer_drafts(&mut self) {
        let current = self.current_composer_drafts();
        let gone = self
            .composer_drafts
            .saved
            .keys()
            .filter(|session_id| !current.contains_key(*session_id))
            .cloned()
            .collect::<Vec<_>>();
        for session_id in gone {
            self.composer_drafts.saved.remove(&session_id);
            self.write_composer_draft(&session_id, "", 0).await;
        }

        for (session_id, draft) in current {
            if self.composer_drafts.saved.get(&session_id) == Some(&draft) {
                continue;
            }

            self.write_composer_draft(&session_id, &draft.text, draft.cursor)
                .await;
            self.composer_drafts.saved.insert(session_id, draft);
        }
    }

    /// Returns the non-empty drafts of the open composer and of the saved
    /// ones that reopen with their session.
    fn current_composer_drafts(&self) -> HashMap<SessionId, ComposerDraft> {
        self.prompt_progress
            .values()
            .map(|snapshot| (&snapshot.session_id, &snapshot.input))
            .chain(self.mode.prompt_composer_input())
            .filter(|(_, input)| !input.is_empty())
            .map(|(session_id, input)| (session_id.clone(), ComposerDraft::from_input(input)))
            .collect()
    }

    /// Saves one session's draft, removing it when `text` is empty, and logs
    /// a failure.
    async fn write_composer_draft(&self, session_id: &SessionId, text: &str, cursor: usize) {
        let cursor = i64::try_from(cursor).unwrap_or(i64::MAX);
        if let Err(error) = self
            .services
            .db()
            .pending_inputs()
            .save_composer_draft(session_id, text, cursor)
            .await
        {
            warn!(session_id = %session_id, %error, "failed to save composer draft");
        }
    }
}

#[cfg(test)]
#[path = "composer_draft_test.rs"]
mod tests;
