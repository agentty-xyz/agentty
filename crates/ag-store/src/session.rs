//! Session-scoped persistence adapters and query helpers.

use std::sync::Arc;

use ag_contracts::{CostEstimate, ModelUsage, PlanLogin, TurnUsage, UsagePurpose};
use ag_session::{
    AgentKind, AgentModel, AgentSelection, AgentSelectionMetadata, FocusedReviewStatus,
    ReasoningLevel, ResponseStyle, SessionMessageKind, SettingName, SpeedMode,
};
use async_trait::async_trait;
use sqlx::{FromRow, SqliteConnection, SqlitePool};
use tracing::warn;

use crate::connection::begin_write;
use crate::review::{
    NewSessionReviewCommentResolution, SessionReviewRequestRow, insert_review_comment_resolutions,
};
use crate::session_message::SessionMessageStore;
use crate::session_snapshot::SessionSnapshotStore;
use crate::timestamp::TimestampSource;
use crate::{DbError, status};

/// Upgrade marker requiring an explicit clearing of obsolete session agent
/// instructions. Successful ordinary-turn metadata persistence replaces it.
pub const LEGACY_SESSION_AGENT_CLEAR_MARKER: &str = "agentty:clear-legacy-session-agent:v1";

/// Transactional turn-metadata payload persisted after one completed agent
/// turn.
///
/// Owns its fields so the persistence trait method stays lifetime-free. A
/// borrowed variant (`SessionTurnMetadata<'a>`) forced the persist method to
/// carry a generic lifetime, which `mockall::automock` drops in the generated
/// mock and newer `clippy` then rejects via `extra_unused_lifetimes`. Owning
/// the data is allocation-cheap on this once-per-turn path and keeps the trait
/// signature stable across toolchains.
pub struct SessionTurnMetadata {
    /// Content-free JSON report of an in-process harness turn, kept in
    /// `harness_turn_report` for later analysis; `None` for other agents.
    pub harness_turn_report: Option<String>,
    /// Session-scoped instruction bootstrap marker for app-server providers.
    pub instruction_conversation_id: Option<String>,
    /// Session model the harness turn report is recorded under.
    pub model: String,
    /// The directives an orchestrator turn sent and the outcomes its brief
    /// reported; `None` for every other turn.
    pub orchestrator: Option<crate::OrchestratorTurnRecord>,
    /// Persisted provider-native conversation identifier for future resumes.
    pub provider_conversation_id: Option<String>,
    /// Serialized clarification-question payload stored on the session row.
    pub questions_json: String,
    /// Review-comment operations committed with this completed turn.
    pub review_comment_resolutions: Vec<NewSessionReviewCommentResolution>,
    /// Usage of every model the completed turn used.
    pub usage: TurnUsage,
}

/// Borrowed values used to persist a newly created session with explicit
/// provider identity and reasoning configuration.
pub struct PersistedSessionCreation<'a> {
    /// Persisted agent provider kind for the session.
    pub agent: &'a str,
    /// Base branch or parent branch used for future worktree materialization.
    pub base_branch: &'a str,
    /// Stable session identifier.
    pub id: &'a str,
    /// Whether the row was created through explicit draft staging.
    pub is_draft: bool,
    /// Persisted model identifier for the session.
    pub model: &'a str,
    /// Owning project identifier.
    pub project_id: i64,
    /// Reasoning level captured from the project default at creation.
    pub reasoning_level: ReasoningLevel,
    /// Response style captured from the project default at creation.
    pub response_style: ResponseStyle,
    /// Response-speed preference captured for the session.
    pub speed_mode: SpeedMode,
    /// Initial lifecycle status string.
    pub status: &'a str,
}

/// Borrowed identifiers used to persist one forked session snapshot.
pub struct ForkSessionSnapshot<'a> {
    /// Stable id assigned to the newly forked session.
    pub new_session_id: &'a str,
    /// Stable id of the source session whose metadata and transcript are
    /// copied.
    pub source_session_id: &'a str,
    /// Initial lifecycle status for the forked session.
    pub status: &'a str,
}

/// One saved call from the latest completed focused review. Requests retain
/// discovery input and consolidation groups; answers retain discovered
/// candidates and group-local disposition indices and reasons.
#[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct SessionReviewAuditRow {
    /// Opaque saved call result, using the same encoding as retry checkpoints.
    pub answer: String,
    /// Input identity binding the review to its captured diff and history.
    pub generation: String,
    /// Full request key, including provider configuration and prompt input.
    pub request: String,
}

