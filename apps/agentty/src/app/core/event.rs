//! Event types and reducer helpers for the app core module.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::future::poll_fn;
use std::path::PathBuf;
use std::sync::Arc;
use std::task::Poll;

use ag_session::{NodePullRequestState, restack_fix_stalled_wording};
use app::branch_publish::{
    BranchPublishActionUpdate, BranchPublishTaskResult, BranchPublishTaskSuccess,
    branch_publish_loading_label as branch_publish_loading_label_text,
    branch_publish_success_title as branch_publish_success_title_text,
    detected_forge_kind_from_git_push_error, git_push_authentication_message,
    is_git_push_authentication_error,
    review_request_created_notice as review_request_created_notice_text,
};
use app::reducer::AppEventReducer;
use app::review::{
    FocusedReviewPersistence, FocusedReviewPersistenceRetry, ReviewUpdate, apply_review_updates,
};
use app::review_request_merge::ReviewRequestMergeCompletion;
use tracing::warn;

use super::state::{App, SyncReviewRequestTaskResult, UpdateStatus};
use crate::analytics::{TurnOutcome, TurnSelection};
use crate::app::chatgpt_sign_in::ChatGptSignInUpdate;
use crate::app::node_pull_request_sync::{NodePullRequestPoll, store_poll};
use crate::app::platform::PlatformUpdate;
use crate::app::platform_sync::PlatformTaskUpdate;
use crate::app::project::ProjectContext;
use crate::app::prompt_intent::PromptImagePasteUpdate;
use crate::app::session::{
    SessionPage, SessionTaskService, StatusTransition, SyncSessionStartError, TurnAppliedState,
};
use crate::app::session_state::SessionGitStatus;
use crate::app::sync::{
    ProjectSyncContext, ProjectSyncPhase, ProjectSyncStatus, SyncMainCompletion,
    SyncMainReviewUpdate,
};
use crate::app::{self, SessionRuntimeCommand};
use crate::domain::agent::{AgentCliInfo, HarnessModelOption};
use crate::domain::file_entry::{
    AT_MENTION_MAX_VISIBLE_ENTRIES, FileEntry, at_mention_lookup_root,
};
use crate::domain::input::InputState;
use crate::domain::question::{QuestionAttachmentState, default_option_index};
use crate::domain::session::{
    PublishBranchAction, PublishedBranchSyncStatus, SessionDiffStats, SessionHandles, SessionId,
    Status,
};
use crate::domain::transcript_notice::TranscriptNotice;
use crate::domain::transient_message::{GeneratedTurnUpdate, TransientMessageBody};
use crate::infra::db::DbError;
use crate::infra::platform::SyncTaskLink;
use crate::presentation::app_mode::{
    AppMode, ChatFocus, ConfirmationViewMode, DiffPreview, DiffPreviewUnavailableReason,
    DiffReviewComments, HelpContext,
};
use crate::presentation::prompt::PromptAtMentionState;
use crate::presentation::review_comment as review_comment_selection;

/// Next foreground-owned runtime event accepted by the app.
pub(crate) enum AppRuntimeEvent {
    /// One event emitted by a background workflow.
    App(Box<AppEvent>),
    /// One API command accepted by the bounded session actor mailbox.
    Session(Box<SessionRuntimeCommand>),
}

/// One batch of graph directives an orchestrator turn of a session
/// recorded.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DirectiveBatch {
    /// The batch the turn recorded.
    pub(crate) batch_id: String,
    /// The session whose turn recorded it.
    pub(crate) session_id: SessionId,
}

/// Internal app events emitted by background workers and workflows.
///
/// Producers should emit events only; state mutation is centralized in
/// [`App::apply_app_events`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum AppEvent {
    /// User-authorized repository scan completed; cancelled results are
    /// ignored.
    ProjectDiscoveryCompleted {
        completion: crate::app::project_catalog::ProjectDiscoveryCompletion,
    },
    /// Result of external session creation, acknowledged after snapshot
    /// refresh.
    SessionCreationCompleted {
        request_id: String,
        result: Result<String, String>,
    },
    /// Indicates background-loaded prompt at-mention entries for one session.
    AtMentionEntriesLoaded {
        entries: Vec<FileEntry>,
        session_id: SessionId,
    },
    /// Indicates background-read descriptions for visible `@`-mention files,
    /// keyed by entry path; `None` means the file has no description.
    AtMentionDescriptionsLoaded {
        descriptions: Vec<(String, Option<String>)>,
        session_id: SessionId,
    },
    /// Indicates completion of one background clipboard-image capture for a
    /// prompt composer.
    PromptImagePasted { update: PromptImagePasteUpdate },
    /// Indicates completion of one bounded diff-preview worktree read.
    DiffPreviewLoaded {
        /// Selected repository-relative markdown path.
        path: String,
        /// Request generation used to reject stale completions.
        request_id: u64,
        /// Bounded worktree-file result.
        result: Result<ag_git::WorktreeFileContent, String>,
        /// Session whose diff preview requested the file.
        session_id: SessionId,
    },
    /// Indicates completion of one background read of a session's settled
    /// harness turns for the trajectory page, with the read's identity.
    SessionTranscriptLoaded(crate::app::trajectory::TranscriptLoad),
    /// Indicates that `f` in the graph inspector of a session finished
    /// measuring what can be freed: the session, and what freeing would
    /// delete.
    ReclaimOfferLoaded(SessionId, crate::domain::graph_resource::ReclaimOffer),
    /// Indicates completion of one background full session-diff load.
    SessionDiffLoaded {
        /// Request generation used to reject stale completions.
        request_id: u64,
        /// Full diff text or a user-facing load failure.
        result: Result<String, String>,
        /// Session whose worktree or archive was loaded.
        session_id: SessionId,
    },
    /// Indicates the latest project-branch and session-branch ahead/behind
    /// information of one polled project from the git status worker.
    GitStatusUpdated {
        /// Sync-context generation used to reject stale completions.
        generation: u64,
        /// Project whose branch and loaded sessions the snapshot describes.
        project_id: i64,
        session_statuses: HashMap<SessionId, SessionGitStatus>,
        status: Option<(u32, u32)>,
    },
    /// Indicates whether a newer stable `agentty` release is available.
    VersionAvailabilityUpdated {
        latest_available_version: Option<String>,
    },
    /// Reports the authenticated connections of the remote-control server
    /// identified by `generation`.
    RemoteControlStatusUpdated {
        generation: u64,
        status: ag_remote::RemoteServerStatus,
    },
    /// Reports whether `tmux` copied the remote pairing link identified by
    /// `request_id` in the background. When it did not, the foreground asks
    /// the terminal to copy the link.
    RemoteLinkCopied { is_copied: bool, request_id: u64 },
    /// Reports whether `tmux` copied the platform sign-in page identified
    /// by `request_id` in the background.
    PlatformLinkCopied { is_copied: bool, request_id: u64 },
    /// Reports progress of a background platform request: a sign-in code,
    /// a finished sign-in, a checked account, or a sign-out. Updates for a
    /// replaced request are ignored.
    PlatformUpdated { update: PlatformUpdate },
    /// Reports the answer to a background request of the platform's Sync
    /// about one session's task.
    PlatformTaskUpdated { update: PlatformTaskUpdate },
    /// Reports that `tmux` did not copy the screen `text` the user selected,
    /// so the foreground asks the terminal to copy it.
    ScreenCopyDeclined { text: String },
    /// Indicates locally available agent CLI versions finished loading.
    AgentCliVersionsUpdated { agent_clis: Vec<AgentCliInfo> },
    /// Indicates a background listing of harness models finished.
    HarnessModelsUpdated { options: Vec<HarnessModelOption> },
    /// Indicates progress of one background `ChatGPT` plan sign-in: its
    /// browser URL is ready, or it finished. Stale request generations are
    /// ignored.
    ChatGptSignInUpdated { update: ChatGptSignInUpdate },
    /// Indicates progress of the background auto-update.
    UpdateStatusChanged { update_status: UpdateStatus },
    /// Reports the first OTLP export failure of one signal for one reason.
    ExportFailed {
        notice: ag_telemetry::otlp::ExportFailureNotice,
    },
    /// Indicates a session agent/model selection has been persisted.
    SessionModelUpdated {
        session_id: SessionId,
        session_agent: crate::domain::agent::AgentSelection,
    },
    /// Indicates a session reasoning-level selection has been persisted.
    SessionReasoningLevelUpdated {
        reasoning_level: crate::domain::agent::ReasoningLevel,
        session_id: SessionId,
    },
    /// Indicates a session response-style selection has been persisted.
    SessionResponseStyleUpdated {
        response_style: crate::domain::agent::ResponseStyle,
        session_id: SessionId,
    },
    /// Indicates a session response-speed selection has been persisted.
    SessionSpeedModeUpdated {
        session_id: SessionId,
        speed_mode: crate::domain::agent::SpeedMode,
    },
    /// Requests a DB-backed session list refresh.
    RefreshSessions,
    /// Requests a DB-backed project list refresh, including aggregate session
    /// counts shown on the projects tab.
    RefreshProjects,
    /// Requests an immediate git-status refresh outside the periodic poll
    /// cadence.
    RefreshGitStatus,
    /// Indicates completion of a linked session review-request comment load.
    SessionReviewCommentSnapshotLoaded {
        /// Request generation used to reject stale completions.
        request_id: u64,
        /// Comment snapshot result from the background forge task.
        result: Result<ag_forge::ReviewCommentSnapshot, String>,
        /// Session whose comments were requested.
        session_id: SessionId,
    },
    /// Signals a running turn's live timeline awaiting foreground grouping;
    /// `key` names the session and the run, so overlapping turns in one
    /// session keep separate timelines.
    SessionTurnReady {
        key: crate::domain::session_usage::LiveUsageKey,
        turn: crate::app::session::LiveTurn,
    },
    /// Removes one run's live timeline once its result is shown.
    SessionTurnCleared {
        key: crate::domain::session_usage::LiveUsageKey,
    },
    /// Indicates compact live thinking text for an in-progress session.
    SessionProgressUpdated {
        progress_message: Option<String>,
        session_id: SessionId,
    },
    /// Replaces the cumulative usage of one running turn, reported after
    /// each completed model request.
    SessionUsageUpdated {
        key: crate::domain::session_usage::LiveUsageKey,
        usage: ag_contracts::TurnUsage,
    },
    /// Indicates the store recorded usage for a session, or that the live
    /// usage of `run`, when given, ended because its usage is now stored or
    /// its turn stopped.
    SessionUsageRecorded {
        run: Option<crate::domain::session_usage::LiveUsageRun>,
        session_id: SessionId,
    },
    /// Indicates completion of a list-mode sync workflow.
    SyncMainCompleted { completion: SyncMainCompletion },
    /// Indicates list-mode sync is resolving rebase conflicts.
    SyncMainConflictResolutionStarted {
        conflicted_files: Vec<String>,
        operation: ProjectSyncContext,
    },
    /// Indicates the background fetch of a project skipped because `origin`
    /// is not the remote the user confirmed.
    ProjectRemoteUnconfirmed { project_id: i64 },
    /// Indicates recomputed diff-derived metadata for one session.
    SessionDiffStatsUpdated {
        diff_stats: SessionDiffStats,
        session_id: SessionId,
    },
    /// Indicates one tracked draft-title generation task reached a terminal
    /// outcome and can be pruned from in-memory task tracking.
    SessionTitleGenerationFinished {
        generation: u64,
        session_id: SessionId,
    },
    /// Indicates completion of a session-view branch-publish action.
    BranchPublishActionCompleted {
        /// Worker operation of a review-request publication; `None` for a
        /// plain branch push.
        operation_id: Option<String>,
        result: Box<BranchPublishTaskResult>,
        session_id: SessionId,
    },
    /// Indicates a queued review-request action resolved without starting.
    BranchPublishActionResolved {
        operation_id: String,
        session_id: SessionId,
    },
    /// Indicates a queued review-request action has begun executing on its
    /// session worker.
    BranchPublishActionStarted { session_id: SessionId },
    /// Indicates a queued session sync has either started or failed visibly.
    SessionQueuedSyncResolved { session_id: SessionId },
    /// An Agentty-generated turn started, finished, or was skipped.
    SessionGeneratedTurnUpdated {
        session_id: SessionId,
        update: GeneratedTurnUpdate,
    },
    /// A rebase conflict invalidated the focused review before assistance.
    SessionRebaseReviewInvalidated { session_id: SessionId },
    /// Indicates a session start or resume command began its turn.
    SessionTurnStarted {
        session_id: SessionId,
        turn: TurnSelection,
    },
    /// Reports a session turn ending after post-processing: successful or
    /// user-interrupted with its `outcome`, or failed without one.
    SessionTurnEnded {
        outcome: Option<TurnOutcome>,
        session_id: SessionId,
        turn: TurnSelection,
    },
    /// Indicates review assist output became available for a session.
    ReviewPrepared {
        request_id: uuid::Uuid,
        diff_hash: u64,
        review_text: String,
        session_id: SessionId,
    },
    /// Reports progress only for the still-loading review generation.
    ReviewProgressUpdated {
        request_id: uuid::Uuid,
        diff_hash: u64,
        progress: app::review::ReviewProgress,
        session_id: SessionId,
    },
    /// Indicates review assist failed for a session.
    ReviewPreparationFailed {
        request_id: uuid::Uuid,
        diff_hash: u64,
        error: String,
        session_id: SessionId,
    },
    /// Retries one automatic focused-review deferral write after a transient
    /// persistence failure.
    DeferredAutoReviewPersistenceRetry {
        retry: crate::app::session_diff::DeferredAutoReviewPersistenceRetry,
    },
    /// Retries one focused-review persistence write that failed while its
    /// cache generation remains current.
    FocusedReviewPersistenceRetry {
        retry: FocusedReviewPersistenceRetry,
    },
    /// Indicates that a session handle snapshot changed in-memory and carries
    /// the latest observable handle version for redraw deduplication.
    SessionUpdated { session_id: SessionId, version: u64 },
    /// Indicates that an agent turn completed and persisted one reducer-ready
    /// projection.
    AgentResponseReceived {
        session_id: SessionId,
        turn_applied_state: TurnAppliedState,
    },
    /// Indicates that an Implementer task attempt finished without questions
    /// after its implementation effects, so the ordinary automatic review may
    /// start when this attempt still owns role review suppression.
    ImplementerAttemptSucceeded {
        attempt_id: String,
        session_id: SessionId,
    },
    /// Indicates that an orchestrator turn recorded a batch of graph
    /// directives the app still has to apply.
    OrchestratorDirectivesRecorded(DirectiveBatch),
    /// Indicates a transient workflow notice changed for one session.
    SessionWorkflowNoticeUpdated {
        notice: String,
        session_id: SessionId,
    },
    /// Carries a lasting workflow notice of one session from a background
    /// run, which the reducer stores and shows in the session's loaded
    /// transcript.
    SessionWorkflowNoticeWritten {
        notice: String,
        session_id: SessionId,
    },
    /// Indicates that one published session branch started or finished a
    /// background auto-push after a completed turn.
    PublishedBranchSyncUpdated {
        /// Durable transcript notice promoted into place for a terminal
        /// operation, or `None` for progress-only updates.
        persistent_notice: Option<String>,
        session_id: SessionId,
        sync_operation_id: String,
        sync_status: PublishedBranchSyncStatus,
    },
    /// Indicates completion of one background review-request status refresh.
    ReviewRequestStatusUpdated {
        /// Sync-context generation used to reject stale completions.
        generation: u64,
        result: Result<SyncReviewRequestTaskResult, String>,
        session_id: SessionId,
    },
    /// Carries what one background poll read of a node worktree's open pull
    /// request, which the reducer stores.
    NodePullRequestPolled {
        /// Sync-context generation used to reject stale completions.
        generation: u64,
        poll: Box<NodePullRequestPoll>,
    },
    /// Indicates that a restack added a fixer node to resolve the conflicts of
    /// one node's branch, so the reducer runs the graph it joined.
    NodeRestackFixerAdded(NodeRestackFixer),
    /// Indicates that review watch finished sending one session's forge
    /// rerun requests, whether or not the forge accepted them.
    ReviewWatchRerunFinished { session_id: SessionId },
    /// Indicates that a merge of one session's pull request finished.
    ReviewRequestMergeCompleted {
        completion: Box<ReviewRequestMergeCompletion>,
        session_id: SessionId,
    },
}

