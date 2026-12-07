//! Prompt submission, cancellation, and per-session prompt settings for the
//! `App`, including review-comment and focused-review prompts.

use std::fmt::Write as _;
use std::path::PathBuf;

use ag_forge::{ReviewCommentSnapshot, ReviewCommentThread};
use ag_session::SessionError;
use tracing::warn;

use crate::app::command_gateway::{
    CommandDelivery, CommandInitiator, SessionCommand, SessionMutation,
};
use crate::app::graph_reply::GraphReplyOutcome;
use crate::app::message_admission::MessageIntent;
use crate::app::task::{PromptImagePasteTaskInput, TaskService};
use crate::app::{App, AppEvent, ReviewCacheEntry, SessionManager, spawn};
use crate::domain::agent::{
    AgentSelection, HarnessModelStatus, ReasoningLevel, ResponseStyle, SpeedMode,
};
use crate::domain::composer::{PromptAttachment, PromptSlashCommandSet};
use crate::domain::question::QuestionAttachmentState;
use crate::domain::review;
use crate::domain::session::{Session, SessionId, Status};
use crate::domain::transcript_notice::TranscriptNotice;
use crate::domain::turn_prompt::{TurnPrompt, TurnPromptAttachment, TurnPromptTextSource};
use crate::presentation::app_mode::{AppMode, ReviewCommentSelection};
use crate::presentation::prompt::{
    PendingImagePaste, insert_local_image_at, insert_prompt_local_image_at,
};

/// Maximum automatic focused-review remediation turns per user prompt.
pub(crate) const MAX_AUTO_ADDRESS_REVIEW_ITERATIONS: u8 = 3;
/// Checked-in prompt template submitted from the review-comments page.
const RESOLVE_REVIEW_COMMENT_PROMPT_TEMPLATE: &str =
    include_str!("template/resolve_review_comment_prompt.md");

/// Presentation navigation requested after a review-comment resolution attempt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ReviewCommentResolutionOutcome {
    /// Keep the review-comment page open because no reply was enqueued.
    KeepReviewComments,
    /// Show the session that accepted the review-comment reply.
    ShowSession { session_id: SessionId },
}

/// Typed prompt submission emitted by the presentation boundary.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PromptSubmission {
    /// Structured user input drained from the prompt composer.
    pub(crate) prompt: TurnPrompt,
    /// Stable identifier for the active prompt session.
    pub(crate) session_id: SessionId,
    /// Session lifecycle shape used for app-layer submission routing.
    pub(crate) session_mode: PromptSessionMode,
}

/// Result of one prompt-selected model change.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PromptModelChange {
    /// The change waits until the session worker becomes idle.
    Deferred,
    /// The session model could not be changed.
    Failed,
    /// The session now uses the selected model.
    Switched,
}

/// Model and speed changes selected while a session worker owned accepted
/// work.
///
/// Changing the model replaces the session worker, so these changes apply
/// once the active turn or rebase and every queued message have finished.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct DeferredSessionSettings {
    /// Agent and model to switch to.
    pub(crate) agent: Option<AgentSelection>,
    /// Response speed to switch to after any model change.
    pub(crate) speed_mode: Option<SpeedMode>,
}

impl DeferredSessionSettings {
    /// Returns the queued-action label describing the pending changes, or
    /// `None` when nothing remains pending.
    fn queued_label(&self) -> Option<String> {
        let model_change = self
            .agent
            .map(|agent| format!("model {}", agent.model().as_str()));
        let speed_change = self.speed_mode.map(|speed_mode| match speed_mode {
            SpeedMode::Normal => "normal responses".to_string(),
            SpeedMode::Fast => "fast responses".to_string(),
        });
        let changes = model_change
            .into_iter()
            .chain(speed_change)
            .collect::<Vec<_>>();
        if changes.is_empty() {
            return None;
        }

        Some(format!(
            "settings — switch to {} after queued work",
            changes.join(" and ")
        ))
    }

    /// Returns the response speed the session will use once the pending
    /// model change applies, before any pending speed change.
    ///
    /// Switching to a model that cannot run fast mode disables it, matching
    /// `App::switch_session_model`.
    fn speed_mode_after_model_change(&self, current_speed_mode: SpeedMode) -> SpeedMode {
        match self.agent {
            Some(selected_agent)
                if current_speed_mode == SpeedMode::Fast
                    && !selected_agent.supports_fast_mode() =>
            {
                SpeedMode::Normal
            }
            _ => current_speed_mode,
        }
    }
}

/// Typed cancellation request emitted by the presentation boundary.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PromptCancellation {
    /// Stable identifier for the active prompt session.
    pub(crate) session_id: SessionId,
    /// Session lifecycle shape used for app-layer cancellation routing.
    pub(crate) session_mode: PromptSessionMode,
}

