//! Branch-publish workflow helpers for session review branches.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ag_forge as forge;
use ag_git::{BranchPushOutcome, GitClient, SessionBranchPush, SessionPushExpectation};
use ag_telemetry::{Outcome, Span};
use ag_worker::RunClient;
use tokio::sync::mpsc;

use super::session::{self, unix_timestamp_from_system_time};
use crate::app::service::SessionUpdateVersionMap;
use crate::app::{AppEvent, review_request};
use crate::domain::agent::AgentSelection;
use crate::domain::session::{PublishBranchAction, ReviewRequest, Session, SessionId, Status};
use crate::domain::session_message::SessionTranscript;
use crate::domain::transcript_notice::TranscriptNotice;
use crate::infra::clock::Clock;
use crate::infra::db;

/// Session snapshot cloned into a branch-publish background task.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BranchPublishTaskSession {
    /// Review-request target branch used when a forge link is generated after
    /// push.
    pub(crate) base_branch: String,
    /// Session worktree used for git push and remote inspection.
    pub(crate) folder: PathBuf,
    /// Stable session identifier.
    pub(crate) id: SessionId,
    /// Persisted upstream reference from a previous push, when the session
    /// already tracks one.
    pub(crate) published_upstream_ref: Option<String>,
    /// Persisted linked review request, when the session already tracks one.
    pub(crate) review_request: Option<ReviewRequest>,
    /// Current session lifecycle state checked before push.
    pub(crate) status: Status,
}

impl BranchPublishTaskSession {
    /// Builds one background-task snapshot from a live session row.
    pub(crate) fn from_session(session: &Session) -> Self {
        Self {
            base_branch: session.base_branch.clone(),
            folder: session.folder.clone(),
            id: session.id.clone(),
            published_upstream_ref: session.published_upstream_ref.clone(),
            review_request: session.review_request.clone(),
            status: session.status,
        }
    }
}

/// Session snapshot and shared operation lock moved into one publish task.
pub(crate) struct BranchPublishTaskContext {
    /// Event sink for post-push review-comment notices.
    pub(crate) app_event_tx: mpsc::UnboundedSender<AppEvent>,
    /// Serializes manual publishing with other branch mutations for the same
    /// session.
    pub(crate) branch_operation_lock: Arc<tokio::sync::Mutex<()>>,
    /// Scoped worker client for review-request description generation.
    pub(crate) run_client: Arc<dyn RunClient>,
    /// Immutable session data used throughout the background workflow.
    pub(crate) session: BranchPublishTaskSession,
    /// Agent/model used by review-request utilities.
    pub(crate) session_agent: AgentSelection,
    /// Shared transcript projection versions.
    pub(crate) session_update_versions: SessionUpdateVersionMap,
    /// Live transcript receiving durable review-comment progress.
    pub(crate) transcript: Arc<Mutex<SessionTranscript>>,
}

/// Final reducer payload for a completed branch-publish background action.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BranchPublishActionUpdate {
    /// Worker operation of a review-request publication; `None` for a plain
    /// branch push.
    pub(crate) operation_id: Option<String>,
    /// Branch-publish task result routed through the reducer.
    pub(crate) result: BranchPublishTaskResult,
    /// Session id targeted by the completed action.
    pub(crate) session_id: SessionId,
}

/// Error payload shown inline in session chat for branch-publish failures.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BranchPublishTaskFailure {
    /// Whether the failure represents a blocked state (e.g. auth required)
    /// rather than an execution error.
    pub(crate) is_blocked: bool,
    /// Inline body text describing the failure.
    pub(crate) message: String,
    /// Inline title shown for the failure.
    pub(crate) title: String,
}

impl BranchPublishTaskFailure {
    /// Builds one blocked-state popup payload from an actionable message.
    pub(crate) fn blocked(publish_branch_action: PublishBranchAction, message: String) -> Self {
        Self {
            is_blocked: true,
            message,
            title: match publish_branch_action {
                PublishBranchAction::Push => "Branch push blocked".to_string(),
                PublishBranchAction::PublishPullRequest => {
                    "Review request publish blocked".to_string()
                }
            },
        }
    }

    /// Builds one failure-state popup payload from an execution error.
    pub(crate) fn failed(publish_branch_action: PublishBranchAction, message: String) -> Self {
        Self {
            is_blocked: false,
            message,
            title: match publish_branch_action {
                PublishBranchAction::Push => "Branch push failed".to_string(),
                PublishBranchAction::PublishPullRequest => {
                    "Review request publish failed".to_string()
                }
            },
        }
    }

    /// Classifies a failure for its execution span. Blocked publications did
    /// not complete, so they are failures too.
    pub(crate) fn trace_outcome(_failure: &Self) -> Outcome {
        Outcome::Failed
    }
}

/// Successful outcome returned by a branch-publish background action.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum BranchPublishTaskSuccess {
    /// Carries the pushed branch name and persisted upstream reference.
    Pushed {
        /// Remote branch name that was pushed successfully.
        branch_name: String,
        /// Optional forge-native metadata that can open or describe the new
        /// review-request flow.
        review_request_creation: Option<ReviewRequestCreationInfo>,
        /// Persisted upstream ref recorded after the successful push.
        upstream_reference: String,
    },
    /// Carries the pushed branch name, linked review request, and upstream
    /// ref.
    PullRequestPublished {
        /// Remote branch name that was pushed successfully.
        branch_name: String,
        /// Persisted review-request summary refreshed or created by the action.
        review_request: ReviewRequest,
        /// Persisted upstream ref recorded after the successful push.
        upstream_reference: String,
    },
}