/// Ordered external effects planned before an app-event batch mutates state.
#[derive(Debug, Eq, PartialEq)]
enum AppEventEffect {
    ReloadSessions,
    ReloadProjects,
    RefreshGitStatus,
    RecordTurnStarts(Vec<TurnSelection>),
    /// Sends every completed turn without coalescing outcomes.
    RecordTurnEnds(Vec<(TurnSelection, TurnOutcome)>),
    ApplyReviewUpdates(Vec<(SessionId, ReviewUpdate)>),
    PersistDeferredAutoReviewTriggers(
        Vec<crate::app::session_diff::DeferredAutoReviewPersistenceRetry>,
    ),
    PersistFocusedReviewUpdates(Vec<FocusedReviewPersistenceRetry>),
}

/// Deterministic state/effect plan derived from one coalesced event batch.
#[derive(Debug, Eq, PartialEq)]
struct AppEventReductionPlan {
    after_snapshot_effects: Vec<AppEventEffect>,
    before_snapshot_effects: Vec<AppEventEffect>,
    changes_observable_state: bool,
}

/// Completed diff-preview file read ready for stale-safe reducer application.
pub(super) struct DiffPreviewUpdate {
    pub(super) path: String,
    pub(super) request_id: u64,
    pub(super) result: Result<ag_git::WorktreeFileContent, String>,
    pub(super) session_id: SessionId,
}

/// Completed review-comment load ready for stale-safe reducer application.
pub(super) struct SessionReviewCommentSnapshotUpdate {
    pub(super) request_id: u64,
    pub(super) result: Result<ag_forge::ReviewCommentSnapshot, String>,
    pub(super) session_id: SessionId,
}

/// Git status payload of one project from the newest status event for that
/// project in one reducer batch.
pub(super) struct GitStatusBatchUpdate {
    /// Sync-context generation that produced this status snapshot.
    pub(super) generation: u64,
    /// Ahead/behind snapshots of the project's loaded sessions.
    pub(super) session_statuses: HashMap<SessionId, SessionGitStatus>,
    /// Ahead/behind counts of the project branch against its upstream, when
    /// available.
    pub(super) status: Option<(u32, u32)>,
}

/// Optional version-availability payload from the latest updater event in one
/// reducer batch.
pub(super) struct LatestAvailableVersionUpdate {
    /// Latest available version string, or `None` when no update is available.
    latest_available_version: Option<String>,
}

/// One ordered published-branch sync update queued for one session.
pub(super) struct PublishedBranchSyncUpdate {
    /// Durable notice promoted while retracting the matching loading slot.
    persistent_notice: Option<String>,
    /// Operation identifier used to ignore stale terminal auto-push updates.
    sync_operation_id: String,
    /// Auto-push state carried by this update.
    sync_status: PublishedBranchSyncStatus,
}

/// Completed review-request status refresh payload ready for reducer
/// application.
pub(crate) struct ReviewRequestStatusUpdate {
    pub(crate) generation: u64,
    pub(crate) result: Result<SyncReviewRequestTaskResult, String>,
    pub(crate) session_id: SessionId,
}

/// A fixer node a restack added, whose graph the reducer runs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NodeRestackFixer {
    /// Identity of the fixer node.
    pub(crate) fixer: String,
    /// Graph the fixer joined.
    pub(crate) graph_id: String,
    /// The top-level node whose worktree is restacked.
    pub(crate) node_id: String,
    pub(crate) session_id: SessionId,
}

/// Reduced representation of all app events currently queued for one tick.
#[derive(Default)]
pub(super) struct AppEventBatch {
    pub(super) agent_cli_updates: Option<Vec<AgentCliInfo>>,
    pub(super) harness_model_updates: Option<Vec<HarnessModelOption>>,
    /// Retains sign-in progress in arrival order so a URL precedes its
    /// completion.
    pub(super) chatgpt_sign_in_updates: Vec<ChatGptSignInUpdate>,
    pub(super) applied_turns: HashMap<SessionId, TurnAppliedState>,
    pub(super) at_mention_description_updates: HashMap<SessionId, Vec<(String, Option<String>)>>,
    pub(super) at_mention_entries_updates: HashMap<SessionId, Vec<FileEntry>>,
    pub(super) branch_publish_action_updates: Vec<BranchPublishActionUpdate>,
    pub(super) branch_publish_resolved_operation_ids: HashSet<String>,
    pub(super) branch_publish_resolved_session_ids: HashSet<SessionId>,
    pub(super) branch_publish_started_session_ids: HashSet<SessionId>,
    pub(super) deferred_auto_review_persistence_retries:
        Vec<crate::app::session_diff::DeferredAutoReviewPersistenceRetry>,
    pub(super) diff_preview_updates: Vec<DiffPreviewUpdate>,
    pub(super) focused_review_persistence_retries: Vec<FocusedReviewPersistenceRetry>,
    /// Newest git status of each polled project, keyed by project id.
    pub(super) git_status_updates: HashMap<i64, GitStatusBatchUpdate>,
    /// Retains every Implementer success, including duplicates, so ownership
    /// matching decides which completion may start review.
    pub(super) implementer_attempt_successes: Vec<(SessionId, String)>,
    /// Directive batches orchestrator turns recorded for the app to apply,
    /// in the order they were recorded.
    pub(super) orchestrator_directive_batches: Vec<DirectiveBatch>,
    pub(super) latest_available_version_update: Option<LatestAvailableVersionUpdate>,
    /// Latest remote-control connections with their server generation.
    pub(super) remote_control_status: Option<(u64, ag_remote::RemoteServerStatus)>,
    /// Latest remote pairing link copy result with its request.
    pub(super) remote_link_copy: Option<(u64, bool)>,
    /// Latest platform sign-in page copy result with its request.
    pub(super) platform_link_copy: Option<(u64, bool)>,
    /// Retains platform progress in arrival order, so a sign-in code
    /// precedes the finished sign-in.
    pub(super) platform_updates: Vec<PlatformUpdate>,
    /// Node pull request readings in arrival order, each with the sync
    /// generation it was polled under.
    pub(super) node_pull_request_polls: Vec<(u64, NodePullRequestPoll)>,
    /// Fixer nodes restacks added, in arrival order, whose graphs the reducer
    /// runs.
    pub(super) node_restack_fixers: Vec<NodeRestackFixer>,
    /// Sessions whose turns started or ended, in arrival order, so each
    /// reports its activity to the platform's Sync.
    pub(super) platform_task_activity: Vec<SessionId>,
    /// Sessions whose turns ended, in arrival order.
    pub(super) platform_task_turn_ends: Vec<SessionId>,
    /// Answers of the platform's Sync in arrival order.
    pub(super) platform_task_updates: Vec<PlatformTaskUpdate>,
    pub(super) prompt_image_paste_updates: Vec<PromptImagePasteUpdate>,
    pub(super) published_branch_sync_updates: Vec<(SessionId, PublishedBranchSyncUpdate)>,
    pub(super) review_progress_updates:
        Vec<(SessionId, u64, uuid::Uuid, app::review::ReviewProgress)>,
    /// Finished pull-request merges in arrival order.
    pub(super) review_request_merge_completions: Vec<(SessionId, ReviewRequestMergeCompletion)>,
    pub(super) review_request_status_updates: Vec<ReviewRequestStatusUpdate>,
    pub(super) review_updates: Vec<(SessionId, ReviewUpdate)>,
    /// Sessions whose review-watch rerun requests finished, applied before
    /// review-request reports so the same batch's report can count.
    pub(super) review_watch_reruns_finished: HashSet<SessionId>,
    /// Selected screen texts that `tmux` did not copy, in selection order.
    pub(super) screen_copies_declined: Vec<String>,
    pub(super) session_creations: Vec<(String, Result<String, String>)>,
    pub(super) session_diff_stats_updates: HashMap<SessionId, SessionDiffStats>,
    pub(super) session_diff_updates: Vec<crate::app::SessionDiffUpdate>,
    pub(super) session_generated_turn_updates: Vec<(SessionId, GeneratedTurnUpdate)>,
    pub(super) session_ids: HashSet<SessionId>,
    pub(super) session_model_updates: HashMap<SessionId, crate::domain::agent::AgentSelection>,
    pub(super) session_progress_updates: HashMap<SessionId, Option<String>>,
    /// Live usage changes in arrival order.
    pub(super) session_live_usage_ops: Vec<crate::app::session_usage::LiveUsageOp>,
    pub(super) session_queued_sync_resolved_ids: HashSet<SessionId>,
    pub(super) session_rebase_review_invalidated_ids: HashSet<SessionId>,
    pub(super) session_reasoning_level_updates:
        HashMap<SessionId, crate::domain::agent::ReasoningLevel>,
    pub(super) session_response_style_updates:
        HashMap<SessionId, crate::domain::agent::ResponseStyle>,
    pub(super) session_review_comment_snapshots: Vec<SessionReviewCommentSnapshotUpdate>,
    pub(super) session_speed_mode_updates: HashMap<SessionId, crate::domain::agent::SpeedMode>,
    pub(super) session_title_generation_finished: HashMap<SessionId, u64>,
    /// Retains every settled turn even when UI updates are coalesced.
    pub(super) session_turn_ends: Vec<(TurnSelection, TurnOutcome)>,
    /// Retains queued selections for every accepted message before coalescing.
    pub(super) session_turn_starts: Vec<TurnSelection>,
    pub(super) session_turn_started_ids: HashSet<SessionId>,
    /// Latest live-timeline handle per run, or `None` once cleared, in
    /// first-arrival order.
    pub(super) session_turn_updates: Vec<(
        crate::domain::session_usage::LiveUsageKey,
        Option<crate::app::session::LiveTurn>,
    )>,
    pub(super) session_update_versions: HashMap<SessionId, u64>,
    pub(super) session_workflow_notice_updates: HashMap<SessionId, Vec<String>>,
    /// Lasting notices in arrival order, so each is stored in order.
    pub(super) session_workflow_notices_written: Vec<(SessionId, String)>,
    pub(super) should_refresh_git_status: bool,
    /// Whether this batch should reload project list snapshots from
    /// persistence.
    pub(super) should_reload_projects: bool,
    /// Whether this batch should reload session list snapshots from
    /// persistence.
    pub(super) should_reload_sessions: bool,
    /// Retains every sync result, because projects sync concurrently and
    /// several can finish within one batch.
    pub(super) sync_main_completions: Vec<SyncMainCompletion>,
    /// Retains every conflict phase in arrival order for the same reason.
    pub(super) sync_main_conflicts: Vec<(ProjectSyncContext, Vec<String>)>,
    /// Projects whose background fetch skipped for want of a confirmed remote,
    /// in arrival order.
    pub(super) unconfirmed_remote_projects: Vec<i64>,
    /// Completed trajectory transcript reads, in arrival order.
    pub(super) transcript_loads: Vec<crate::app::trajectory::TranscriptLoad>,
    /// Completed listings of what freeing worktree space would delete.
    pub(super) reclaim_offers: Vec<(SessionId, crate::domain::graph_resource::ReclaimOffer)>,
    pub(super) update_status: Option<UpdateStatus>,
    /// OTLP export failure notices in arrival order.
    pub(super) export_failure_notices: Vec<ag_telemetry::otlp::ExportFailureNotice>,
    project_discovery_completions: Vec<crate::app::project_catalog::ProjectDiscoveryCompletion>,
}

impl AppEventBatch {
    /// Drains payload-bearing updates into an ordered effect plan without
    /// mutating application state or performing I/O.
    ///
    /// The batch remains available for later reducer phases, but updates
    /// moved into the returned plan must not be read from the batch again.
    fn drain_reduction_plan(&mut self) -> AppEventReductionPlan {
        let mut before_snapshot_effects = Vec::new();
        if self.should_reload_sessions {
            before_snapshot_effects.push(AppEventEffect::ReloadSessions);
        }
        if self.should_reload_projects {
            before_snapshot_effects.push(AppEventEffect::ReloadProjects);
        }
        if self.should_refresh_git_status {
            before_snapshot_effects.push(AppEventEffect::RefreshGitStatus);
        }
        let turn_starts = std::mem::take(&mut self.session_turn_starts);
        if !turn_starts.is_empty() {
            before_snapshot_effects.push(AppEventEffect::RecordTurnStarts(turn_starts));
        }
        let turn_ends = std::mem::take(&mut self.session_turn_ends);
        if !turn_ends.is_empty() {
            before_snapshot_effects.push(AppEventEffect::RecordTurnEnds(turn_ends));
        }
        let changes_observable_state = !self.project_discovery_completions.is_empty()
            || self.should_reload_sessions
            || self.should_reload_projects
            || self.agent_cli_updates.is_some()
            || self.harness_model_updates.is_some()
            || !self.chatgpt_sign_in_updates.is_empty()
            || !self.git_status_updates.is_empty()
            || self.latest_available_version_update.is_some()
            || self.remote_control_status.is_some()
            || self.remote_link_copy.is_some()
            || self.platform_link_copy.is_some()
            || !self.platform_updates.is_empty()
            || !self.platform_task_updates.is_empty()
            || !self.platform_task_turn_ends.is_empty()
            || self.update_status.is_some()
            || !self.export_failure_notices.is_empty()
            || !self.applied_turns.is_empty()
            || !self.implementer_attempt_successes.is_empty()
            || !self.orchestrator_directive_batches.is_empty()
            || !self.at_mention_description_updates.is_empty()
            || !self.at_mention_entries_updates.is_empty()
            || !self.branch_publish_action_updates.is_empty()
            || !self.branch_publish_resolved_session_ids.is_empty()
            || !self.branch_publish_started_session_ids.is_empty()
            || !self.diff_preview_updates.is_empty()
            || !self.transcript_loads.is_empty()
            || !self.reclaim_offers.is_empty()
            || !self.prompt_image_paste_updates.is_empty()
            || !self.published_branch_sync_updates.is_empty()
            || !self.review_request_merge_completions.is_empty()
            || !self.review_request_status_updates.is_empty()
            || !self.node_pull_request_polls.is_empty()
            || !self.node_restack_fixers.is_empty()
            || !self.review_updates.is_empty()
            || !self.review_progress_updates.is_empty()
            || !self.session_model_updates.is_empty()
            || !self.session_progress_updates.is_empty()
            || !self.session_live_usage_ops.is_empty()
            || !self.session_turn_updates.is_empty()
            || !self.session_generated_turn_updates.is_empty()
            || !self.session_queued_sync_resolved_ids.is_empty()
            || !self.session_rebase_review_invalidated_ids.is_empty()
            || !self.session_turn_started_ids.is_empty()
            || !self.session_review_comment_snapshots.is_empty()
            || !self.session_reasoning_level_updates.is_empty()
            || !self.session_response_style_updates.is_empty()
            || !self.session_speed_mode_updates.is_empty()
            || !self.session_diff_stats_updates.is_empty()
            || !self.session_diff_updates.is_empty()
            || !self.session_title_generation_finished.is_empty()
            || !self.session_workflow_notice_updates.is_empty()
            || !self.session_workflow_notices_written.is_empty()
            || !self.sync_main_conflicts.is_empty()
            || !self.unconfirmed_remote_projects.is_empty()
            || !self.sync_main_completions.is_empty();
        let mut after_snapshot_effects = (!self.review_updates.is_empty())
            .then(|| AppEventEffect::ApplyReviewUpdates(std::mem::take(&mut self.review_updates)))
            .into_iter()
            .collect::<Vec<_>>();
        if !self.deferred_auto_review_persistence_retries.is_empty() {
            after_snapshot_effects.push(AppEventEffect::PersistDeferredAutoReviewTriggers(
                std::mem::take(&mut self.deferred_auto_review_persistence_retries),
            ));
        }
        if !self.focused_review_persistence_retries.is_empty() {
            after_snapshot_effects.push(AppEventEffect::PersistFocusedReviewUpdates(
                std::mem::take(&mut self.focused_review_persistence_retries),
            ));
        }

        AppEventReductionPlan {
            after_snapshot_effects,
            before_snapshot_effects,
            changes_observable_state,
        }
    }