/// Session lifecycle shape used by prompt submission and cancellation routing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PromptSessionMode {
    /// Existing session receiving a follow-up reply.
    Existing,
    /// New non-draft session that can be deleted when prompt composition is
    /// canceled.
    NewDeletable,
    /// Draft-mode session that stages prompt text instead of starting a turn.
    NewDraft,
    /// New non-draft session that should be preserved on cancel because it
    /// has staged drafts.
    NewRegular,
}

impl PromptSessionMode {
    /// Drops composer cancellation policy before application admission.
    pub(super) fn message_intent(self) -> MessageIntent {
        match self {
            Self::Existing => MessageIntent::FollowUp,
            Self::NewDraft => MessageIntent::Stage,
            Self::NewDeletable | Self::NewRegular => MessageIntent::Start,
        }
    }
}

/// Presentation navigation requested after one app-layer prompt workflow.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PromptWorkflowOutcome {
    /// Keep the prompt composer open because no submit action was performed.
    KeepPrompt,
    /// Return to the active session chat view.
    ShowSession { session_id: SessionId },
    /// Return to the top-level session list after deleting a blank draft.
    ShowSessionList,
    /// Return to the top-level session list keeping the new session and its
    /// composer, the way leaving it with `q` does, so the draft is saved.
    ShowSessionListKeepingDraft,
}

/// Presentation action requested after executing `/apply`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PromptApplyOutcome {
    /// Clear the accepted slash command and keep the composer open.
    ClearComposer,
    /// Preserve the slash command for correction or retry.
    KeepComposer,
    /// Clear the composer and show the session chat view.
    ShowSession { session_id: SessionId },
}

/// Clipboard-image capture request emitted from a prompt composer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PromptImagePaste {
    /// One-based image placeholder number allocated by presentation state.
    pub(crate) attachment_number: usize,
    /// Session that owns the prompt composer.
    pub(crate) session_id: SessionId,
}

/// Completed clipboard-image capture ready for stale-safe reducer
/// application.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PromptImagePasteUpdate {
    /// Request id returned when the capture started.
    pub(crate) request_id: u64,
    /// Persisted PNG path or normalized user-facing failure text.
    pub(crate) result: Result<PathBuf, String>,
    /// Session whose prompt composer requested the paste.
    pub(crate) session_id: SessionId,
}

impl App {
    /// Submits one agent turn for the selected forge review comments.
    ///
    /// Returns a navigation effect that shows the session only when at least
    /// one actionable comment was rendered and its worker accepted the reply.
    pub(crate) async fn resolve_session_review_comments(
        &mut self,
        session_id: &SessionId,
        snapshot: &ReviewCommentSnapshot,
        selections: &[ReviewCommentSelection],
    ) -> ReviewCommentResolutionOutcome {
        let Some((prompt, thread_ids)) = build_resolve_review_comment_prompt(snapshot, selections)
        else {
            return ReviewCommentResolutionOutcome::KeepReviewComments;
        };

        self.submit_review_comment_turn(session_id, prompt, thread_ids)
            .await
    }

    /// Submits one agent turn whose prompt asks for an outcome for every
    /// forge thread in `thread_ids`.
    ///
    /// Returns a navigation effect that shows the session only when the
    /// session accepts review-comment replies and its worker accepted the
    /// turn.
    pub(crate) async fn submit_review_comment_turn(
        &mut self,
        session_id: &SessionId,
        prompt: TurnPrompt,
        thread_ids: Vec<String>,
    ) -> ReviewCommentResolutionOutcome {
        let Some(session) = self.sessions.session_for_id(session_id) else {
            return ReviewCommentResolutionOutcome::KeepReviewComments;
        };
        if !session.allows_review_comment_reply() {
            return ReviewCommentResolutionOutcome::KeepReviewComments;
        }

        let is_queued = session.queues_review_comment_reply();
        let enqueued = self
            .sessions
            .reply_to_review_comments(&self.services, session_id, prompt, thread_ids)
            .await;
        if !enqueued {
            return ReviewCommentResolutionOutcome::KeepReviewComments;
        }
        if is_queued {
            return ReviewCommentResolutionOutcome::ShowSession {
                session_id: session_id.clone(),
            };
        }
        self.clear_review_output(session_id.as_str());
        self.clear_diff_comment_progress(session_id);

        ReviewCommentResolutionOutcome::ShowSession {
            session_id: session_id.clone(),
        }
    }