/// Reducer-friendly result for a completed branch-publish background action.
pub(crate) type BranchPublishTaskResult =
    Result<BranchPublishTaskSuccess, BranchPublishTaskFailure>;

/// Extracts the review request created by a completed publish action.
///
/// # Errors
/// Returns the user-facing publish failure, or an invariant error when a
/// plain branch-push result is supplied for review-request creation.
pub(crate) fn review_request_from_publish_result(
    result: &BranchPublishTaskResult,
) -> Result<ReviewRequest, String> {
    match result {
        Ok(BranchPublishTaskSuccess::PullRequestPublished { review_request, .. }) => {
            Ok(review_request.clone())
        }
        Ok(BranchPublishTaskSuccess::Pushed { .. }) => {
            Err("Review-request publishing completed without a review request".to_string())
        }
        Err(BranchPublishTaskFailure { message, .. }) => Err(message.clone()),
    }
}

/// Forge-specific metadata used to describe one review-request creation path
/// after a branch push.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReviewRequestCreationInfo {
    /// Forge family that can open or create the follow-up review request.
    pub(crate) forge_kind: forge::ForgeKind,
    /// Optional forge-native URL for starting the review-request flow.
    pub(crate) web_url: Option<String>,
}

/// Returns the inline loading label for one branch-publish action.
pub(crate) fn branch_publish_loading_label(publish_branch_action: PublishBranchAction) -> String {
    match publish_branch_action {
        PublishBranchAction::Push => "Pushing branch...".to_string(),
        PublishBranchAction::PublishPullRequest => "Publishing review request...".to_string(),
    }
}

/// Returns the inline label shown while review-request creation waits behind
/// an active session turn.
pub(crate) fn review_request_queued_label() -> String {
    "review request — publish after this turn".to_string()
}

/// Returns the inline success title for a completed branch-publish action.
pub(crate) fn branch_publish_success_title(publish_branch_action: PublishBranchAction) -> String {
    match publish_branch_action {
        PublishBranchAction::Push => "Branch pushed".to_string(),
        PublishBranchAction::PublishPullRequest => "Review request published".to_string(),
    }
}

/// Returns the success popup body for one completed branch push.
pub(crate) fn branch_push_success_message(
    branch_name: &str,
    review_request_creation: Option<&ReviewRequestCreationInfo>,
) -> String {
    match review_request_creation {
        Some(ReviewRequestCreationInfo {
            forge_kind,
            web_url: Some(review_request_creation_url),
        }) => format!(
            "Pushed session branch `{branch_name}`.\n\nOpen this link to create the {}:\n{}",
            forge_kind.review_request_name(),
            review_request_creation_url
        ),
        Some(ReviewRequestCreationInfo {
            forge_kind,
            web_url: None,
        }) => format!(
            "Pushed session branch `{branch_name}`.\n\nCreate the {} manually from your forge UI.",
            forge_kind.review_request_name()
        ),
        None => format!(
            "Pushed session branch `{branch_name}`.\n\nCreate the review request manually from \
             your forge UI."
        ),
    }
}

/// Returns the durable transcript notice for one completed review-request
/// publish.
pub(crate) fn review_request_created_notice(review_request: &ReviewRequest) -> String {
    TranscriptNotice::ReviewRequest.format(format!(
        "Created {} {}",
        review_request
            .summary
            .forge_kind
            .review_request_short_name(),
        review_request.summary.web_url
    ))
}

/// Executes one background branch-publish action while holding the session's
/// shared branch-operation lock.
pub(crate) async fn run_branch_publish_action(
    publish_branch_action: PublishBranchAction,
    branch_publish_context: BranchPublishTaskContext,
    db: db::AppRepositories,
    clock: Arc<dyn Clock>,
    git_client: Arc<dyn GitClient>,
    review_request_client: Arc<dyn forge::ReviewRequestClient>,
    remote_branch_name: Option<String>,
) -> BranchPublishTaskResult {
    let BranchPublishTaskContext {
        app_event_tx,
        branch_operation_lock,
        run_client,
        session: branch_publish_session,
        session_agent,
        session_update_versions,
        transcript,
    } = branch_publish_context;
    let _branch_operation_guard = branch_operation_lock.lock_owned().await;
    let review_sync = session::ReviewCommentSyncInput {
        app_event_tx,
        db: db.clone(),
        folder: branch_publish_session.folder.clone(),
        git_client: Arc::clone(&git_client),
        review_request_client: Arc::clone(&review_request_client),
        session_id: branch_publish_session.id.clone(),
        session_update_versions,
        transcript: Arc::clone(&transcript),
    };

    let result = match publish_branch_action {
        PublishBranchAction::Push => {
            push_session_branch(
                publish_branch_action,
                &branch_publish_session,
                db,
                git_client,
                remote_branch_name.as_deref(),
            )
            .await
        }
        PublishBranchAction::PublishPullRequest => {
            publish_pull_request(
                &branch_publish_session,
                clock,
                review_request_client,
                &review_request::ReviewRequestGenerator {
                    db: &db,
                    folder: &branch_publish_session.folder,
                    git_client: &git_client,
                    run_client: run_client.as_ref(),
                    session_agent,
                    session_id: &branch_publish_session.id,
                    transcript: &transcript,
                },
                remote_branch_name.as_deref(),
            )
            .await
        }
    };
    if result.is_ok() {
        session::resolve_review_comments_after_push(&review_sync).await;
    }

    result
}

