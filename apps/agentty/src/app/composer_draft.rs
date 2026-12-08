//! Store copy of each session's unsent composer text, so a restart or a
//! crash keeps the draft and its cursor position.
//!
//! The foreground compares the composers with the store copy at most once
//! per [`COMPOSER_DRAFT_SAVE_INTERVAL`], then once more when the event loop
//! ends, and hands only the drafts that changed to a background writer,
//! which graceful shutdown waits for. Typing never waits for a store write,
//! and a crash loses at most the last interval of typing. Pasted images
//! stay out of the copy: a restored draft names them as not kept.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, oneshot};
use tracing::warn;

use crate::app::service::AppServices;
use crate::app::{App, spawn};
use crate::domain::composer::image_token_ranges;
use crate::domain::input::InputState;
use crate::domain::session::SessionId;
use crate::infra::db::AppRepositories;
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

/// One draft for the background writer to store, or to remove when its text
/// is empty.
struct DraftWrite {
    draft: ComposerDraft,
    session_id: SessionId,
}

/// Composer drafts as last handed to the store writer, when the composers
/// were last compared with them, and the writer itself.
#[derive(Default)]
pub(crate) struct ComposerDrafts {
    checked_at: Option<Instant>,
    /// Reports when the latest writer ended, so a writer started after it
    /// waits for it.
    previous_writer_done: Option<oneshot::Receiver<()>>,
    saved: HashMap<SessionId, ComposerDraft>,
    /// Sends draft batches to the running background writer, if any.
    writer: Option<mpsc::UnboundedSender<Vec<DraftWrite>>>,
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
            let saved_cursor = usize::try_from(row.cursor).unwrap_or(usize::MAX);
            let (text, cursor) = mark_images_not_kept(&row.text, saved_cursor);
            let mut input = InputState::with_text(text);
            input.cursor = cursor.min(input.cursor);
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

    /// Hands the drafts that changed to the background writer, at most once
    /// per [`COMPOSER_DRAFT_SAVE_INTERVAL`].
    pub(crate) fn save_composer_drafts(&mut self) {
        let now = self.services.clock().now_instant();
        if self
            .composer_drafts
            .checked_at
            .is_some_and(|checked_at| now.duration_since(checked_at) < COMPOSER_DRAFT_SAVE_INTERVAL)
        {
            return;
        }

        self.composer_drafts.checked_at = Some(now);
        self.queue_changed_composer_drafts();
    }

    /// Hands every draft that differs from the store copy to the background
    /// writer and closes it, so the writer ends once it wrote them.
    /// Graceful shutdown waits for it.
    pub(crate) fn flush_composer_drafts(&mut self) {
        self.queue_changed_composer_drafts();
        self.composer_drafts.writer = None;
    }

    /// Hands every draft that differs from the store copy to the background
    /// writer, starting one when none runs.
    ///
    /// A changed draft is saved. A draft that is gone, because it was sent,
    /// emptied, or canceled, or because its session was deleted, is
    /// removed. A failed write is logged and not retried until the draft
    /// changes again.
    fn queue_changed_composer_drafts(&mut self) {
        let current = self.current_composer_drafts();
        let mut writes = self
            .composer_drafts
            .saved
            .keys()
            .filter(|session_id| !current.contains_key(*session_id))
            .map(|session_id| DraftWrite {
                draft: ComposerDraft {
                    cursor: 0,
                    text: String::new(),
                },
                session_id: session_id.clone(),
            })
            .collect::<Vec<_>>();
        for write in &writes {
            self.composer_drafts.saved.remove(&write.session_id);
        }
        for (session_id, draft) in current {
            if self.composer_drafts.saved.get(&session_id) == Some(&draft) {
                continue;
            }

            self.composer_drafts
                .saved
                .insert(session_id.clone(), draft.clone());
            writes.push(DraftWrite { draft, session_id });
        }
        if writes.is_empty() {
            return;
        }

        let composer_drafts = &mut self.composer_drafts;
        let draft_sender = composer_drafts.writer.get_or_insert_with(|| {
            spawn_draft_writer(&self.services, &mut composer_drafts.previous_writer_done)
        });
        let _ = draft_sender.send(writes);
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
}

/// Starts the background task that writes queued draft batches in order and
/// returns its sender. The task first waits for the writer before it, whose
/// end `previous_done` reports, so batches never overtake older ones.
/// Graceful shutdown waits for the task.
fn spawn_draft_writer(
    services: &AppServices,
    previous_done: &mut Option<oneshot::Receiver<()>>,
) -> mpsc::UnboundedSender<Vec<DraftWrite>> {
    let (writes_tx, mut writes_rx) = mpsc::unbounded_channel::<Vec<DraftWrite>>();
    let (done_tx, done_rx) = oneshot::channel();
    let previous_done = previous_done.replace(done_rx);
    let db = services.db().clone();
    services.track_cleanup_task(spawn::spawn_detached(async move {
        if let Some(previous_done) = previous_done {
            let _ = previous_done.await;
        }
        while let Some(writes) = writes_rx.recv().await {
            for write in writes {
                write_composer_draft(&db, &write).await;
            }
        }
        let _ = done_tx.send(());
    }));

    writes_tx
}

/// Saves one session's draft, removing it when its text is empty, and logs a
/// failure.
async fn write_composer_draft(db: &AppRepositories, write: &DraftWrite) {
    let cursor = i64::try_from(write.draft.cursor).unwrap_or(i64::MAX);
    if let Err(error) = db
        .pending_inputs()
        .save_composer_draft(&write.session_id, &write.draft.text, cursor)
        .await
    {
        warn!(session_id = %write.session_id, %error, "failed to save composer draft");
    }
}

/// Rewrites the `[Image #n]` placeholders of a restored draft, whose images
/// were not kept, as plain `[image n not kept]` text, so they neither point
/// at a missing image nor share a number with the next pasted one.
///
/// `cursor`, in characters, moves with the text before it; a cursor inside
/// a placeholder moves to the end of its replacement, and one past the text
/// to the end.
fn mark_images_not_kept(text: &str, cursor: usize) -> (String, usize) {
    let characters = text.chars().collect::<Vec<_>>();
    let mut output = String::with_capacity(text.len());
    let mut output_length = 0;
    let mut copied = 0;
    let mut moved_cursor = None;
    for (start, end, placeholder) in image_token_ranges(text) {
        if moved_cursor.is_none() && cursor <= start {
            moved_cursor = Some(output_length + cursor - copied);
        }
        output.extend(&characters[copied..start]);
        output_length += start - copied;

        let number = placeholder
            .trim_start_matches("[Image #")
            .trim_end_matches(']');
        let replacement = format!("[image {number} not kept]");
        output_length += replacement.chars().count();
        output.push_str(&replacement);
        if moved_cursor.is_none() && cursor < end {
            moved_cursor = Some(output_length);
        }
        copied = end;
    }
    output.extend(&characters[copied..]);
    let moved_cursor = moved_cursor
        .unwrap_or_else(|| output_length + cursor.min(characters.len()).saturating_sub(copied));

    (output, moved_cursor)
}

#[cfg(test)]
#[path = "composer_draft_test.rs"]
mod tests;