    /// Collects one app event into the coalesced batch state.
    ///
    /// Most per-session projections use latest-wins semantics, but queued
    /// `AgentResponseReceived` events merge token-usage deltas so one reducer
    /// tick preserves cumulative usage from multiple completed turns.
    pub(super) fn collect_event(&mut self, event: AppEvent) {
        match event {
            AppEvent::ProjectDiscoveryCompleted { completion } => {
                self.project_discovery_completions.push(completion);
            }
            AppEvent::ImplementerAttemptSucceeded {
                attempt_id,
                session_id,
            } => self.collect_implementer_attempt_succeeded(session_id, attempt_id),
            AppEvent::OrchestratorDirectivesRecorded(batch) => {
                self.orchestrator_directive_batches.push(batch);
            }
            AppEvent::SessionGeneratedTurnUpdated { session_id, update } => {
                self.session_ids.insert(session_id.clone());
                self.session_generated_turn_updates
                    .push((session_id, update));
            }
            AppEvent::SessionTurnStarted { session_id, turn } => {
                self.collect_turn_started(session_id, turn);
            }
            AppEvent::ReviewProgressUpdated {
                request_id,
                diff_hash,
                progress,
                session_id,
            } => {
                self.review_progress_updates
                    .push((session_id, diff_hash, request_id, progress));
            }
            AppEvent::SessionCreationCompleted { request_id, result } => {
                self.session_creations.push((request_id, result));
            }
            AppEvent::GitStatusUpdated {
                generation,
                project_id,
                session_statuses,
                status,
            } => self.collect_git_status_updated(project_id, generation, session_statuses, status),
            AppEvent::VersionAvailabilityUpdated {
                latest_available_version,
            } => self.collect_version_availability_updated(latest_available_version),
            AppEvent::RemoteControlStatusUpdated { generation, status } => {
                self.remote_control_status = Some((generation, status));
            }
            AppEvent::RemoteLinkCopied {
                is_copied,
                request_id,
            } => self.collect_remote_link_copied(request_id, is_copied),
            AppEvent::PlatformLinkCopied {
                is_copied,
                request_id,
            } => self.collect_platform_link_copied(request_id, is_copied),
            AppEvent::PlatformUpdated { update } => self.platform_updates.push(update),
            AppEvent::PlatformTaskUpdated { update } => self.platform_task_updates.push(update),
            AppEvent::ScreenCopyDeclined { text } => self.screen_copies_declined.push(text),
            AppEvent::AgentCliVersionsUpdated { agent_clis } => {
                self.agent_cli_updates = Some(agent_clis);
            }
            AppEvent::HarnessModelsUpdated { options } => {
                self.harness_model_updates = Some(options);
            }
            AppEvent::ChatGptSignInUpdated { update } => self.chatgpt_sign_in_updates.push(update),
            AppEvent::UpdateStatusChanged { update_status } => {
                self.update_status = Some(update_status);
            }
            AppEvent::SessionReasoningLevelUpdated {
                reasoning_level,
                session_id,
            } => {
                self.session_reasoning_level_updates
                    .insert(session_id, reasoning_level);
            }
            AppEvent::SessionResponseStyleUpdated {
                response_style,
                session_id,
            } => {
                self.session_response_style_updates
                    .insert(session_id, response_style);
            }
            AppEvent::SessionSpeedModeUpdated {
                session_id,
                speed_mode,
            } => {
                self.session_speed_mode_updates
                    .insert(session_id, speed_mode);
            }
            AppEvent::SessionRebaseReviewInvalidated { session_id } => {
                self.session_rebase_review_invalidated_ids
                    .insert(session_id);
            }
            AppEvent::PromptImagePasted { update } => self.prompt_image_paste_updates.push(update),
            AppEvent::ReclaimOfferLoaded(id, offer) => self.reclaim_offers.push((id, offer)),
            AppEvent::RefreshSessions => self.should_reload_sessions = true,
            AppEvent::RefreshProjects => self.should_reload_projects = true,
            AppEvent::RefreshGitStatus => self.should_refresh_git_status = true,
            AppEvent::AtMentionDescriptionsLoaded {
                descriptions,
                session_id,
            } => self.collect_at_mention_descriptions_loaded(descriptions, session_id),
            event => self.collect_runtime_event(event),
        }
    }

    /// Collects session, workflow, and runtime events after top-level app
    /// refresh events have been handled.
    fn collect_runtime_event(&mut self, event: AppEvent) {
        match event {
            AppEvent::AtMentionEntriesLoaded {
                entries,
                session_id,
            } => self.collect_at_mention_entries_loaded(entries, session_id),
            AppEvent::SessionModelUpdated {
                session_id,
                session_agent,
            } => self.collect_session_model_updated(session_id, session_agent),
            AppEvent::DiffPreviewLoaded {
                path,
                request_id,
                result,
                session_id,
            } => self.collect_diff_preview_loaded(path, request_id, result, session_id),
            AppEvent::SessionTranscriptLoaded(load) => self.transcript_loads.push(load),
            AppEvent::ExportFailed { notice } => self.export_failure_notices.push(notice),
            AppEvent::SessionDiffLoaded {
                request_id,
                result,
                session_id,
            } => self.collect_session_diff_loaded(request_id, result, session_id),
            event @ (AppEvent::SessionTurnEnded { .. }
            | AppEvent::SessionTurnReady { .. }
            | AppEvent::SessionTurnCleared { .. }
            | AppEvent::SessionProgressUpdated { .. }
            | AppEvent::SessionUsageUpdated { .. }
            | AppEvent::SessionUsageRecorded { .. }) => self.collect_activity_event(event),
            AppEvent::SessionReviewCommentSnapshotLoaded {
                request_id,
                result,
                session_id,
            } => self.collect_session_review_comment_snapshot(request_id, result, session_id),
            AppEvent::SyncMainCompleted { completion } => {
                self.collect_sync_main_completed(completion);
            }
            AppEvent::SyncMainConflictResolutionStarted {
                conflicted_files,
                operation,
            } => self.collect_sync_main_conflict(operation, conflicted_files),
            AppEvent::SessionDiffStatsUpdated {
                diff_stats,
                session_id,
            } => self.collect_session_diff_stats(diff_stats, session_id),
            AppEvent::SessionTitleGenerationFinished {
                generation,
                session_id,
            } => {
                self.session_title_generation_finished
                    .insert(session_id, generation);
            }
            event @ (AppEvent::BranchPublishActionCompleted { .. }
            | AppEvent::BranchPublishActionResolved { .. }
            | AppEvent::BranchPublishActionStarted { .. }
            | AppEvent::SessionQueuedSyncResolved { .. }
            | AppEvent::ReviewPrepared { .. }
            | AppEvent::ReviewPreparationFailed { .. }
            | AppEvent::DeferredAutoReviewPersistenceRetry { .. }
            | AppEvent::FocusedReviewPersistenceRetry { .. }
            | AppEvent::SessionUpdated { .. }
            | AppEvent::AgentResponseReceived { .. }
            | AppEvent::PublishedBranchSyncUpdated { .. }
            | AppEvent::SessionWorkflowNoticeUpdated { .. }
            | AppEvent::SessionWorkflowNoticeWritten { .. }
            | AppEvent::ReviewRequestStatusUpdated { .. }
            | AppEvent::NodePullRequestPolled { .. }
            | AppEvent::NodeRestackFixerAdded(_)
            | AppEvent::ReviewWatchRerunFinished { .. }
            | AppEvent::ProjectRemoteUnconfirmed { .. }
            | AppEvent::ReviewRequestMergeCompleted { .. }) => self.collect_workflow_event(event),
            AppEvent::ImplementerAttemptSucceeded { .. }
            | AppEvent::OrchestratorDirectivesRecorded(_)
            | AppEvent::ProjectDiscoveryCompleted { .. }
            | AppEvent::ReviewProgressUpdated { .. }
            | AppEvent::SessionCreationCompleted { .. }
            | AppEvent::GitStatusUpdated { .. }
            | AppEvent::VersionAvailabilityUpdated { .. }
            | AppEvent::RemoteControlStatusUpdated { .. }
            | AppEvent::RemoteLinkCopied { .. }
            | AppEvent::PlatformLinkCopied { .. }
            | AppEvent::PlatformUpdated { .. }
            | AppEvent::PlatformTaskUpdated { .. }
            | AppEvent::ScreenCopyDeclined { .. }
            | AppEvent::AgentCliVersionsUpdated { .. }
            | AppEvent::HarnessModelsUpdated { .. }
            | AppEvent::ChatGptSignInUpdated { .. }
            | AppEvent::UpdateStatusChanged { .. }
            | AppEvent::SessionReasoningLevelUpdated { .. }
            | AppEvent::SessionResponseStyleUpdated { .. }
            | AppEvent::SessionSpeedModeUpdated { .. }
            | AppEvent::SessionRebaseReviewInvalidated { .. }
            | AppEvent::PromptImagePasted { .. }
            | AppEvent::ReclaimOfferLoaded(..)
            | AppEvent::AtMentionDescriptionsLoaded { .. }
            | AppEvent::RefreshSessions
            | AppEvent::RefreshProjects
            | AppEvent::RefreshGitStatus
            | AppEvent::SessionGeneratedTurnUpdated { .. }
            | AppEvent::SessionTurnStarted { .. } => unreachable!("event was already collected"),
        }
    }

    /// Collects the diff statistics of `session_id`; a later update in the
    /// same batch wins.
    fn collect_session_diff_stats(&mut self, diff_stats: SessionDiffStats, session_id: SessionId) {
        self.session_diff_stats_updates
            .insert(session_id, diff_stats);
    }

    /// Collects the agent `session_id` now runs with; a later update in the
    /// same batch wins.
    fn collect_session_model_updated(
        &mut self,
        session_id: SessionId,
        session_agent: crate::domain::agent::AgentSelection,
    ) {
        self.session_model_updates.insert(session_id, session_agent);
    }

    /// Collects a turn start for analytics and for the activity of the
    /// session's task on a platform's Sync.
    fn collect_turn_started(&mut self, session_id: SessionId, turn: TurnSelection) {
        self.session_turn_starts.push(turn);
        self.platform_task_activity.push(session_id.clone());
        self.session_turn_started_ids.insert(session_id);
    }

    /// Collects a turn end for analytics, when it has an outcome, and for
    /// the activity of the session's task on a platform's Sync.
    fn collect_turn_ended(
        &mut self,
        outcome: Option<TurnOutcome>,
        session_id: SessionId,
        turn: TurnSelection,
    ) {
        if let Some(outcome) = outcome {
            self.session_turn_ends.push((turn, outcome));
        }
        // The turn's operation is finished by now, so an automatic turn
        // that its operation kept from starting is looked at again.
        self.session_ids.insert(session_id.clone());
        self.platform_task_turn_ends.push(session_id);
    }

    /// Collects a session turn's end, live timeline, progress, and live
    /// usage.
    ///
    /// Each run's timeline keeps its handle, which the foreground groups when
    /// it applies the batch and again on later frames; a later clear of the
    /// same run wins. Live usage changes keep their arrival order.
    fn collect_activity_event(&mut self, event: AppEvent) {
        match event {
            AppEvent::SessionTurnEnded {
                outcome,
                session_id,
                turn,
            } => self.collect_turn_ended(outcome, session_id, turn),
            AppEvent::SessionTurnReady { key, turn } => {
                self.collect_session_turn_update(key, Some(turn));
            }
            AppEvent::SessionTurnCleared { key } => {
                self.collect_session_turn_update(key, None);
            }
            AppEvent::SessionProgressUpdated {
                progress_message,
                session_id,
            } => {
                self.session_progress_updates
                    .insert(session_id, progress_message);
            }
            AppEvent::SessionUsageUpdated { key, usage } => {
                self.session_live_usage_ops
                    .push(crate::app::session_usage::LiveUsageOp::Update { key, usage });
            }
            AppEvent::SessionUsageRecorded { run, session_id } => {
                self.session_live_usage_ops
                    .push(crate::app::session_usage::LiveUsageOp::Recorded { run, session_id });
            }
            _ => unreachable!("only activity events are routed here"),
        }
    }

    /// Keeps the latest timeline update of `key`'s run at the position where
    /// the run first arrived in this batch.
    fn collect_session_turn_update(
        &mut self,
        key: crate::domain::session_usage::LiveUsageKey,
        turn: Option<crate::app::session::LiveTurn>,
    ) {
        match self
            .session_turn_updates
            .iter_mut()
            .find(|(existing, _)| *existing == key)
        {
            Some((_, existing)) => *existing = turn,
            None => self.session_turn_updates.push((key, turn)),
        }
    }

    /// Retains a completed file preview for stale-safe foreground application.
    fn collect_diff_preview_loaded(
        &mut self,
        path: String,
        request_id: u64,
        result: Result<ag_git::WorktreeFileContent, String>,
        session_id: SessionId,
    ) {
        self.diff_preview_updates.push(DiffPreviewUpdate {
            path,
            request_id,
            result,
            session_id,
        });
    }

    /// Collects the latest background `@`-mention index for one session.
    fn collect_at_mention_entries_loaded(
        &mut self,
        entries: Vec<FileEntry>,
        session_id: SessionId,
    ) {
        self.at_mention_entries_updates.insert(session_id, entries);
    }

    /// Accumulates background `@`-mention file descriptions for one session.
    fn collect_at_mention_descriptions_loaded(
        &mut self,
        descriptions: Vec<(String, Option<String>)>,
        session_id: SessionId,
    ) {
        self.at_mention_description_updates
            .entry(session_id)
            .or_default()
            .extend(descriptions);
    }