/// Returns whether `normalized_detail` (already lower-cased) contains any
/// credential- or authentication-related keywords produced by git remote
/// operations.
pub(crate) fn has_authentication_error_keywords(normalized_detail: &str) -> bool {
    normalized_detail.contains("authentication failed")
        || normalized_detail.contains("terminal prompts disabled")
        || normalized_detail.contains("could not read username")
        || normalized_detail.contains("could not read password")
        || normalized_detail.contains("permission denied")
        || normalized_detail.contains("access denied")
        || normalized_detail.contains("not authorized")
        || normalized_detail.contains("support for password authentication was removed")
        || normalized_detail.contains("the requested url returned error: 403")
        || normalized_detail.contains("repository not found")
}

/// Returns whether error output looks like a git push authentication failure.
pub(crate) fn is_git_push_authentication_error(detail_message: &str) -> bool {
    let normalized_detail = detail_message.to_ascii_lowercase();

    let is_push_context = normalized_detail.contains("git push failed")
        || (normalized_detail.contains("push")
            && (normalized_detail.contains("remote") || normalized_detail.contains("origin")));
    if !is_push_context {
        return false;
    }

    has_authentication_error_keywords(&normalized_detail)
}

/// Attempts to infer one forge kind from a git push authentication failure.
pub(crate) fn detected_forge_kind_from_git_push_error(
    detail_message: &str,
) -> Option<forge::ForgeKind> {
    let normalized_detail = detail_message.to_ascii_lowercase();

    if let Some(forge_kind) = detected_forge_kind_from_push_auth_url(&normalized_detail) {
        return Some(forge_kind);
    }

    if let Some(forge_kind) = detected_forge_kind_from_text(detail_message) {
        return Some(forge_kind);
    }

    if normalized_detail.contains(" gh ") {
        return Some(forge::ForgeKind::GitHub);
    }

    if normalized_detail.contains(" glab ") {
        return Some(forge::ForgeKind::GitLab);
    }

    None
}

/// Returns the user-facing retry guidance phrase for one publish action.
fn retry_action_text(publish_branch_action: PublishBranchAction) -> &'static str {
    match publish_branch_action {
        PublishBranchAction::Push => "push the branch again",
        PublishBranchAction::PublishPullRequest => "publish the review request again",
    }
}

/// Returns actionable copy for one git push authentication failure.
pub(crate) fn git_push_authentication_message(
    forge_kind: Option<forge::ForgeKind>,
    retry_action: &str,
) -> String {
    match forge_kind {
        Some(forge::ForgeKind::GitHub) => format!(
            "Git push requires authentication for this repository.\nAuthorize git access, then \
             {retry_action}.\nRun `gh auth login`, or configure credentials with a PAT/SSH key."
        ),
        Some(forge::ForgeKind::GitLab) => format!(
            "Git push requires authentication for this repository.\nAuthorize git access, then \
             {retry_action}.\nRun `glab auth login`, or configure credentials with a PAT/SSH key."
        ),
        None => format!(
            "Git push requires authentication for this repository.\nAuthorize git access, then \
             {retry_action}.\nConfigure Git credentials with a PAT/SSH key or credential helper."
        ),
    }
}

/// Pushes one session branch to the configured Git remote.
pub(crate) async fn push_session_branch(
    publish_branch_action: PublishBranchAction,
    branch_publish_session: &BranchPublishTaskSession,
    db: db::AppRepositories,
    git_client: Arc<dyn GitClient>,
    remote_branch_name: Option<&str>,
) -> BranchPublishTaskResult {
    if !branch_publish_session.status.allows_review_actions() {
        return Err(BranchPublishTaskFailure::failed(
            publish_branch_action,
            "Session must be in review to push the branch.".to_string(),
        ));
    }

    let branch_name = remote_branch_name.map_or_else(
        || session::session_branch(&branch_publish_session.id),
        str::to_string,
    );
    let push_outcome = push_session_branch_to_remote(
        &db,
        branch_publish_session.folder.clone(),
        git_client.clone(),
        publish_branch_action,
        &branch_publish_session.id,
        remote_branch_name,
        branch_publish_session.published_upstream_ref.as_deref(),
    )
    .await?;
    let review_request_creation = branch_review_request_creation_info(
        branch_publish_session,
        (&db, git_client),
        &branch_name,
    )
    .await;

    Ok(BranchPublishTaskSuccess::Pushed {
        branch_name,
        review_request_creation,
        upstream_reference: push_outcome.upstream_reference,
    })
}