    /// Routes one presentation-owned prompt submission through the matching
    /// session workflow and returns the requested navigation effect.
    ///
    /// Graph work waiting for the session's chat receives the message first,
    /// through the routing session API messages share; otherwise it starts an
    /// ordinary turn. A rejected graph reply keeps the composer and its draft,
    /// as does a first prompt refused while a restart waits for running work.
    pub(crate) async fn submit_prompt(
        &mut self,
        submission: PromptSubmission,
    ) -> PromptWorkflowOutcome {
        let PromptSubmission {
            prompt,
            session_id,
            session_mode,
        } = submission;
        if prompt.is_empty() {
            return PromptWorkflowOutcome::KeepPrompt;
        }

        if session_mode == PromptSessionMode::NewDraft
            && self
                .services
                .db()
                .sessions()
                .load_session_preparation(&session_id)
                .await
                .is_ok_and(|preparation| preparation.is_some_and(|row| row.prompt.is_some()))
        {
            self.append_output_for_session(
                &session_id,
                &TranscriptNotice::Error
                    .format("The staged prompt is already waiting for workspace setup"),
            )
            .await;
            return PromptWorkflowOutcome::KeepPrompt;
        }
        if session_mode != PromptSessionMode::NewDraft {
            // The reply answers only the item the composer named, if any.
            let binding = self.graph_chat.reply_binding(&session_id);
            match self.submit_graph_reply(&session_id, &prompt, binding).await {
                Some(GraphReplyOutcome::Accepted) => {
                    return PromptWorkflowOutcome::ShowSession { session_id };
                }
                // The rejection notice is already in the transcript.
                Some(GraphReplyOutcome::Rejected(_)) => return PromptWorkflowOutcome::KeepPrompt,
                None => {}
            }
            match self.queue_preparation_prompt(&session_id, &prompt).await {
                Ok(true) => return PromptWorkflowOutcome::ShowSession { session_id },
                Ok(false) => {}
                Err(error) => {
                    self.append_output_for_session(
                        &session_id,
                        &TranscriptNotice::Error.format(error),
                    )
                    .await;
                    return PromptWorkflowOutcome::KeepPrompt;
                }
            }
        }
        self.auto_address_review_iterations.remove(&session_id);
        // Plan failures already wrote their transcript notice. The composer
        // clears, except for a prompt refused while a restart holds new
        // work, such as a first prompt, which the user sends once the hold
        // ends.
        let submitted = self
            .submit_turn_prompt(session_id.clone(), session_mode, prompt)
            .await;
        if submitted.is_err() && self.services.work_hold().is_held() {
            return PromptWorkflowOutcome::KeepPrompt;
        }

        PromptWorkflowOutcome::ShowSession { session_id }
    }

    /// Starts one background clipboard-image capture and returns the request
    /// id the presentation-owned composer tracks while the capture runs.
    ///
    /// The result arrives as [`crate::app::AppEvent::PromptImagePasted`] and is
    /// applied by [`App::apply_prompt_image_paste_update`]. The capture is
    /// tracked as cleanup work so graceful shutdown waits for it and removes
    /// an image that was never applied.
    pub(crate) fn start_prompt_image_paste(&self, request: PromptImagePaste) -> u64 {
        let (request_id, capture_task) =
            TaskService::spawn_prompt_image_paste_task(PromptImagePasteTaskInput {
                app_event_tx: self.services.event_sender(),
                attachment_number: request.attachment_number,
                clipboard_image_client: self.services.clipboard_image_client(),
                session_id: request.session_id,
            });
        self.services.track_cleanup_task(capture_task);

        request_id
    }

    /// Applies one completed clipboard-image capture to the prompt composer
    /// that is still waiting for it.
    ///
    /// The placeholder lands where the paste shortcut was pressed, shifted
    /// across edits made while the capture ran. Captures finishing after
    /// their composer was submitted, canceled, or replaced remove their
    /// orphaned PNG instead of inserting a placeholder. Capture failures are
    /// reported in the session transcript.
    pub(crate) async fn apply_prompt_image_paste_update(&mut self, update: PromptImagePasteUpdate) {
        let PromptImagePasteUpdate {
            request_id,
            result,
            session_id,
        } = update;
        let pending_image_paste = self.take_pending_prompt_image_paste(&session_id, request_id);

        match (result, pending_image_paste) {
            (Ok(local_image_path), Some(pending_image_paste)) => {
                let unreachable_attachments = self
                    .insert_prompt_image_placeholder(local_image_path, pending_image_paste.anchor);
                self.cleanup_prompt_attachments(unreachable_attachments)
                    .await;
            }
            (Ok(local_image_path), None) => {
                let orphaned_prompt = TurnPrompt {
                    attachments: vec![TurnPromptAttachment {
                        local_image_path,
                        placeholder: String::new(),
                    }],
                    text: String::new(),
                    text_source: TurnPromptTextSource::UserPrompt,
                };
                self.cleanup_prompt_attachment_files(&orphaned_prompt).await;
            }
            (Err(message), _) => {
                self.append_prompt_status_line(
                    session_id.as_str(),
                    TranscriptNotice::PasteImageError,
                    &message,
                )
                .await;
            }
        }
    }

