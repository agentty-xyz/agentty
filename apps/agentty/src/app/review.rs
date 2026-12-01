//! Focused review-cache and review-assist orchestration helpers.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use uuid::Uuid;

use super::task;
use crate::app::session_state::SessionState;
use crate::app::setting;
use crate::domain::agent::{AgentKind, AgentModel, AgentSelection, ReasoningLevel, SpeedMode};
use crate::domain::review::FocusedReviewStatus;
use crate::domain::session::{Session, SessionId, Status};
use crate::domain::transient_message::{
    TransientMessage, TransientMessageAnchor, TransientMessageBody, TransientMessageLifecycle,
    TransientMessageSlot,
};
use crate::infra::db::SessionFocusedReviewRow;

/// Cached focused review state for a session.
#[derive(Debug)]
pub(crate) enum ReviewCacheEntry {
    /// Review generation is in progress.
    Loading {
        /// Unique invocation token, independent of reusable input hashes.
        request_id: Uuid,
        /// Hash of the diff text that triggered this review generation.
        diff_hash: u64,
        /// Normalized agent profile selected for this review generation.
        review_agent: ReviewAgent,
        /// Latest phase and batch count for this generation.
        progress: Option<ReviewProgress>,
    },
    /// Review text was successfully generated.
    Ready {
        /// Unique invocation token, independent of reusable input hashes.
        request_id: Uuid,
        /// Hash of the diff text that was reviewed.
        diff_hash: u64,
        /// Generated review text.
        text: String,
    },
    /// Review generation failed with an error description.
    Failed {
        /// Unique invocation token, independent of reusable input hashes.
        request_id: Uuid,
        /// Hash of the diff text that triggered the failed review.
        diff_hash: u64,
        /// Human-readable error description.
        error: String,
    },
    /// Automatic focused review is intentionally suppressed for the current
    /// stopped turn.
    ///
    /// Manual focused review can still replace this entry with `Loading`.
    Suppressed,
}

/// Temporary diagnostics: names a cache entry.
pub(crate) fn diag_cache_kind(entry: Option<&ReviewCacheEntry>) -> String {
    match entry {
        None => "none".to_string(),
        Some(ReviewCacheEntry::Loading {
            request_id,
            diff_hash,
            ..
        }) => format!("Loading(req={request_id}, hash={diff_hash})"),
        Some(ReviewCacheEntry::Ready {
            request_id,
            diff_hash,
            ..
        }) => format!("Ready(req={request_id}, hash={diff_hash})"),
        Some(ReviewCacheEntry::Failed {
            request_id,
            diff_hash,
            error,
        }) => format!("Failed(req={request_id}, hash={diff_hash}, {error})"),
        Some(ReviewCacheEntry::Suppressed) => "Suppressed".to_string(),
    }
}

impl ReviewCacheEntry {
    /// Returns the diff content hash stored by generated review states.
    pub(crate) fn diff_hash(&self) -> Option<u64> {
        match self {
            Self::Loading { diff_hash, .. }
            | Self::Ready { diff_hash, .. }
            | Self::Failed { diff_hash, .. } => Some(*diff_hash),
            Self::Suppressed => None,
        }
    }

    /// Returns the invocation token for generated review states.
    pub(crate) fn request_id(&self) -> Option<Uuid> {
        match self {
            Self::Loading { request_id, .. }
            | Self::Ready { request_id, .. }
            | Self::Failed { request_id, .. } => Some(*request_id),
            Self::Suppressed => None,
        }
    }

    /// Returns whether one persistence update still represents this cache
    /// generation and lifecycle state.
    pub(crate) fn matches_persistence(&self, update: &FocusedReviewPersistence) -> bool {
        let status = match self {
            Self::Loading { .. } => FocusedReviewStatus::Pending,
            Self::Ready { text, .. } => FocusedReviewStatus::for_text(text),
            Self::Failed { .. } => FocusedReviewStatus::Failed,
            Self::Suppressed => return false,
        };

        status == update.status
            && self.diff_hash() == update.diff_hash
            && self.request_id() == Some(update.request_id)
    }

    /// Builds one cache entry from a completed focused-review result.
    pub(crate) fn from_result(
        diff_hash: u64,
        request_id: Uuid,
        result: &Result<String, String>,
    ) -> Self {
        match result {
            Ok(review_text) => Self::Ready {
                request_id,
                diff_hash,
                text: review_text.clone(),
            },
            Err(error) => Self::Failed {
                request_id,
                diff_hash,
                error: error.clone(),
            },
        }
    }
}