/// Pushes one session branch, then creates or refreshes its forge review
/// request.
async fn publish_pull_request(
    branch_publish_session: &BranchPublishTaskSession,
    clock: Arc<dyn Clock>,
    review_request_client: Arc<dyn forge::ReviewRequestClient>,
    generator: &review_request::ReviewRequestGenerator<'_>,
    remote_branch_name: Option<&str>,
) -> BranchPublishTaskResult {
    if !branch_publish_session.status.allows_review_actions() {
        return Err(BranchPublishTaskFailure::failed(
            PublishBranchAction::PublishPullRequest,
            "Session must be in review to publish the review request.".to_string(),
        ));
    }

    let branch_name = remote_branch_name.map_or_else(
        || session::session_branch(&branch_publish_session.id),
        str::to_string,
    );
    let remote = review_request_remote(
        branch_publish_session,
        (generator.db, Arc::clone(generator.git_client)),
        review_request_client.as_ref(),
    )
    .await?;
    let existing_display_id = existing_review_request_display_id(
        branch_publish_session,
        review_request_client.as_ref(),
        remote.clone(),
        &branch_name,
    )
    .await?;
    if existing_display_id.is_none() {
        ensure_review_target_published(
            branch_publish_session,
            generator.db,
            generator.git_client.as_ref(),
        )
        .await?;
    }

    let push_outcome = push_session_branch_to_remote(
        generator.db,
        branch_publish_session.folder.clone(),
        Arc::clone(generator.git_client),
        PublishBranchAction::PublishPullRequest,
        &branch_publish_session.id,
        remote_branch_name,
        branch_publish_session.published_upstream_ref.as_deref(),
    )
    .await?;
    let review_request = Span::child("review_request.publish")
        .run(
            create_or_refresh_review_request(
                branch_publish_session,
                &clock,
                review_request_client,
                generator,
                remote,
                branch_name.clone(),
                existing_display_id,
            ),
            BranchPublishTaskFailure::trace_outcome,
        )
        .await?;

    Ok(BranchPublishTaskSuccess::PullRequestPublished {
        branch_name,
        review_request,
        upstream_reference: push_outcome.upstream_reference,
    })
}

/// Returns the display id of the review request that publication refreshes:
/// the session's linked request, or an open one the forge already has for
/// `source_branch`. `None` means publication creates a new review request.
async fn existing_review_request_display_id(
    branch_publish_session: &BranchPublishTaskSession,
    review_request_client: &dyn forge::ReviewRequestClient,
    remote: forge::ForgeRemote,
    source_branch: &str,
) -> Result<Option<String>, BranchPublishTaskFailure> {
    if let Some(review_request) = &branch_publish_session.review_request {
        return Ok(Some(review_request.summary.display_id.clone()));
    }

    let discovered_review_request = review_request_client
        .find_by_source_branch(remote, source_branch.to_string())
        .await
        .map_err(|error| {
            BranchPublishTaskFailure::failed(
                PublishBranchAction::PublishPullRequest,
                error.detail_message(),
            )
        })?;

    Ok(discovered_review_request.map(|summary| summary.display_id))
}

/// Blocks a new review request before pushing when its target, the session
/// base branch, is absent from the remote, such as a local-only branch or one
/// deleted after its own review request merged. An existing review request
/// keeps its own target, so callers skip this check when refreshing one.
async fn ensure_review_target_published(
    branch_publish_session: &BranchPublishTaskSession,
    db: &db::AppRepositories,
    git_client: &dyn GitClient,
) -> Result<(), BranchPublishTaskFailure> {
    let base_branch = &branch_publish_session.base_branch;
    let (common_dir, remote) = recorded_target(
        db,
        git_client,
        branch_publish_session.id.as_str(),
        PublishBranchAction::PublishPullRequest,
    )
    .await?;
    let is_published = remote_branch_exists(
        git_client,
        (common_dir, remote.fetch_url),
        base_branch,
        PublishBranchAction::PublishPullRequest,
    )
    .await?;
    if is_published {
        return Ok(());
    }

    Err(BranchPublishTaskFailure::blocked(
        PublishBranchAction::PublishPullRequest,
        format!(
            "Base branch `{base_branch}` does not exist on the remote, so a review request cannot \
             target it. It may be local-only, or deleted after it merged. Push `{base_branch}`, \
             then {}.",
            retry_action_text(PublishBranchAction::PublishPullRequest)
        ),
    ))
}

/// Pushes the session branch to the remote the host recorded for the
/// session, never one the repository's configuration names now, and
/// persists the resulting upstream reference.
///
/// Every forced push names the remote value it expects, never a bare
/// `--force-with-lease`, whose expectation a background fetch moves: a first
/// push to a new `remote_branch_name` expects the branch absent, after a
/// pre-flight lookup blocks one that exists, and a push to the session's
/// published branch expects the commit the session last pushed there. Where
/// that commit is unknown or the branch has moved, the push only creates a
/// missing branch, replaces one at a commit the session branch once had as
/// its tip, or fast-forwards an existing one, and otherwise stops with a
/// message naming what the remote holds, overwriting nothing. Without a
/// caller-supplied branch name, the default session branch name is still
/// pushed explicitly so Git does not reuse an inherited base-branch upstream
/// such as `origin/main`. The push is traced as a `branch.push` interval of
/// the current workflow.
pub(crate) async fn push_session_branch_to_remote(
    db: &db::AppRepositories,
    folder: PathBuf,
    git_client: Arc<dyn GitClient>,
    publish_branch_action: PublishBranchAction,
    session_id: &str,
    remote_branch_name: Option<&str>,
    published_upstream_ref: Option<&str>,
) -> Result<BranchPushOutcome, BranchPublishTaskFailure> {
    Span::child("branch.push")
        .run(
            push_and_record_session_branch(
                db,
                folder,
                git_client,
                publish_branch_action,
                session_id,
                remote_branch_name,
                published_upstream_ref,
            ),
            BranchPublishTaskFailure::trace_outcome,
        )
        .await
}