    /// Inserts one persisted image placeholder into the active prompt
    /// composer at `anchor`, or at the cursor when no anchor survived, and
    /// returns archived attachments that are no longer reachable through
    /// undo history.
    pub(crate) fn insert_prompt_image_placeholder(
        &mut self,
        local_image_path: PathBuf,
        anchor: Option<usize>,
    ) -> Vec<PromptAttachment> {
        match &mut self.mode {
            AppMode::Prompt {
                at_mention_state,
                attachment_state,
                history_state,
                input,
                slash_state,
                ..
            } => {
                let anchor = anchor.unwrap_or(input.cursor);
                insert_prompt_local_image_at(
                    attachment_state,
                    history_state,
                    input,
                    slash_state,
                    local_image_path,
                    anchor,
                );
                *at_mention_state = None;

                attachment_state.prune_unreachable(input)
            }
            AppMode::Question {
                at_mention_state,
                attachment_state: QuestionAttachmentState { composer, .. },
                input,
                ..
            } => {
                let anchor = anchor.unwrap_or(input.cursor);
                insert_local_image_at(composer, input, local_image_path, anchor);
                *at_mention_state = None;

                composer.prune_unreachable(input)
            }
            _ => Vec::new(),
        }
    }

    /// Clears and returns the composer's pending capture when it matches
    /// `request_id`, meaning the completion still belongs to that prompt
    /// composer or clarification answer.
    fn take_pending_prompt_image_paste(
        &mut self,
        session_id: &SessionId,
        request_id: u64,
    ) -> Option<PendingImagePaste> {
        let (attachment_state, mode_session_id) = match &mut self.mode {
            AppMode::Prompt {
                attachment_state,
                session_id,
                ..
            } => (attachment_state, session_id),
            AppMode::Question {
                attachment_state: QuestionAttachmentState { composer, .. },
                session_id,
                ..
            } => (composer, session_id),
            _ => return None,
        };
        if mode_session_id != session_id
            || attachment_state
                .pending_image_paste
                .is_none_or(|pending_image_paste| pending_image_paste.request_id != request_id)
        {
            return None;
        }

        attachment_state.pending_image_paste.take()
    }

    /// Removes image files whose attachment identities are no longer
    /// reachable through the presentation-owned prompt composer.
    pub(crate) async fn cleanup_prompt_attachments(&self, attachments: Vec<PromptAttachment>) {
        if attachments.is_empty() {
            return;
        }

        let attachments = attachments
            .into_iter()
            .map(|attachment| TurnPromptAttachment {
                local_image_path: attachment.local_image_path,
                placeholder: attachment.placeholder,
            })
            .collect();
        let prompt = TurnPrompt {
            attachments,
            text: String::new(),
            text_source: TurnPromptTextSource::UserPrompt,
        };

        self.cleanup_prompt_attachment_files(&prompt).await;
    }

    /// Removes released attachment files in a tracked background task, for
    /// synchronous reducers that cannot await the cleanup.
    pub(crate) fn spawn_prompt_attachment_cleanup(&self, attachments: Vec<PromptAttachment>) {
        if attachments.is_empty() {
            return;
        }

        let attachment_paths = attachments
            .into_iter()
            .map(|attachment| attachment.local_image_path)
            .collect();
        let agentty_root = self.services.agentty_root().to_path_buf();
        let fs_client = self.services.fs_client();
        let cleanup_task = spawn::spawn_detached(async move {
            SessionManager::cleanup_prompt_attachment_paths(
                fs_client,
                &agentty_root,
                attachment_paths,
            )
            .await;
        });

        self.services.track_cleanup_task(cleanup_task);
    }

    /// Cancels one presentation-owned prompt and returns the requested
    /// navigation effect.
    ///
    /// Cancelling a new session's composer deletes the session, except while
    /// a restart waits and the composer has text: a first prompt refused
    /// meanwhile then stays as the session's draft, which carries over to
    /// the new version.
    pub(crate) async fn cancel_prompt(
        &mut self,
        cancellation: PromptCancellation,
    ) -> PromptWorkflowOutcome {
        if cancellation.session_mode == PromptSessionMode::NewDeletable {
            let keeps_draft = self.services.work_hold().is_held()
                && self
                    .mode
                    .prompt_composer_input()
                    .is_some_and(|(_, input)| !input.is_empty());
            if keeps_draft {
                return PromptWorkflowOutcome::ShowSessionListKeepingDraft;
            }

            self.delete_selected_session_deferred_cleanup().await;

            return PromptWorkflowOutcome::ShowSessionList;
        }

        PromptWorkflowOutcome::ShowSession {
            session_id: cancellation.session_id,
        }
    }

    /// Returns the slash commands offered for one session.
    ///
    /// `/apply` requires actionable cached focused-review suggestions, and a
    /// session that queues chat messages offers setting commands only.
    pub(crate) fn prompt_slash_command_set(&self, session_id: &str) -> PromptSlashCommandSet {
        let allow_apply_command = matches!(
            self.review_cache.get(session_id),
            Some(ReviewCacheEntry::Ready { text, .. })
                if review::has_actionable_review_suggestions(Some(text))
        );
        let session_is_busy = self
            .sessions
            .session_for_id(session_id)
            .is_some_and(Session::queues_chat_messages);

        PromptSlashCommandSet::for_session(allow_apply_command, session_is_busy)
    }

    /// Lists the harness models again in the background, so a server started
    /// or a model pulled after launch appears in `/model` and can start new
    /// sessions in a launch without agent CLIs.
    pub(crate) fn refresh_harness_models(&self) {
        self.services.refresh_harness_models();
    }