/// Aggregated review assist output keyed by session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReviewUpdate {
    /// Hash of the diff that triggered this review, carried from the task.
    pub(crate) diff_hash: u64,
    /// Invocation token required for accepting and persisting this result.
    pub(crate) request_id: Uuid,
    /// Completed review assist result for the matching session.
    pub(crate) result: Result<String, String>,
}

/// Persistable focused-review cache change produced by the reducer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FocusedReviewPersistence {
    /// Hash of the diff that the persisted text applies to, or `None` when
    /// clearing a stale persisted review.
    pub(crate) diff_hash: Option<u64>,
    /// Generated review invocation that must still own durable evidence.
    pub(crate) generation_request_id: Option<Uuid>,
    /// Invocation token required for accepting and persisting this result.
    pub(crate) request_id: Uuid,
    /// Stable session identifier for the focused-review cache row.
    pub(crate) session_id: SessionId,
    /// Durable generation state used to recover pending reviews.
    pub(crate) status: FocusedReviewStatus,
    /// Focused-review markdown to persist, or `None` when clearing it.
    pub(crate) text: Option<String>,
}

/// Maximum number of delayed persistence attempts after the initial
/// focused-review write fails.
pub(crate) const MAX_FOCUSED_REVIEW_PERSISTENCE_RETRIES: u8 = 3;

/// One delayed focused-review persistence attempt carried by the app event
/// reducer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FocusedReviewPersistenceRetry {
    /// One-based delayed retry number.
    pub(crate) attempt: u8,
    /// Focused-review generation that still needs persistence.
    pub(crate) persistence_update: FocusedReviewPersistence,
}

impl FocusedReviewPersistenceRetry {
    /// Wraps one initial write before any delayed retries have run.
    pub(crate) fn initial(persistence_update: FocusedReviewPersistence) -> Self {
        Self {
            attempt: 0,
            persistence_update,
        }
    }

    /// Returns the next bounded retry, or `None` after the retry limit.
    pub(crate) fn next(self) -> Option<Self> {
        (self.attempt < MAX_FOCUSED_REVIEW_PERSISTENCE_RETRIES).then(|| Self {
            attempt: self.attempt.saturating_add(1),
            persistence_update: self.persistence_update,
        })
    }
}

/// Focused-review loading heading shown while assist output is being prepared.
const REVIEW_LOADING_MESSAGE: &str = "Reviewing changes";

/// Agent selection, reasoning effort, and response speed used for focused
/// review generation.
pub(crate) type ReviewAgent = (AgentSelection, ReasoningLevel, SpeedMode);

/// Live progress within one focused-review generation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReviewProgress {
    /// Reducing saved conversation context before inspecting changes.
    SummarizingHistory,
    /// Completed original-diff batches and the current total, including queued
    /// fragments. Provider size rejection can increase the total.
    Batches { completed: usize, total: usize },
    /// Checking interactions after every original-diff batch finished.
    CrossFile,
    /// Reconciling all batch and cross-file findings into the final review.
    Reducing,
}

/// Formats the stable review profile together with its latest phase.
pub(crate) fn review_progress_message(
    review_agent: ReviewAgent,
    progress: Option<ReviewProgress>,
) -> String {
    let message = review_loading_message(review_agent);
    let detail = match progress {
        None => return message,
        Some(ReviewProgress::SummarizingHistory) => "Summarizing session history".to_string(),
        Some(ReviewProgress::Batches { completed, total }) => {
            format!("{completed}/{total} batches complete")
        }
        Some(ReviewProgress::CrossFile) => "Checking cross-file interactions".to_string(),
        Some(ReviewProgress::Reducing) => "Consolidating review findings".to_string(),
    };

    format!("{message}\n{detail}")
}

/// Stable manual-review result shown when the session has no diff changes.
pub(crate) const REVIEW_NO_DIFF_MESSAGE: &str = "No diff changes found for review.";

/// `FNV-1a` offset basis shared by review hashes.
const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;