    /// Collects one background full-diff completion for foreground reduction.
    fn collect_session_diff_loaded(
        &mut self,
        request_id: u64,
        result: Result<String, String>,
        session_id: SessionId,
    ) {
        self.session_diff_updates
            .push(crate::app::SessionDiffUpdate {
                request_id,
                result,
                session_id,
            });
    }

    /// Collects workflow completion and follow-up events into the batch.
    fn collect_workflow_event(&mut self, event: AppEvent) {
        match event {
            AppEvent::BranchPublishActionCompleted {
                operation_id,
                result,
                session_id,
            } => {
                self.collect_branch_publish_action_completed(operation_id, *result, session_id);
            }
            AppEvent::BranchPublishActionResolved {
                operation_id,
                session_id,
            } => {
                self.branch_publish_resolved_operation_ids
                    .insert(operation_id);
                self.branch_publish_resolved_session_ids.insert(session_id);
            }
            AppEvent::BranchPublishActionStarted { session_id } => {
                self.branch_publish_started_session_ids.insert(session_id);
            }
            AppEvent::SessionQueuedSyncResolved { session_id } => {
                self.session_queued_sync_resolved_ids.insert(session_id);
            }
            AppEvent::ReviewPrepared {
                request_id,
                diff_hash,
                review_text,
                session_id,
            } => self.collect_review_prepared(diff_hash, request_id, review_text, session_id),
            AppEvent::ReviewPreparationFailed {
                request_id,
                diff_hash,
                error,
                session_id,
            } => self.collect_review_preparation_failed(diff_hash, request_id, error, session_id),
            AppEvent::DeferredAutoReviewPersistenceRetry { retry } => {
                self.deferred_auto_review_persistence_retries.push(retry);
            }
            AppEvent::FocusedReviewPersistenceRetry { retry } => {
                self.focused_review_persistence_retries.push(retry);
            }
            AppEvent::SessionUpdated {
                session_id,
                version,
            } => self.collect_session_updated(session_id, version),
            AppEvent::AgentResponseReceived {
                session_id,
                turn_applied_state,
            } => self.collect_agent_response_received(session_id, turn_applied_state),
            AppEvent::PublishedBranchSyncUpdated {
                persistent_notice,
                session_id,
                sync_operation_id,
                sync_status,
            } => self.collect_published_branch_sync_updated(
                session_id,
                sync_operation_id,
                sync_status,
                persistent_notice,
            ),
            AppEvent::SessionWorkflowNoticeUpdated { notice, session_id } => {
                self.collect_session_workflow_notice_updated(session_id, notice);
            }
            AppEvent::SessionWorkflowNoticeWritten { notice, session_id } => {
                self.session_ids.insert(session_id.clone());
                self.session_workflow_notices_written
                    .push((session_id, notice));
            }
            AppEvent::ReviewRequestStatusUpdated {
                generation,
                result,
                session_id,
            } => self.collect_review_request_status_updated(generation, result, session_id),
            AppEvent::NodePullRequestPolled { generation, poll } => {
                self.session_ids.insert(poll.worktree.session_id.clone());
                self.node_pull_request_polls.push((generation, *poll));
            }
            AppEvent::NodeRestackFixerAdded(added) => self.collect_node_restack_fixer_added(added),
            AppEvent::ProjectRemoteUnconfirmed { project_id } => {
                self.unconfirmed_remote_projects.push(project_id);
            }
            AppEvent::ReviewWatchRerunFinished { session_id } => {
                self.review_watch_reruns_finished.insert(session_id);
            }
            AppEvent::ReviewRequestMergeCompleted {
                completion,
                session_id,
            } => {
                self.session_ids.insert(session_id.clone());
                self.review_request_merge_completions
                    .push((session_id, *completion));
            }
            // The exhaustive runtime dispatcher handles other event categories
            // before calling this collector.
            _ => unreachable!("event was already collected"),
        }
    }

    /// Stores a workflow notice update and marks its session as touched.
    fn collect_session_workflow_notice_updated(&mut self, session_id: SessionId, notice: String) {
        self.session_ids.insert(session_id.clone());
        self.session_workflow_notice_updates
            .entry(session_id)
            .or_default()
            .push(notice);
    }

    /// Stores the newest git status event of `project_id` for this reducer
    /// batch, keeping the newest one of every other project too.
    fn collect_git_status_updated(
        &mut self,
        project_id: i64,
        generation: u64,
        session_statuses: HashMap<SessionId, SessionGitStatus>,
        status: Option<(u32, u32)>,
    ) {
        let update = GitStatusBatchUpdate {
            generation,
            session_statuses,
            status,
        };
        match self.git_status_updates.entry(project_id) {
            Entry::Occupied(mut batched_update) => {
                if update.generation >= batched_update.get().generation {
                    batched_update.insert(update);
                }
            }
            Entry::Vacant(slot) => {
                slot.insert(update);
            }
        }
    }

    /// Stores the latest version availability event for this reducer batch.
    fn collect_version_availability_updated(&mut self, latest_available_version: Option<String>) {
        self.latest_available_version_update = Some(LatestAvailableVersionUpdate {
            latest_available_version,
        });
    }

    /// Stores the remote pairing link copy result of the newest request in
    /// this reducer batch. Each copy runs on its own thread, so an older
    /// result can arrive after a newer one.
    fn collect_remote_link_copied(&mut self, request_id: u64, is_copied: bool) {
        keep_newest_link_copy(&mut self.remote_link_copy, request_id, is_copied);
    }

    /// Stores the platform sign-in page copy result of the newest request
    /// in this reducer batch.
    fn collect_platform_link_copied(&mut self, request_id: u64, is_copied: bool) {
        keep_newest_link_copy(&mut self.platform_link_copy, request_id, is_copied);
    }

    /// Stores one completed linked review-comment snapshot load.
    fn collect_session_review_comment_snapshot(
        &mut self,
        request_id: u64,
        result: Result<ag_forge::ReviewCommentSnapshot, String>,
        session_id: SessionId,
    ) {
        self.session_review_comment_snapshots
            .push(SessionReviewCommentSnapshotUpdate {
                request_id,
                result,
                session_id,
            });
    }

    /// Stores one default-branch sync result for this reducer batch.
    fn collect_sync_main_completed(&mut self, completion: SyncMainCompletion) {
        if completion.result.is_ok() {
            self.should_refresh_git_status = true;
        }

        self.sync_main_completions.push(completion);
    }

    /// Stores one explicit sync conflict phase for this reducer batch.
    fn collect_sync_main_conflict(
        &mut self,
        operation: ProjectSyncContext,
        conflicted_files: Vec<String>,
    ) {
        self.sync_main_conflicts.push((operation, conflicted_files));
    }

    /// Stores one branch-publish action result for this reducer batch.
    fn collect_branch_publish_action_completed(
        &mut self,
        operation_id: Option<String>,
        result: BranchPublishTaskResult,
        session_id: SessionId,
    ) {
        if result.is_ok() {
            self.should_refresh_git_status = true;
        }

        self.branch_publish_action_updates
            .push(BranchPublishActionUpdate {
                operation_id,
                result,
                session_id,
            });
    }

    /// Stores a successful focused-review preparation result.
    fn collect_review_prepared(
        &mut self,
        diff_hash: u64,
        request_id: uuid::Uuid,
        review_text: String,
        session_id: SessionId,
    ) {
        self.review_updates.push((
            session_id,
            ReviewUpdate {
                request_id,
                diff_hash,
                result: Ok(review_text),
            },
        ));
    }

    /// Stores a failed focused-review preparation result.
    fn collect_review_preparation_failed(
        &mut self,
        diff_hash: u64,
        request_id: uuid::Uuid,
        error: String,
        session_id: SessionId,
    ) {
        self.review_updates.push((
            session_id,
            ReviewUpdate {
                request_id,
                diff_hash,
                result: Err(error),
            },
        ));
    }

    /// Queues one published-branch sync state transition for ordered
    /// reducer application.
    fn collect_published_branch_sync_updated(
        &mut self,
        session_id: SessionId,
        sync_operation_id: String,
        sync_status: PublishedBranchSyncStatus,
        persistent_notice: Option<String>,
    ) {
        if matches!(
            sync_status,
            PublishedBranchSyncStatus::Idle | PublishedBranchSyncStatus::Succeeded
        ) {
            self.should_refresh_git_status = true;
        }

        self.session_ids.insert(session_id.clone());
        self.published_branch_sync_updates.push((
            session_id,
            PublishedBranchSyncUpdate {
                persistent_notice,
                sync_operation_id,
                sync_status,
            },
        ));
    }

    /// Queues one fixer node a restack added, so the reducer runs its graph.
    fn collect_node_restack_fixer_added(&mut self, added: NodeRestackFixer) {
        self.session_ids.insert(added.session_id.clone());
        self.node_restack_fixers.push(added);
    }

    /// Queues one review-request status refresh result for reducer
    /// application.
    fn collect_review_request_status_updated(
        &mut self,
        generation: u64,
        result: Result<SyncReviewRequestTaskResult, String>,
        session_id: SessionId,
    ) {
        self.review_request_status_updates
            .push(ReviewRequestStatusUpdate {
                generation,
                result,
                session_id,
            });
    }

    /// Stores the latest reduced handle version for one touched session.
    fn collect_session_updated(&mut self, session_id: SessionId, version: u64) {
        self.session_ids.insert(session_id.clone());
        self.session_update_versions.insert(session_id, version);
    }

    /// Merges one completed-turn projection into the per-session batch.
    ///
    /// Agent responses also mark the session as touched so the reducer still
    /// synchronizes handle-backed status and evaluates auto-review startup
    /// even when the matching `SessionUpdated` event lands in a later tick.
    /// Latest reducer-facing fields replace the older projection, while token
    /// deltas accumulate to preserve usage across multiple queued completions
    /// for the same session. The turn's usage is stored before its response
    /// is sent, so its live usage ends here, in arrival order.
    fn collect_agent_response_received(
        &mut self,
        session_id: SessionId,
        turn_applied_state: TurnAppliedState,
    ) {
        self.session_ids.insert(session_id.clone());
        self.session_live_usage_ops
            .push(crate::app::session_usage::LiveUsageOp::Recorded {
                run: Some(crate::domain::session_usage::LiveUsageRun::SessionTurn),
                session_id: session_id.clone(),
            });

        match self.applied_turns.entry(session_id) {
            Entry::Occupied(mut occupied_entry) => {
                occupied_entry.get_mut().merge_newer(turn_applied_state);
            }
            Entry::Vacant(vacant_entry) => {
                vacant_entry.insert(turn_applied_state);
            }
        }
    }

    /// Retains one Implementer success and marks its session as touched so
    /// the reducer evaluates review startup with synchronized status.
    fn collect_implementer_attempt_succeeded(&mut self, session_id: SessionId, attempt_id: String) {
        self.session_ids.insert(session_id.clone());
        self.implementer_attempt_successes
            .push((session_id, attempt_id));
    }
}

impl App {
    /// Applies one or more queued app events through a single reducer path.
    ///
    /// This method drains one bounded batch of currently queued app events,
    /// coalesces refresh and git-status updates within that batch, then applies
    /// session-handle sync for touched sessions. Events beyond the per-cycle
    /// budget remain queued so foreground redraws are not starved.
    pub(crate) async fn apply_app_events(&mut self, first_event: AppEvent) {
        let drained_events = AppEventReducer::drain(&mut self.event_rx, first_event);
        let mut event_batch = AppEventBatch::default();
        for event in drained_events {
            event_batch.collect_event(event);
        }

        // Bound reducer effect state across session creation and event loops.
        Box::pin(self.apply_app_event_batch(event_batch)).await;
        self.reconcile_terminal_session_input_mode().await;
    }

    /// Processes one bounded batch of currently queued app events without
    /// waiting.
    ///
    /// The foreground runtime calls this before draw so queued
    /// `SessionUpdated` events can synchronize only the touched sessions into
    /// render snapshots without polling every live handle each frame. It
    /// first applies live timelines that changed since the previous frame,
    /// which is how a fast stream redraws once per frame.
    pub(crate) async fn process_pending_app_events(&mut self) {
        self.ask_node_publish_consent_if_due().await;
        if self.sessions.refresh_live_turns() {
            self.mark_dirty();
        }
        let Ok(first_event) = self.event_rx.try_recv() else {
            return;
        };

        self.apply_app_events(first_event).await;
    }

    /// Waits for either a background app event or a session actor command.
    pub(crate) async fn next_runtime_event(&mut self) -> AppRuntimeEvent {
        let event_rx = &mut self.event_rx;
        let sessions = &mut self.sessions;

        tokio::select! {
            event = poll_fn(|context| match event_rx.poll_recv(context) {
                Poll::Ready(Some(event)) => Poll::Ready(event),
                Poll::Ready(None) | Poll::Pending => Poll::Pending,
            }) => AppRuntimeEvent::App(Box::new(event)),
            command = sessions.next_command() => AppRuntimeEvent::Session(Box::new(command)),
        }
    }

    /// Applies one event [`Self::next_runtime_event`] returned: reduces a
    /// background app event, or serves a session actor command.
    pub(crate) async fn apply_runtime_event(&mut self, event: AppRuntimeEvent) {
        match event {
            AppRuntimeEvent::App(event) => self.apply_app_events(*event).await,
            AppRuntimeEvent::Session(command) => self.apply_session_runtime_command(*command).await,
        }
    }

    /// Applies the batch's completed turns, then the directives that its
    /// sessions' orchestrator turns recorded.
    async fn apply_completed_turns(&mut self, event_batch: &mut AppEventBatch) {
        for (session_id, turn_applied_state) in std::mem::take(&mut event_batch.applied_turns) {
            self.apply_agent_response_received(&session_id, &turn_applied_state)
                .await;
        }
        for batch in std::mem::take(&mut event_batch.orchestrator_directive_batches) {
            Box::pin(self.apply_orchestrator_directives(&batch.session_id, &batch.batch_id)).await;
        }
    }