/// Performs the untraced push described by [`push_session_branch_to_remote`].
async fn push_and_record_session_branch(
    db: &db::AppRepositories,
    folder: PathBuf,
    git_client: Arc<dyn GitClient>,
    publish_branch_action: PublishBranchAction,
    session_id: &str,
    remote_branch_name: Option<&str>,
    published_upstream_ref: Option<&str>,
) -> Result<BranchPushOutcome, BranchPublishTaskFailure> {
    let target_branch =
        remote_branch_name.map_or_else(|| session::session_branch(session_id), str::to_string);
    ensure_session_branch_push_safe(
        git_client.as_ref(),
        folder.clone(),
        publish_branch_action,
        session_id,
    )
    .await?;
    if let Some((published_remote, _)) =
        published_upstream_ref.and_then(|upstream| upstream.split_once('/'))
        && published_remote != ag_git::SESSION_REMOTE
    {
        return Err(BranchPublishTaskFailure::blocked(
            publish_branch_action,
            format!(
                "This session's branch was published to `{published_remote}`, but Agentty pushes \
                 only to `{}` at the address recorded when the session started.",
                ag_git::SESSION_REMOTE
            ),
        ));
    }
    let (common_dir, remote) =
        recorded_target(db, git_client.as_ref(), session_id, publish_branch_action).await?;

    if let Some(target_branch) = remote_branch_name
        && published_upstream_ref.is_none()
    {
        let already_exists = remote_branch_exists(
            git_client.as_ref(),
            (common_dir.clone(), remote.fetch_url.clone()),
            target_branch,
            publish_branch_action,
        )
        .await?;

        if already_exists {
            return Err(BranchPublishTaskFailure::blocked(
                publish_branch_action,
                format!(
                    "Remote branch `{target_branch}` already exists. Choose a different name or \
                     use the default session branch."
                ),
            ));
        }
    }

    let expectation = if remote_branch_name.is_some() && published_upstream_ref.is_none() {
        SessionPushExpectation::Absent
    } else {
        published_push_expectation(db, session_id, published_upstream_ref, &target_branch)
            .await
            .map_err(|error| {
                BranchPublishTaskFailure::failed(
                    publish_branch_action,
                    format!("Failed to read what this session last pushed: {error}"),
                )
            })?
    };
    let (outcome, commit) = push_without_overwriting(
        git_client.as_ref(),
        (&folder, &common_dir),
        (&remote, &target_branch),
        expectation,
        publish_branch_action,
    )
    .await?;

    db.sessions()
        .record_session_published_push(session_id, &outcome.upstream_reference, &commit)
        .await
        .map_err(|error| {
            BranchPublishTaskFailure::failed(
                publish_branch_action,
                format!(
                    "Branch push succeeded, but Agentty could not persist the upstream reference: \
                     {error}"
                ),
            )
        })?;

    Ok(outcome)
}

/// Pushes the session branch at `folder` to `target_branch` at the recorded
/// addresses of `remote` under `expectation` and returns the outcome and
/// the pushed commit. A refused lease on the session's last push is retried
/// as a push with no record, which overwrites only the session branch's own
/// earlier tips; any other refusal stops with a message naming what the
/// remote branch holds.
async fn push_without_overwriting(
    git_client: &dyn GitClient,
    (folder, common_dir): (&std::path::Path, &std::path::Path),
    (remote, target_branch): (&ag_git::RemoteAddresses, &str),
    expectation: SessionPushExpectation,
    publish_branch_action: PublishBranchAction,
) -> Result<(BranchPushOutcome, String), BranchPublishTaskFailure> {
    let retry_text = retry_action_text(publish_branch_action);
    let mut pushed = push_branch_under(
        git_client,
        (folder, common_dir),
        (remote, target_branch),
        expectation.clone(),
    )
    .await
    .map_err(|error| push_failure(publish_branch_action, retry_text, &error))?;
    // The branch no longer holds what this session last pushed. Pushing
    // without that record creates it again when it was deleted, replaces it
    // when it holds an earlier tip of the session branch, and otherwise only
    // fast-forwards it, which never overwrites anyone else's commit.
    let expected_last_push = matches!(expectation, SessionPushExpectation::Commit(_));
    if expected_last_push && !matches!(pushed, SessionBranchPush::Pushed { .. }) {
        pushed = push_branch_under(
            git_client,
            (folder, common_dir),
            (remote, target_branch),
            SessionPushExpectation::Unknown,
        )
        .await
        .map_err(|error| push_failure(publish_branch_action, retry_text, &error))?;
    }
    match pushed {
        SessionBranchPush::Pushed { outcome, commit } => Ok((outcome, commit)),
        SessionBranchPush::Moved { remote_head } | SessionBranchPush::Diverged { remote_head }
            if expected_last_push =>
        {
            Err(BranchPublishTaskFailure::blocked(
                publish_branch_action,
                format!(
                    "The remote branch `{target_branch}` moved since this session last pushed: it \
                     now holds {}. Agentty did not overwrite it. Bring that work into the session \
                     branch, or publish to a different branch name, then {retry_text}.",
                    remote_head_label(remote_head.as_deref())
                ),
            ))
        }
        SessionBranchPush::Moved { remote_head } | SessionBranchPush::Diverged { remote_head } => {
            Err(BranchPublishTaskFailure::blocked(
                publish_branch_action,
                format!(
                    "The remote branch `{target_branch}` has commits this session did not push: \
                     it holds {}. Agentty did not overwrite them. Bring them into the session \
                     branch, or publish to a different branch name, then {retry_text}.",
                    remote_head_label(remote_head.as_deref())
                ),
            ))
        }
    }
}