/// Computes a deterministic `FNV-1a` hash of the session's own changes for
/// focused-review freshness.
///
/// A conflict-free rebase moves hunk positions, `index` blob ids, rename
/// similarity, and context lines without changing what the session changed,
/// so those are excluded. Changed lines, file headers, mode and rename
/// metadata, and binary blob ids remain. Text outside a file section is
/// hashed verbatim, so non-diff text hashes like [`text_hash`].
pub(crate) fn diff_content_hash(diff: &str) -> u64 {
    let mut hash = FNV_OFFSET_BASIS;
    let mut in_hunk = false;
    let mut in_file = false;
    let mut index_line = None;
    let mut follows_change = false;

    for line in diff.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            in_file = true;
            in_hunk = false;
            index_line = None;
        }
        let included = if !in_file {
            true
        } else if in_hunk || line.starts_with("@@") {
            in_hunk = true;

            line.starts_with(['+', '-']) || (line.starts_with('\\') && follows_change)
        } else if line.starts_with("index ") {
            index_line = Some(line);

            false
        } else if line.starts_with("Binary files ") {
            if let Some(index_line) = index_line {
                hash = fnv1a_extend(hash, index_line);
            }

            true
        } else {
            !line.starts_with("similarity index ") && !line.starts_with("dissimilarity index ")
        };
        follows_change = in_hunk && line.starts_with(['+', '-']);

        if included {
            hash = fnv1a_extend(hash, line);
        }
    }

    hash
}

/// Computes a deterministic `FNV-1a` hash of exact text.
pub(crate) fn text_hash(text: &str) -> u64 {
    fnv1a_extend(FNV_OFFSET_BASIS, text)
}

/// Folds `text` bytes into one running `FNV-1a` hash.
fn fnv1a_extend(hash: u64, text: &str) -> u64 {
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

    text.as_bytes().iter().fold(hash, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(FNV_PRIME)
    })
}

/// Formats the focused-review loading status with the active agent profile.
pub(crate) fn review_loading_message(review_agent: ReviewAgent) -> String {
    let (review_selection, reasoning_level, speed_mode) = normalize_review_agent(review_agent);

    format!(
        "{REVIEW_LOADING_MESSAGE}\n{} · {} · {} · {}",
        review_agent_kind_label(review_selection.kind()),
        review_selection.model().as_str(),
        review_reasoning_label(reasoning_level),
        speed_mode.name(),
    )
}

/// Returns the title-cased provider label used in focused-review metadata.
fn review_agent_kind_label(agent_kind: AgentKind) -> &'static str {
    match agent_kind {
        AgentKind::Antigravity => "Antigravity",
        AgentKind::Claude => "Claude",
        AgentKind::Codex => "Codex",
        AgentKind::Harness => "Harness",
    }
}

/// Returns the human-readable reasoning label used in focused-review metadata.
fn review_reasoning_label(reasoning_level: ReasoningLevel) -> &'static str {
    match reasoning_level {
        ReasoningLevel::Low => "Low reasoning",
        ReasoningLevel::Medium => "Medium reasoning",
        ReasoningLevel::High => "High reasoning",
        ReasoningLevel::XHigh => "Extra-high reasoning",
        ReasoningLevel::Max => "Maximum reasoning",
    }
}

/// Formats a focused-review failure for the session output panel.
pub(crate) fn review_failure_message(error: &str) -> String {
    format!("Review assist unavailable: {}", error.trim())
}

/// Returns focused-review markdown available to prompt actions for one
/// session.
pub(crate) fn review_view_text<'a>(
    review_cache: &'a HashMap<SessionId, ReviewCacheEntry>,
    session_id: &str,
) -> Option<&'a str> {
    let cache_entry = review_cache.get(session_id)?;

    match cache_entry {
        ReviewCacheEntry::Ready { text, .. } => Some(text.as_str()),
        ReviewCacheEntry::Loading { .. }
        | ReviewCacheEntry::Failed { .. }
        | ReviewCacheEntry::Suppressed => None,
    }
}

/// Rehydrates cached focused-review states and restores the transient running
/// status after workflows such as sync return a session to `Review`.
pub(crate) fn hydrate_review_transients(
    review_cache: &HashMap<SessionId, ReviewCacheEntry>,
    session_state: &mut SessionState,
) {
    for (session_id, entry) in review_cache {
        if matches!(entry, ReviewCacheEntry::Loading { .. }) {
            mark_session_agent_review(session_state, session_id);
        }
    }

    for session in session_state.all_sessions_mut() {
        hydrate_session_review_transient(review_cache, session);
    }
}

/// Rehydrates one session's focused-review cache entry into its stable display
/// slot, retracting stale display state when the cache no longer owns output.
pub(crate) fn hydrate_review_transient(
    review_cache: &HashMap<SessionId, ReviewCacheEntry>,
    session_state: &mut SessionState,
    session_id: &str,
) {
    if matches!(
        review_cache.get(session_id),
        Some(ReviewCacheEntry::Loading { .. })
    ) {
        mark_session_agent_review(session_state, session_id);
    }

    let Some(session) = session_state.session_mut_for_id(session_id) else {
        return;
    };

    hydrate_session_review_transient(review_cache, session);
}