    /// Applies one reduced app-event batch to in-memory app state.
    ///
    /// The reducer first records whether the batch changes any render-visible
    /// state, applies global runtime updates, and then synchronizes touched
    /// session snapshots from their live handles. Any touched session that
    /// reached terminal status (`Done`, `Canceled`) then drops its worker queue
    /// so background workers can shut down provider runtimes.
    async fn apply_app_event_batch(&mut self, mut event_batch: AppEventBatch) {
        let sync_generation_for_review_updates = self.sync_handle.current_generation();
        let AppEventReductionPlan {
            after_snapshot_effects,
            before_snapshot_effects,
            changes_observable_state,
        } = event_batch.drain_reduction_plan();
        let mut should_mark_dirty = changes_observable_state;
        let previous_session_states = self.previous_session_states(&event_batch.session_ids);

        should_mark_dirty |=
            self.update_session_redraw_versions(&event_batch.session_update_versions);

        self.apply_app_event_effects(before_snapshot_effects).await;
        for session_id in std::mem::take(&mut event_batch.session_rebase_review_invalidated_ids) {
            self.clear_review_output(&session_id);
        }
        self.complete_loaded_dialogs(&mut event_batch);
        self.apply_batch_runtime_updates(&mut event_batch).await;

        self.apply_batch_session_snapshot_updates(&mut event_batch);
        self.apply_app_event_effects(after_snapshot_effects).await;
        self.complete_session_creations(std::mem::take(&mut event_batch.session_creations))
            .await;

        self.apply_worker_action_transitions(&mut event_batch);

        for branch_publish_action_update in
            std::mem::take(&mut event_batch.branch_publish_action_updates)
        {
            self.apply_branch_publish_action_update(branch_publish_action_update)
                .await;
        }

        self.apply_review_request_status_updates_and_synced_merges(
            &mut event_batch,
            sync_generation_for_review_updates,
        )
        .await;

        self.apply_session_progress_updates(std::mem::take(
            &mut event_batch.session_progress_updates,
        ));
        self.apply_session_review_comment_snapshot_updates(std::mem::take(
            &mut event_batch.session_review_comment_snapshots,
        ));
        let (completed_turn_session_ids, completed_review_session_ids) =
            self.completed_turn_review_session_ids(&mut event_batch);
        self.supersede_review_diff_loads(&completed_turn_session_ids);
        for session_diff_update in std::mem::take(&mut event_batch.session_diff_updates) {
            self.apply_session_diff_update(session_diff_update).await;
        }
        for prompt_image_paste_update in std::mem::take(&mut event_batch.prompt_image_paste_updates)
        {
            self.apply_prompt_image_paste_update(prompt_image_paste_update)
                .await;
        }

        self.apply_completed_turns(&mut event_batch).await;
        for (session_id, sync_update) in
            std::mem::take(&mut event_batch.published_branch_sync_updates)
        {
            self.apply_published_branch_sync_update(&session_id, sync_update)
                .await;
        }

        for (operation, conflicted_files) in std::mem::take(&mut event_batch.sync_main_conflicts) {
            self.apply_sync_main_conflict_resolution_started(&operation, &conflicted_files);
        }
        self.show_remotes_unconfirmed(std::mem::take(&mut event_batch.unconfirmed_remote_projects));
        self.apply_written_workflow_notices(&mut event_batch).await;

        self.sync_touched_sessions(&event_batch.session_ids);
        self.refresh_panels(&event_batch.session_ids).await;
        // A session event may change only its stored transcript, which the
        // foreground fingerprint does not hold.
        if !event_batch.session_ids.is_empty() {
            self.publish_session_change();
        }
        if let Some((generation, status)) = event_batch.remote_control_status.take() {
            self.apply_remote_control_status(generation, status).await;
        }
        if let Some((request_id, is_copied)) = event_batch.remote_link_copy.take() {
            self.apply_remote_link_copied(request_id, is_copied);
        }
        for text in std::mem::take(&mut event_batch.screen_copies_declined) {
            self.copy_screen_text_through_terminal(&text);
        }
        self.apply_session_transient_updates(&mut event_batch);
        self.apply_deferred_session_settings().await;
        let mut auto_review_session_ids =
            self.sessions_entering_review(&event_batch.session_ids, &previous_session_states);
        auto_review_session_ids.extend(completed_review_session_ids);
        auto_review_session_ids.extend(
            event_batch
                .session_ids
                .intersection(&self.deferred_auto_review_session_ids)
                .cloned(),
        );
        self.start_or_defer_auto_reviews(&auto_review_session_ids)
            .await;
        // An automatic turn starts only in a session left quiescent. An
        // automatic review above only starts loading its diff, so a turn
        // claimed here keeps the session busy and the review starts once
        // the turn ends.
        Box::pin(self.start_automatic_turns(&event_batch.session_ids)).await;
        app::review::hydrate_review_transients(&self.review_cache, self.sessions.state_mut());

        self.handle_merge_queue_progress(&event_batch.session_ids, &previous_session_states)
            .await;
        self.reconcile_review_watch_statuses().await;
        self.retain_valid_session_progress_messages();
        self.sessions.retain_active_prompt_outputs();

        if should_mark_dirty {
            self.mark_dirty();
        }
    }

    /// Applies request-scoped background snapshots to foreground dialogs.
    fn complete_loaded_dialogs(&mut self, event_batch: &mut AppEventBatch) {
        for completion in std::mem::take(&mut event_batch.project_discovery_completions) {
            self.complete_project_discovery(completion);
        }
    }

    /// Temporary diagnostics: one line per touched session of a batch.
    fn diag_batch(
        &self,
        session_ids: &HashSet<SessionId>,
        previous_session_states: &HashMap<SessionId, Status>,
        entering_session_ids: &HashSet<SessionId>,
    ) {
        for session_id in session_ids {
            let session = self.sessions.session_for_id(session_id);
            crate::diag!(
                "batch session={session_id} prev={:?} now={:?} entering={} deferred={} cache={} \
                 baseline={:?} worker_work={:?}",
                previous_session_states.get(session_id),
                session.map(|session| session.status),
                entering_session_ids.contains(session_id),
                self.deferred_auto_review_session_ids.contains(session_id),
                app::review::diag_cache_kind(self.review_cache.get(session_id)),
                self.review_diff_hashes.get(session_id),
                session.map(crate::domain::session::Session::has_pending_worker_work),
            );
        }
    }

    /// Applies transient updates after completed-turn snapshots are
    /// synchronized.
    fn apply_session_transient_updates(&mut self, event_batch: &mut AppEventBatch) {
        for (key, turn) in std::mem::take(&mut event_batch.session_turn_updates) {
            self.sessions.track_live_turn(key, turn);
        }
        for (session_id, update) in std::mem::take(&mut event_batch.session_generated_turn_updates)
        {
            crate::diag!("generated_turn_update session={session_id} {update:?}");
            // A turn that changes files ends the review of the diff it
            // changes; a read-only automatic turn leaves it to show again.
            if matches!(
                update,
                GeneratedTurnUpdate::Started {
                    keeps_review: false,
                    ..
                }
            ) {
                self.clear_review_output(&session_id);
            }
            self.sessions.update_generated_turn(&session_id, update);
        }
        for (session_id, notices) in
            std::mem::take(&mut event_batch.session_workflow_notice_updates)
        {
            for notice in notices {
                self.sessions.append_workflow_notice(&session_id, notice);
            }
        }
    }

    /// Returns sessions whose turns completed in this batch and may have
    /// changed their diff, and the sessions eligible for automatic focused
    /// review.
    ///
    /// Ordinary completions come from applied turns. A read-only orchestrator
    /// turn, such as an automatic turn, leaves the diff and so the focused
    /// review that finished while it ran unchanged; it is still eligible for
    /// review, which then finds that review current. An Implementer success
    /// joins both sets only when it releases the role review ownership of the
    /// attempt that emitted it. Planner attempts never emit a success, and
    /// stale or duplicate completions no longer match the owning attempt.
    fn completed_turn_review_session_ids(
        &mut self,
        event_batch: &mut AppEventBatch,
    ) -> (HashSet<SessionId>, HashSet<SessionId>) {
        let implementer_session_ids =
            std::mem::take(&mut event_batch.implementer_attempt_successes)
                .into_iter()
                .filter(|(session_id, attempt_id)| {
                    self.release_role_review_for_implementer(session_id, attempt_id)
                })
                .map(|(session_id, _)| session_id)
                .collect::<HashSet<_>>();
        let mut completed_turn_session_ids = event_batch
            .applied_turns
            .iter()
            .filter(|(_, turn_applied_state)| !turn_applied_state.keeps_review)
            .map(|(session_id, _)| session_id.clone())
            .collect::<HashSet<_>>();
        completed_turn_session_ids.extend(implementer_session_ids.iter().cloned());
        let mut completed_review_session_ids =
            Self::completed_review_session_ids(&event_batch.applied_turns);
        completed_review_session_ids.extend(implementer_session_ids);
        crate::diag!(
            "completed_turns turns={completed_turn_session_ids:?} \
             review={completed_review_session_ids:?}"
        );

        (completed_turn_session_ids, completed_review_session_ids)
    }

    /// Returns completed turns eligible to trigger an automatic focused
    /// review rather than clarification-question input.
    fn completed_review_session_ids(
        applied_turns: &HashMap<SessionId, TurnAppliedState>,
    ) -> HashSet<SessionId> {
        applied_turns
            .iter()
            .filter(|(_, turn_applied_state)| turn_applied_state.questions.is_empty())
            .map(|(session_id, _)| session_id.clone())
            .collect()
    }

    /// Applies queued worker actions that started or otherwise resolved.
    fn apply_worker_action_transitions(&mut self, event_batch: &mut AppEventBatch) {
        self.apply_branch_publish_starts(std::mem::take(
            &mut event_batch.branch_publish_started_session_ids,
        ));
        self.apply_branch_publish_resolutions(
            std::mem::take(&mut event_batch.branch_publish_resolved_session_ids),
            std::mem::take(&mut event_batch.branch_publish_resolved_operation_ids),
        );
        self.apply_session_queued_sync_resolutions(std::mem::take(
            &mut event_batch.session_queued_sync_resolved_ids,
        ));
        self.apply_session_turn_starts(std::mem::take(&mut event_batch.session_turn_started_ids));
    }

    /// Replaces queued review-request labels when their worker actions start.
    fn apply_branch_publish_starts(&mut self, session_ids: HashSet<SessionId>) {
        for session_id in session_ids {
            self.sessions.start_branch_publish(
                &session_id,
                Self::branch_publish_loading_label(PublishBranchAction::PublishPullRequest),
            );
        }
    }

    /// Removes queued review-request labels that resolved without starting,
    /// and forgets any watch request held for that publication.
    fn apply_branch_publish_resolutions(
        &mut self,
        session_ids: HashSet<SessionId>,
        operation_ids: HashSet<String>,
    ) {
        for session_id in session_ids {
            self.sessions.resolve_queued_branch_publish(&session_id);
        }

        for operation_id in operation_ids {
            self.take_review_watch_on_publish(&operation_id);
        }
    }

    /// Removes queued-sync labels once work starts or a visible failure lands.
    fn apply_session_queued_sync_resolutions(&mut self, session_ids: HashSet<SessionId>) {
        for session_id in session_ids {
            self.sessions.resolve_queued_session_sync(&session_id);
        }
    }

    /// Clears diff comment drafts when their session turn starts.
    fn apply_session_turn_starts(&mut self, session_ids: HashSet<SessionId>) {
        for session_id in session_ids {
            self.clear_diff_comment_progress(&session_id);
        }
    }

    async fn apply_review_request_status_updates_and_synced_merges(
        &mut self,
        event_batch: &mut AppEventBatch,
        sync_generation: u64,
    ) {
        for session_id in std::mem::take(&mut event_batch.review_watch_reruns_finished) {
            self.review_watch.finish_rerun(&session_id);
        }
        // A finished pull-request merge carries its own refresh, applied
        // whatever the sync generation.
        for (session_id, completion) in
            std::mem::take(&mut event_batch.review_request_merge_completions)
        {
            self.apply_review_request_merge_completion(session_id, completion)
                .await;
        }
        let review_request_status_updates =
            std::mem::take(&mut event_batch.review_request_status_updates);
        let applied_review_request_status_update = review_request_status_updates
            .iter()
            .any(|update| update.generation == sync_generation);
        for review_request_status_update in review_request_status_updates {
            if review_request_status_update.generation != sync_generation {
                continue;
            }
            self.apply_review_request_status_update(review_request_status_update)
                .await;
        }
        if applied_review_request_status_update {
            self.publish_sync_context();
        }
        self.apply_node_polls(event_batch, sync_generation).await;
        self.apply_node_restack_fixers(event_batch).await;

        for completion in std::mem::take(&mut event_batch.sync_main_completions) {
            self.apply_sync_main_completion(completion).await;
        }
    }

    /// Applies one terminal sync result now while a page of its project is
    /// loaded, or defers project-scoped reconciliation until one loads.
    async fn apply_sync_main_completion(&mut self, mut completion: SyncMainCompletion) {
        if !self.is_latest_project_sync_operation(&completion.operation) {
            return;
        }

        let project_id = completion.operation.project_id;
        if self.sessions.state().page_for_project(project_id).is_some() {
            self.reconcile_project_sync_completion(&mut completion)
                .await;
            self.set_project_sync_terminal_status(&completion);
        } else {
            self.set_project_sync_terminal_status(&completion);
            self.pending_project_sync_completions
                .insert(project_id, completion);
        }

        self.resume_base_checkout_work().await;
    }

    /// Reconciles a completed sync of `project_id` that was deferred while no
    /// page of the project was loaded, once the project becomes active or a
    /// session-API caller loads its page, then reloads the pages it changed.
    pub(in crate::app) async fn apply_pending_project_sync_completion(&mut self, project_id: i64) {
        let Some(mut completion) = self.pending_project_sync_completions.remove(&project_id) else {
            return;
        };
        if !self.is_latest_project_sync_operation(&completion.operation) {
            return;
        }

        self.reconcile_project_sync_completion(&mut completion)
            .await;
        self.set_project_sync_terminal_status(&completion);
        self.refresh_sessions_now().await;
    }

    /// Returns whether an operation is still the newest request for its
    /// project. Missing entries support startup state and injected test
    /// completions that predate an in-memory request.
    fn is_latest_project_sync_operation(&self, operation: &ProjectSyncContext) -> bool {
        self.latest_project_sync_operation_ids
            .get(&operation.project_id)
            .is_none_or(|operation_id| *operation_id == operation.operation_id)
    }

    /// Applies review results and merged-session finalization to the owning
    /// project's loaded session snapshot.
    async fn reconcile_project_sync_completion(&mut self, completion: &mut SyncMainCompletion) {
        let Ok(sync_main_outcome) = &mut completion.result else {
            return;
        };

        let review_request_updates = std::mem::take(&mut completion.review_request_updates);
        let did_apply_review_updates = !review_request_updates.is_empty();
        for SyncMainReviewUpdate { result, session_id } in review_request_updates {
            self.apply_review_request_status_update(ReviewRequestStatusUpdate {
                generation: self.sync_handle.current_generation(),
                result,
                session_id,
            })
            .await;
        }
        if did_apply_review_updates {
            self.publish_sync_context();
        }

        let default_branch = sync_main_outcome.default_branch.clone();
        self.finalize_merged_sessions_after_main_sync(
            completion.operation.project_id,
            &default_branch,
        )
        .await;
    }

    /// Replaces the matching running status with a compact terminal phase.
    fn set_project_sync_terminal_status(&mut self, completion: &SyncMainCompletion) {
        if self
            .project_sync_statuses
            .get(&completion.operation.project_id)
            .is_some_and(|status| status.context.operation_id != completion.operation.operation_id)
        {
            return;
        }

        let phase = match &completion.result {
            Ok(outcome) => ProjectSyncPhase::Complete {
                pulled_commits: outcome.pulled_commits,
                pushed_commits: outcome.pushed_commits,
                resolved_conflict_count: outcome.resolved_conflict_files.len(),
            },
            Err(error @ SyncSessionStartError::MainHasUncommittedChanges { .. }) => {
                ProjectSyncPhase::Blocked {
                    message: error.detail_message(),
                }
            }
            Err(error @ SyncSessionStartError::Other(_)) => ProjectSyncPhase::Failed {
                message: Self::sync_failure_message(error),
            },
        };
        self.set_project_sync_status(ProjectSyncStatus {
            context: completion.operation.clone(),
            phase,
        });
    }