    /// Publishes the cached harness models with every row whose status
    /// matches `needs_ready` marked ready, so the composer accepts a model the
    /// user just enabled before the next listing completes.
    pub(crate) fn publish_harness_models_ready(
        &self,
        needs_ready: impl Fn(&HarnessModelStatus) -> bool,
    ) {
        let options = self
            .services
            .harness_model_options()
            .into_iter()
            .map(|mut option| {
                if needs_ready(&option.status) {
                    option.status = HarnessModelStatus::Ready;
                }

                option
            })
            .collect();
        let _ = self
            .services
            .event_sender()
            .send(AppEvent::HarnessModelsUpdated { options });
    }

    /// Applies one slash-selected model change and logs any failure with
    /// session context.
    ///
    /// A session whose worker still owns accepted work keeps its model until
    /// that work finishes, because replacing the worker would block on the
    /// active turn and drop queued messages.
    pub(crate) async fn update_prompt_session_model(
        &mut self,
        session_id: &SessionId,
        selected_agent: AgentSelection,
    ) -> PromptModelChange {
        if let Some(busy_session) = self.busy_session(session_id) {
            let current_agent = busy_session.agent;
            self.defer_prompt_session_model(session_id, current_agent, selected_agent);

            return PromptModelChange::Deferred;
        }

        let switched = self.switch_session_model(session_id, selected_agent).await;
        self.process_pending_app_events().await;

        if switched {
            PromptModelChange::Switched
        } else {
            PromptModelChange::Failed
        }
    }

    /// Toggles the slash-selected response speed, starting from a change
    /// still waiting for the session worker.
    pub(crate) async fn toggle_prompt_session_speed_mode(&mut self, session_id: &SessionId) {
        let Some(current_speed_mode) = self
            .sessions
            .session_for_id(session_id)
            .map(|session| session.speed_mode)
        else {
            return;
        };
        let effective_speed_mode =
            self.deferred_session_settings
                .get(session_id)
                .map_or(current_speed_mode, |settings| {
                    settings.speed_mode.unwrap_or_else(|| {
                        settings.speed_mode_after_model_change(current_speed_mode)
                    })
                });
        let speed_mode = match effective_speed_mode {
            SpeedMode::Normal => SpeedMode::Fast,
            SpeedMode::Fast => SpeedMode::Normal,
        };

        self.update_prompt_session_speed_mode(session_id, speed_mode)
            .await;
    }

    /// Applies deferred model and speed changes for loaded sessions whose
    /// workers became idle, and discards them for finished sessions.
    ///
    /// Reducer batches call this after synchronizing session snapshots, so
    /// emitted model and speed events are reduced by the next batch.
    pub(crate) async fn apply_deferred_session_settings(&mut self) {
        let settled_sessions = self
            .deferred_session_settings
            .keys()
            .filter_map(|session_id| self.sessions.session_for_id(session_id))
            .filter(|session| {
                matches!(
                    session.status,
                    Status::Review | Status::Question | Status::Done | Status::Canceled
                ) && !session.has_pending_worker_work()
            })
            .map(|session| (session.id.clone(), session.status, session.agent))
            .collect::<Vec<_>>();
        for (session_id, status, mut session_agent) in settled_sessions {
            let settings = self
                .deferred_session_settings
                .remove(&session_id)
                .unwrap_or_default();
            self.sessions.resolve_queued_session_settings(&session_id);
            if matches!(status, Status::Done | Status::Canceled) {
                continue;
            }

            if let Some(selected_agent) = settings.agent {
                if !self.switch_session_model(&session_id, selected_agent).await {
                    continue;
                }
                session_agent = selected_agent;
            }
            if let Some(speed_mode) = settings.speed_mode {
                let result = self
                    .switch_session_speed_mode(&session_id, session_agent, speed_mode)
                    .await;
                warn_on_speed_mode_failure(&session_id, speed_mode, result);
            }
        }
    }

    /// Returns the loaded session when its worker still owns accepted work.
    fn busy_session(&self, session_id: &str) -> Option<&Session> {
        self.sessions
            .session_for_id(session_id)
            .filter(|session| session.has_pending_worker_work())
    }

    /// Records a model change for when the session worker becomes idle and
    /// shows it in the session's action queue.
    ///
    /// Choosing the current model cancels a pending switch. A pending fast
    /// mode is dropped when the chosen model cannot run it, so the later
    /// choice wins.
    fn defer_prompt_session_model(
        &mut self,
        session_id: &SessionId,
        current_agent: AgentSelection,
        selected_agent: AgentSelection,
    ) {
        let settings = self
            .deferred_session_settings
            .entry(session_id.clone())
            .or_default();
        settings.agent = (selected_agent != current_agent).then_some(selected_agent);
        if settings.speed_mode == Some(SpeedMode::Fast) && !selected_agent.supports_fast_mode() {
            settings.speed_mode = None;
        }

        self.sync_queued_session_settings(session_id);
    }