// Declare the shared columns once while preserving both flat public row
// contracts. Detail fields stay out of list rows and list-query allocations.
macro_rules! session_rows {
    (
        before_draft_attachments { $( $(#[$first_doc:meta])* pub $first:ident: $first_type:ty, )* }
        before_prompt { $( $(#[$before_doc:meta])* pub $before:ident: $before_type:ty, )* }
        before_questions { $( $(#[$between_doc:meta])* pub $between:ident: $between_type:ty, )* }
        remaining { $( $(#[$after_doc:meta])* pub $after:ident: $after_type:ty, )* }
    ) => {
        /// Row returned when loading a session from the `session` table.
        ///
        /// Includes normalized forge review-request metadata loaded through
        /// `session_review_request` when published for remote review.
        pub struct SessionRow {
            $( $(#[$first_doc])* pub $first: $first_type, )*
            /// Serialized staged draft attachments, when present.
            pub draft_attachments: Option<String>,
            $( $(#[$before_doc])* pub $before: $before_type, )*
            /// Initial or staged prompt text.
            pub prompt: String,
            $( $(#[$between_doc])* pub $between: $between_type, )*
            /// Serialized clarification-question payload, when present.
            pub questions: Option<String>,
            $( $(#[$after_doc])* pub $after: $after_type, )*
        }

        /// Lightweight row returned when loading session-list metadata.
        ///
        /// Omits transcript-scale fields (`draft_attachments`, `prompt`, and
        /// `questions`) so list refreshes scale with metadata rather than
        /// saved conversations.
        pub struct SessionListRow {
            $( $(#[$first_doc])* pub $first: $first_type, )*
            $( $(#[$before_doc])* pub $before: $before_type, )*
            $( $(#[$between_doc])* pub $between: $between_type, )*
            $( $(#[$after_doc])* pub $after: $after_type, )*
        }

        impl SessionListRow {
            /// Combines list metadata with separately loaded transcript detail.
            fn into_session_row(self, detail: SessionDetailRow) -> SessionRow {
                SessionRow {
                    $( $first: self.$first, )*
                    draft_attachments: detail.draft_attachments,
                    $( $before: self.$before, )*
                    prompt: detail.prompt,
                    $( $between: self.$between, )*
                    questions: detail.questions,
                    $( $after: self.$after, )*
                }
            }
        }

        impl From<SessionRow> for SessionListRow {
            fn from(row: SessionRow) -> Self {
                Self {
                    $( $first: row.$first, )*
                    $( $before: row.$before, )*
                    $( $between: row.$between, )*
                    $( $after: row.$after, )*
                }
            }
        }
    };
}

session_rows! {
    before_draft_attachments {
        /// Persisted added-line count from the latest diff stats refresh.
        pub added_lines: i64,
        /// Persisted agent provider kind selected for this session.
        pub agent: String,
        /// Base branch used to create the session worktree.
        pub base_branch: String,
        /// Session creation timestamp in Unix seconds.
        pub created_at: i64,
        /// Persisted deleted-line count from the latest diff stats refresh.
        pub deleted_lines: i64,
    }
    before_prompt {
        /// Whether retained archive storage contains a nonempty diff.
        pub has_archived_diff: bool,
        /// Whether the latest successful diff refresh returned content, or
        /// `None` when diff availability is unknown.
        pub has_diff: Option<bool>,
        /// Stable session identifier.
        pub id: String,
        /// Open active-work interval start timestamp, if any.
        pub in_progress_started_at: Option<i64>,
        /// Completed active-work duration in whole seconds.
        pub in_progress_total_seconds: i64,
        /// Whether the session is still an explicit draft.
        pub is_draft: bool,
        /// Persisted agent model identifier.
        pub model: String,
        /// Owning project identifier, when present.
        pub project_id: Option<i64>,
    }
    before_questions {
        /// Published upstream branch reference, when present.
        pub published_upstream_ref: Option<String>,
    }
    remaining {
        /// Persisted session-specific reasoning override, when present.
        pub reasoning_level_override: Option<String>,
        /// Persisted session response style.
        pub response_style: String,
        /// Joined forge review-request metadata, when present and complete.
        pub review_request: Option<SessionReviewRequestRow>,
        /// Persisted size bucket string.
        pub size: String,
        /// Persisted session response-speed preference.
        pub speed_mode: String,
        /// Persisted lifecycle status string.
        pub status: String,
        /// Optional display title.
        pub title: Option<String>,
        /// Last update timestamp in Unix seconds.
        pub updated_at: i64,
    }
}

/// Minimal provider/model row used to migrate active sessions across projects.
#[derive(sqlx::FromRow)]
pub struct SessionAgentModelRow {
    /// Persisted agent provider kind for this session.
    pub agent: String,
    /// Stable session identifier.
    pub id: String,
    /// Persisted agent model identifier.
    pub model: String,
    /// Persisted lifecycle status string.
    pub status: String,
}

/// Transcript-detail row loaded lazily for the session being viewed.
pub struct SessionDetailRow {
    /// Serialized staged draft attachments, when present.
    pub draft_attachments: Option<String>,
    /// Initial or staged prompt text.
    pub prompt: String,
    /// Serialized clarification-question payload, when present.
    pub questions: Option<String>,
}

/// Row returned when loading one persisted `session_message`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionMessageRow {
    /// Canonical transcript text for this message.
    pub content: String,
    /// Stable message-kind string.
    pub kind: String,
    /// Monotonic position within the owning session transcript.
    pub position: i64,
}

/// Row returned when hydrating persisted focused-review cache entries.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionFocusedReviewRow {
    /// Diff-content hash captured when the focused review was generated.
    pub diff_hash: String,
    /// Stable session identifier.
    pub session_id: String,
    /// Generated focused-review markdown text.
    pub text: String,
}

/// The addresses of a session's remote as the host recorded them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionRemote {
    /// The address the remote fetches from.
    pub fetch_url: String,
    /// The addresses a push goes to, in order; none holds a line break.
    pub push_urls: Vec<String>,
}

/// Session-focused persistence boundary used by app orchestration and tests.
#[async_trait]
pub trait SessionRepository: crate::SessionPreparationRepository + Send + Sync {
    /// Appends one typed transcript message and refreshes session ordering
    /// metadata.
    async fn append_session_message(
        &self,
        id: &str,
        kind: SessionMessageKind,
        content: &str,
    ) -> Result<(), DbError>;

    /// Sets `project_id` for sessions that do not yet reference a project.
    async fn backfill_session_project(&self, project_id: i64) -> Result<(), DbError>;

    /// Persists an automatic focused-review trigger when the session still
    /// exists and is eligible for a worker review.
    ///
    /// A review claimed but not finished stays unfinished, so its diff never
    /// becomes the baseline [`Self::load_session_review_diff_hash`] returns.
    async fn defer_session_focused_review(&self, id: &str) -> Result<bool, DbError>;

    /// Deletes a session row by identifier.
    async fn delete_session(&self, id: &str) -> Result<(), DbError>;

    /// Returns the persisted base branch for a session, when present.
    async fn get_session_base_branch(&self, id: &str) -> Result<Option<String>, DbError>;

    /// Returns the persisted app-server instruction bootstrap marker for a
    /// session, when present.
    async fn get_session_instruction_conversation_id(
        &self,
        id: &str,
    ) -> Result<Option<String>, DbError>;

    /// Returns the provider conversation identifier for a session, when
    /// present.
    async fn get_session_provider_conversation_id(
        &self,
        id: &str,
    ) -> Result<Option<String>, DbError>;

    /// Returns the usage checkpoint the session's latest continued turn
    /// reported, when present.
    async fn get_session_usage_checkpoint(&self, id: &str) -> Result<Option<String>, DbError>;

    /// Inserts a newly created draft-session row.
    async fn insert_draft_session(
        &self,
        id: &str,
        model: &str,
        base_branch: &str,
        status: &str,
        project_id: i64,
    ) -> Result<(), DbError>;

    /// Inserts a newly created session row.
    async fn insert_session(
        &self,
        id: &str,
        model: &str,
        base_branch: &str,
        status: &str,
        project_id: i64,
    ) -> Result<(), DbError>;

    /// Inserts a newly created session row with explicit provider identity.
    async fn insert_session_with_agent(
        &self,
        session: PersistedSessionCreation<'_>,
    ) -> Result<(), DbError>;

    /// Inserts a new session by snapshotting source metadata and ordered
    /// transcript messages while clearing source-specific runtime linkage.
    async fn fork_session_snapshot(&self, snapshot: ForkSessionSnapshot<'_>)
    -> Result<(), DbError>;

    /// Atomically snapshots a fork and its frozen workspace start commit.
    async fn reserve_fork_session_snapshot(
        &self,
        snapshot: ForkSessionSnapshot<'_>,
        start_ref: &str,
    ) -> Result<(), DbError>;

    /// Loads one complete persisted session row by stable identifier.
    async fn load_session(&self, session_id: &str) -> Result<Option<SessionRow>, DbError>;

    /// Loads provider/model metadata for every non-terminal session across
    /// projects.
    async fn load_active_session_agent_models(&self) -> Result<Vec<SessionAgentModelRow>, DbError>;

    /// Loads all sessions ordered by most recent update.
    async fn load_sessions(&self) -> Result<Vec<SessionRow>, DbError>;

    /// Loads lightweight session-list metadata ordered by most recent update
    /// for one project.
    async fn load_sessions_for_project(
        &self,
        project_id: i64,
    ) -> Result<Vec<SessionListRow>, DbError>;

    /// Loads all non-archived rows and the newest `archive_limit` archived
    /// rows.
    ///
    /// Returns whether any archived rows are omitted. The currently open detail
    /// session is retained even if it falls outside the archive window.
    async fn load_sessions_for_project_page(
        &self,
        project_id: i64,
        archive_limit: usize,
        detail_session_id: Option<String>,
    ) -> Result<(Vec<SessionListRow>, bool), DbError>;

    /// Counts all `Done` and `Canceled` sessions for one project, including
    /// archived rows outside the loaded page.
    async fn load_archived_session_count(&self, project_id: i64) -> Result<i64, DbError>;

    /// Loads transcript-scale detail for one session when it becomes active.
    async fn load_session_detail(
        &self,
        session_id: &str,
    ) -> Result<Option<SessionDetailRow>, DbError>;

    /// Loads the detail of every unstarted draft of one project that has
    /// staged a prompt, keyed by session identifier. The prompt stays the
    /// session's pending work until its first turn starts. A draft whose
    /// detail cannot be decoded is left out with a warning, so it never hides
    /// the project's other drafts.
    async fn load_staged_drafts(
        &self,
        project_id: i64,
    ) -> Result<Vec<(String, SessionDetailRow)>, DbError>;

    /// Loads ordered transcript messages for one session.
    async fn load_session_messages(
        &self,
        session_id: &str,
    ) -> Result<Vec<SessionMessageRow>, DbError>;

    /// Loads persisted focused-review cache rows for one project.
    async fn load_session_focused_reviews_for_project(
        &self,
        project_id: i64,
    ) -> Result<Vec<SessionFocusedReviewRow>, DbError>;

    /// Loads lightweight session metadata used for cheap change detection.
    ///
    /// Returns the session count across every project, which changes when any
    /// project creates or deletes a session, and the latest `updated_at` among
    /// `project_id` sessions, so updates elsewhere do not signal a change.
    async fn load_sessions_metadata(&self, project_id: i64) -> Result<(i64, i64), DbError>;

    /// Loads the project identifier associated with one session.
    async fn load_session_project_id(&self, session_id: &str) -> Result<Option<i64>, DbError>;

    /// Loads eligible worker sessions with a durable automatic focused-review
    /// trigger for one project.
    async fn load_pending_focused_review_session_ids(
        &self,
        project_id: i64,
    ) -> Result<Vec<String>, DbError>;

    /// Returns the persisted upstream reference for a published session
    /// branch, when present.
    async fn load_session_published_upstream_ref(
        &self,
        id: &str,
    ) -> Result<Option<String>, DbError>;

    /// Loads the persisted merged commit hash for one session, when present.
    async fn load_session_merged_commit_hash(
        &self,
        session_id: &str,
    ) -> Result<Option<String>, DbError>;

    /// Loads the immutable diff archived before session cleanup.
    async fn load_session_archived_diff(&self, session_id: &str)
    -> Result<Option<String>, DbError>;

    /// Loads the persisted session reasoning level.
    async fn load_session_reasoning_level(
        &self,
        session_id: &str,
    ) -> Result<ReasoningLevel, DbError>;

    /// Loads the persisted session response style.
    async fn load_session_response_style(&self, session_id: &str)
    -> Result<ResponseStyle, DbError>;

    /// Loads the persisted session response-speed preference.
    async fn load_session_speed_mode(&self, session_id: &str) -> Result<SpeedMode, DbError>;

    /// Returns `(created_at, updated_at)` timestamps for a session.
    async fn load_session_timestamps(
        &self,
        session_id: &str,
    ) -> Result<Option<(i64, i64)>, DbError>;

    /// Persists all canonical turn metadata for one completed agent turn in a
    /// single transaction.
    async fn persist_session_turn_metadata(
        &self,
        session_id: &str,
        turn_metadata: &SessionTurnMetadata,
    ) -> Result<(), DbError>;

    /// Marks persisted diff availability unknown while retaining the last
    /// known size and line counts.
    async fn mark_session_diff_unknown(&self, id: &str) -> Result<(), DbError>;

    /// Updates persisted diff-derived presence, size, and line-count fields
    /// for a session row.
    async fn update_session_diff_stats(
        &self,
        added_lines: u64,
        deleted_lines: u64,
        has_diff: bool,
        id: &str,
        size: &str,
    ) -> Result<(), DbError>;

    /// Updates the persisted app-server instruction bootstrap marker for a
    /// session.
    async fn update_session_instruction_conversation_id(
        &self,
        id: &str,
        provider_conversation_id: Option<String>,
    ) -> Result<(), DbError>;

    /// Updates the persisted model for a session.
    async fn update_session_model(&self, id: &str, model: &str) -> Result<(), DbError>;

    /// Updates the persisted agent provider and model for a session.
    async fn update_session_agent_model(
        &self,
        id: &str,
        agent: &str,
        model: &str,
    ) -> Result<(), DbError>;

    /// Atomically saves a selection, optional conversation reset, and optional
    /// project defaults. A failure preserves all previous values.
    async fn apply_session_agent_model(
        &self,
        id: &str,
        selection: AgentSelection,
        clear_conversation: bool,
        default_project_id: Option<i64>,
    ) -> Result<(), DbError>;

    /// Updates the persisted agent provider and model only while the session
    /// remains non-terminal, without changing its activity timestamp.
    async fn update_active_session_agent_model(
        &self,
        id: &str,
        agent: &str,
        model: &str,
    ) -> Result<(), DbError>;

    /// Clears the draft flag for a session row once its staged draft bundle
    /// starts the first live turn.
    async fn clear_session_draft_flag(&self, id: &str) -> Result<(), DbError>;

    /// Updates the persisted merged commit hash for a session row.
    async fn update_session_merged_commit_hash(
        &self,
        id: &str,
        merged_commit_hash: Option<String>,
    ) -> Result<(), DbError>;

    /// Persists or clears the immutable diff retained for archived sessions.
    ///
    /// A blank or whitespace-only diff is stored as `NULL`, so session loaders
    /// report its availability without reading the stored text.
    async fn update_session_archived_diff(
        &self,
        id: &str,
        archived_diff: Option<String>,
    ) -> Result<(), DbError>;

    /// Updates the saved prompt and serialized staged draft attachments for a
    /// session row as one atomic row mutation.
    async fn update_session_draft(
        &self,
        id: &str,
        prompt: &str,
        draft_attachments: Option<&str>,
    ) -> Result<(), DbError>;

    /// Updates or clears the serialized staged draft attachments for a session
    /// row.
    async fn update_session_draft_attachments(
        &self,
        id: &str,
        draft_attachments: Option<&str>,
    ) -> Result<(), DbError>;

    /// Updates the saved prompt for a session row.
    async fn update_session_prompt(&self, id: &str, prompt: &str) -> Result<(), DbError>;

    /// Updates the persisted provider conversation identifier for a session.
    async fn update_session_provider_conversation_id(
        &self,
        id: &str,
        provider_conversation_id: Option<String>,
    ) -> Result<(), DbError>;

    /// Updates the model clarification questions for a session row.
    async fn update_session_questions(&self, id: &str, questions: &str) -> Result<(), DbError>;

    /// Updates the persisted session reasoning level.
    async fn update_session_reasoning_level(
        &self,
        id: &str,
        reasoning_level: ReasoningLevel,
    ) -> Result<(), DbError>;

    /// Updates the persisted session response style.
    async fn update_session_response_style(
        &self,
        id: &str,
        response_style: ResponseStyle,
    ) -> Result<(), DbError>;

    /// Updates the persisted session response-speed preference.
    async fn update_session_speed_mode(
        &self,
        id: &str,
        speed_mode: SpeedMode,
    ) -> Result<(), DbError>;

    /// Records a successful push: the remote branch `published_upstream_ref`
    /// names now holds `published_commit`, which the session's next push
    /// expects there.
    async fn record_session_published_push(
        &self,
        id: &str,
        published_upstream_ref: &str,
        published_commit: &str,
    ) -> Result<(), DbError>;

    /// Loads the commit the session last pushed to its published branch, if
    /// it recorded one.
    async fn load_session_published_commit(&self, id: &str) -> Result<Option<String>, DbError>;

    /// Loads the common Git directory the host recorded for the session's
    /// repository, if it recorded one.
    async fn load_session_repository_common_dir(&self, id: &str)
    -> Result<Option<String>, DbError>;

    /// Records `common_dir` as the session's repository common Git
    /// directory unless one is recorded already, and returns the one the
    /// session holds afterwards: the first record stands.
    async fn record_session_repository_common_dir(
        &self,
        id: &str,
        common_dir: &str,
    ) -> Result<Option<String>, DbError>;

    /// Loads the remote addresses the host recorded for the session, if it
    /// recorded them.
    async fn load_session_remote(&self, id: &str) -> Result<Option<SessionRemote>, DbError>;

    /// Loads when the remote addresses recorded for the session were
    /// confirmed, in Unix seconds. `None` means they are unconfirmed, or
    /// that none are recorded.
    async fn load_session_remote_confirmed_at(&self, id: &str) -> Result<Option<i64>, DbError>;

    /// Records `remote` as the session's remote addresses unless they are
    /// recorded already, confirmed at `confirmed_at` when it is given, and
    /// returns the addresses the session holds afterwards: the first record
    /// stands.
    async fn record_session_remote(
        &self,
        id: &str,
        remote: &SessionRemote,
        confirmed_at: Option<i64>,
    ) -> Result<Option<SessionRemote>, DbError>;

    /// Confirms the session's recorded remote addresses at `confirmed_at`
    /// only while they still equal `expected`. Returns whether it did.
    async fn confirm_session_remote(
        &self,
        id: &str,
        expected: &SessionRemote,
        confirmed_at: i64,
    ) -> Result<bool, DbError>;

    /// Makes `shown` the confirmed remote of the session's project, at
    /// `confirmed_at`, and confirms it for the session, only while the
    /// session's recorded addresses still equal `shown` and the project's
    /// confirmed remote still equals `expected_project` (`None` for a project
    /// that has none), so a confirmation made from a stale prompt replaces
    /// nothing. Returns whether it did. In the same transaction, the
    /// project's other sessions that hold the same addresses unconfirmed are
    /// confirmed, and those that hold any other addresses and have published
    /// nothing take `shown`, see [`Self::session_has_published_work`]; a
    /// session that published keeps its own.
    async fn confirm_project_remote(
        &self,
        id: &str,
        (shown, expected_project): (&SessionRemote, Option<&SessionRemote>),
        confirmed_at: i64,
    ) -> Result<bool, DbError>;

    /// Gives the session the project's confirmed remote, confirmed at
    /// `confirmed_at`, only while the session's recorded addresses equal
    /// `expected.0` (`None` for a session that has none), the project's
    /// confirmed remote equals `expected.1`, and the session has published
    /// nothing. Returns whether it did.
    async fn adopt_project_remote(
        &self,
        id: &str,
        expected: (Option<&SessionRemote>, &SessionRemote),
        confirmed_at: i64,
    ) -> Result<bool, DbError>;

    /// Returns whether the session published anything to a remote: it holds
    /// a pushed branch, a review request, or a node pull request.
    async fn session_has_published_work(&self, id: &str) -> Result<bool, DbError>;

    /// Loads why the host recorded no remote for the session when it made
    /// the session's worktree, if it said so.
    async fn load_session_remote_unavailable(&self, id: &str) -> Result<Option<String>, DbError>;

    /// Records `reason` as why the session has no recorded remote, unless a
    /// remote is recorded already.
    async fn record_session_remote_unavailable(
        &self,
        id: &str,
        reason: &str,
    ) -> Result<(), DbError>;

    /// Updates the status for a session row and opens or closes the persisted
    /// cumulative active-work interval when crossing the `InProgress`
    /// boundary.
    async fn update_session_status_with_timing_at(
        &self,
        id: &str,
        status: &str,
        timestamp_seconds: i64,
    ) -> Result<(), DbError>;

    /// Updates or clears the persisted focused-review cache for a session.
    /// A `Ready` result with an active generation atomically archives call
    /// records before discarding checkpoints and closing that generation.
    /// Restoring cached `Ready` state without a generation and explicit clear
    /// (`None`) retain the latest completed audit. Clearing an unfinished
    /// (`Pending`) review also discards the diff baseline it claimed, so the
    /// next turn reviews that diff again. Failed persistence leaves the prior
    /// result, audit, and evidence intact.
    async fn update_session_focused_review(
        &self,
        id: &str,
        status: Option<FocusedReviewStatus>,
        diff_hash: Option<String>,
        text: Option<String>,
    ) -> Result<(), DbError>;

    /// Persists a generated review only while its invocation still owns the
    /// active generation. Returns `false` after invalidation or replacement.
    async fn update_session_focused_review_for_generation(
        &self,
        id: &str,
        request_id: &str,
        status: FocusedReviewStatus,
        diff_hash: Option<String>,
        text: Option<String>,
    ) -> Result<bool, DbError>;

    /// Activates one generation, preserving its checkpoints and atomically
    /// pruning superseded generations. Late writes from older callers are
    /// ignored. Hosts must serialize activation with review creation, before
    /// spawning background work; provider submissions must not reactivate it.
    /// Each invocation supplies a unique `request_id`, fencing old writers even
    /// when identical inputs are activated again after invalidation.
    async fn begin_review_generation(
        &self,
        id: &str,
        generation: &str,
        request_id: &str,
    ) -> Result<(), DbError>;

    /// Loads a successful call from an unchanged review generation.
    async fn load_review_fragment(
        &self,
        id: &str,
        generation: &str,
        request: &str,
    ) -> Result<Option<String>, DbError>;

    /// Loads the latest completed review's discovery and consolidation call
    /// records, ordered by request key. Partial retries, invalidation, and
    /// cache restoration leave them intact; completing the next active
    /// generation replaces them atomically.
    async fn load_completed_review_audit(
        &self,
        id: &str,
    ) -> Result<Vec<SessionReviewAuditRow>, DbError>;

    /// Saves evidence only while both its input generation and invocation
    /// remain active, including after an identical generation is restarted.
    async fn save_review_fragment(
        &self,
        id: &str,
        generation: &str,
        request_id: &str,
        request: &str,
        answer: &str,
    ) -> Result<(), DbError>;

    /// Explicitly discards resumable evidence for one generation.
    async fn clear_review_fragments(&self, id: &str, generation: &str) -> Result<(), DbError>;

    /// Loads the prior diff baseline independently of focused-review output.
    /// An unfinished generated review returns no baseline so restart recovery
    /// can regenerate it instead of treating it as an unchanged completed turn.
    async fn load_session_review_diff_hash(&self, id: &str) -> Result<Option<String>, DbError>;

    /// Persists the observed diff baseline, atomically claiming a pending
    /// focused review when `claim_review` is true. Callers must commit this
    /// claim before starting review generation.
    async fn update_session_review_diff_hash(
        &self,
        id: &str,
        diff_hash: &str,
        claim_review: bool,
    ) -> Result<(), DbError>;

    /// Updates the display title for a session row.
    async fn update_session_title(&self, id: &str, title: &str) -> Result<(), DbError>;

    /// Stores a fallback title that can be refined by a later substantive
    /// user prompt.
    async fn update_session_provisional_title(&self, id: &str, title: &str) -> Result<(), DbError>;

    /// Claims the next ordered title candidate for a session.
    ///
    /// When `requires_provisional_title` is true, no candidate is claimed
    /// after a generated or commit-derived title becomes authoritative.
    async fn begin_session_title_generation(
        &self,
        id: &str,
        requires_provisional_title: bool,
    ) -> Result<Option<i64>, DbError>;

    /// Applies one generated title unless a newer candidate or authoritative
    /// title has already been accepted.
    async fn update_session_title_for_generation(
        &self,
        id: &str,
        expected_generation: i64,
        title: &str,
    ) -> Result<bool, DbError>;

    /// Overrides the `created_at` timestamp for one session row.
    async fn update_session_created_at(&self, id: &str, created_at: i64) -> Result<(), DbError>;

    /// Overrides the `updated_at` timestamp for one session row.
    async fn update_session_updated_at(&self, id: &str, updated_at: i64) -> Result<(), DbError>;
}

/// `SQLite` implementation of [`SessionRepository`].
#[derive(Clone)]
pub(crate) struct SqliteSessionRepository(
    pub(super) SqlitePool,
    Arc<dyn TimestampSource>,
    SessionMessageStore,
    SessionSnapshotStore,
);

impl SqliteSessionRepository {
    /// Characters that make an archived diff blank, matching the `trim()` set
    /// used by migration `117_clear_blank_archived_diff.sql`.
    const ARCHIVED_DIFF_BLANK_CHARS: [char; 4] = ['\t', '\n', '\r', ' '];

    /// Creates a session repository backed by the provided pool.
    pub(crate) fn new(pool: SqlitePool, timestamp_source: Arc<dyn TimestampSource>) -> Self {
        Self(
            pool.clone(),
            Arc::clone(&timestamp_source),
            SessionMessageStore::new(pool.clone(), Arc::clone(&timestamp_source)),
            SessionSnapshotStore::new(pool, timestamp_source),
        )
    }

    /// Returns the shared persistence timestamp in Unix seconds.
    pub(super) fn now(&self) -> i64 {
        self.1.now_timestamp_seconds()
    }

    /// Inserts one newly created session row with explicit draft-mode
    /// persistence.
    pub(super) async fn insert_with_draft_mode<'executor>(
        executor: impl sqlx::Executor<'executor, Database = sqlx::Sqlite>,
        timestamp_seconds: i64,
        row: PersistedSessionCreation<'_>,
    ) -> Result<(), DbError> {
        let PersistedSessionCreation {
            agent,
            base_branch,
            id,
            is_draft,
            model,
            project_id,
            reasoning_level,
            response_style,
            speed_mode,
            status,
        } = row;
        status::validate_session(status)?;

        sqlx::query(
            r"
    INSERT INTO session (
        id,
        agent,
        model,
        base_branch,
        status,
        has_diff,
        is_draft,
        project_id,
        reasoning_level,
        response_style,
        speed_mode,
        prompt,
        created_at,
        updated_at
    )
    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
    ",
        )
        .bind(id)
        .bind(agent)
        .bind(model)
        .bind(base_branch)
        .bind(status)
        // Diff availability remains unknown until the worktree is refreshed.
        .bind(Option::<bool>::None)
        .bind(is_draft)
        .bind(project_id)
        .bind(reasoning_level.as_str())
        .bind(response_style.as_str())
        .bind(speed_mode.as_str())
        .bind("")
        .bind(timestamp_seconds)
        .bind(timestamp_seconds)
        .execute(executor)
        .await?;

        Ok(())
    }

    /// Replaces the completed audit only when completing an active generation.
    /// Restoring a cached Ready review preserves the previous audit.
    /// Keep whole call records so reduction indices remain scoped to the
    /// exact candidate group rather than a later merged suggestion list.
    async fn archive_review_fragments(
        transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        id: &str,
    ) -> Result<(), DbError> {
        sqlx::query(
            "DELETE FROM session_review_audit WHERE session_id = ? AND EXISTS (SELECT 1 FROM \
             session_review_generation WHERE session_id = ?)",
        )
        .bind(id)
        .bind(id)
        .execute(&mut **transaction)
        .await?;
        sqlx::query(
            "INSERT INTO session_review_audit (session_id, generation, request, answer) SELECT \
             fragment.session_id, fragment.generation, fragment.request, fragment.answer FROM \
             session_review_fragment AS fragment JOIN session_review_generation AS active ON \
             active.session_id = fragment.session_id AND active.generation = fragment.generation \
             WHERE fragment.session_id = ?",
        )
        .bind(id)
        .execute(&mut **transaction)
        .await?;

        Ok(())
    }

    /// Infers the provider for a model-only write.
    ///
    /// Catalog models resolve to their [`AgentModel::owner_kind`], so ids
    /// whose prefix names another provider family, such as Antigravity's
    /// `gpt-oss-120b`, still load back unchanged. Retired and unknown ids
    /// fall back to the provider their family prefix names, retaining
    /// Antigravity for `gemini-*` and unrecognized identifiers.
    fn persisted_agent_for_model(model: &str) -> String {
        let agent_kind = if let Ok(catalog_model) = model.parse::<AgentModel>() {
            catalog_model.owner_kind()
        } else if model.starts_with("claude-") {
            AgentKind::Claude
        } else if model.starts_with("gpt-") {
            AgentKind::Codex
        } else {
            AgentKind::Antigravity
        };

        agent_kind.to_string()
    }
}

#[async_trait]
impl SessionRepository for SqliteSessionRepository {
    async fn append_session_message(
        &self,
        id: &str,
        kind: SessionMessageKind,
        content: &str,
    ) -> Result<(), DbError> {
        self.2.append(id, kind, content).await
    }

    async fn backfill_session_project(&self, project_id: i64) -> Result<(), DbError> {
        let now = self.now();

        sqlx::query!(
            r"
UPDATE session
SET project_id = ?,
    updated_at = ?
WHERE project_id IS NULL
",
            project_id,
            now
        )
        .execute(&self.0)
        .await?;

        Ok(())
    }

    async fn defer_session_focused_review(&self, id: &str) -> Result<bool, DbError> {
        let now = self.now();
        let result = sqlx::query!(
            r#"
UPDATE session
SET focused_review_diff_hash = CASE
        WHEN focused_review_status = 'Pending' THEN focused_review_diff_hash
    END,
    focused_review_status = 'Pending',
    focused_review_text = NULL,
    updated_at = ?
WHERE id = ?
  AND status IN ('InProgress', 'Review', 'AgentReview', 'Watching')
"#,
            now,
            id
        )
        .execute(&self.0)
        .await?;

        Ok(result.rows_affected() > 0)
    }

    async fn delete_session(&self, id: &str) -> Result<(), DbError> {
        sqlx::query!(
            r"
DELETE FROM session
WHERE id = ?
",
            id
        )
        .execute(&self.0)
        .await?;

        Ok(())
    }

    async fn get_session_base_branch(&self, id: &str) -> Result<Option<String>, DbError> {
        let row = sqlx::query_as!(
            RequiredStringValueRow,
            r#"
SELECT base_branch AS "value!: _"
FROM session
WHERE id = ?
"#,
            id
        )
        .fetch_optional(&self.0)
        .await?;

        Ok(row.map(|row| row.value))
    }

    async fn get_session_instruction_conversation_id(
        &self,
        id: &str,
    ) -> Result<Option<String>, DbError> {
        let row = sqlx::query_as!(
            SessionInstructionStateRow,
            r"
SELECT app_server_instruction_provider_conversation_id
FROM session
WHERE id = ?
",
            id
        )
        .fetch_optional(&self.0)
        .await?;

        Ok(row.and_then(SessionInstructionStateRow::into_instruction_conversation_id))
    }

    async fn get_session_provider_conversation_id(
        &self,
        id: &str,
    ) -> Result<Option<String>, DbError> {
        let value = sqlx::query_scalar!(
            r"SELECT provider_conversation_id FROM session WHERE id = ?",
            id
        )
        .fetch_optional(&self.0)
        .await?
        .flatten();

        Ok(value)
    }

    async fn get_session_usage_checkpoint(&self, id: &str) -> Result<Option<String>, DbError> {
        let value = sqlx::query_scalar!(r"SELECT usage_checkpoint FROM session WHERE id = ?", id)
            .fetch_optional(&self.0)
            .await?
            .flatten();

        Ok(value)
    }

    async fn insert_draft_session(
        &self,
        id: &str,
        model: &str,
        base_branch: &str,
        status: &str,
        project_id: i64,
    ) -> Result<(), DbError> {
        let agent = Self::persisted_agent_for_model(model);

        Self::insert_with_draft_mode(
            &self.0,
            self.now(),
            PersistedSessionCreation {
                agent: &agent,
                base_branch,
                id,
                is_draft: true,
                model,
                project_id,
                reasoning_level: ReasoningLevel::default(),
                response_style: ResponseStyle::default(),
                speed_mode: SpeedMode::Normal,
                status,
            },
        )
        .await
    }

    async fn insert_session(
        &self,
        id: &str,
        model: &str,
        base_branch: &str,
        status: &str,
        project_id: i64,
    ) -> Result<(), DbError> {
        let agent = Self::persisted_agent_for_model(model);

        Self::insert_with_draft_mode(
            &self.0,
            self.now(),
            PersistedSessionCreation {
                agent: &agent,
                base_branch,
                id,
                is_draft: false,
                model,
                project_id,
                reasoning_level: ReasoningLevel::default(),
                response_style: ResponseStyle::default(),
                speed_mode: SpeedMode::Normal,
                status,
            },
        )
        .await
    }

    async fn insert_session_with_agent(
        &self,
        session: PersistedSessionCreation<'_>,
    ) -> Result<(), DbError> {
        let PersistedSessionCreation {
            agent,
            base_branch,
            id,
            is_draft,
            model,
            project_id,
            reasoning_level,
            response_style,
            speed_mode,
            status,
        } = session;

        Self::insert_with_draft_mode(
            &self.0,
            self.now(),
            PersistedSessionCreation {
                agent,
                base_branch,
                id,
                is_draft,
                model,
                project_id,
                reasoning_level,
                response_style,
                speed_mode,
                status,
            },
        )
        .await
    }

    async fn fork_session_snapshot(
        &self,
        snapshot: ForkSessionSnapshot<'_>,
    ) -> Result<(), DbError> {
        self.3.fork(snapshot, None).await
    }

    async fn reserve_fork_session_snapshot(
        &self,
        snapshot: ForkSessionSnapshot<'_>,
        start_ref: &str,
    ) -> Result<(), DbError> {
        self.3.fork(snapshot, Some(start_ref)).await
    }

    async fn load_session(&self, session_id: &str) -> Result<Option<SessionRow>, DbError> {
        let row = sqlx::query_as::<_, SessionJoinRow>(
            r"
SELECT session.base_branch AS base_branch,
       session.added_lines AS added_lines,
       session.agent AS agent,
       session.created_at AS created_at,
       session.deleted_lines AS deleted_lines,
       session.draft_attachments,
       session.archived_diff IS NOT NULL AS has_archived_diff,
       session.has_diff AS has_diff,
       session.id AS id,
       session.in_progress_started_at,
       session.in_progress_total_seconds AS in_progress_total_seconds,
       session.is_draft AS is_draft,
       session.model AS model,
       session.project_id,
       session.prompt AS prompt,
       session.reasoning_level AS reasoning_level_override,
       session.response_style AS response_style,
       session.speed_mode AS speed_mode,
       session.published_upstream_ref,
       session.questions,
       session_review_request.display_id AS review_request_display_id,
       session_review_request.forge_kind AS review_request_forge_kind,
       session_review_request.last_refreshed_at AS review_request_last_refreshed_at,
       session_review_request.source_branch AS review_request_source_branch,
       session_review_request.state AS review_request_state,
       session_review_request.status_summary AS review_request_status_summary,
       session_review_request.target_branch AS review_request_target_branch,
       session_review_request.title AS review_request_title,
       session_review_request.web_url AS review_request_web_url,
       session.size AS size,
       session.status AS status,
       session.title,
       session.updated_at AS updated_at
FROM session
LEFT JOIN session_review_request
ON session_review_request.session_id = session.id
WHERE session.id = ?
",
        )
        .bind(session_id)
        .fetch_optional(&self.0)
        .await?;

        let row = row.map(SessionJoinRow::into_session_row);
        if let Some(row) = &row {
            status::validate_session(&row.status)?;
        }

        Ok(row)
    }

    async fn load_active_session_agent_models(&self) -> Result<Vec<SessionAgentModelRow>, DbError> {
        let rows = sqlx::query_as::<_, SessionAgentModelRow>(
            r"
SELECT agent,
       id,
       model,
       status
FROM session
WHERE status NOT IN ('Merged', 'Done', 'Canceled')
ORDER BY id
",
        )
        .fetch_all(&self.0)
        .await?;

        Ok(rows)
    }

    async fn load_sessions(&self) -> Result<Vec<SessionRow>, DbError> {
        let rows = sqlx::query_as!(
            SessionJoinRow,
            r#"
SELECT session.base_branch AS base_branch,
       session.added_lines AS added_lines,
       session.agent AS agent,
       session.created_at AS created_at,
       session.deleted_lines AS deleted_lines,
       session.draft_attachments,
       session.archived_diff IS NOT NULL AS "has_archived_diff!: bool",
       session.has_diff AS "has_diff: bool",
       session.id AS id,
       session.in_progress_started_at,
       session.in_progress_total_seconds AS in_progress_total_seconds,
       session.is_draft AS "is_draft: bool",
       session.model AS model,
       session.project_id,
       session.prompt AS prompt,
       session.reasoning_level AS reasoning_level_override,
       session.response_style AS response_style,
       session.speed_mode AS speed_mode,
       session.published_upstream_ref,
       session.questions,
       session_review_request.display_id AS review_request_display_id,
       session_review_request.forge_kind AS review_request_forge_kind,
       session_review_request.last_refreshed_at AS review_request_last_refreshed_at,
       session_review_request.source_branch AS review_request_source_branch,
       session_review_request.state AS review_request_state,
       session_review_request.status_summary AS review_request_status_summary,
       session_review_request.target_branch AS review_request_target_branch,
       session_review_request.title AS review_request_title,
       session_review_request.web_url AS review_request_web_url,
       session.size AS size,
       session.status AS status,
       session.title,
       session.updated_at AS updated_at
FROM session
LEFT JOIN session_review_request
ON session_review_request.session_id = session.id
ORDER BY session.updated_at DESC, session.created_at DESC, session.id
"#
        )
        .fetch_all(&self.0)
        .await?;

        let rows = rows
            .into_iter()
            .filter(SessionJoinRow::has_loadable_status)
            .map(SessionJoinRow::into_session_row)
            .collect::<Vec<_>>();

        Ok(rows)
    }

    async fn load_sessions_for_project(
        &self,
        project_id: i64,
    ) -> Result<Vec<SessionListRow>, DbError> {
        let rows = sqlx::query_as!(
            SessionJoinRow,
            r#"
SELECT session.base_branch AS base_branch,
       session.added_lines AS added_lines,
       session.agent AS agent,
       session.created_at AS created_at,
       session.deleted_lines AS deleted_lines,
       NULL AS "draft_attachments: String",
       session.archived_diff IS NOT NULL AS "has_archived_diff!: bool",
       session.has_diff AS "has_diff: bool",
       session.id AS id,
       session.in_progress_started_at,
       session.in_progress_total_seconds AS in_progress_total_seconds,
       session.is_draft AS "is_draft: bool",
       session.model AS model,
       session.project_id,
       '' AS "prompt!: String",
       session.reasoning_level AS reasoning_level_override,
       session.response_style AS response_style,
       session.speed_mode AS speed_mode,
       session.published_upstream_ref,
       NULL AS "questions: String",
       session_review_request.display_id AS review_request_display_id,
       session_review_request.forge_kind AS review_request_forge_kind,
       session_review_request.last_refreshed_at AS review_request_last_refreshed_at,
       session_review_request.source_branch AS review_request_source_branch,
       session_review_request.state AS review_request_state,
       session_review_request.status_summary AS review_request_status_summary,
       session_review_request.target_branch AS review_request_target_branch,
       session_review_request.title AS review_request_title,
       session_review_request.web_url AS review_request_web_url,
       session.size AS size,
       session.status AS status,
       session.title,
       session.updated_at AS updated_at
FROM session
LEFT JOIN session_review_request
ON session_review_request.session_id = session.id
WHERE session.project_id = ?
ORDER BY session.updated_at DESC, session.created_at DESC, session.id
"#,
            project_id
        )
        .fetch_all(&self.0)
        .await?;

        let rows = rows
            .into_iter()
            .filter(SessionJoinRow::has_loadable_status)
            .map(SessionJoinRow::into_session_list_row)
            .collect::<Vec<_>>();

        Ok(rows)
    }

    async fn load_sessions_for_project_page(
        &self,
        project_id: i64,
        archive_limit: usize,
        detail_session_id: Option<String>,
    ) -> Result<(Vec<SessionListRow>, bool), DbError> {
        // A pinned archive can occupy the first lookahead row.
        let lookahead = 1 + usize::from(detail_session_id.is_some());
        let fetch_limit =
            i64::try_from(archive_limit.saturating_add(lookahead)).unwrap_or(i64::MAX);
        let rows = sqlx::query_as::<_, SessionJoinRow>(
            r"WITH archived AS (
    SELECT id FROM session
    WHERE project_id = ?1 AND status IN ('Done', 'Canceled')
    ORDER BY updated_at DESC, created_at DESC, id
    LIMIT ?2
)
SELECT session.base_branch AS base_branch,
       session.added_lines AS added_lines,
       session.agent AS agent,
       session.created_at AS created_at,
       session.deleted_lines AS deleted_lines,
       NULL AS draft_attachments,
       session.archived_diff IS NOT NULL AS has_archived_diff,
       session.has_diff AS has_diff,
       session.id AS id,
       session.in_progress_started_at,
       session.in_progress_total_seconds AS in_progress_total_seconds,
       session.is_draft AS is_draft,
       session.model AS model,
       session.project_id,
       '' AS prompt,
       session.reasoning_level AS reasoning_level_override,
       session.response_style AS response_style,
       session.speed_mode AS speed_mode,
       session.published_upstream_ref,
       NULL AS questions,
       session_review_request.display_id AS review_request_display_id,
       session_review_request.forge_kind AS review_request_forge_kind,
       session_review_request.last_refreshed_at AS review_request_last_refreshed_at,
       session_review_request.source_branch AS review_request_source_branch,
       session_review_request.state AS review_request_state,
       session_review_request.status_summary AS review_request_status_summary,
       session_review_request.target_branch AS review_request_target_branch,
       session_review_request.title AS review_request_title,
       session_review_request.web_url AS review_request_web_url,
       session.size AS size,
       session.status AS status,
       session.title,
       session.updated_at AS updated_at
FROM session
LEFT JOIN session_review_request
ON session_review_request.session_id = session.id
WHERE session.project_id = ?1
  AND (session.status NOT IN ('Done', 'Canceled')
       OR session.id IN (SELECT id FROM archived)
       OR session.id = ?3)
ORDER BY session.updated_at DESC, session.created_at DESC, session.id
",
        )
        .bind(project_id)
        .bind(fetch_limit)
        .bind(&detail_session_id)
        .fetch_all(&self.0)
        .await?;
        let mut archive_count = 0;
        let mut has_more_archived_sessions = false;
        let rows = rows
            .into_iter()
            .filter(SessionJoinRow::has_loadable_status)
            .filter(|row| {
                if matches!(row.status.as_str(), "Done" | "Canceled") {
                    archive_count += 1;

                    if archive_count > archive_limit
                        && detail_session_id.as_deref() != Some(row.id.as_str())
                    {
                        has_more_archived_sessions = true;

                        return false;
                    }
                }

                true
            })
            .map(SessionJoinRow::into_session_list_row)
            .collect();

        Ok((rows, has_more_archived_sessions))
    }

    async fn load_archived_session_count(&self, project_id: i64) -> Result<i64, DbError> {
        let count = sqlx::query_scalar(
            "SELECT COUNT(*) FROM session WHERE project_id = ? AND status IN ('Done', 'Canceled')",
        )
        .bind(project_id)
        .fetch_one(&self.0)
        .await?;

        Ok(count)
    }

    async fn load_session_detail(
        &self,
        session_id: &str,
    ) -> Result<Option<SessionDetailRow>, DbError> {
        let row = sqlx::query_as!(
            SessionDetailRow,
            r"
SELECT draft_attachments,
       prompt,
       questions
FROM session
WHERE id = ?
",
            session_id
        )
        .fetch_optional(&self.0)
        .await?;

        Ok(row)
    }

    async fn load_staged_drafts(
        &self,
        project_id: i64,
    ) -> Result<Vec<(String, SessionDetailRow)>, DbError> {
        let rows = sqlx::query(
            r"
SELECT id,
       draft_attachments,
       prompt,
       questions
FROM session
WHERE project_id = ?
  AND is_draft = 1
  AND status = 'Draft'
  AND prompt != ''
",
        )
        .bind(project_id)
        .fetch_all(&self.0)
        .await?;

        let mut staged_drafts = Vec::with_capacity(rows.len());
        for row in &rows {
            match <(String, Option<String>, String, Option<String>)>::from_row(row) {
                Ok((id, draft_attachments, prompt, questions)) => staged_drafts.push((
                    id,
                    SessionDetailRow {
                        draft_attachments,
                        prompt,
                        questions,
                    },
                )),
                Err(error) => warn!(%error, "a staged draft could not be read"),
            }
        }

        Ok(staged_drafts)
    }

    async fn load_session_messages(
        &self,
        session_id: &str,
    ) -> Result<Vec<SessionMessageRow>, DbError> {
        let rows = sqlx::query_as!(
            SessionMessageRow,
            r"
SELECT content,
       kind,
       position
FROM session_message
WHERE session_id = ?
ORDER BY position, id
",
            session_id
        )
        .fetch_all(&self.0)
        .await?;

        Ok(rows)
    }

    async fn load_session_focused_reviews_for_project(
        &self,
        project_id: i64,
    ) -> Result<Vec<SessionFocusedReviewRow>, DbError> {
        let rows = sqlx::query_as!(
            SessionFocusedReviewRow,
            r#"
SELECT id AS session_id,
       focused_review_diff_hash AS "diff_hash!: String",
       focused_review_text AS "text!: String"
FROM session
WHERE project_id = ?
  AND focused_review_diff_hash IS NOT NULL
  AND focused_review_text IS NOT NULL
  AND focused_review_text <> ''
ORDER BY updated_at DESC, id
"#,
            project_id
        )
        .fetch_all(&self.0)
        .await?;

        Ok(rows)
    }

    async fn load_sessions_metadata(&self, project_id: i64) -> Result<(i64, i64), DbError> {
        let row = sqlx::query_as!(
            SessionStatsMetadataRow,
            r#"
SELECT (SELECT COUNT(*) FROM session) AS "session_count!: _",
       COALESCE(
           (
               SELECT updated_at
               FROM session
               WHERE project_id = ?
               ORDER BY updated_at DESC, created_at DESC, id
               LIMIT 1
           ),
           0
       ) AS "max_updated_at!: _"
"#,
            project_id
        )
        .fetch_one(&self.0)
        .await?;

        Ok((row.session_count, row.max_updated_at))
    }

    async fn load_session_project_id(&self, session_id: &str) -> Result<Option<i64>, DbError> {
        let row = sqlx::query_as!(
            OptionalI64ValueRow,
            r#"
SELECT project_id AS "value: _"
FROM session
WHERE id = ?
"#,
            session_id
        )
        .fetch_optional(&self.0)
        .await?;

        Ok(row.and_then(|row| row.value))
    }

    async fn load_pending_focused_review_session_ids(
        &self,
        project_id: i64,
    ) -> Result<Vec<String>, DbError> {
        let session_ids = sqlx::query_scalar!(
            r#"
SELECT id
FROM session
WHERE project_id = ?
  AND focused_review_status = 'Pending'
  AND status IN ('Review', 'AgentReview', 'Watching')
ORDER BY updated_at DESC, id
"#,
            project_id
        )
        .fetch_all(&self.0)
        .await?;

        Ok(session_ids)
    }

    async fn load_session_published_upstream_ref(
        &self,
        id: &str,
    ) -> Result<Option<String>, DbError> {
        let value = sqlx::query_scalar!(
            r"SELECT published_upstream_ref FROM session WHERE id = ?",
            id
        )
        .fetch_optional(&self.0)
        .await?
        .flatten();

        Ok(value)
    }

    async fn load_session_merged_commit_hash(
        &self,
        session_id: &str,
    ) -> Result<Option<String>, DbError> {
        let row = sqlx::query_scalar!(
            r"
SELECT merged_commit_hash
FROM session
WHERE id = ?
",
            session_id
        )
        .fetch_optional(&self.0)
        .await?;

        Ok(row.flatten())
    }

    async fn load_session_archived_diff(
        &self,
        session_id: &str,
    ) -> Result<Option<String>, DbError> {
        let row = sqlx::query_scalar!(
            r"
SELECT archived_diff
FROM session
WHERE id = ?
",
            session_id
        )
        .fetch_optional(&self.0)
        .await?;

        Ok(row.flatten())
    }

    async fn load_session_reasoning_level(
        &self,
        session_id: &str,
    ) -> Result<ReasoningLevel, DbError> {
        let value = sqlx::query_scalar!(
            r"SELECT reasoning_level FROM session WHERE id = ?",
            session_id
        )
        .fetch_optional(&self.0)
        .await?
        .flatten();

        Ok(value
            .and_then(|value| value.parse::<ReasoningLevel>().ok())
            .unwrap_or_default())
    }

    async fn load_session_response_style(
        &self,
        session_id: &str,
    ) -> Result<ResponseStyle, DbError> {
        let value = sqlx::query_scalar!(
            r"SELECT response_style FROM session WHERE id = ?",
            session_id
        )
        .fetch_optional(&self.0)
        .await?;

        Ok(value
            .and_then(|value| value.parse::<ResponseStyle>().ok())
            .unwrap_or_default())
    }

    async fn load_session_speed_mode(&self, session_id: &str) -> Result<SpeedMode, DbError> {
        let value = sqlx::query_scalar!(r"SELECT speed_mode FROM session WHERE id = ?", session_id)
            .fetch_optional(&self.0)
            .await?;

        Ok(value
            .and_then(|value| value.parse::<SpeedMode>().ok())
            .unwrap_or_default())
    }

    async fn load_session_timestamps(
        &self,
        session_id: &str,
    ) -> Result<Option<(i64, i64)>, DbError> {
        let row = sqlx::query_as!(
            SessionTimestampsRow,
            r#"
SELECT created_at, updated_at
FROM session
WHERE id = ?
            "#,
            session_id
        )
        .fetch_optional(&self.0)
        .await?;

        Ok(row.map(|row| (row.created_at, row.updated_at)))
    }

    async fn persist_session_turn_metadata(
        &self,
        session_id: &str,
        turn_metadata: &SessionTurnMetadata,
    ) -> Result<(), DbError> {
        let now = self.now();
        let mut transaction = begin_write(&self.0, "persist session turn metadata").await?;

        let session_update = sqlx::query!(
            r"
UPDATE session
SET questions = ?,
    provider_conversation_id = ?,
    app_server_instruction_provider_conversation_id = ?,
    updated_at = ?
WHERE id = ?
",
            turn_metadata.questions_json.as_str(),
            turn_metadata.provider_conversation_id.as_deref(),
            turn_metadata.instruction_conversation_id.as_deref(),
            now,
            session_id
        )
        .execute(&mut *transaction)
        .await?;
        if session_update.rows_affected() != 1 {
            return Err(sqlx::Error::RowNotFound.into());
        }

        persist_turn_usage(
            &mut transaction,
            session_id,
            UsagePurpose::Turn,
            now,
            &turn_metadata.usage,
        )
        .await?;
        persist_harness_turn_report(
            &mut transaction,
            session_id,
            turn_metadata.model.as_str(),
            now,
            turn_metadata.harness_turn_report.as_deref(),
        )
        .await?;

        insert_review_comment_resolutions(
            &mut transaction,
            session_id,
            &turn_metadata.review_comment_resolutions,
        )
        .await?;
        if let Some(record) = &turn_metadata.orchestrator {
            crate::session_orchestration::record_orchestrator_turn(
                &mut transaction,
                session_id,
                record,
                now,
            )
            .await?;
        }

        transaction.commit().await?;

        Ok(())
    }

    async fn update_session_diff_stats(
        &self,
        added_lines: u64,
        deleted_lines: u64,
        has_diff: bool,
        id: &str,
        size: &str,
    ) -> Result<(), DbError> {
        let now = self.now();

        sqlx::query!(
            r"
UPDATE session
SET added_lines = ?,
    deleted_lines = ?,
    has_diff = ?,
    size = ?,
    updated_at = ?
WHERE id = ?
  AND (
      added_lines <> ?
      OR deleted_lines <> ?
      OR has_diff IS NOT ?
      OR size <> ?
  )
",
            added_lines.cast_signed(),
            deleted_lines.cast_signed(),
            has_diff,
            size,
            now,
            id,
            added_lines.cast_signed(),
            deleted_lines.cast_signed(),
            has_diff,
            size
        )
        .execute(&self.0)
        .await?;

        Ok(())
    }

    async fn mark_session_diff_unknown(&self, id: &str) -> Result<(), DbError> {
        let now = self.now();

        sqlx::query!(
            r"
UPDATE session
SET has_diff = NULL,
    updated_at = ?
WHERE id = ?
  AND has_diff IS NOT NULL
",
            now,
            id
        )
        .execute(&self.0)
        .await?;

        Ok(())
    }

    async fn update_session_instruction_conversation_id(
        &self,
        id: &str,
        provider_conversation_id: Option<String>,
    ) -> Result<(), DbError> {
        let now = self.now();

        sqlx::query!(
            r"
UPDATE session
SET app_server_instruction_provider_conversation_id = ?,
    updated_at = ?
WHERE id = ?
",
            provider_conversation_id.as_deref(),
            now,
            id
        )
        .execute(&self.0)
        .await?;

        Ok(())
    }

    async fn update_session_model(&self, id: &str, model: &str) -> Result<(), DbError> {
        let agent = Self::persisted_agent_for_model(model);
        let now = self.now();

        sqlx::query!(
            r"
UPDATE session
SET agent = ?,
    model = ?,
    updated_at = ?
WHERE id = ?
",
            agent,
            model,
            now,
            id
        )
        .execute(&self.0)
        .await?;

        Ok(())
    }

    async fn update_session_agent_model(
        &self,
        id: &str,
        agent: &str,
        model: &str,
    ) -> Result<(), DbError> {
        let now = self.now();

        sqlx::query!(
            r"
UPDATE session
SET agent = ?,
    model = ?,
    updated_at = ?
WHERE id = ?
",
            agent,
            model,
            now,
            id
        )
        .execute(&self.0)
        .await?;

        Ok(())
    }

    async fn apply_session_agent_model(
        &self,
        id: &str,
        selection: AgentSelection,
        clear_conversation: bool,
        default_project_id: Option<i64>,
    ) -> Result<(), DbError> {
        let agent = selection.kind().to_string();
        let model = selection.model().as_str();
        let now = self.now();
        let mut transaction = begin_write(&self.0, "apply session agent model").await?;
        sqlx::query!(
            r"
UPDATE session
SET agent = ?,
    model = ?,
    updated_at = ?
WHERE id = ?
",
            agent,
            model,
            now,
            id
        )
        .execute(&mut *transaction)
        .await?;
        if clear_conversation {
            let conversation: Option<&str> = None;
            sqlx::query!(
                r"
UPDATE session
SET provider_conversation_id = ?,
    updated_at = ?
WHERE id = ?
",
                conversation,
                now,
                id
            )
            .execute(&mut *transaction)
            .await?;
            sqlx::query!(
                r"
UPDATE session
SET app_server_instruction_provider_conversation_id = ?,
    updated_at = ?
WHERE id = ?
",
                conversation,
                now,
                id
            )
            .execute(&mut *transaction)
            .await?;
        }
        if let Some(project_id) = default_project_id {
            for (name, value) in [
                (SettingName::DefaultSmartAgent, selection.kind().name()),
                (SettingName::DefaultSmartModel, model),
            ] {
                sqlx::query!(
                    r"
INSERT INTO project_setting (project_id, name, value)
VALUES (?, ?, ?)
ON CONFLICT(project_id, name) DO UPDATE
SET value = excluded.value
",
                    project_id,
                    name.as_str(),
                    value
                )
                .execute(&mut *transaction)
                .await?;
            }
        }
        transaction.commit().await?;

        Ok(())
    }

    async fn update_active_session_agent_model(
        &self,
        id: &str,
        agent: &str,
        model: &str,
    ) -> Result<(), DbError> {
        sqlx::query!(
            r"
UPDATE session
SET agent = ?,
    model = ?
WHERE id = ?
  AND status NOT IN ('Merged', 'Done', 'Canceled')
",
            agent,
            model,
            id
        )
        .execute(&self.0)
        .await?;

        Ok(())
    }

    async fn clear_session_draft_flag(&self, id: &str) -> Result<(), DbError> {
        let now = self.now();

        sqlx::query!(
            r"
UPDATE session
SET is_draft = 0,
    updated_at = ?
WHERE id = ?
",
            now,
            id
        )
        .execute(&self.0)
        .await?;

        Ok(())
    }

    async fn update_session_merged_commit_hash(
        &self,
        id: &str,
        merged_commit_hash: Option<String>,
    ) -> Result<(), DbError> {
        let now = self.now();

        sqlx::query!(
            r"
UPDATE session
SET merged_commit_hash = ?,
    updated_at = ?
WHERE id = ?
",
            merged_commit_hash.as_deref(),
            now,
            id
        )
        .execute(&self.0)
        .await?;

        Ok(())
    }

    async fn update_session_archived_diff(
        &self,
        id: &str,
        archived_diff: Option<String>,
    ) -> Result<(), DbError> {
        let now = self.now();
        let archived_diff = archived_diff.filter(|diff| {
            !diff
                .trim_matches(Self::ARCHIVED_DIFF_BLANK_CHARS)
                .is_empty()
        });

        sqlx::query!(
            r"
UPDATE session
SET archived_diff = ?,
    updated_at = ?
WHERE id = ?
",
            archived_diff.as_deref(),
            now,
            id
        )
        .execute(&self.0)
        .await?;

        Ok(())
    }

    async fn update_session_draft(
        &self,
        id: &str,
        prompt: &str,
        draft_attachments: Option<&str>,
    ) -> Result<(), DbError> {
        let now = self.now();

        sqlx::query!(
            r"
UPDATE session
SET prompt = ?,
    draft_attachments = ?,
    updated_at = ?
WHERE id = ?
",
            prompt,
            draft_attachments,
            now,
            id
        )
        .execute(&self.0)
        .await?;

        Ok(())
    }

    async fn update_session_draft_attachments(
        &self,
        id: &str,
        draft_attachments: Option<&str>,
    ) -> Result<(), DbError> {
        let now = self.now();

        sqlx::query!(
            r"
UPDATE session
SET draft_attachments = ?,
    updated_at = ?
WHERE id = ?
",
            draft_attachments,
            now,
            id
        )
        .execute(&self.0)
        .await?;

        Ok(())
    }

    async fn update_session_prompt(&self, id: &str, prompt: &str) -> Result<(), DbError> {
        let now = self.now();

        sqlx::query!(
            r"
UPDATE session
SET prompt = ?,
    updated_at = ?
WHERE id = ?
",
            prompt,
            now,
            id
        )
        .execute(&self.0)
        .await?;

        Ok(())
    }

    async fn update_session_provider_conversation_id(
        &self,
        id: &str,
        provider_conversation_id: Option<String>,
    ) -> Result<(), DbError> {
        let now = self.now();

        sqlx::query!(
            r"
UPDATE session
SET provider_conversation_id = ?,
    updated_at = ?
WHERE id = ?
",
            provider_conversation_id.as_deref(),
            now,
            id
        )
        .execute(&self.0)
        .await?;

        Ok(())
    }

    async fn update_session_questions(&self, id: &str, questions: &str) -> Result<(), DbError> {
        let now = self.now();

        sqlx::query!(
            r"
UPDATE session
SET questions = ?,
    updated_at = ?
WHERE id = ?
",
            questions,
            now,
            id
        )
        .execute(&self.0)
        .await?;

        Ok(())
    }

    async fn update_session_reasoning_level(
        &self,
        id: &str,
        reasoning_level: ReasoningLevel,
    ) -> Result<(), DbError> {
        let now = self.now();

        sqlx::query!(
            r#"
UPDATE session
SET reasoning_level = ?,
    updated_at = ?
WHERE id = ?
            "#,
            reasoning_level.as_str(),
            now,
            id
        )
        .execute(&self.0)
        .await?;

        Ok(())
    }

    async fn update_session_response_style(
        &self,
        id: &str,
        response_style: ResponseStyle,
    ) -> Result<(), DbError> {
        let now = self.now();

        sqlx::query!(
            r#"
UPDATE session
SET response_style = ?,
    updated_at = ?
WHERE id = ?
            "#,
            response_style.as_str(),
            now,
            id
        )
        .execute(&self.0)
        .await?;

        Ok(())
    }

    async fn update_session_speed_mode(
        &self,
        id: &str,
        speed_mode: SpeedMode,
    ) -> Result<(), DbError> {
        let now = self.now();

        sqlx::query!(
            r#"
UPDATE session
SET speed_mode = ?,
    updated_at = ?
WHERE id = ?
            "#,
            speed_mode.as_str(),
            now,
            id
        )
        .execute(&self.0)
        .await?;

        Ok(())
    }

    async fn record_session_published_push(
        &self,
        id: &str,
        published_upstream_ref: &str,
        published_commit: &str,
    ) -> Result<(), DbError> {
        let now = self.now();

        sqlx::query!(
            r"
UPDATE session
SET published_upstream_ref = ?,
    published_commit = ?,
    updated_at = ?
WHERE id = ?
",
            published_upstream_ref,
            published_commit,
            now,
            id
        )
        .execute(&self.0)
        .await?;

        Ok(())
    }

    async fn load_session_repository_common_dir(
        &self,
        id: &str,
    ) -> Result<Option<String>, DbError> {
        let value = sqlx::query_scalar!(
            r"SELECT repository_common_dir FROM session WHERE id = ?",
            id
        )
        .fetch_optional(&self.0)
        .await?;

        Ok(value.flatten())
    }

    async fn record_session_repository_common_dir(
        &self,
        id: &str,
        common_dir: &str,
    ) -> Result<Option<String>, DbError> {
        sqlx::query!(
            r"
UPDATE session
SET repository_common_dir = ?
WHERE id = ? AND repository_common_dir IS NULL
",
            common_dir,
            id
        )
        .execute(&self.0)
        .await?;

        self.load_session_repository_common_dir(id).await
    }

    async fn load_session_remote(&self, id: &str) -> Result<Option<SessionRemote>, DbError> {
        let row = sqlx::query!(
            r"SELECT remote_fetch_url, remote_push_urls FROM session WHERE id = ?",
            id
        )
        .fetch_optional(&self.0)
        .await?;

        Ok(row.and_then(|row| {
            Some(SessionRemote {
                fetch_url: row.remote_fetch_url?,
                push_urls: split_push_urls(&row.remote_push_urls?),
            })
        }))
    }

    async fn load_session_remote_confirmed_at(&self, id: &str) -> Result<Option<i64>, DbError> {
        let confirmed_at =
            sqlx::query_scalar!(r"SELECT remote_confirmed_at FROM session WHERE id = ?", id)
                .fetch_optional(&self.0)
                .await?
                .flatten();

        Ok(confirmed_at)
    }

    async fn record_session_remote(
        &self,
        id: &str,
        remote: &SessionRemote,
        confirmed_at: Option<i64>,
    ) -> Result<Option<SessionRemote>, DbError> {
        let push_urls = join_push_urls(remote);
        sqlx::query!(
            r"
UPDATE session
SET remote_fetch_url = ?, remote_push_urls = ?, remote_confirmed_at = ?
WHERE id = ? AND remote_fetch_url IS NULL
",
            remote.fetch_url,
            push_urls,
            confirmed_at,
            id
        )
        .execute(&self.0)
        .await?;

        self.load_session_remote(id).await
    }

    async fn confirm_session_remote(
        &self,
        id: &str,
        expected: &SessionRemote,
        confirmed_at: i64,
    ) -> Result<bool, DbError> {
        let push_urls = join_push_urls(expected);
        let result = sqlx::query!(
            r"
UPDATE session
SET remote_confirmed_at = ?
WHERE id = ? AND remote_fetch_url = ? AND remote_push_urls = ?
",
            confirmed_at,
            id,
            expected.fetch_url,
            push_urls
        )
        .execute(&self.0)
        .await?;

        Ok(result.rows_affected() == 1)
    }

    async fn confirm_project_remote(
        &self,
        id: &str,
        (shown, expected_project): (&SessionRemote, Option<&SessionRemote>),
        confirmed_at: i64,
    ) -> Result<bool, DbError> {
        let push_urls = join_push_urls(shown);
        let mut transaction = begin_write(&self.0, "confirm project remote").await?;
        let confirmed = sqlx::query!(
            r#"
UPDATE session
SET remote_confirmed_at = ?
WHERE id = ? AND project_id IS NOT NULL AND remote_fetch_url = ? AND remote_push_urls = ?
RETURNING project_id AS "project_id!"
"#,
            confirmed_at,
            id,
            shown.fetch_url,
            push_urls
        )
        .fetch_optional(&mut *transaction)
        .await?;
        let Some(confirmed) = confirmed else {
            return Ok(false);
        };
        let project_id = confirmed.project_id;
        let replaced = crate::project::swap_project_remote(
            &mut transaction,
            project_id,
            expected_project,
            (shown, confirmed_at),
        )
        .await?;
        if !replaced {
            return Ok(false);
        }
        spread_project_remote(&mut transaction, (project_id, id), shown, confirmed_at).await?;
        transaction.commit().await?;

        Ok(true)
    }

    async fn adopt_project_remote(
        &self,
        id: &str,
        (expected_session, expected_project): (Option<&SessionRemote>, &SessionRemote),
        confirmed_at: i64,
    ) -> Result<bool, DbError> {
        let session_fetch_url = expected_session.map(|remote| remote.fetch_url.as_str());
        let session_push_urls = expected_session.map(join_push_urls);
        let project_push_urls = join_push_urls(expected_project);
        let mut transaction = begin_write(&self.0, "adopt project remote").await?;
        let project = sqlx::query!(
            r#"
SELECT project_remote.project_id AS "project_id!"
FROM session
JOIN project_remote ON project_remote.project_id = session.project_id
WHERE session.id = ?
  AND project_remote.fetch_url = ?
  AND project_remote.push_urls = ?
"#,
            id,
            expected_project.fetch_url,
            project_push_urls
        )
        .fetch_optional(&mut *transaction)
        .await?;
        if project.is_none() || published_work(&mut transaction, id).await? {
            return Ok(false);
        }
        let result = sqlx::query!(
            r"
UPDATE session
SET remote_fetch_url = ?, remote_push_urls = ?, remote_confirmed_at = ?
WHERE id = ? AND remote_fetch_url IS ? AND remote_push_urls IS ?
",
            expected_project.fetch_url,
            project_push_urls,
            confirmed_at,
            id,
            session_fetch_url,
            session_push_urls
        )
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;

        Ok(result.rows_affected() == 1)
    }

    async fn session_has_published_work(&self, id: &str) -> Result<bool, DbError> {
        let mut connection = self.0.acquire().await?;

        published_work(&mut connection, id).await
    }

    async fn load_session_remote_unavailable(&self, id: &str) -> Result<Option<String>, DbError> {
        let reason =
            sqlx::query_scalar!(r"SELECT remote_unavailable FROM session WHERE id = ?", id)
                .fetch_optional(&self.0)
                .await?
                .flatten();

        Ok(reason)
    }

    async fn record_session_remote_unavailable(
        &self,
        id: &str,
        reason: &str,
    ) -> Result<(), DbError> {
        sqlx::query!(
            r"
UPDATE session
SET remote_unavailable = ?
WHERE id = ? AND remote_fetch_url IS NULL
",
            reason,
            id
        )
        .execute(&self.0)
        .await?;

        Ok(())
    }

    async fn load_session_published_commit(&self, id: &str) -> Result<Option<String>, DbError> {
        let value = sqlx::query_scalar!(r"SELECT published_commit FROM session WHERE id = ?", id)
            .fetch_optional(&self.0)
            .await?
            .flatten();

        Ok(value)
    }

    async fn update_session_status_with_timing_at(
        &self,
        id: &str,
        status: &str,
        timestamp_seconds: i64,
    ) -> Result<(), DbError> {
        status::validate_session(status)?;
        let now = self.now();

        sqlx::query!(
            r"
UPDATE session
SET status = ?,
    in_progress_total_seconds = CASE
        WHEN ? = 'InProgress' OR in_progress_started_at IS NULL THEN in_progress_total_seconds
        ELSE in_progress_total_seconds + MAX(0, ? - in_progress_started_at)
    END,
    in_progress_started_at = CASE
        WHEN ? = 'InProgress' THEN COALESCE(in_progress_started_at, ?)
        ELSE NULL
    END,
    updated_at = ?
WHERE id = ?
",
            status,
            status,
            timestamp_seconds,
            status,
            timestamp_seconds,
            now,
            id
        )
        .execute(&self.0)
        .await?;

        Ok(())
    }

    async fn update_session_focused_review(
        &self,
        id: &str,
        status: Option<FocusedReviewStatus>,
        diff_hash: Option<String>,
        text: Option<String>,
    ) -> Result<(), DbError> {
        let now = self.now();
        let mut transaction = begin_write(&self.0, "update session focused review").await?;

        if status.is_none() {
            sqlx::query(
                "UPDATE session SET review_diff_hash = NULL WHERE id = ? AND \
                 focused_review_status = 'Pending'",
            )
            .bind(id)
            .execute(&mut *transaction)
            .await?;
        }
        sqlx::query!(
            r"
UPDATE session
SET focused_review_status = ?,
    focused_review_diff_hash = ?,
    focused_review_text = ?,
    updated_at = ?
WHERE id = ?
",
            status.map(|status| status.to_string()),
            diff_hash.as_deref(),
            text.as_deref(),
            now,
            id
        )
        .execute(&mut *transaction)
        .await?;

        if status == Some(FocusedReviewStatus::Ready) {
            Self::archive_review_fragments(&mut transaction, id).await?;
        }
        if status.is_none() || status == Some(FocusedReviewStatus::Ready) {
            sqlx::query("DELETE FROM session_review_fragment WHERE session_id = ?")
                .bind(id)
                .execute(&mut *transaction)
                .await?;
            sqlx::query("DELETE FROM session_review_generation WHERE session_id = ?")
                .bind(id)
                .execute(&mut *transaction)
                .await?;
        }
        transaction.commit().await?;

        Ok(())
    }

    async fn update_session_focused_review_for_generation(
        &self,
        id: &str,
        request_id: &str,
        status: FocusedReviewStatus,
        diff_hash: Option<String>,
        text: Option<String>,
    ) -> Result<bool, DbError> {
        let mut transaction =
            begin_write(&self.0, "update session focused review for generation").await?;
        let updated = sqlx::query(
            "UPDATE session SET focused_review_status = ?, focused_review_diff_hash = ?, \
             focused_review_text = ?, updated_at = ? WHERE id = ? AND EXISTS (SELECT 1 FROM \
             session_review_generation WHERE session_id = ? AND request_id = ?)",
        )
        .bind(status.to_string())
        .bind(diff_hash)
        .bind(text)
        .bind(self.now())
        .bind(id)
        .bind(id)
        .bind(request_id)
        .execute(&mut *transaction)
        .await?
        .rows_affected()
            > 0;
        if !updated {
            return Ok(false);
        }

        if status == FocusedReviewStatus::Ready {
            Self::archive_review_fragments(&mut transaction, id).await?;
            sqlx::query("DELETE FROM session_review_fragment WHERE session_id = ?")
                .bind(id)
                .execute(&mut *transaction)
                .await?;
            sqlx::query("DELETE FROM session_review_generation WHERE session_id = ?")
                .bind(id)
                .execute(&mut *transaction)
                .await?;
        }
        transaction.commit().await?;

        Ok(true)
    }

    async fn begin_review_generation(
        &self,
        id: &str,
        generation: &str,
        request_id: &str,
    ) -> Result<(), DbError> {
        let mut transaction = begin_write(&self.0, "begin review generation").await?;
        sqlx::query(
            "INSERT INTO session_review_generation (session_id, generation, request_id) SELECT \
             id, ?, ? FROM session WHERE id = ? ON CONFLICT(session_id) DO UPDATE SET generation \
             = excluded.generation, request_id = excluded.request_id",
        )
        .bind(generation)
        .bind(request_id)
        .bind(id)
        .execute(&mut *transaction)
        .await?;
        sqlx::query("DELETE FROM session_review_fragment WHERE session_id = ? AND generation != ?")
            .bind(id)
            .bind(generation)
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;

        Ok(())
    }

    async fn load_review_fragment(
        &self,
        id: &str,
        generation: &str,
        request: &str,
    ) -> Result<Option<String>, DbError> {
        Ok(sqlx::query_scalar::<_, String>(
            "SELECT answer FROM session_review_fragment WHERE session_id = ? AND generation = ? \
             AND request = ?",
        )
        .bind(id)
        .bind(generation)
        .bind(request)
        .fetch_optional(&self.0)
        .await?)
    }

    async fn load_completed_review_audit(
        &self,
        id: &str,
    ) -> Result<Vec<SessionReviewAuditRow>, DbError> {
        Ok(sqlx::query_as::<_, SessionReviewAuditRow>(
            "SELECT answer, generation, request FROM session_review_audit WHERE session_id = ? \
             ORDER BY request",
        )
        .bind(id)
        .fetch_all(&self.0)
        .await?)
    }

    async fn save_review_fragment(
        &self,
        id: &str,
        generation: &str,
        request_id: &str,
        request: &str,
        answer: &str,
    ) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO session_review_fragment (session_id, generation, request, answer) SELECT \
             session_id, generation, ?, ? FROM session_review_generation WHERE session_id = ? AND \
             generation = ? AND request_id = ? ON CONFLICT(session_id, generation, request) DO \
             UPDATE SET answer = excluded.answer",
        )
        .bind(request)
        .bind(answer)
        .bind(id)
        .bind(generation)
        .bind(request_id)
        .execute(&self.0)
        .await?;
        Ok(())
    }

    async fn clear_review_fragments(&self, id: &str, generation: &str) -> Result<(), DbError> {
        sqlx::query("DELETE FROM session_review_fragment WHERE session_id = ? AND generation = ?")
            .bind(id)
            .bind(generation)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    async fn load_session_review_diff_hash(&self, id: &str) -> Result<Option<String>, DbError> {
        let previous = sqlx::query_scalar!(
            r#"SELECT CASE WHEN focused_review_status = 'Pending' AND focused_review_diff_hash IS NOT NULL
                    THEN NULL ELSE review_diff_hash END AS "review_diff_hash?: String"
               FROM session WHERE id = ?"#,
            id
        )
            .fetch_optional(&self.0)
            .await?
            .flatten();

        Ok(previous)
    }

    async fn update_session_review_diff_hash(
        &self,
        id: &str,
        diff_hash: &str,
        claim_review: bool,
    ) -> Result<(), DbError> {
        let mut transaction = begin_write(&self.0, "update session review diff hash").await?;
        sqlx::query!(
            "UPDATE session SET review_diff_hash = ? WHERE id = ?",
            diff_hash,
            id
        )
        .execute(&mut *transaction)
        .await?;
        if claim_review {
            let now = self.now();
            sqlx::query!(
                r"
UPDATE session
SET focused_review_status = ?,
    focused_review_diff_hash = ?,
    focused_review_text = ?,
    updated_at = ?
WHERE id = ?
",
                "Pending",
                diff_hash,
                None::<String>,
                now,
                id
            )
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;

        Ok(())
    }

    async fn update_session_title(&self, id: &str, title: &str) -> Result<(), DbError> {
        let now = self.now();

        sqlx::query!(
            r#"
UPDATE session
SET title = ?,
    is_title_provisional = 0,
    title_generation = title_generation + 1,
    applied_title_generation = title_generation + 1,
    updated_at = ?
WHERE id = ?
"#,
            title,
            now,
            id,
        )
        .execute(&self.0)
        .await?;

        Ok(())
    }

    async fn update_session_provisional_title(&self, id: &str, title: &str) -> Result<(), DbError> {
        let now = self.now();

        sqlx::query!(
            r#"
UPDATE session
SET title = ?,
    is_title_provisional = 1,
    title_generation = title_generation + 1,
    applied_title_generation = title_generation + 1,
    updated_at = ?
WHERE id = ?
"#,
            title,
            now,
            id,
        )
        .execute(&self.0)
        .await?;

        Ok(())
    }

    async fn begin_session_title_generation(
        &self,
        id: &str,
        requires_provisional_title: bool,
    ) -> Result<Option<i64>, DbError> {
        let now = self.now();
        let generation = if requires_provisional_title {
            sqlx::query_scalar!(
                r#"
UPDATE session
SET is_title_provisional = 1,
    title_generation = title_generation + 1,
    updated_at = ?
WHERE id = ?
  AND is_title_provisional = 1
RETURNING title_generation
"#,
                now,
                id,
            )
            .fetch_optional(&self.0)
            .await?
        } else {
            sqlx::query_scalar!(
                r#"
UPDATE session
SET is_title_provisional = 1,
    title_generation = title_generation + 1,
    updated_at = ?
WHERE id = ?
RETURNING title_generation
"#,
                now,
                id,
            )
            .fetch_optional(&self.0)
            .await?
        };

        Ok(generation)
    }

    async fn update_session_title_for_generation(
        &self,
        id: &str,
        expected_generation: i64,
        title: &str,
    ) -> Result<bool, DbError> {
        let now = self.now();

        let result = sqlx::query!(
            r#"
UPDATE session
SET title = ?,
    is_title_provisional = 0,
    applied_title_generation = ?,
    updated_at = ?
WHERE id = ?
  AND title_generation >= ?
  AND applied_title_generation < ?
"#,
            title,
            expected_generation,
            now,
            id,
            expected_generation,
            expected_generation,
        )
        .execute(&self.0)
        .await?;

        Ok(result.rows_affected() > 0)
    }

    async fn update_session_created_at(&self, id: &str, created_at: i64) -> Result<(), DbError> {
        sqlx::query!(
            r"
UPDATE session
SET created_at = ?
WHERE id = ?
",
            created_at,
            id
        )
        .execute(&self.0)
        .await?;

        Ok(())
    }

    async fn update_session_updated_at(&self, id: &str, updated_at: i64) -> Result<(), DbError> {
        sqlx::query!(
            r"
UPDATE session
SET updated_at = ?
WHERE id = ?
",
            updated_at,
            id
        )
        .execute(&self.0)
        .await?;

        Ok(())
    }
}

/// Row returned when loading a required string scalar value.
struct RequiredStringValueRow {
    value: String,
}

/// Row returned when loading session count and latest-update metadata.
struct SessionStatsMetadataRow {
    /// Latest `session.updated_at` timestamp across rows.
    max_updated_at: i64,
    /// Total number of persisted sessions.
    session_count: i64,
}

/// Row returned when loading an optional `i64` scalar value.
struct OptionalI64ValueRow {
    value: Option<i64>,
}

/// Row returned when loading the persisted instruction bootstrap marker for
/// one session.
struct SessionInstructionStateRow {
    app_server_instruction_provider_conversation_id: Option<String>,
}

impl SessionInstructionStateRow {
    /// Converts the optional stored provider conversation id into one
    /// normalized bootstrap conversation id when present and non-empty.
    fn into_instruction_conversation_id(self) -> Option<String> {
        ag_contracts::normalize_instruction_conversation_id(
            self.app_server_instruction_provider_conversation_id
                .as_deref(),
        )
    }
}

/// Row returned when loading both persisted timestamps for one session.
struct SessionTimestampsRow {
    created_at: i64,
    updated_at: i64,
}

/// Row returned when loading one complete `session` plus aliased
/// `session_review_request` join columns.
#[derive(sqlx::FromRow)]
struct SessionJoinRow {
    added_lines: i64,
    agent: String,
    base_branch: String,
    created_at: i64,
    deleted_lines: i64,
    draft_attachments: Option<String>,
    has_archived_diff: bool,
    has_diff: Option<bool>,
    id: String,
    in_progress_started_at: Option<i64>,
    in_progress_total_seconds: i64,
    is_draft: bool,
    model: String,
    project_id: Option<i64>,
    prompt: String,
    published_upstream_ref: Option<String>,
    questions: Option<String>,
    reasoning_level_override: Option<String>,
    response_style: String,
    review_request_display_id: Option<String>,
    review_request_forge_kind: Option<String>,
    review_request_last_refreshed_at: Option<i64>,
    review_request_source_branch: Option<String>,
    review_request_state: Option<String>,
    review_request_status_summary: Option<String>,
    review_request_target_branch: Option<String>,
    review_request_title: Option<String>,
    review_request_web_url: Option<String>,
    size: String,
    speed_mode: String,
    status: String,
    title: Option<String>,
    updated_at: i64,
}

impl SessionJoinRow {
    /// Returns whether this row can be included in a collection load.
    ///
    /// Invalid persisted statuses are logged and omitted so one corrupt row
    /// cannot hide every otherwise valid session in the project list.
    fn has_loadable_status(&self) -> bool {
        if let Err(error) = status::validate_session(&self.status) {
            warn!(
                session_id = %self.id,
                %error,
                "Skipping session with invalid persisted status"
            );

            return false;
        }

        true
    }

    /// Converts the query-mapped join row into a complete [`SessionRow`].
    fn into_session_row(self) -> SessionRow {
        let (metadata, detail) = self.into_parts();

        metadata.into_session_row(detail)
    }

    /// Converts placeholder-detail query rows into a lightweight
    /// [`SessionListRow`].
    fn into_session_list_row(self) -> SessionListRow {
        let (metadata, _) = self.into_parts();

        metadata
    }

    /// Splits the flat query row into shared metadata, transcript detail, and
    /// normalized review-request data.
    fn into_parts(self) -> (SessionListRow, SessionDetailRow) {
        let Self {
            added_lines,
            agent,
            base_branch,
            created_at,
            deleted_lines,
            draft_attachments,
            has_archived_diff,
            has_diff,
            id,
            in_progress_started_at,
            in_progress_total_seconds,
            is_draft,
            model,
            project_id,
            prompt,
            published_upstream_ref,
            questions,
            reasoning_level_override,
            response_style,
            review_request_display_id,
            review_request_forge_kind,
            review_request_last_refreshed_at,
            review_request_source_branch,
            review_request_state,
            review_request_status_summary,
            review_request_target_branch,
            review_request_title,
            review_request_web_url,
            size,
            speed_mode,
            status,
            title,
            updated_at,
        } = self;

        let review_request = SessionReviewRequestJoinRow {
            display_id: review_request_display_id,
            forge_kind: review_request_forge_kind,
            last_refreshed_at: review_request_last_refreshed_at,
            source_branch: review_request_source_branch,
            state: review_request_state,
            status_summary: review_request_status_summary,
            target_branch: review_request_target_branch,
            title: review_request_title,
            web_url: review_request_web_url,
        }
        .into_review_request_row();

        let metadata = SessionListRow {
            added_lines,
            agent,
            base_branch,
            created_at,
            deleted_lines,
            has_archived_diff,
            has_diff,
            id,
            in_progress_started_at,
            in_progress_total_seconds,
            is_draft,
            model,
            project_id,
            published_upstream_ref,
            reasoning_level_override,
            response_style,
            review_request,
            size,
            speed_mode,
            status,
            title,
            updated_at,
        };
        let detail = SessionDetailRow {
            draft_attachments,
            prompt,
            questions,
        };

        (metadata, detail)
    }
}

/// Joins the push addresses of `remote` into the one-per-line form the store
/// keeps them in.
pub(crate) fn join_push_urls(remote: &SessionRemote) -> String {
    remote.push_urls.join("\n")
}

/// Carries the project's newly confirmed remote `shown` to the sessions of
/// the project `project_id` other than `except_session_id`, at
/// `confirmed_at`: those that hold the same addresses unconfirmed are
/// confirmed, and those that hold any other addresses and have published
/// nothing take `shown`; a session that published keeps its own. An empty
/// `except_session_id` excludes none.
pub(crate) async fn spread_project_remote(
    connection: &mut SqliteConnection,
    (project_id, except_session_id): (i64, &str),
    shown: &SessionRemote,
    confirmed_at: i64,
) -> Result<(), DbError> {
    let push_urls = join_push_urls(shown);
    sqlx::query!(
        r"
UPDATE session
SET remote_confirmed_at = ?
WHERE project_id = ?
  AND id != ?
  AND remote_confirmed_at IS NULL
  AND remote_fetch_url = ?
  AND remote_push_urls = ?
",
        confirmed_at,
        project_id,
        except_session_id,
        shown.fetch_url,
        push_urls
    )
    .execute(&mut *connection)
    .await?;
    // A session that published nothing has nothing tied to the addresses it
    // holds. The conditions are those of `published_work`.
    sqlx::query!(
        r"
UPDATE session
SET remote_fetch_url = ?, remote_push_urls = ?, remote_confirmed_at = ?
WHERE project_id = ?
  AND id != ?
  AND remote_fetch_url IS NOT NULL
  AND (remote_fetch_url != ? OR remote_push_urls != ?)
  AND published_upstream_ref IS NULL
  AND NOT EXISTS (SELECT 1 FROM session_review_request WHERE session_id = session.id)
  AND NOT EXISTS (SELECT 1 FROM node_pull_request WHERE session_id = session.id)
",
        shown.fetch_url,
        push_urls,
        confirmed_at,
        project_id,
        except_session_id,
        shown.fetch_url,
        push_urls
    )
    .execute(&mut *connection)
    .await?;

    Ok(())
}

/// Splits push addresses kept one per line into the addresses.
pub(crate) fn split_push_urls(stored: &str) -> Vec<String> {
    stored
        .lines()
        .filter(|url| !url.is_empty())
        .map(str::to_string)
        .collect()
}

/// Returns whether the session `id` published anything to a remote: it holds
/// a pushed branch, a review request, or a node pull request. The
/// confirmation of a project's remote sets these conditions against the
/// sessions it may re-point.
async fn published_work(connection: &mut SqliteConnection, id: &str) -> Result<bool, DbError> {
    let published = sqlx::query_scalar!(
        r#"
SELECT EXISTS (SELECT 1 FROM session WHERE id = ?1 AND published_upstream_ref IS NOT NULL)
    OR EXISTS (SELECT 1 FROM session_review_request WHERE session_id = ?1)
    OR EXISTS (SELECT 1 FROM node_pull_request WHERE session_id = ?1) AS "published!: bool"
"#,
        id
    )
    .fetch_one(connection)
    .await?;

    Ok(published)
}

/// Records one invocation's usage under `purpose`.
///
/// Each model's row accumulates the invocation; a detail stays known only
/// while every invocation of the row reported it. Models whose usage is
/// empty are skipped, but a model whose requests went unreported is
/// recorded. The session's token totals grow by every model's tokens, and a
/// session turn also records the context fill of its latest request.
///
/// A session's continued turns resume the most recent conversation in its
/// worktree, whether a chat turn, task turn, or utility prompt left it, so
/// the session keeps one checkpoint with the folder it was reported in.
/// Session turns always run in the worktree, so their checkpoint replaces
/// the session's and names the worktree. A utility prompt's checkpoint
/// replaces it only when reported in that same folder, or before any turn
/// named one; a prompt run elsewhere, such as a draft title generated in the
/// project folder, leaves it. An invocation without a checkpoint leaves it.
pub(crate) async fn persist_turn_usage(
    connection: &mut SqliteConnection,
    session_id: &str,
    purpose: UsagePurpose,
    now: i64,
    usage: &TurnUsage,
) -> Result<(), DbError> {
    if let Some(checkpoint) = &usage.checkpoint {
        let folder = checkpoint.folder.to_string_lossy();
        let is_turn = purpose == UsagePurpose::Turn;
        sqlx::query!(
            r"
UPDATE session
SET usage_checkpoint = ?,
    usage_checkpoint_folder = ?
WHERE id = ?
    AND (? OR usage_checkpoint_folder IS NULL OR usage_checkpoint_folder = ?)
",
            checkpoint.totals,
            folder,
            session_id,
            is_turn,
            folder
        )
        .execute(&mut *connection)
        .await?;
    }
    let models = usage
        .models
        .iter()
        .filter(|model| !model.is_empty())
        .collect::<Vec<_>>();
    if models.is_empty() {
        return Ok(());
    }
    for model in models {
        upsert_model_usage(&mut *connection, session_id, purpose, now, model).await?;
    }
    let input_tokens = usage.input_tokens().cast_signed();
    let output_tokens = usage.output_tokens().cast_signed();
    let context = usage.context().filter(|_| purpose == UsagePurpose::Turn);
    let context_tokens = context.map(|context| context.last_input_tokens.cast_signed());
    let context_window_tokens = context
        .and_then(|context| context.window_tokens)
        .map(u64::cast_signed);
    sqlx::query!(
        r"
UPDATE session
SET input_tokens = input_tokens + ?,
    output_tokens = output_tokens + ?,
    context_window_tokens = CASE WHEN ? IS NULL THEN context_window_tokens ELSE ? END,
    context_tokens = COALESCE(?, context_tokens),
    updated_at = ?
WHERE id = ?
",
        input_tokens,
        output_tokens,
        context_tokens,
        context_window_tokens,
        context_tokens,
        now,
        session_id
    )
    .execute(&mut *connection)
    .await?;

    Ok(())
}

/// Persisted login label of an API equivalent summed over several logins.
const MIXED_PLAN_LOGIN: &str = "mixed";

/// Accumulates one invocation's usage of one model into its row for
/// `purpose`.
async fn upsert_model_usage(
    connection: &mut SqliteConnection,
    session_id: &str,
    purpose: UsagePurpose,
    now: i64,
    model: &ModelUsage,
) -> Result<(), DbError> {
    let purpose_label = purpose.as_str();
    let cache_read_tokens = model.cache_read_tokens.map(u64::cast_signed);
    let cache_write_tokens = model.cache_write_tokens.map(u64::cast_signed);
    let reasoning_tokens = model.reasoning_tokens.map(u64::cast_signed);
    let cost = CostColumns::of(model.cost);
    let unpriced_invocation_count = i64::from(model.cost.is_none());
    let context_peak_tokens = model
        .context
        .map(|context| context.peak_input_tokens.cast_signed());
    let context_window_tokens = model
        .context
        .and_then(|context| context.window_tokens)
        .map(u64::cast_signed);
    sqlx::query!(
        r"
INSERT INTO session_usage (
    session_id, model, purpose, created_at, input_tokens, output_tokens, invocation_count,
    cache_read_tokens, cache_write_tokens, reasoning_tokens, request_count,
    unreported_request_count, detailed_invocation_count, cost_micro_usd, cost_basis,
    is_cost_upper_bound, api_equivalent_micro_usd, api_equivalent_login,
    is_api_equivalent_upper_bound, unpriced_invocation_count, context_peak_tokens,
    context_window_tokens
)
VALUES (?, ?, ?, ?, ?, ?, 1, ?, ?, ?, ?, ?, 1, ?, ?, ?, ?, ?, ?, ?, ?, ?)
ON CONFLICT(session_id, model, purpose) DO UPDATE SET
    input_tokens = input_tokens + excluded.input_tokens,
    output_tokens = output_tokens + excluded.output_tokens,
    invocation_count = invocation_count + 1,
    cache_read_tokens = cache_read_tokens + excluded.cache_read_tokens,
    cache_write_tokens = cache_write_tokens + excluded.cache_write_tokens,
    reasoning_tokens = reasoning_tokens + excluded.reasoning_tokens,
    request_count = request_count + excluded.request_count,
    unreported_request_count = unreported_request_count + excluded.unreported_request_count,
    detailed_invocation_count = detailed_invocation_count + 1,
    cost_micro_usd = CASE
        WHEN excluded.cost_micro_usd IS NULL THEN cost_micro_usd
        ELSE COALESCE(cost_micro_usd, 0) + excluded.cost_micro_usd
    END,
    cost_basis = CASE
        WHEN excluded.cost_basis IS NULL THEN cost_basis
        WHEN cost_basis IS NULL OR cost_basis = excluded.cost_basis THEN excluded.cost_basis
        ELSE 'mixed'
    END,
    is_cost_upper_bound = MAX(is_cost_upper_bound, excluded.is_cost_upper_bound),
    api_equivalent_micro_usd = CASE
        WHEN excluded.api_equivalent_micro_usd IS NULL THEN api_equivalent_micro_usd
        ELSE COALESCE(api_equivalent_micro_usd, 0) + excluded.api_equivalent_micro_usd
    END,
    api_equivalent_login = CASE
        WHEN excluded.api_equivalent_login IS NULL THEN api_equivalent_login
        WHEN api_equivalent_login IS NULL OR api_equivalent_login = excluded.api_equivalent_login
            THEN excluded.api_equivalent_login
        ELSE 'mixed'
    END,
    is_api_equivalent_upper_bound = MAX(
        is_api_equivalent_upper_bound,
        excluded.is_api_equivalent_upper_bound
    ),
    unpriced_invocation_count = unpriced_invocation_count + excluded.unpriced_invocation_count,
    context_peak_tokens = MAX(
        COALESCE(context_peak_tokens, excluded.context_peak_tokens),
        COALESCE(excluded.context_peak_tokens, context_peak_tokens)
    ),
    context_window_tokens = COALESCE(excluded.context_window_tokens, context_window_tokens)
",
        session_id,
        model.model,
        purpose_label,
        now,
        model.input_tokens.cast_signed(),
        model.output_tokens.cast_signed(),
        cache_read_tokens,
        cache_write_tokens,
        reasoning_tokens,
        model.requests,
        model.unreported_requests,
        cost.charge_micro_usd,
        cost.charge_basis,
        cost.is_charge_upper_bound,
        cost.api_equivalent_micro_usd,
        cost.api_equivalent_login,
        cost.is_api_equivalent_upper_bound,
        unpriced_invocation_count,
        context_peak_tokens,
        context_window_tokens
    )
    .execute(connection)
    .await?;

    Ok(())
}

/// Stored columns of one invocation's estimated cost: its charge and its
/// API equivalent, each `None` when the invocation had none.
struct CostColumns {
    api_equivalent_login: Option<&'static str>,
    api_equivalent_micro_usd: Option<i64>,
    charge_basis: Option<&'static str>,
    charge_micro_usd: Option<i64>,
    is_api_equivalent_upper_bound: bool,
    is_charge_upper_bound: bool,
}

impl CostColumns {
    /// Returns the columns of `cost`; an API equivalent of several logins
    /// stores the login label [`MIXED_PLAN_LOGIN`].
    fn of(cost: Option<CostEstimate>) -> Self {
        let charge = cost.and_then(CostEstimate::charge);
        let api_equivalent = cost.and_then(CostEstimate::api_equivalent);

        Self {
            api_equivalent_login: api_equivalent
                .map(|equivalent| equivalent.login.map_or(MIXED_PLAN_LOGIN, PlanLogin::as_str)),
            api_equivalent_micro_usd: api_equivalent
                .map(|equivalent| equivalent.cost.micro_usd.cast_signed()),
            charge_basis: charge.map(|charge| charge.basis.as_str()),
            charge_micro_usd: charge.map(|charge| charge.micro_usd.cast_signed()),
            is_api_equivalent_upper_bound: api_equivalent
                .is_some_and(|equivalent| equivalent.cost.upper_bound),
            is_charge_upper_bound: charge.is_some_and(|charge| charge.upper_bound),
        }
    }
}

/// Records the content-free report of one in-process harness turn under the
/// session model; other agents report none.
pub(crate) async fn persist_harness_turn_report(
    connection: &mut SqliteConnection,
    session_id: &str,
    model: &str,
    now: i64,
    harness_report: Option<&str>,
) -> Result<(), DbError> {
    if let Some(report) = harness_report {
        sqlx::query!(
            r"
INSERT INTO harness_turn_report (session_id, model, created_at, report)
VALUES (?, ?, ?, ?)
",
            session_id,
            model,
            now,
            report
        )
        .execute(connection)
        .await?;
    }

    Ok(())
}

/// Aliased nullable `session_review_request` columns loaded through a joined
/// session query.
struct SessionReviewRequestJoinRow {
    display_id: Option<String>,
    forge_kind: Option<String>,
    last_refreshed_at: Option<i64>,
    source_branch: Option<String>,
    state: Option<String>,
    status_summary: Option<String>,
    target_branch: Option<String>,
    title: Option<String>,
    web_url: Option<String>,
}

impl SessionReviewRequestJoinRow {
    /// Converts the joined nullable columns into a review-request row only
    /// when every required field is present.
    fn into_review_request_row(self) -> Option<SessionReviewRequestRow> {
        let Self {
            display_id,
            forge_kind,
            last_refreshed_at,
            source_branch,
            state,
            status_summary,
            target_branch,
            title,
            web_url,
        } = self;

        Some(SessionReviewRequestRow {
            display_id: display_id?,
            forge_kind: forge_kind?,
            last_refreshed_at: last_refreshed_at?,
            source_branch: source_branch?,
            state: state?,
            status_summary,
            target_branch: target_branch?,
            title: title?,
            web_url: web_url?,
        })
    }
}

#[cfg(test)]
#[path = "session_test.rs"]
mod tests;