    /// Applies completed linked-session comment loads only while the matching
    /// diff workspace remains visible.
    fn apply_session_review_comment_snapshot_updates(
        &mut self,
        updates: Vec<SessionReviewCommentSnapshotUpdate>,
    ) {
        for SessionReviewCommentSnapshotUpdate {
            request_id,
            result,
            session_id,
        } in updates
        {
            let Some(review_comments) = self.diff_review_comments_for_session(&session_id) else {
                continue;
            };
            if review_comments.request_id != request_id {
                continue;
            }

            review_comments.is_loading_comments = false;
            match result {
                Ok(snapshot) => {
                    review_comment_selection::retain_actionable_selections(
                        &mut review_comments.selected_comments,
                        &snapshot,
                    );
                    review_comments.selected_comment_index =
                        review_comment_selection::retarget_selected_index(
                            review_comments.comment_snapshot.as_ref(),
                            review_comments.selected_comment_index,
                            &snapshot,
                        );
                    review_comments.comment_error = None;
                    review_comments.comment_snapshot = Some(snapshot);
                }
                Err(error) => {
                    review_comments.comment_error =
                        Some(format!("Failed to load review comments: {error}"));
                    review_comments.comment_snapshot = None;
                }
            }
        }
    }

    /// Returns mutable review-comment state for the active diff or its help
    /// overlay when it belongs to `session_id`.
    fn diff_review_comments_for_session(
        &mut self,
        session_id: &SessionId,
    ) -> Option<&mut DiffReviewComments> {
        match &mut self.mode {
            AppMode::Diff {
                review_comments: Some(review_comments),
                session_id: diff_session_id,
                ..
            } if diff_session_id == session_id => Some(review_comments),
            AppMode::Help {
                context:
                    HelpContext::Diff {
                        review_comments: Some(review_comments),
                        session_id: diff_session_id,
                        ..
                    },
                ..
            } if diff_session_id == session_id => Some(review_comments),
            _ => None,
        }
    }

    /// Executes the ordered external effects from a pure reduction plan.
    async fn apply_app_event_effects(&mut self, effects: Vec<AppEventEffect>) {
        for effect in effects {
            match effect {
                AppEventEffect::ReloadSessions => self.refresh_sessions_now().await,
                AppEventEffect::ReloadProjects => self.reload_projects().await,
                AppEventEffect::RefreshGitStatus => self.restart_git_status_task(),
                AppEventEffect::RecordTurnStarts(turns) => {
                    for turn in turns {
                        self.services.record_turn_start(turn);
                    }
                }
                AppEventEffect::RecordTurnEnds(turns) => {
                    for (turn, outcome) in turns {
                        self.services.record_turn_end(turn, outcome);
                    }
                }
                AppEventEffect::ApplyReviewUpdates(review_updates) => {
                    let focused_review_persistence = apply_review_updates(
                        &mut self.review_cache,
                        self.sessions.state_mut(),
                        review_updates,
                    );
                    let ready_session_ids = focused_review_persistence
                        .iter()
                        .filter(|update| {
                            update.status == crate::domain::review::FocusedReviewStatus::Ready
                        })
                        .map(|update| update.session_id.clone())
                        .collect();
                    self.persist_focused_review_updates(focused_review_persistence)
                        .await;
                    self.auto_address_focused_reviews(ready_session_ids);
                }
                AppEventEffect::PersistDeferredAutoReviewTriggers(retries) => {
                    self.persist_deferred_auto_review_retries(retries).await;
                }
                AppEventEffect::PersistFocusedReviewUpdates(persistence_updates) => {
                    self.persist_focused_review_retries(persistence_updates)
                        .await;
                }
            }
        }
    }

    /// Applies reducer-batch payloads that mutate global app runtime state.
    async fn apply_batch_runtime_updates(&mut self, event_batch: &mut AppEventBatch) {
        if let Some(agent_clis) = event_batch.agent_cli_updates.take() {
            self.services.replace_available_agent_clis(agent_clis);
        }
        for update in std::mem::take(&mut event_batch.chatgpt_sign_in_updates) {
            self.apply_chatgpt_sign_in_update(update).await;
        }
        if let Some((request_id, is_copied)) = event_batch.platform_link_copy.take() {
            self.apply_platform_link_copied(request_id, is_copied);
        }
        for update in std::mem::take(&mut event_batch.platform_updates) {
            self.apply_platform_update(update).await;
        }
        for update in std::mem::take(&mut event_batch.platform_task_updates) {
            self.apply_platform_task_update(update).await;
        }
        for session_id in std::mem::take(&mut event_batch.platform_task_activity) {
            self.report_platform_task_activity(&session_id).await;
        }
        for session_id in std::mem::take(&mut event_batch.platform_task_turn_ends) {
            self.report_platform_task_activity(&session_id).await;
            self.settle_platform_task_notice(&session_id);
        }
        if let Some(options) = event_batch.harness_model_updates.take() {
            match &mut self.mode {
                AppMode::Prompt { slash_state, .. } => {
                    slash_state.harness_models.clone_from(&options);
                }
                AppMode::ChatGptSignIn { dialog } => {
                    dialog
                        .restore
                        .slash_state
                        .harness_models
                        .clone_from(&options);
                }
                AppMode::ApiKeyInput { dialog } => {
                    dialog
                        .restore
                        .slash_state
                        .harness_models
                        .clone_from(&options);
                }
                _ => {}
            }
            self.settings.replace_harness_models(options.clone()).await;
            self.services.replace_harness_model_options(options);
        }

        for (project_id, git_status_update) in std::mem::take(&mut event_batch.git_status_updates) {
            self.apply_git_status_update(project_id, git_status_update);
        }

        for diff_preview_update in std::mem::take(&mut event_batch.diff_preview_updates) {
            self.apply_diff_preview_update(&diff_preview_update);
        }
        for load in std::mem::take(&mut event_batch.transcript_loads) {
            self.apply_trajectory_loaded(load);
        }
        for (session_id, offer) in std::mem::take(&mut event_batch.reclaim_offers) {
            self.apply_reclaim_offer(&session_id, offer);
        }
        self.apply_live_usage_ops(std::mem::take(&mut event_batch.session_live_usage_ops))
            .await;
        for (session_id, diff_hash, request_id, progress) in
            std::mem::take(&mut event_batch.review_progress_updates)
        {
            if let Some(app::review::ReviewCacheEntry::Loading {
                request_id: active_request,
                diff_hash: active_hash,
                progress: current,
                ..
            }) = self.review_cache.get_mut(&session_id)
                && *active_hash == diff_hash
                && *active_request == request_id
            {
                *current = Some(progress);
                self.restore_review_output(&session_id);
            }
        }

        self.apply_status_bar_updates(
            event_batch.latest_available_version_update.as_ref(),
            event_batch.update_status.take(),
        );
        for notice in std::mem::take(&mut event_batch.export_failure_notices) {
            if !self.export_failure_notices.contains(&notice) {
                self.export_failure_notices.push(notice);
            }
        }
    }

    /// Applies one project's git status to that project's context and its
    /// loaded page, and to nothing else, when the status comes from the
    /// context the host currently polls the project with.
    ///
    /// A status computed before the project's polling inputs changed, or
    /// for its earlier role as the active or a viewed project, carries a
    /// generation the project's current context does not have and is
    /// dropped; a project without a loaded page has no context or page to
    /// change.
    fn apply_git_status_update(&mut self, project_id: i64, update: GitStatusBatchUpdate) {
        if self.sync_handle.generation_for(project_id) != Some(update.generation) {
            return;
        }

        self.projects.set_git_status(project_id, update.status);
        self.sessions
            .replace_session_git_statuses(project_id, update.session_statuses);
    }

    /// Applies a worktree read only to its still-loading diff selection.
    fn apply_diff_preview_update(&mut self, update: &DiffPreviewUpdate) {
        match &mut self.mode {
            AppMode::Diff {
                preview,
                scroll_cache,
                session_id,
                ..
            } if *session_id == update.session_id => {
                if Self::resolve_diff_preview(preview, update) {
                    *scroll_cache = None;
                }
            }
            AppMode::Help {
                context:
                    HelpContext::Diff {
                        preview,
                        session_id,
                        ..
                    },
                ..
            } if *session_id == update.session_id => {
                Self::resolve_diff_preview(preview, update);
            }
            _ => {}
        }
    }

    /// Resolves one matching loading state into ready or unavailable content.
    fn resolve_diff_preview(preview: &mut DiffPreview, update: &DiffPreviewUpdate) -> bool {
        if !matches!(
            preview,
            DiffPreview::Loading { path, request_id }
                if path == &update.path && *request_id == update.request_id
        ) {
            return false;
        }

        let unavailable = |reason| DiffPreview::Unavailable {
            path: update.path.clone(),
            reason,
            request_id: update.request_id,
        };
        *preview = match &update.result {
            Ok(ag_git::WorktreeFileContent::Text(content)) => DiffPreview::Ready {
                content: content.clone(),
                path: update.path.clone(),
                request_id: update.request_id,
            },
            Ok(ag_git::WorktreeFileContent::Missing) => {
                unavailable(DiffPreviewUnavailableReason::Deleted)
            }
            Ok(ag_git::WorktreeFileContent::Binary) => {
                unavailable(DiffPreviewUnavailableReason::Binary)
            }
            Ok(ag_git::WorktreeFileContent::TooLarge) => {
                unavailable(DiffPreviewUnavailableReason::TooLarge)
            }
            Err(error) => unavailable(DiffPreviewUnavailableReason::LoadFailed(error.clone())),
        };

        true
    }

    /// Synchronizes touched sessions from their runtime handles and drops
    /// worker queues for sessions that reached a terminal status.
    fn sync_touched_sessions(&mut self, session_ids: &HashSet<SessionId>) {
        for session_id in session_ids {
            self.sessions.sync_session_from_handle(session_id);
        }

        self.sessions.clear_terminal_session_workers(session_ids);
    }

    /// Applies status-bar state updates carried by one reducer batch.
    fn apply_status_bar_updates(
        &mut self,
        latest_available_version_update: Option<&LatestAvailableVersionUpdate>,
        update_status: Option<UpdateStatus>,
    ) {
        if let Some(latest_available_version_update) = latest_available_version_update {
            self.latest_available_version
                .clone_from(&latest_available_version_update.latest_available_version);
        }

        if let Some(update_status) = update_status {
            self.update_status = Some(update_status);
        }
    }

    /// Returns status snapshots for sessions touched before applying a
    /// reducer batch.
    fn previous_session_states(
        &self,
        session_ids: &HashSet<SessionId>,
    ) -> HashMap<SessionId, Status> {
        session_ids
            .iter()
            .filter_map(|session_id| {
                self.sessions
                    .session_for_id(session_id)
                    .map(|session| (session_id.clone(), session.status))
            })
            .collect()
    }

    /// Returns touched sessions whose synchronized status newly entered the
    /// review-ready lifecycle.
    fn sessions_entering_review(
        &self,
        session_ids: &HashSet<SessionId>,
        previous_session_states: &HashMap<SessionId, Status>,
    ) -> HashSet<SessionId> {
        let entering = session_ids
            .iter()
            .filter(|session_id| {
                previous_session_states
                    .get(*session_id)
                    .is_some_and(|status| {
                        !status.allows_review_actions()
                            && (*status != Status::Rebasing
                                || !matches!(
                                    self.review_cache.get(*session_id),
                                    Some(app::review::ReviewCacheEntry::Ready { .. })
                                ))
                    })
                    && self
                        .sessions
                        .session_for_id(session_id)
                        .is_some_and(|session| session.status == Status::Review)
            })
            .cloned()
            .collect();
        self.diag_batch(session_ids, previous_session_states, &entering);

        entering
    }

    /// Stores what each node pull request poll of the current sync
    /// generation read, then follows up its failed checks or conflicts, and
    /// queues the notice of each merge or close it recorded first and of
    /// each follow-up, which the written-notice step stores and shows. A
    /// merge frees its worktree and starts a publishing run of its session.
    /// Readings polled under an earlier generation are dropped.
    async fn apply_node_polls(&mut self, event_batch: &mut AppEventBatch, sync_generation: u64) {
        for (generation, poll) in std::mem::take(&mut event_batch.node_pull_request_polls) {
            if generation != sync_generation {
                continue;
            }
            let finished = store_poll(self.services.db(), &poll).await;
            if finished.is_some() && poll.reading.state == NodePullRequestState::Merged {
                self.services
                    .free_merged_node_worktrees(&poll.worktree.session_id);
                // The branches built on the merged one move onto the branch
                // it merged into.
                self.services
                    .check_node_publishing(poll.worktree.session_id.as_str());
            }
            let follow_up = self.follow_up_node_checks(&poll).await;
            for notice in finished.into_iter().chain(follow_up) {
                event_batch
                    .session_workflow_notices_written
                    .push((poll.worktree.session_id.clone(), notice));
            }
        }
    }

    /// Runs the graph of each fixer node a restack added, and queues the
    /// notice of one the graph could not run, which the written-notice step
    /// stores and shows.
    async fn apply_node_restack_fixers(&mut self, event_batch: &mut AppEventBatch) {
        for added in std::mem::take(&mut event_batch.node_restack_fixers) {
            let Err(error) = self.run_expanded_graph(&added.graph_id).await else {
                continue;
            };
            let notice = restack_fix_stalled_wording(&added.node_id, &added.fixer, &error);
            event_batch.session_workflow_notices_written.push((
                added.session_id,
                TranscriptNotice::PullRequest.format(notice),
            ));
        }
    }

    /// Stores each lasting notice a background run wrote, and shows it in
    /// its session's transcript when that transcript is loaded.
    async fn apply_written_workflow_notices(&mut self, event_batch: &mut AppEventBatch) {
        for (session_id, notice) in
            std::mem::take(&mut event_batch.session_workflow_notices_written)
        {
            self.sessions
                .append_written_workflow_notice(&session_id, &notice);
            SessionTaskService::persist_workflow_notice(self.services.db(), &session_id, &notice)
                .await;
        }
    }

    /// Updates non-modal sync progress for the matching live operation.
    fn apply_sync_main_conflict_resolution_started(
        &mut self,
        operation: &ProjectSyncContext,
        conflicted_files: &[String],
    ) {
        let Some(status) = self.project_sync_statuses.get_mut(&operation.project_id) else {
            return;
        };
        if status.context.operation_id != operation.operation_id || !status.is_running() {
            return;
        }

        status.phase = ProjectSyncPhase::ResolvingConflicts {
            conflicted_file_count: conflicted_files.len(),
        };
    }

    /// Updates the last-seen session-handle versions and returns whether any
    /// carried version is newer than the reduced value already applied.
    fn update_session_redraw_versions(
        &mut self,
        session_update_versions: &HashMap<SessionId, u64>,
    ) -> bool {
        let mut did_change = false;

        for (session_id, version) in session_update_versions {
            let previous_version = self
                .last_seen_session_update_versions
                .insert(session_id.clone(), *version);

            if previous_version != Some(*version) {
                did_change = true;
            }
        }

        did_change
    }