    /// Records a response-speed change for when the session worker becomes
    /// idle and shows it in the session's action queue.
    ///
    /// Choosing the speed the session will have after any pending model
    /// change cancels a pending speed change. Like an immediate change, fast
    /// mode is refused with an error notice when the pending or current model
    /// has no Fast support.
    async fn defer_prompt_session_speed_mode(
        &mut self,
        session_id: &SessionId,
        current_agent: AgentSelection,
        current_speed_mode: SpeedMode,
        speed_mode: SpeedMode,
    ) {
        let settings = self
            .deferred_session_settings
            .entry(session_id.clone())
            .or_default();
        let effective_agent = settings.agent.unwrap_or(current_agent);
        if speed_mode == SpeedMode::Fast && !effective_agent.supports_fast_mode() {
            self.sync_queued_session_settings(session_id);

            self.append_unsupported_fast_mode_notice(session_id, effective_agent)
                .await;

            return;
        }

        let baseline_speed_mode = settings.speed_mode_after_model_change(current_speed_mode);
        settings.speed_mode = (speed_mode != baseline_speed_mode).then_some(speed_mode);

        self.sync_queued_session_settings(session_id);
    }

    /// Reports that `agent` cannot run fast mode and points to `/model`.
    async fn append_unsupported_fast_mode_notice(
        &self,
        session_id: &SessionId,
        agent: AgentSelection,
    ) {
        let notice = format!(
            "Fast mode is not supported by `{}`. Use `/model` to choose a model that supports it.",
            agent.model().as_str()
        );

        self.append_prompt_status_line(session_id, TranscriptNotice::Error, &notice)
            .await;
    }

    /// Mirrors the pending changes into the session's queued-settings row,
    /// removing both the row and the deferred entry once nothing changes.
    fn sync_queued_session_settings(&mut self, session_id: &SessionId) {
        if let Some(label) = self
            .deferred_session_settings
            .get(session_id)
            .and_then(DeferredSessionSettings::queued_label)
        {
            self.sessions.queue_session_settings(session_id, label);

            return;
        }

        self.deferred_session_settings.remove(session_id);
        self.sessions.resolve_queued_session_settings(session_id);
    }

    /// Persists one model change, first disabling fast mode when the model
    /// cannot run it, and returns whether the session now uses
    /// `selected_agent`.
    ///
    /// Emitted events are left for the caller to reduce, so reducer batches
    /// can apply deferred changes without re-entering event processing.
    async fn switch_session_model(
        &mut self,
        session_id: &SessionId,
        selected_agent: AgentSelection,
    ) -> bool {
        let should_disable_fast_mode =
            self.sessions
                .session_for_id(session_id)
                .is_some_and(|session| {
                    session.speed_mode == SpeedMode::Fast && !selected_agent.supports_fast_mode()
                });
        if should_disable_fast_mode
            && let Err(error) = self
                .sessions
                .set_session_speed_mode(&self.services, session_id, SpeedMode::Normal)
                .await
        {
            let agent_kind = selected_agent.kind();
            let agent_model = selected_agent.model().as_str();
            warn!(
                session_id = %session_id,
                agent = %agent_kind,
                model = %agent_model,
                error = %error,
                "failed to disable fast mode before switching to an incompatible model"
            );

            return false;
        }

        if let Err(error) = self
            .sessions
            .set_session_model(&self.services, session_id, selected_agent)
            .await
        {
            warn!(
                session_id = %session_id,
                agent = %selected_agent.kind(),
                model = %selected_agent.model().as_str(),
                error = %error,
                "failed to switch session model from prompt slash command"
            );

            return false;
        }

        true
    }

    /// Persists one slash-selected reasoning level and logs any failure with
    /// session context.
    pub(crate) async fn update_prompt_session_reasoning_level(
        &mut self,
        session_id: &SessionId,
        reasoning_level: ReasoningLevel,
    ) {
        if let Err(error) = self
            .set_session_reasoning_level(session_id, reasoning_level)
            .await
        {
            warn!(
                session_id = %session_id,
                reasoning_level = ?reasoning_level,
                error = %error,
                "failed to update session reasoning level from prompt slash command"
            );
        }
    }

    /// Persists one slash-selected response style and logs any failure with
    /// session context.
    pub(crate) async fn update_prompt_session_response_style(
        &mut self,
        session_id: &SessionId,
        response_style: ResponseStyle,
    ) {
        if let Err(error) = self
            .set_session_response_style(session_id, response_style)
            .await
        {
            warn!(
                session_id = %session_id,
                response_style = ?response_style,
                error = %error,
                "failed to update session response style from prompt slash command"
            );
        }
    }