/// What the session's push to `target_branch` expects there: the commit it
/// last pushed when `target_branch` is its published branch and it recorded
/// one, and otherwise no record, under which the push forces only over an
/// earlier tip of the session branch.
async fn published_push_expectation(
    db: &db::AppRepositories,
    session_id: &str,
    published_upstream_ref: Option<&str>,
    target_branch: &str,
) -> Result<SessionPushExpectation, db::DbError> {
    let is_published_branch = published_upstream_ref.is_some_and(|upstream| {
        session::remote_branch_name_from_upstream_ref(upstream) == target_branch
    });
    if !is_published_branch {
        return Ok(SessionPushExpectation::Unknown);
    }

    Ok(db
        .sessions()
        .load_session_published_commit(session_id)
        .await?
        .map_or(
            SessionPushExpectation::Unknown,
            SessionPushExpectation::Commit,
        ))
}

/// Pushes the session branch at `folder` to `target_branch` at the recorded
/// addresses of `remote` under `expectation`.
async fn push_branch_under(
    git_client: &dyn GitClient,
    (folder, common_dir): (&std::path::Path, &std::path::Path),
    (remote, target_branch): (&ag_git::RemoteAddresses, &str),
    expectation: SessionPushExpectation,
) -> Result<SessionBranchPush, ag_git::GitError> {
    git_client
        .push_session_branch(
            folder.to_path_buf(),
            common_dir.to_path_buf(),
            remote.clone(),
            target_branch.to_string(),
            expectation,
        )
        .await
}

/// The common Git directory and the remote addresses the host recorded for
/// `session_id`'s repository: its pushes and remote reads use the objects
/// of the one and reach only the other.
async fn recorded_target(
    db: &db::AppRepositories,
    git_client: &dyn GitClient,
    session_id: &str,
    publish_branch_action: PublishBranchAction,
) -> Result<(PathBuf, ag_git::RemoteAddresses), BranchPublishTaskFailure> {
    let failed = |error: crate::app::SessionError| {
        BranchPublishTaskFailure::failed(
            publish_branch_action,
            format!("Agentty could not find the session's repository: {error}"),
        )
    };
    let common_dir = crate::app::node_pull_request::session_common_dir(db, git_client, session_id)
        .await
        .map_err(failed)?;
    let remote = crate::app::node_pull_request::session_remote(db, git_client, session_id)
        .await
        .map_err(failed)?;

    Ok((common_dir, remote))
}

/// Words a failed push: sign-in guidance for a credential failure, the
/// error otherwise.
fn push_failure(
    publish_branch_action: PublishBranchAction,
    retry_text: &str,
    error: &ag_git::GitError,
) -> BranchPublishTaskFailure {
    let detail = error.to_string();
    let normalized = detail.to_ascii_lowercase();

    if has_authentication_error_keywords(&normalized) {
        BranchPublishTaskFailure::blocked(
            publish_branch_action,
            git_push_authentication_message(
                detected_forge_kind_from_git_push_error(&detail),
                retry_text,
            ),
        )
    } else {
        BranchPublishTaskFailure::failed(
            publish_branch_action,
            format!("Failed to publish session branch: {error}"),
        )
    }
}

/// Names what the remote branch holds: its short commit, or that it is
/// gone.
fn remote_head_label(remote_head: Option<&str>) -> String {
    remote_head.map_or_else(
        || "no commit Agentty can see".to_string(),
        |head| format!("commit `{}`", head.chars().take(7).collect::<String>()),
    )
}

/// Looks up one remote branch at `url`, the recorded fetch address, turning
/// credential failures into actionable sign-in guidance.
async fn remote_branch_exists(
    git_client: &dyn GitClient,
    (common_dir, url): (PathBuf, String),
    branch_name: &str,
    publish_branch_action: PublishBranchAction,
) -> Result<bool, BranchPublishTaskFailure> {
    git_client
        .remote_branch_exists(common_dir, url, branch_name.to_string())
        .await
        .map_err(|error| {
            let detail = error.to_string();
            let normalized = detail.to_ascii_lowercase();

            if has_authentication_error_keywords(&normalized) {
                BranchPublishTaskFailure::blocked(
                    publish_branch_action,
                    git_push_authentication_message(
                        detected_forge_kind_from_git_push_error(&detail),
                        retry_action_text(publish_branch_action),
                    ),
                )
            } else {
                BranchPublishTaskFailure::failed(
                    publish_branch_action,
                    format!("Failed to check remote branch existence: {error}"),
                )
            }
        })
}

/// Blocks session-branch force-pushes while the worktree is in an unsafe git
/// state.
async fn ensure_session_branch_push_safe(
    git_client: &dyn GitClient,
    folder: PathBuf,
    publish_branch_action: PublishBranchAction,
    session_id: &str,
) -> Result<(), BranchPublishTaskFailure> {
    let retry_text = retry_action_text(publish_branch_action);
    let folder_display = folder.display().to_string();
    let in_progress_operation = git_client
        .in_progress_operation(folder.clone())
        .await
        .map_err(|error| {
            BranchPublishTaskFailure::failed(
                publish_branch_action,
                format!(
                    "Failed to inspect session branch git state in `{folder_display}`: {error}"
                ),
            )
        })?;
    if let Some(in_progress_operation) = in_progress_operation {
        return Err(BranchPublishTaskFailure::blocked(
            publish_branch_action,
            format!(
                "Session branch push is paused because {} is in progress in `{folder_display}`. \
                 Finish or abort the {}, then {retry_text}.",
                in_progress_operation.article_name(),
                in_progress_operation.name()
            ),
        ));
    }

    let expected_branch = session::session_branch(session_id);
    let Some(current_branch) = git_client.detect_git_info(folder).await else {
        return Err(BranchPublishTaskFailure::failed(
            publish_branch_action,
            format!(
                "Failed to detect the current session branch in `{folder_display}` before pushing."
            ),
        ));
    };
    if current_branch != expected_branch {
        return Err(BranchPublishTaskFailure::blocked(
            publish_branch_action,
            format!(
                "Refusing to push session branch because the worktree is on `{current_branch}` \
                 instead of `{expected_branch}`. Return to the session branch, then {retry_text}."
            ),
        ));
    }

    Ok(())
}