/// Evicts completed review entries of sessions no loaded page holds while
/// retaining in-flight work.
///
/// A `Loading` entry must survive project switches so its eventual result can
/// still be validated and persisted. Completed entries also remain while
/// their durable write is pending; settled entries of unloaded sessions are
/// removed.
pub(crate) fn prune_review_cache(
    review_cache: &mut HashMap<SessionId, ReviewCacheEntry>,
    pending_persistence: &HashMap<SessionId, FocusedReviewPersistence>,
    session_state: &SessionState,
) {
    let loaded_session_ids = session_state
        .all_sessions()
        .map(|session| session.id.as_str())
        .collect::<HashSet<_>>();

    review_cache.retain(|session_id, cache_entry| {
        loaded_session_ids.contains(session_id.as_str())
            || matches!(cache_entry, ReviewCacheEntry::Loading { .. })
            || pending_persistence.contains_key(session_id)
    });
}

/// Keeps a completed focused review at the position established by its
/// loading row, falling back to completed-turn placement for restored output.
pub(crate) fn focused_review_result_anchor(session: &Session) -> TransientMessageAnchor {
    session
        .transient_messages
        .get(TransientMessageSlot::Review)
        .map_or(TransientMessageAnchor::AfterCompletedTurn, |message| {
            message.anchor
        })
}

/// Returns the finished or failed focused review that `session` shows, as
/// the session view shows it under the transcript.
///
/// `Loading` and `Suppressed` entries give `None`: the status line
/// describes a running review instead. The text is the raw review, without
/// the terminal's `/apply` hint.
pub(crate) fn shown_focused_review(
    review_cache: &HashMap<SessionId, ReviewCacheEntry>,
    session: &Session,
) -> Option<ag_session::SessionFocusedReview> {
    match shown_review_entry(review_cache, session)? {
        ReviewCacheEntry::Ready { text, .. } => {
            Some(ag_session::SessionFocusedReview::Ready { text: text.clone() })
        }
        ReviewCacheEntry::Failed { error, .. } => Some(ag_session::SessionFocusedReview::Failed {
            message: review_failure_message(error),
        }),
        ReviewCacheEntry::Loading { .. } | ReviewCacheEntry::Suppressed => None,
    }
}

/// Identifies the focused review that [`shown_focused_review`] reports for
/// `session`, without copying its text.
///
/// Every `Ready` or `Failed` entry carries its own invocation token, so the
/// token changes whenever the shown review does.
pub(crate) fn shown_focused_review_id(
    review_cache: &HashMap<SessionId, ReviewCacheEntry>,
    session: &Session,
) -> Option<Uuid> {
    match shown_review_entry(review_cache, session)? {
        ReviewCacheEntry::Ready { request_id, .. }
        | ReviewCacheEntry::Failed { request_id, .. } => Some(*request_id),
        ReviewCacheEntry::Loading { .. } | ReviewCacheEntry::Suppressed => None,
    }
}

/// Returns the cache entry of `session` while its status shows focused
/// review output.
fn shown_review_entry<'a>(
    review_cache: &'a HashMap<SessionId, ReviewCacheEntry>,
    session: &Session,
) -> Option<&'a ReviewCacheEntry> {
    if !shows_focused_review(session.status) {
        return None;
    }

    review_cache.get(&session.id)
}

/// Returns whether a session in `status` shows its focused review.
fn shows_focused_review(status: Status) -> bool {
    matches!(
        status,
        Status::Review
            | Status::Question
            | Status::AgentReview
            | Status::Watching
            | Status::Rebasing
    )
}