    /// Starts bounded `/apply`-equivalent turns for newly ready focused
    /// reviews when the project enables automatic remediation.
    ///
    /// The setting is the active project's, so only sessions on the active
    /// page are addressed.
    pub(crate) fn auto_address_focused_reviews(&mut self, ready_session_ids: Vec<SessionId>) {
        if !self.settings.auto_address_review_comments() {
            return;
        }

        for session_id in ready_session_ids {
            if !self.sessions.is_in_active_page(&session_id) {
                continue;
            }

            let completed_iterations = self
                .auto_address_review_iterations
                .get(&session_id)
                .copied()
                .unwrap_or(0);
            if completed_iterations >= MAX_AUTO_ADDRESS_REVIEW_ITERATIONS {
                continue;
            }

            let Some((cached_hash, suggestions)) =
                self.review_cache
                    .get(&session_id)
                    .and_then(|entry| match entry {
                        ReviewCacheEntry::Ready {
                            diff_hash, text, ..
                        } => review::review_suggestions(text)
                            .map(|suggestions| (*diff_hash, suggestions)),
                        ReviewCacheEntry::Loading { .. }
                        | ReviewCacheEntry::Failed { .. }
                        | ReviewCacheEntry::Suppressed => None,
                    })
            else {
                continue;
            };
            self.start_auto_apply_review_diff_load(&session_id, cached_hash, suggestions);
        }
    }

    /// Applies one slash-selected response-speed preference and logs any
    /// failure with session context.
    ///
    /// Like model changes, speed changes wait while the session worker still
    /// owns accepted work. Enabling Fast on a model without Fast support
    /// keeps the session unchanged and appends an error notice instead of
    /// switching models.
    pub(crate) async fn update_prompt_session_speed_mode(
        &mut self,
        session_id: &SessionId,
        speed_mode: SpeedMode,
    ) {
        let result = self
            .try_update_prompt_session_speed_mode(session_id, speed_mode)
            .await;

        warn_on_speed_mode_failure(session_id, speed_mode, result);
    }

    /// Applies one response-speed preference like
    /// [`App::update_prompt_session_speed_mode`], returning a persistence
    /// failure instead of logging it.
    ///
    /// A deferred change, a missing session, and fast mode refused with an
    /// error notice all return `Ok`, as none of them fails to persist.
    ///
    /// # Errors
    /// Returns an error when the speed preference cannot be persisted.
    pub(crate) async fn try_update_prompt_session_speed_mode(
        &mut self,
        session_id: &SessionId,
        speed_mode: SpeedMode,
    ) -> Result<(), crate::app::SessionError> {
        if let Some(busy_session) = self.busy_session(session_id) {
            let current_agent = busy_session.agent;
            let current_speed_mode = busy_session.speed_mode;
            self.defer_prompt_session_speed_mode(
                session_id,
                current_agent,
                current_speed_mode,
                speed_mode,
            )
            .await;

            return Ok(());
        }
        let Some(session_agent) = self
            .sessions
            .session_for_id(session_id)
            .map(|session| session.agent)
        else {
            return Ok(());
        };

        let result = self
            .switch_session_speed_mode(session_id, session_agent, speed_mode)
            .await;
        self.process_pending_app_events().await;

        result
    }

    /// Persists one response-speed preference for a session running
    /// `session_agent`.
    ///
    /// Enabling fast mode on a model without Fast support appends an error
    /// notice and keeps the session unchanged. Emitted events are left for
    /// the caller to reduce.
    ///
    /// # Errors
    /// Returns an error when the speed preference cannot be persisted.
    async fn switch_session_speed_mode(
        &mut self,
        session_id: &SessionId,
        session_agent: AgentSelection,
        speed_mode: SpeedMode,
    ) -> Result<(), crate::app::SessionError> {
        if speed_mode == SpeedMode::Fast && !session_agent.supports_fast_mode() {
            self.append_unsupported_fast_mode_notice(session_id, session_agent)
                .await;

            return Ok(());
        }

        self.sessions
            .set_session_speed_mode(&self.services, session_id, speed_mode)
            .await
    }

    /// Handles `/apply` by extracting suggestions from the focused review and
    /// submitting them as a verification-gated prompt to the agent.
    pub(crate) async fn apply_focused_review(
        &mut self,
        session_id: &SessionId,
        session_index: usize,
    ) -> PromptApplyOutcome {
        let Some(session_status) = self.session_at(session_index).map(|session| session.status)
        else {
            return PromptApplyOutcome::KeepComposer;
        };

        if !matches!(session_status, Status::Review | Status::Watching) {
            self.append_prompt_status_line(
                session_id,
                TranscriptNotice::Apply,
                "Apply is only available after a focused review completes (session status must be \
                 Review).",
            )
            .await;

            return PromptApplyOutcome::ClearComposer;
        }

        let (cached_hash, cached_text) =
            if let Some(ReviewCacheEntry::Ready {
                diff_hash, text, ..
            }) = self.review_cache.get(session_id.as_str())
            {
                (*diff_hash, text.clone())
            } else {
                self.append_prompt_status_line(
                    session_id,
                    TranscriptNotice::Apply,
                    "No actionable suggestions available. Run a focused review first (f key).",
                )
                .await;

                return PromptApplyOutcome::ClearComposer;
            };

        let Some(suggestions) = review::review_suggestions(&cached_text) else {
            self.append_prompt_status_line(
                session_id,
                TranscriptNotice::Apply,
                "No actionable suggestions found in the current review.",
            )
            .await;

            return PromptApplyOutcome::KeepComposer;
        };

        if !self.start_apply_review_diff_load(session_id, cached_hash, suggestions) {
            self.append_prompt_status_line(
                session_id,
                TranscriptNotice::Apply,
                "An /apply worktree diff check is already running or unavailable; try again \
                 shortly.",
            )
            .await;

            return PromptApplyOutcome::ClearComposer;
        }

        PromptApplyOutcome::ShowSession {
            session_id: session_id.clone(),
        }
    }