/// Resolves one forge remote for review-request publishing: the repository
/// the session's recorded remote names, never the worktree's configuration,
/// with the forge CLI run in the session worktree.
async fn review_request_remote(
    branch_publish_session: &BranchPublishTaskSession,
    (db, git_client): (&db::AppRepositories, Arc<dyn GitClient>),
    review_request_client: &dyn forge::ReviewRequestClient,
) -> Result<forge::ForgeRemote, BranchPublishTaskFailure> {
    let repo_url = crate::app::node_pull_request::session_repo_url(
        db,
        git_client.as_ref(),
        &branch_publish_session.id,
    )
    .await
    .map_err(|error| {
        BranchPublishTaskFailure::failed(
            PublishBranchAction::PublishPullRequest,
            format!("Failed to resolve repository remote for review request: {error}"),
        )
    })?;

    review_request_client
        .detect_remote(repo_url)
        .map(|remote| remote.with_command_working_directory(branch_publish_session.folder.clone()))
        .map_err(|error| {
            BranchPublishTaskFailure::failed(
                PublishBranchAction::PublishPullRequest,
                error.detail_message(),
            )
        })
}

/// Refreshes the review request named by `existing_display_id`, or creates one
/// for the published session branch when it is `None`, and persists the
/// normalized summary.
async fn create_or_refresh_review_request(
    branch_publish_session: &BranchPublishTaskSession,
    clock: &Arc<dyn Clock>,
    review_request_client: Arc<dyn forge::ReviewRequestClient>,
    generator: &review_request::ReviewRequestGenerator<'_>,
    remote: forge::ForgeRemote,
    source_branch: String,
    existing_display_id: Option<String>,
) -> Result<ReviewRequest, BranchPublishTaskFailure> {
    let mut refresh_metadata = true;
    let review_request_summary = if let Some(existing_display_id) = existing_display_id {
        review_request_client
            .refresh_review_request(remote.clone(), existing_display_id)
            .await
            .map_err(|error| {
                BranchPublishTaskFailure::failed(
                    PublishBranchAction::PublishPullRequest,
                    error.detail_message(),
                )
            })?
    } else {
        refresh_metadata = false;
        let create_input =
            load_review_request_create_input(branch_publish_session, generator, source_branch)
                .await?;

        review_request_client
            .create_review_request(remote.clone(), create_input)
            .await
            .map_err(|error| {
                BranchPublishTaskFailure::failed(
                    PublishBranchAction::PublishPullRequest,
                    error.detail_message(),
                )
            })?
    };
    let review_request_summary =
        if review_request_summary.state == forge::ReviewRequestState::Open && refresh_metadata {
            refresh_review_request_metadata(
                branch_publish_session,
                generator,
                review_request_client.as_ref(),
                remote,
                &review_request_summary,
            )
            .await?
        } else {
            review_request_summary
        };
    let review_request = ReviewRequest {
        last_refreshed_at: unix_timestamp_from_system_time(clock.now_system_time()),
        summary: review_request_summary,
    };

    generator
        .db
        .reviews()
        .update_session_review_request(&branch_publish_session.id, Some(review_request.clone()))
        .await
        .map_err(|error| {
            BranchPublishTaskFailure::failed(
                PublishBranchAction::PublishPullRequest,
                format!(
                    "Review-request publish succeeded, but Agentty could not persist the linked \
                     review request: {error}"
                ),
            )
        })?;

    Ok(review_request)
}

/// Generates a PR/MR description for initial publication.
async fn load_review_request_create_input(
    branch_publish_session: &BranchPublishTaskSession,
    generator: &review_request::ReviewRequestGenerator<'_>,
    source_branch: String,
) -> Result<forge::CreateReviewRequestInput, BranchPublishTaskFailure> {
    let commit_message = generator
        .git_client
        .head_commit_message(branch_publish_session.folder.clone())
        .await
        .map_err(|error| {
            BranchPublishTaskFailure::failed(
                PublishBranchAction::PublishPullRequest,
                format!("Failed to load session branch commit message: {error}"),
            )
        })?
        .ok_or_else(|| {
            BranchPublishTaskFailure::failed(
                PublishBranchAction::PublishPullRequest,
                "Session branch has no commit message for review-request publishing.".to_string(),
            )
        })?;
    let review_request_commit_message =
        review_request::parse_review_request_commit_message(&commit_message).ok_or_else(|| {
            BranchPublishTaskFailure::failed(
                PublishBranchAction::PublishPullRequest,
                "Session branch commit message must have a non-empty title for review-request \
                 publishing."
                    .to_string(),
            )
        })?;

    let metadata = generator
        .generate(
            None,
            &review_request_commit_message,
            &branch_publish_session.base_branch,
        )
        .await
        .map_err(|error| {
            BranchPublishTaskFailure::failed(
                PublishBranchAction::PublishPullRequest,
                format!("Failed to generate review-request description: {error}"),
            )
        })?;

    Ok(forge::CreateReviewRequestInput {
        body: Some(metadata.body),
        source_branch,
        target_branch: branch_publish_session.base_branch.clone(),
        title: metadata.title,
    })
}