/// Synchronizes one session's focused-review display slot from the canonical
/// cache state.
fn hydrate_session_review_transient(
    review_cache: &HashMap<SessionId, ReviewCacheEntry>,
    session: &mut Session,
) {
    if !shows_focused_review(session.status) {
        session
            .transient_messages
            .retract(TransientMessageSlot::Review);

        return;
    }
    let Some(cache_entry) = review_cache.get(&session.id) else {
        session
            .transient_messages
            .retract(TransientMessageSlot::Review);

        return;
    };
    let (anchor, body) = match cache_entry {
        ReviewCacheEntry::Loading {
            review_agent,
            progress,
            ..
        } => (
            TransientMessageAnchor::Tail,
            TransientMessageBody::Loading(review_progress_message(*review_agent, *progress)),
        ),
        ReviewCacheEntry::Ready { text, .. } => (
            focused_review_result_anchor(session),
            TransientMessageBody::Markdown(text.clone()),
        ),
        ReviewCacheEntry::Failed { error, .. } => (
            focused_review_result_anchor(session),
            TransientMessageBody::Plain(review_failure_message(error)),
        ),
        ReviewCacheEntry::Suppressed => {
            session
                .transient_messages
                .retract(TransientMessageSlot::Review);

            return;
        }
    };

    session.transient_messages.upsert(TransientMessage {
        anchor,
        body,
        lifecycle: TransientMessageLifecycle::ClearOnNewTurn,
        slot: TransientMessageSlot::Review,
        turn_position: session.latest_user_prompt_position(),
    });
}

/// Builds the startup focused-review cache from persisted rows.
pub(crate) fn review_cache_from_rows(
    focused_review_rows: Vec<SessionFocusedReviewRow>,
) -> HashMap<SessionId, ReviewCacheEntry> {
    focused_review_rows
        .into_iter()
        .filter_map(|row| {
            let diff_hash = row.diff_hash.parse::<u64>().ok()?;

            Some((
                SessionId::from(row.session_id),
                ReviewCacheEntry::Ready {
                    request_id: Uuid::new_v4(),
                    diff_hash,
                    text: row.text,
                },
            ))
        })
        .collect()
}

/// Spawns focused review and returns its unique invocation token before the
/// foreground owner can process any emitted events.
pub(crate) async fn start_review_assist(
    services: &crate::app::AppServices,
    review_agent: ReviewAgent,
    session_id: &str,
    session_folder: &Path,
    diff_hash: u64,
    review_diff: &str,
    session_chat_history: Option<&str>,
) -> Uuid {
    let request_id = Uuid::new_v4();
    let (review_selection, reasoning_level, speed_mode) = normalize_review_agent(review_agent);

    // Review graph nodes hold background-reader leases, so child calls use
    // the unleased client; nested leases could wait behind a queued writer.
    let run_client = ag_worker::scoped_client(
        services.run_client(),
        ag_worker::RunScope {
            session_id: Some(session_id.to_string()),
            purpose: Some("focused review".to_string()),
            usage_purpose: Some(ag_contracts::UsagePurpose::Review),
            ..ag_worker::RunScope::default()
        },
    );
    task::TaskService::spawn_review_assist_task_with_client(
        task::ReviewAssistTaskInput {
            request_id,
            app_event_tx: services.event_sender(),
            diff_hash,
            fs_client: services.fs_client(),
            graph_host: services.review_graph_host(),
            reasoning_level,
            review_diff: review_diff.to_string(),
            review_selection,
            session_chat_history: session_chat_history.map(str::to_string),
            session_folder: session_folder.to_path_buf(),
            session_id: SessionId::from(session_id),
            speed_mode,
        },
        run_client,
    )
    .await;

    request_id
}

/// Returns the review agent for one session: the configured review agent when
/// its CLI is installed or it names a Harness model in
/// `ready_harness_models`, otherwise the session's own selection, so a
/// Harness session in a launch without CLIs never reviews through a missing
/// CLI.
pub(crate) fn session_review_agent(
    review_agent: ReviewAgent,
    session_agent: AgentSelection,
    available_agent_kinds: &[AgentKind],
    ready_harness_models: &[AgentModel],
) -> ReviewAgent {
    let (review_selection, reasoning_level, speed_mode) = review_agent;
    let is_ready_harness_review = review_selection.kind() == AgentKind::Harness
        && ready_harness_models.contains(&review_selection.model());
    if available_agent_kinds.contains(&review_selection.kind()) || is_ready_harness_review {
        return review_agent;
    }

    normalize_review_agent((session_agent, reasoning_level, speed_mode))
}

pub(crate) fn normalize_review_agent(review_agent: ReviewAgent) -> ReviewAgent {
    let (review_selection, reasoning_level, speed_mode) = review_agent;
    let speed_mode = setting::normalized_speed_mode(review_selection, speed_mode);

    (review_selection, reasoning_level, speed_mode)
}

/// Marks one review-ready session as transient `AgentReview` while focused
/// review generation is running.
///
/// A `Watching` session pauses watching for the review; it returns to
/// `Review` afterwards and the review-watch reducer resumes watching.
pub(crate) fn mark_session_agent_review(session_state: &mut SessionState, session_id: &str) {
    for review_ready_status in [Status::Review, Status::Watching] {
        update_transient_review_status(
            session_state,
            session_id,
            review_ready_status,
            Status::AgentReview,
        );
    }
}