    /// Applies reducer batch updates that mutate cached session snapshots or
    /// auxiliary session-view lookup state.
    fn apply_batch_session_snapshot_updates(&mut self, event_batch: &mut AppEventBatch) {
        for (session_id, session_agent) in std::mem::take(&mut event_batch.session_model_updates) {
            self.sessions
                .apply_session_model_updated(&session_id, session_agent);
        }

        for (session_id, reasoning_level) in
            std::mem::take(&mut event_batch.session_reasoning_level_updates)
        {
            self.sessions
                .apply_session_reasoning_level_updated(&session_id, reasoning_level);
        }

        for (session_id, response_style) in
            std::mem::take(&mut event_batch.session_response_style_updates)
        {
            self.sessions
                .apply_session_response_style_updated(&session_id, response_style);
        }

        for (session_id, speed_mode) in std::mem::take(&mut event_batch.session_speed_mode_updates)
        {
            self.sessions
                .apply_session_speed_mode_updated(&session_id, speed_mode);
        }

        for (session_id, diff_stats) in std::mem::take(&mut event_batch.session_diff_stats_updates)
        {
            self.sessions
                .apply_session_diff_stats_updated(&session_id, diff_stats);
        }

        for (session_id, generation) in
            std::mem::take(&mut event_batch.session_title_generation_finished)
        {
            self.sessions
                .clear_title_generation_task_if_matches(&session_id, generation);
        }

        for (session_id, entries) in std::mem::take(&mut event_batch.at_mention_entries_updates) {
            let lookup_root = self.at_mention_lookup_root(&session_id);
            self.sessions
                .set_at_mention_index_for_root(lookup_root, entries.clone());

            self.apply_prompt_at_mention_entries(&session_id, entries);
        }

        for (session_id, descriptions) in
            std::mem::take(&mut event_batch.at_mention_description_updates)
        {
            if let Some(active) = self.mode.active_at_mention_mut()
                && *active.session_id == session_id
            {
                active.state.apply_file_descriptions(descriptions);
            }
        }
    }

    /// Applies active progress message updates from one reducer batch.
    fn apply_session_progress_updates(
        &mut self,
        session_progress_updates: HashMap<SessionId, Option<String>>,
    ) {
        for (session_id, progress_message) in session_progress_updates {
            if let Some(progress_message) = progress_message {
                self.session_progress_messages
                    .insert(session_id, progress_message);
            } else {
                self.session_progress_messages.remove(&session_id);
            }
        }
    }

    /// Routes one persisted turn projection to the currently focused session
    /// UI.
    ///
    /// The session worker persists clarification questions and the token-usage
    /// delta before sending this
    /// event, so the reducer can apply the exact same projection in memory
    /// without waiting for a forced reload. Images pasted into replaced
    /// partial answers are removed.
    async fn apply_agent_response_received(
        &mut self,
        session_id: &str,
        turn_applied_state: &TurnAppliedState,
    ) {
        if self.sessions.session_for_id(session_id).is_none() {
            return;
        }

        self.sessions
            .apply_turn_applied_state(session_id, turn_applied_state);
        self.discard_question_progress(session_id).await;
        let questions = turn_applied_state.questions.clone();
        if questions.is_empty() {
            return;
        }

        // Keep the inspector's snapshot and any unsent graph input intact,
        // and the question about publishing until it is answered. Session
        // questions remain available when returning to session chat.
        if self.is_viewing_session(session_id)
            && !matches!(
                self.mode,
                AppMode::ExecutionGraph(_) | AppMode::NodePublishConsent { .. }
            )
        {
            self.graph_questions.clear_active();
            let previous_mode = std::mem::replace(
                &mut self.mode,
                AppMode::Question {
                    at_mention_state: None,
                    attachment_state: QuestionAttachmentState::default(),
                    selected_option_index: default_option_index(&questions, 0),
                    session_id: session_id.into(),
                    questions,
                    responses: Vec::new(),
                    current_index: 0,
                    focus: ChatFocus::Input,
                    input: InputState::default(),
                    scroll_offset: None,
                },
            );
            self.cleanup_prompt_attachments(previous_mode.into_input_attachments())
                .await;
        }
    }

    /// Returns whether the active UI mode currently shows the provided
    /// session.
    fn is_viewing_session(&self, session_id: &str) -> bool {
        match &self.mode {
            AppMode::ExecutionGraph(view) => view.restore.session_id == session_id,
            AppMode::View {
                session_id: view_id,
                ..
            }
            | AppMode::Prompt {
                session_id: view_id,
                ..
            }
            | AppMode::Diff {
                session_id: view_id,
                ..
            }
            | AppMode::DiffLoading {
                session_id: view_id,
                ..
            }
            | AppMode::Question {
                session_id: view_id,
                ..
            }
            | AppMode::LaunchConfigurationSelector {
                restore_view:
                    ConfirmationViewMode {
                        session_id: view_id,
                        ..
                    },
                ..
            }
            | AppMode::PublishBranchInput {
                restore_view:
                    ConfirmationViewMode {
                        session_id: view_id,
                        ..
                    },
                ..
            }
            | AppMode::RemoteConfirmation {
                restore_view:
                    ConfirmationViewMode {
                        session_id: view_id,
                        ..
                    },
                ..
            }
            | AppMode::ViewInfoPopup {
                restore_view:
                    ConfirmationViewMode {
                        session_id: view_id,
                        ..
                    },
                ..
            } => view_id == session_id,
            AppMode::NodePublishConsent { restore, .. } => restore.session_id() == session_id,
            AppMode::ChatGptSignIn { dialog } => dialog.session_id() == session_id,
            AppMode::ApiKeyInput { dialog } => dialog.session_id() == session_id,
            AppMode::List
            | AppMode::SessionCreation { .. }
            | AppMode::PreCommitHookWarning { .. }
            | AppMode::ProjectCatalog { .. }
            | AppMode::ProjectSwitcher { .. }
            | AppMode::SyncProjectPicker { .. }
            | AppMode::SyncQueuePicker { .. }
            | AppMode::ProjectRemoteConfirmation { .. }
            | AppMode::Confirmation { .. }
            | AppMode::SyncBlockedPopup { .. }
            | AppMode::Help { .. }
            | AppMode::SessionDocument(_)
            | AppMode::Trajectory(_)
            | AppMode::Usage(_) => false,
        }
    }

    /// Routes one published-branch auto-push update to the matching in-memory
    /// session snapshot.
    async fn apply_published_branch_sync_update(
        &mut self,
        session_id: &str,
        sync_update: PublishedBranchSyncUpdate,
    ) {
        let PublishedBranchSyncUpdate {
            persistent_notice,
            sync_operation_id,
            sync_status,
        } = sync_update;

        match sync_status {
            PublishedBranchSyncStatus::InProgress => {
                self.sessions
                    .start_published_branch_sync(session_id, sync_operation_id);
            }
            PublishedBranchSyncStatus::Idle
            | PublishedBranchSyncStatus::Succeeded
            | PublishedBranchSyncStatus::Failed => {
                let was_applied = self.sessions.finish_published_branch_sync(
                    session_id,
                    &sync_operation_id,
                    persistent_notice.as_deref(),
                );
                if was_applied && let Some(persistent_notice) = persistent_notice {
                    SessionTaskService::persist_workflow_notice(
                        self.services.db(),
                        session_id,
                        &persistent_notice,
                    )
                    .await;
                }
            }
        }
    }

    /// Starts loading descriptions for visible files in the open `@`-mention
    /// lookup.
    ///
    /// The runtime calls this once per cycle before drawing. A cycle with an
    /// unchanged query, selection, and index spawns nothing, and each file is
    /// read at most once while the lookup stays open.
    pub(crate) fn request_visible_at_mention_descriptions(&mut self) {
        let Some(active) = self.mode.active_at_mention_mut() else {
            return;
        };
        let Some((_, query)) = active.input.at_mention_query() else {
            return;
        };
        let paths = active
            .state
            .take_description_requests(&query, AT_MENTION_MAX_VISIBLE_ENTRIES);
        if paths.is_empty() {
            return;
        }

        let session_id = active.session_id.clone();
        let lookup_root = self.at_mention_lookup_root(&session_id);
        app::task::TaskService::spawn_at_mention_descriptions_task(
            self.services.event_sender(),
            self.services.fs_client(),
            lookup_root,
            session_id,
            paths,
        );
    }

    /// Returns the lookup root for one session's at-mention entries.
    ///
    /// Materialized sessions use their own worktree; unmaterialized drafts use
    /// the checkout of the project whose loaded page holds them, or the
    /// active project's for a session no page holds.
    pub(crate) fn at_mention_lookup_root(&self, session_id: &str) -> PathBuf {
        let session_folder = self
            .sessions
            .session_for_id(session_id)
            .map(|session| session.folder.clone());
        let has_session_folder = session_folder
            .as_ref()
            .is_some_and(|folder| self.services.fs_client().is_dir(folder.clone()));
        let project_root = self
            .sessions
            .state()
            .session_project_id(session_id)
            .and_then(|project_id| self.projects.context(project_id))
            .map_or(self.working_dir(), ProjectContext::working_dir)
            .to_path_buf();

        at_mention_lookup_root(project_root, session_folder, has_session_folder)
    }

    /// Applies loaded entries to an active prompt, question, or diff-comment
    /// query. Question and comment updates only refresh an open picker so
    /// queued loads cannot undo dismissal.
    fn apply_prompt_at_mention_entries(&mut self, session_id: &str, entries: Vec<FileEntry>) {
        let (at_mention_state, has_query) = match &mut self.mode {
            AppMode::Prompt {
                at_mention_state,
                input,
                session_id: mode_session_id,
                ..
            } if mode_session_id == session_id => {
                (at_mention_state, input.at_mention_query().is_some())
            }
            AppMode::Question {
                at_mention_state,
                input,
                session_id: mode_session_id,
                ..
            } if mode_session_id == session_id && at_mention_state.is_some() => {
                (at_mention_state, input.at_mention_query().is_some())
            }
            AppMode::Diff {
                line_comments,
                session_id: mode_session_id,
                ..
            } if mode_session_id == session_id && line_comments.at_mention_state.is_some() => {
                let has_query = line_comments
                    .editing_input_mut()
                    .is_some_and(|input| input.at_mention_query().is_some());
                if has_query && let Some(state) = &mut line_comments.at_mention_state {
                    state.all_entries = entries;
                    state.selected_index = 0;
                }

                return;
            }
            _ => return,
        };

        if !has_query {
            return;
        }

        if let Some(state) = at_mention_state.as_mut() {
            state.all_entries = entries;
            state.selected_index = 0;

            return;
        }

        *at_mention_state = Some(PromptAtMentionState::new(entries));
    }

    /// Persists current focused-review generations and requeues transient
    /// failures through the foreground reducer.
    pub(crate) async fn persist_focused_review_updates(
        &mut self,
        focused_review_persistence: Vec<FocusedReviewPersistence>,
    ) {
        let retries = focused_review_persistence
            .into_iter()
            .map(|persistence_update| {
                self.pending_focused_review_persistence.insert(
                    persistence_update.session_id.clone(),
                    persistence_update.clone(),
                );

                FocusedReviewPersistenceRetry::initial(persistence_update)
            })
            .collect();

        self.persist_focused_review_retries(retries).await;
    }

    /// Applies bounded focused-review persistence attempts while discarding
    /// retries superseded by newer cache state.
    async fn persist_focused_review_retries(
        &mut self,
        focused_review_retries: Vec<FocusedReviewPersistenceRetry>,
    ) {
        for retry in focused_review_retries {
            let persistence_update = retry.persistence_update.clone();
            let is_current_persistence = self
                .pending_focused_review_persistence
                .get(&persistence_update.session_id)
                == Some(&persistence_update);
            let is_current_cache = self
                .review_cache
                .get(&persistence_update.session_id)
                .is_some_and(|cache_entry| cache_entry.matches_persistence(&persistence_update));
            if !is_current_persistence || !is_current_cache {
                self.remove_current_focused_review_persistence(&persistence_update);

                continue;
            }

            let diff_hash = persistence_update
                .diff_hash
                .map(|diff_hash| diff_hash.to_string());

            let result =
                if let Some(generation_request_id) = persistence_update.generation_request_id {
                    self.services
                        .db()
                        .sessions()
                        .update_session_focused_review_for_generation(
                            persistence_update.session_id.as_str(),
                            &generation_request_id.to_string(),
                            persistence_update.status,
                            diff_hash,
                            persistence_update.text.clone(),
                        )
                        .await
                } else {
                    self.services
                        .db()
                        .sessions()
                        .update_session_focused_review(
                            persistence_update.session_id.as_str(),
                            Some(persistence_update.status),
                            diff_hash,
                            persistence_update.text.clone(),
                        )
                        .await
                        .map(|()| true)
                };
            if matches!(result, Ok(false)) {
                self.clear_review_output(&persistence_update.session_id);
                self.remove_current_focused_review_persistence(&persistence_update);

                continue;
            }
            let retry_scheduled = Self::handle_focused_review_persistence_result(
                self.services.event_sender(),
                retry,
                result.map(|_| ()),
            );
            if !retry_scheduled {
                self.remove_current_focused_review_persistence(&persistence_update);
            }
        }

        app::review::prune_review_cache(
            &mut self.review_cache,
            &self.pending_focused_review_persistence,
            self.sessions.state(),
        );
    }

    /// Clears one settled or stale pending write without removing a newer
    /// focused-review generation for the same session.
    fn remove_current_focused_review_persistence(
        &mut self,
        persistence_update: &FocusedReviewPersistence,
    ) {
        if self
            .pending_focused_review_persistence
            .get(&persistence_update.session_id)
            == Some(persistence_update)
        {
            self.pending_focused_review_persistence
                .remove(&persistence_update.session_id);
        }
    }

    /// Schedules a reducer-owned retry after one focused-review persistence
    /// failure while leaving successful writes settled.
    fn handle_focused_review_persistence_result(
        app_event_tx: tokio::sync::mpsc::UnboundedSender<AppEvent>,
        retry: FocusedReviewPersistenceRetry,
        result: Result<(), DbError>,
    ) -> bool {
        let Err(error) = result else {
            return false;
        };
        let session_id = retry.persistence_update.session_id.clone();
        let Some(retry) = retry.next() else {
            warn!(
                session_id = %session_id,
                error = %error,
                "focused-review persistence retries exhausted; durable review state \
                 will recover the review on restart"
            );

            return false;
        };
        warn!(
            session_id = %session_id,
            retry_attempt = retry.attempt,
            error = %error,
            "failed to persist focused review; scheduling retry"
        );
        app::task::TaskService::spawn_focused_review_persistence_retry(app_event_tx, retry);

        true
    }

    /// Starts focused review generation for sessions that just entered review.
    pub(super) fn auto_start_reviews(&mut self, session_ids: &HashSet<SessionId>) {
        self.start_auto_review_diff_loads(session_ids);
    }