/// Reconciles a manual refresh against live remote metadata, retaining the
/// forge's compare-before-write protection against concurrent edits.
async fn refresh_review_request_metadata(
    session: &BranchPublishTaskSession,
    generator: &review_request::ReviewRequestGenerator<'_>,
    client: &dyn forge::ReviewRequestClient,
    remote: forge::ForgeRemote,
    summary: &forge::ReviewRequestSummary,
) -> Result<forge::ReviewRequestSummary, BranchPublishTaskFailure> {
    let failure = |error: String| {
        BranchPublishTaskFailure::failed(PublishBranchAction::PublishPullRequest, error)
    };
    let commit_message = generator
        .git_client
        .head_commit_message(session.folder.clone())
        .await
        .map_err(|error| failure(error.to_string()))?;
    let commit = commit_message
        .as_deref()
        .and_then(review_request::parse_review_request_commit_message)
        .ok_or_else(|| {
            failure("Session branch has no commit message for review-request refresh.".to_string())
        })?;
    let current = client
        .review_request_metadata(remote.clone(), summary.display_id.clone())
        .await
        .map_err(|error| failure(error.detail_message()))?;
    let desired = generator
        .generate(Some(&current), &commit, &summary.target_branch)
        .await
        .map_err(|error| {
            failure(format!(
                "Failed to generate review-request description: {error}"
            ))
        })?;

    client
        .sync_review_request_metadata(
            remote,
            summary.display_id.clone(),
            forge::UpdateReviewRequestInput {
                body: Some(forge::ReviewRequestMetadataFieldUpdate {
                    current: current.body,
                    desired: desired.body,
                }),
                title: Some(forge::ReviewRequestMetadataFieldUpdate {
                    current: current.title,
                    desired: desired.title,
                }),
            },
        )
        .await
        .map_err(|error| failure(error.detail_message()))
}

/// Returns one forge-native review-request creation helper for a pushed
/// session, on the repository its recorded remote names.
async fn branch_review_request_creation_info(
    branch_publish_session: &BranchPublishTaskSession,
    (db, git_client): (&db::AppRepositories, Arc<dyn GitClient>),
    branch_name: &str,
) -> Option<ReviewRequestCreationInfo> {
    let repo_url = crate::app::node_pull_request::session_repo_url(
        db,
        git_client.as_ref(),
        &branch_publish_session.id,
    )
    .await
    .ok()?;
    let remote = forge::detect_remote(&repo_url).ok()?;

    Some(ReviewRequestCreationInfo {
        forge_kind: remote.forge_kind,
        web_url: remote
            .review_request_creation_url(branch_name, &branch_publish_session.base_branch)
            .ok(),
    })
}

/// Returns one forge family from the remote host shown in a credential error.
fn detected_forge_kind_from_push_auth_url(detail_message: &str) -> Option<forge::ForgeKind> {
    let host = extract_push_auth_prompt_host(detail_message)?;
    if host.is_empty() {
        return None;
    }

    let host = strip_port(host);
    if is_github_host(host) {
        return Some(forge::ForgeKind::GitHub);
    }

    if forge::is_gitlab_host(host) {
        return Some(forge::ForgeKind::GitLab);
    }

    None
}

/// Returns whether `host` is a GitHub-style forge host.
fn is_github_host(host: &str) -> bool {
    host == "github.com" || host.ends_with(".github.com")
}

/// Attempts to infer one forge kind from host-like tokens inside free-form
/// git push error text.
fn detected_forge_kind_from_text(detail_message: &str) -> Option<forge::ForgeKind> {
    for token in detail_message.split_whitespace() {
        let normalized_host = normalized_host_token(token);
        if normalized_host.is_empty() {
            continue;
        }

        if is_github_host(normalized_host) {
            return Some(forge::ForgeKind::GitHub);
        }

        if forge::is_gitlab_host(normalized_host) {
            return Some(forge::ForgeKind::GitLab);
        }
    }

    None
}

/// Normalizes one host-like token found in free-form error text so forge
/// detection can inspect just the hostname.
fn normalized_host_token(token: &str) -> &str {
    let token = token
        .trim()
        .trim_matches(|character: char| "\"'`()[]{}<>,;:".contains(character));
    let token = token
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_start_matches("ssh://");
    let token = token.rsplit_once('@').map_or(token, |(_, host)| host);
    let token = token.split('/').next().unwrap_or(token);

    strip_port(token)
}

/// Extracts one remote host from one `git push` authentication prompt.
fn extract_push_auth_prompt_host(detail_message: &str) -> Option<&str> {
    let username_marker = "could not read username for '";
    let password_marker = "could not read password for '";

    if let Some(host) = extract_host_from_prompt(detail_message, username_marker) {
        return Some(host);
    }

    extract_host_from_prompt(detail_message, password_marker)
}

/// Extracts the host payload from one quoted credential-prompt URL.
fn extract_host_from_prompt<'detail>(
    detail_message: &'detail str,
    marker: &str,
) -> Option<&'detail str> {
    let marker_start = detail_message.find(marker)?;
    let quoted_host = &detail_message[marker_start + marker.len()..];
    let host = quoted_host.split('\'').next()?;
    let host = host.trim().trim_end_matches('/');
    let host = host
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let host = host.split('/').next()?;
    let host = host.rsplit_once('@').map_or(host, |(_, host)| host);

    Some(host)
}

/// Removes one explicit host port, if present.
fn strip_port(host: &str) -> &str {
    host.split(':').next().unwrap_or(host)
}

#[cfg(test)]
#[path = "branch_publish_test.rs"]
pub(crate) mod tests;