/// Applies review assist updates for all sessions in one reducer batch.
pub(crate) fn apply_review_updates(
    review_cache: &mut HashMap<SessionId, ReviewCacheEntry>,
    session_state: &mut SessionState,
    review_updates: Vec<(SessionId, ReviewUpdate)>,
) -> Vec<FocusedReviewPersistence> {
    let mut persistence_updates = Vec::new();

    for (session_id, review_update) in review_updates {
        if let Some(persistence_update) =
            apply_review_update(review_cache, session_state, &session_id, review_update)
        {
            persistence_updates.push(persistence_update);
        }
    }

    persistence_updates
}

/// Records a terminal focused-review failure when preparation cannot load a
/// diff for review generation.
pub(crate) fn fail_review_preparation(
    review_cache: &mut HashMap<SessionId, ReviewCacheEntry>,
    session_state: &mut SessionState,
    session_id: &SessionId,
    error: String,
) -> FocusedReviewPersistence {
    let diff_hash = diff_content_hash("");
    let request_id = Uuid::new_v4();
    review_cache.insert(
        session_id.clone(),
        ReviewCacheEntry::Failed {
            diff_hash,
            request_id,
            error,
        },
    );
    hydrate_review_transient(review_cache, session_state, session_id);

    FocusedReviewPersistence {
        generation_request_id: None,
        request_id,
        diff_hash: Some(diff_hash),
        session_id: session_id.clone(),
        status: FocusedReviewStatus::Failed,
        text: None,
    }
}

/// Applies one review assist update to cache and session review status.
fn apply_review_update(
    review_cache: &mut HashMap<SessionId, ReviewCacheEntry>,
    session_state: &mut SessionState,
    session_id: &str,
    review_update: ReviewUpdate,
) -> Option<FocusedReviewPersistence> {
    let ReviewUpdate {
        diff_hash,
        request_id,
        result,
    } = review_update;
    crate::diag!(
        "review_update session={session_id} req={request_id} hash={diff_hash} ok={} cache={}",
        result.is_ok(),
        diag_cache_kind(review_cache.get(session_id))
    );
    let cache_entry = review_cache.get(session_id)?;

    if !matches!(cache_entry, ReviewCacheEntry::Loading { .. })
        || cache_entry.diff_hash() != Some(diff_hash)
        || cache_entry.request_id() != Some(request_id)
    {
        crate::diag!("review_update DROPPED session={session_id}");
        return None;
    }

    let persistence_update = FocusedReviewPersistence {
        generation_request_id: Some(request_id),
        request_id,
        diff_hash: Some(diff_hash),
        session_id: SessionId::from(session_id),
        status: result.as_ref().map_or(FocusedReviewStatus::Failed, |text| {
            FocusedReviewStatus::for_text(text)
        }),
        text: result.as_ref().ok().cloned(),
    };
    review_cache.insert(
        SessionId::from(session_id),
        ReviewCacheEntry::from_result(diff_hash, request_id, &result),
    );
    if let Some(session) = session_state.session_mut_for_id(session_id) {
        let anchor = focused_review_result_anchor(session);
        let body = match &result {
            Ok(review_text) => TransientMessageBody::Markdown(review_text.clone()),
            Err(error) => TransientMessageBody::Plain(review_failure_message(error)),
        };
        session.transient_messages.upsert(TransientMessage {
            anchor,
            body,
            lifecycle: TransientMessageLifecycle::ClearOnNewTurn,
            slot: TransientMessageSlot::Review,
            turn_position: session.latest_user_prompt_position(),
        });
    }
    restore_session_review_status(session_state, session_id);

    Some(persistence_update)
}

/// Restores one transient `AgentReview` session back to `Review` after the
/// focused-review task completes.
pub(crate) fn restore_session_review_status(session_state: &mut SessionState, session_id: &str) {
    update_transient_review_status(
        session_state,
        session_id,
        Status::AgentReview,
        Status::Review,
    );
}

/// Updates one session snapshot and live handle when a transient review status
/// transition still matches the expected current status.
fn update_transient_review_status(
    session_state: &mut SessionState,
    session_id: &str,
    current_status: Status,
    next_status: Status,
) {
    session_state.transition_status_if_current(session_id, current_status, next_status);
}

#[cfg(test)]
#[path = "review_test.rs"]
mod tests;