    /// Sends prepared terminal intent through shared command admission.
    ///
    /// # Errors
    /// Returns the admission error when the prompt could not be started,
    /// queued, or accepted as a reply. Plan failures have already written a
    /// transcript notice.
    pub(in crate::app) async fn submit_turn_prompt(
        &mut self,
        session_id: SessionId,
        session_mode: PromptSessionMode,
        prompt: TurnPrompt,
    ) -> Result<(), SessionError> {
        let command = SessionCommand::new(
            CommandInitiator::SessionView,
            CommandDelivery::Admission {
                request: SessionMutation::Prompt {
                    session_id,
                    intent: session_mode.message_intent(),
                    prompt,
                },
                response_tx: None,
            },
        );

        self.admit_session_command(command).await
    }

    /// Appends one prompt-workflow status line to the target session
    /// transcript.
    pub(crate) async fn append_prompt_status_line(
        &self,
        session_id: &str,
        notice: TranscriptNotice,
        message: &str,
    ) {
        self.append_output_for_session(session_id, &notice.format(message))
            .await;
    }
}

/// Logs a response-speed preference that failed to persist, with session
/// context, for the terminal paths that report failures only in the log.
fn warn_on_speed_mode_failure(
    session_id: &SessionId,
    speed_mode: SpeedMode,
    result: Result<(), crate::app::SessionError>,
) {
    if let Err(error) = result {
        warn!(
            session_id = %session_id,
            speed_mode = ?speed_mode,
            error = %error,
            "failed to update session speed mode from prompt slash command"
        );
    }
}

/// Builds an agent-facing review-comment prompt and its forge thread
/// allowlist.
///
/// Resolved threads are excluded. Standalone discussion comments are
/// read-only because they have no forge-side thread identifier.
pub(crate) fn build_resolve_review_comment_prompt(
    snapshot: &ReviewCommentSnapshot,
    selections: &[ReviewCommentSelection],
) -> Option<(TurnPrompt, Vec<String>)> {
    let threads = selected_review_comment_threads(snapshot, selections);
    if threads.is_empty() {
        return None;
    }

    let mut review_comments = String::new();
    for thread in &threads {
        append_review_thread_prompt(&mut review_comments, thread);
    }

    let thread_ids = threads
        .into_iter()
        .map(|thread| thread.id.clone())
        .collect::<Vec<_>>();
    let review_comments = review_comments.trim_end();
    let fence = ag_protocol::diff_fence(review_comments);
    let fenced_review_comments = format!("{fence}text\n{review_comments}\n{fence}");
    let prompt = RESOLVE_REVIEW_COMMENT_PROMPT_TEMPLATE
        .trim_end()
        .replace("{{ fenced_review_comments }}", &fenced_review_comments);

    Some((TurnPrompt::from_agent_data(prompt), thread_ids))
}

/// Returns the actionable inline threads selected for a turn.
fn selected_review_comment_threads<'a>(
    snapshot: &'a ReviewCommentSnapshot,
    selections: &[ReviewCommentSelection],
) -> Vec<&'a ReviewCommentThread> {
    snapshot
        .threads
        .iter()
        .filter(|thread| thread.is_actionable())
        .filter_map(|thread| {
            selections
                .iter()
                .find(|selection| selection.thread_id == thread.id)
                .map(|_| thread)
        })
        .collect()
}

/// Appends one thread's stable identifier, anchor, and conversation text.
fn append_review_thread_prompt(review_comments: &mut String, thread: &ReviewCommentThread) {
    let _ = writeln!(review_comments, "Thread ID: {}", thread.id);
    let _ = writeln!(review_comments, "Path: {}", thread.path);
    if thread.is_outdated == Some(true) {
        let _ = writeln!(
            review_comments,
            "Anchor status: outdated; inspect the current file instead of trusting the line anchor"
        );
    }
    let _ = writeln!(
        review_comments,
        "Anchor: {:?}, start line: {}, end line: {}",
        thread.anchor_side,
        thread
            .start_line
            .map_or_else(|| "none".to_string(), |line| line.to_string()),
        thread
            .line
            .map_or_else(|| "none".to_string(), |line| line.to_string())
    );
    for comment in &thread.comments {
        let _ = writeln!(
            review_comments,
            "Comment by {}:\n{}",
            comment.author, comment.body
        );
    }
    review_comments.push('\n');
}

#[cfg(test)]
#[path = "prompt_intent_test.rs"]
mod tests;