    /// Starts automatic reviews for active-page and inactive-project
    /// sessions, retaining durable triggers when preparation cannot start
    /// yet.
    ///
    /// Only a session on the active page reviews with the active project's
    /// review agent; any other session takes the inactive path, which loads
    /// its own project's agent.
    ///
    /// A session whose graph is still working keeps its trigger until the
    /// graph finishes, fails, or stops, so the review covers the whole graph
    /// rather than the diff between two nodes. While a restart holds new
    /// work, every trigger waits, for the restarted app or for the update
    /// that cancelling the restart emits.
    async fn start_or_defer_auto_reviews(&mut self, session_ids: &HashSet<SessionId>) {
        let mut loaded_session_ids = HashSet::new();
        let is_work_held = self.services.work_hold().is_held();

        for session_id in session_ids {
            if self.role_review_suppression.contains_key(session_id) {
                crate::diag!("start_or_defer session={session_id} SKIP role suppression");
                continue;
            }
            if is_work_held || self.services.graph_holds_automatic_review(session_id).await {
                crate::diag!(
                    "start_or_defer session={session_id} DEFER graph holds or work \
                     held={is_work_held}"
                );
                self.defer_auto_review_session(session_id).await;

                continue;
            }
            let loaded_status = self
                .sessions
                .active_page_session(session_id)
                .map(|session| session.status);
            if loaded_status == Some(Status::InProgress) {
                crate::diag!("start_or_defer session={session_id} DEFER in progress");
                self.defer_auto_review_session(session_id).await;

                continue;
            }
            crate::diag!(
                "start_or_defer session={session_id} loaded_status={loaded_status:?} -> start"
            );
            if loaded_status.is_some() {
                self.deferred_auto_review_session_ids.remove(session_id);
                loaded_session_ids.insert(session_id.clone());

                continue;
            }

            if !self.start_inactive_auto_review_diff_load(session_id).await {
                self.defer_auto_review_session(session_id).await;
            }
        }

        self.start_auto_review_diff_loads(&loaded_session_ids);
    }

    /// Consumes deferred automatic-review triggers whose sessions the latest
    /// project switch placed on the active page. A session whose graph is
    /// still working keeps its trigger for the update that graph emits when
    /// it settles or stops.
    pub(super) async fn resume_deferred_auto_reviews(
        &mut self,
        persisted_session_ids: Vec<String>,
    ) {
        self.deferred_auto_review_session_ids
            .extend(persisted_session_ids.into_iter().map(SessionId::from));
        let mut loaded_session_ids = HashSet::new();
        for session_id in &self.deferred_auto_review_session_ids {
            if self.sessions.is_in_active_page(session_id)
                && !self.services.graph_holds_automatic_review(session_id).await
            {
                loaded_session_ids.insert(session_id.clone());
            }
        }

        for session_id in &loaded_session_ids {
            crate::diag!("resume_deferred session={session_id} -> start");
            self.deferred_auto_review_session_ids.remove(session_id);
        }

        self.start_auto_review_diff_loads(&loaded_session_ids);
    }

    /// Applies one completed branch-publish action to the session chat.
    pub(super) async fn apply_branch_publish_action_update(
        &mut self,
        branch_publish_action_update: BranchPublishActionUpdate,
    ) {
        let BranchPublishActionUpdate {
            operation_id,
            result,
            session_id,
        } = branch_publish_action_update;
        let should_watch = operation_id
            .is_some_and(|operation_id| self.take_review_watch_on_publish(&operation_id));

        match result {
            Ok(BranchPublishTaskSuccess::Pushed {
                branch_name,
                review_request_creation,
                upstream_reference,
            }) => {
                self.sessions
                    .apply_published_upstream_ref(&session_id, upstream_reference);

                let result_message = TransientMessageBody::Markdown(format!(
                    "**{}**\n\n{}",
                    Self::branch_publish_success_title(PublishBranchAction::Push),
                    Self::branch_publish_success_message(
                        &branch_name,
                        review_request_creation.as_ref(),
                    )
                ));
                if let Some(persistent_notice) = self
                    .sessions
                    .finish_branch_publish(&session_id, result_message)
                {
                    SessionTaskService::persist_workflow_notice(
                        self.services.db(),
                        &session_id,
                        &persistent_notice,
                    )
                    .await;
                }
                self.report_platform_task_links(
                    &session_id,
                    vec![SyncTaskLink::branch(branch_name)],
                    Vec::new(),
                )
                .await;
            }
            Ok(BranchPublishTaskSuccess::PullRequestPublished {
                branch_name,
                review_request,
                upstream_reference,
            }) => {
                self.sessions
                    .apply_published_upstream_ref(&session_id, upstream_reference);
                self.sessions
                    .apply_review_request(&session_id, review_request.clone());

                let persistent_notice = Self::review_request_created_notice(&review_request);
                if self
                    .sessions
                    .finish_review_request_publish(&session_id, &persistent_notice)
                {
                    SessionTaskService::persist_workflow_notice(
                        self.services.db(),
                        &session_id,
                        &persistent_notice,
                    )
                    .await;
                }
                if should_watch {
                    self.enable_published_review_watch(&session_id, &review_request)
                        .await;
                }
                let mut links = vec![SyncTaskLink::branch(branch_name)];
                if !review_request.summary.web_url.trim().is_empty() {
                    links.push(SyncTaskLink::pull_request(review_request.summary.web_url));
                }
                self.report_platform_task_links(&session_id, links, Vec::new())
                    .await;
            }
            Err(failure) => {
                let result_message = TransientMessageBody::Markdown(format!(
                    "**{}**\n\n{}",
                    failure.title, failure.message
                ));
                if let Some(persistent_notice) = self
                    .sessions
                    .finish_branch_publish(&session_id, result_message)
                {
                    SessionTaskService::persist_workflow_notice(
                        self.services.db(),
                        &session_id,
                        &persistent_notice,
                    )
                    .await;
                }
            }
        }
    }

    /// Applies one background review-request status refresh.
    pub(in crate::app) async fn apply_review_request_status_update(
        &mut self,
        review_request_status_update: ReviewRequestStatusUpdate,
    ) {
        let ReviewRequestStatusUpdate {
            generation: _,
            result,
            session_id,
        } = review_request_status_update;

        let Ok(task_result) = result else {
            return;
        };

        let previous_url = self
            .sessions
            .session_for_id(&session_id)
            .and_then(|session| session.review_request.as_ref())
            .map(|review_request| review_request.summary.web_url.clone());
        let discovered_url = task_result
            .summary
            .as_ref()
            .map(|summary| summary.web_url.clone());

        if let Some(summary) = task_result.summary {
            let _ = self
                .sessions
                .store_review_request_summary(&self.services, &session_id, summary)
                .await;
        }

        match task_result.outcome {
            crate::app::session::SyncReviewRequestOutcome::Merged {
                session_head_hash, ..
            } => {
                self.forget_review_watch(&session_id).await;
                if let Some(warning) = self
                    .record_externally_merged_session(&session_id, session_head_hash)
                    .await
                {
                    self.append_output_for_session(
                        &session_id,
                        &TranscriptNotice::ReviewRequestSyncWarning.format(warning),
                    )
                    .await;
                }
            }
            crate::app::session::SyncReviewRequestOutcome::Closed { .. } => {
                self.forget_review_watch(&session_id).await;
                self.cancel_externally_closed_session(&session_id).await;
            }
            crate::app::session::SyncReviewRequestOutcome::Open { .. } => {
                if let Some(web_url) = discovered_url
                    && !web_url.trim().is_empty()
                    && previous_url.as_deref() != Some(web_url.as_str())
                {
                    self.report_platform_task_links(
                        &session_id,
                        vec![SyncTaskLink::pull_request(web_url)],
                        Vec::new(),
                    )
                    .await;
                }
                // A pull request that just entered the forge's merge queue
                // moves its session to `Queued` first, so the attention
                // fetched with it starts no follow-up during the merge.
                self.reconcile_review_watch_statuses().await;
                match task_result.attention {
                    Some(Ok(attention)) => {
                        self.apply_review_request_attention(&session_id, attention)
                            .await;
                    }
                    Some(Err(error)) => {
                        self.report_review_request_attention_failure(&session_id, &error)
                            .await;
                    }
                    None => {}
                }
            }
            crate::app::session::SyncReviewRequestOutcome::NoReviewRequest => {}
        }
    }

    /// Records one externally merged session as read-only `Merged` without
    /// starting local cleanup.
    pub(super) async fn record_externally_merged_session(
        &self,
        session_id: &str,
        session_head_hash: Option<String>,
    ) -> Option<String> {
        let Ok(handles) = self.sessions.session_handles_or_err(session_id) else {
            return None;
        };
        let mut warnings = Vec::new();

        if let Some(session_head_hash) = session_head_hash
            && let Err(error) = self
                .services
                .db()
                .sessions()
                .update_session_merged_commit_hash(session_id, Some(session_head_hash))
                .await
        {
            warnings.push(format!("Merged commit hash persistence failed: {error}"));
        }

        let status_transition =
            StatusTransition::from_services(&self.services, handles, session_id);
        if !status_transition.apply(Status::Merged).await {
            warnings.push("Could not mark the merged session read-only".to_string());
        }

        (!warnings.is_empty()).then(|| warnings.join("\n"))
    }

    /// Finalizes the read-only merged sessions on `project_id`'s loaded page
    /// that reached the branch updated by a successful user-triggered sync of
    /// that project.
    async fn finalize_merged_sessions_after_main_sync(
        &mut self,
        project_id: i64,
        default_branch: &str,
    ) {
        let session_ids = self
            .sessions
            .state()
            .page_for_project(project_id)
            .map_or_default(SessionPage::sessions)
            .iter()
            .filter(|session| {
                self.sessions
                    .session_handles_or_err(&session.id)
                    .ok()
                    .and_then(|handles| handles.status.lock().ok().map(|status| *status))
                    == Some(Status::Merged)
                    && session
                        .review_request
                        .as_ref()
                        .is_some_and(|review_request| {
                            review_request.summary.target_branch == default_branch
                        })
            })
            .map(|session| session.id.clone())
            .collect::<Vec<_>>();

        for session_id in session_ids {
            self.complete_externally_merged_session(&session_id).await;
        }
    }

    /// Marks one externally merged session `Done` after manual target sync and
    /// starts its worktree cleanup.
    ///
    /// Sessions without a snapshot or runtime handles, and sessions whose
    /// current status cannot move to `Done`, are left unchanged. The session
    /// is still moved to `Done` when cleanup fails because the merge already
    /// happened upstream; the cleanup task surfaces that warning.
    pub(super) async fn complete_externally_merged_session(&self, session_id: &str) {
        let Ok(session) = self.sessions.session_or_err(session_id) else {
            return;
        };
        let Ok(handles) = self.sessions.session_handles_or_err(session_id) else {
            return;
        };

        let folder = session.folder.clone();
        let source_branch = crate::app::session::session_branch(session_id);

        let status_transition =
            StatusTransition::from_services(&self.services, handles, session_id);
        if !status_transition.apply(Status::Done).await {
            return;
        }

        self.spawn_externally_merged_session_cleanup(session_id, folder, source_branch, handles);
    }

    /// Removes an externally merged session worktree without delaying terminal
    /// input or redraws, persisting any cleanup warning after the task
    /// finishes.
    ///
    /// The cleanup waits for the worktree cleanup lane, so the sessions one
    /// manual sync archives are removed one at a time. It deletes the
    /// directory without a Git time bound, then drops the worktree record and
    /// the branch, attempting every step and reporting all failures in one
    /// notice.
    fn spawn_externally_merged_session_cleanup(
        &self,
        session_id: &str,
        folder: PathBuf,
        source_branch: String,
        handles: &SessionHandles,
    ) {
        let app_event_tx = self.services.event_sender();
        let db = self.services.db().clone();
        let fs_client = self.services.fs_client();
        let git_client = self.services.git_client();
        let session_id = SessionId::from(session_id);
        let session_update_versions = self.services.session_update_versions();
        let transcript = Arc::clone(&handles.transcript);
        let worktree_cleanup_lane = self.services.worktree_cleanup_lane();
        let cleanup_task = app::spawn::spawn_detached(async move {
            let worktree_cleanup_turn = worktree_cleanup_lane.lock().await;
            let cleanup_errors =
                crate::app::session::SessionManager::cleanup_session_worktree_resources(
                    fs_client,
                    git_client,
                    folder,
                    source_branch,
                    None,
                    true,
                )
                .await;
            drop(worktree_cleanup_turn);
            if !cleanup_errors.is_empty() {
                let warning = TranscriptNotice::ReviewRequestSyncWarning.format(format!(
                    "Worktree cleanup failed: {}",
                    cleanup_errors.join("; ")
                ));
                SessionTaskService::append_workflow_notice(
                    &transcript,
                    &db,
                    &app_event_tx,
                    &session_update_versions,
                    session_id.as_str(),
                    &warning,
                )
                .await;
            }
        });
        self.services.track_cleanup_task(cleanup_task);
    }

    /// Cancels one externally closed review session like an in-app cancel,
    /// including its worktree cleanup.
    async fn cancel_externally_closed_session(&self, session_id: &str) {
        if let Err(error) = self
            .sessions
            .cancel_externally_closed_session(&self.services, session_id)
            .await
        {
            warn!(
                session_id,
                error = %error,
                "failed to cancel a session whose review request was closed"
            );
        }
    }

    /// Builds a session-view info popup mode with explicit loading metadata.
    pub(super) fn view_info_popup_mode(
        title: String,
        message: String,
        is_loading: bool,
        loading_label: String,
        restore_view: ConfirmationViewMode,
    ) -> AppMode {
        AppMode::ViewInfoPopup {
            is_loading,
            loading_label,
            message,
            restore_view,
            title,
        }
    }

    /// Returns the inline loading label for one branch-publish action.
    pub(super) fn branch_publish_loading_label(
        publish_branch_action: PublishBranchAction,
    ) -> String {
        branch_publish_loading_label_text(publish_branch_action)
    }

    /// Returns the inline success title for a completed branch-publish action.
    pub(super) fn branch_publish_success_title(
        publish_branch_action: PublishBranchAction,
    ) -> String {
        branch_publish_success_title_text(publish_branch_action)
    }

    /// Returns the success popup body for one completed branch push.
    pub(super) fn branch_publish_success_message(
        branch_name: &str,
        review_request_creation: Option<&crate::app::branch_publish::ReviewRequestCreationInfo>,
    ) -> String {
        crate::app::branch_publish::branch_push_success_message(
            branch_name,
            review_request_creation,
        )
    }

    /// Returns the durable transcript notice for one completed review-request
    /// publish.
    pub(super) fn review_request_created_notice(
        review_request: &crate::domain::session::ReviewRequest,
    ) -> String {
        review_request_created_notice_text(review_request)
    }

    /// Returns sync failure copy with actionable guidance for auth failures.
    ///
    /// Authentication failures show a dismiss-only message so users can fix
    /// credentials first, then restart sync from the list. When the failing
    /// remote host is recognizable, the guidance names the matching forge CLI.
    fn sync_failure_message(sync_error: &SyncSessionStartError) -> String {
        let detail_message = sync_error.detail_message();
        if !is_git_push_authentication_error(&detail_message) {
            return detail_message;
        }

        git_push_authentication_message(
            detected_forge_kind_from_git_push_error(&detail_message),
            "run sync again",
        )
    }
}

/// Keeps the link copy result of the newest request in `slot`. Each copy
/// runs on its own thread, so an older result can arrive after a newer one.
fn keep_newest_link_copy(slot: &mut Option<(u64, bool)>, request_id: u64, is_copied: bool) {
    if slot.is_none_or(|(batched_request_id, _)| request_id >= batched_request_id) {
        *slot = Some((request_id, is_copied));
    }
}

#[cfg(test)]
#[path = "event_test.rs"]
mod tests;
