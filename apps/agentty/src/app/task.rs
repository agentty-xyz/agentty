//! App-wide background task helpers for session review-comment loads, periodic
//! version checks, and review-assist generation.
//!
//! Recurring git-status and review-request polling lives in the sync
//! orchestrator (`app/sync.rs`); this module keeps the remaining background
//! tasks.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ag_forge::{ForgeRemote, ReviewCommentAnchorSide, ReviewCommentSnapshot, ReviewRequestClient};
use ag_git::GitClient;
use ag_telemetry::otlp::{ExportFailure, ExportFailureNotice};
use ag_worker::RunClient;
use askama::Template;
use async_trait::async_trait;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;
use tracing::warn;

use crate::app::error::AppError;
use crate::app::prompt_intent::PromptImagePasteUpdate;
use crate::app::review::FocusedReviewPersistenceRetry;
use crate::app::review_graph::{ReviewGraphHost, ReviewGraphRequest};
use crate::app::review_prompt::MAX_REVIEW_PROVIDER_CALLS;
use crate::app::session_diff::DeferredAutoReviewPersistenceRetry;
use crate::app::{AppEvent, UpdateStatus, at_mention_task, spawn};
use crate::domain::agent::{AgentCliInfo, AgentKind, AgentSelection, ReasoningLevel};
use crate::domain::file_description::{FILE_DESCRIPTION_PREFIX_BYTES, FileDescriptionSyntax};
use crate::domain::file_entry::FileEntry;
use crate::domain::session::SessionId;
use crate::infra::clipboard_image::{self, ClipboardImageClient};
use crate::infra::fs::FsClient;
use crate::infra::process_restart::RestartCommand;
use crate::infra::review_deadline::ReviewDeadlineClient;
use crate::infra::{file_index, version};

/// Delay applied before a fresh `@`-mention filesystem walk starts.
const AT_MENTION_LOAD_DEBOUNCE: Duration = Duration::from_millis(75);

/// Delay before a failed focused-review persistence write is retried through
/// the foreground event reducer.
const FOCUSED_REVIEW_PERSISTENCE_RETRY_BASE_DELAY: Duration = Duration::from_millis(250);

/// Total elapsed time shared by every phase of one focused review.
const REVIEW_DEADLINE: Duration = Duration::from_mins(30);

/// Interval between background checks for a newer Agentty release.
const VERSION_CHECK_INTERVAL: Duration = Duration::from_hours(1);

/// Longest wait between automatic update attempts after repeated failures.
const MAX_UPDATE_RETRY_DELAY: Duration = Duration::from_hours(24);

/// Test-only environment override for the version-check interval in
/// milliseconds.
const VERSION_CHECK_INTERVAL_MS_ENV_VAR: &str = "AGENTTY_TEST_VERSION_CHECK_INTERVAL_MS";

/// Monotonic counter used to distinguish stale and current at-mention loads.
static NEXT_AT_MENTION_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

/// Monotonic counter used to distinguish stale prompt clipboard-image
/// captures.
static NEXT_PROMPT_IMAGE_PASTE_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

/// Monotonic counter used to distinguish stale review-comment loads.
static NEXT_REVIEW_COMMENT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

/// Monotonic counter used to distinguish stale session-diff loads.
static NEXT_SESSION_DIFF_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

/// Hand-off between the periodic update task and a restart: the task holds
/// the gate while it probes and installs, and a confirmed restart closes it
/// for good, which stops the task. Either side gives way to the other, so a
/// restart never cuts an install short, even one the task would start after
/// the app's loop stopped and before the process is replaced.
#[derive(Clone, Default)]
pub(crate) struct UpdateGate {
    /// Cancelled once a restart closes the gate; never reopens.
    closed: CancellationToken,
    /// Held by the update task for one probe and install.
    step: Arc<tokio::sync::Mutex<()>>,
}

impl UpdateGate {
    /// Closes the gate for good, or returns `false`, changing nothing,
    /// while the update task holds it.
    pub(crate) fn close(&self) -> bool {
        let Ok(_step) = self.step.try_lock() else {
            return false;
        };
        self.closed.cancel();

        true
    }

    /// Closes the gate for good while `step`, a hold of it, keeps the update
    /// task out until the gate is closed.
    pub(crate) fn close_holding(&self, step: tokio::sync::OwnedMutexGuard<()>) {
        self.closed.cancel();
        drop(step);
    }

    /// Returns whether a restart closed the gate.
    pub(crate) fn is_closed(&self) -> bool {
        self.closed.is_cancelled()
    }

    /// Holds the gate for one update step, or returns `None` while it is
    /// held elsewhere or once a restart closed it.
    pub(crate) fn hold(&self) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        let step = Arc::clone(&self.step).try_lock_owned().ok()?;

        (!self.is_closed()).then_some(step)
    }

    /// Completes once a restart closed the gate.
    async fn closed(&self) {
        self.closed.cancelled().await;
    }
}

/// External version lookup and self-update boundary shared by the periodic
/// update task and `agentty self update`.
#[cfg_attr(test, mockall::automock)]
#[async_trait]
pub(crate) trait VersionTaskRunner: Send + Sync {
    /// Returns the latest published Agentty version tag.
    async fn latest_version_tag(&self) -> Option<String>;

    /// Installs the latest Agentty release through the running binary's
    /// original installer and reports what happened. An `npx` run installs
    /// nothing and reports [`version::UpdateOutcome::AlwaysLatest`].
    async fn run_update(&self) -> Result<version::UpdateOutcome, version::VersionError>;

    /// Returns the version tag the Agentty binary on disk reports, which
    /// differs from the running version once an update replaced it.
    async fn installed_version_tag(&self) -> Option<String>;
}

/// Spacing of automatic update attempts that keep failing.
///
/// The first retry waits one version-check interval. Every further consecutive
/// failure doubles the wait, counted from the start of the failed attempt, up
/// to [`MAX_UPDATE_RETRY_DELAY`], so an installer that keeps failing, such as a
/// long `cargo install` build, is not rerun every hour. A completed update or a
/// newer release resets the wait. The state lives in the running process: each
/// launch tries once at startup, and only the unattended periodic retries back
/// off.
#[derive(Debug)]
struct UpdateBackoff {
    /// Wait after the first failure.
    base_delay: Duration,
    /// Failures since the last completed update or version change.
    consecutive_failures: u32,
    /// Earliest instant the next automatic attempt may start.
    retry_not_before: Option<Instant>,
    /// Version the recorded failures belong to.
    failed_version: Option<String>,
}

impl UpdateBackoff {
    /// Creates a backoff whose first retry waits `base_delay`.
    fn new(base_delay: Duration) -> Self {
        Self {
            base_delay,
            consecutive_failures: 0,
            retry_not_before: None,
            failed_version: None,
        }
    }

    /// Returns whether an automatic update to `version` may start at `now`.
    ///
    /// A version other than the one that failed clears the recorded failures.
    fn may_attempt(&mut self, version: &str, now: Instant) -> bool {
        if self.failed_version.as_deref() != Some(version) {
            self.reset();
        }

        self.retry_not_before
            .is_none_or(|retry_not_before| now >= retry_not_before)
    }

    /// Records an attempt that started at `now` and schedules the next one
    /// after a failure.
    fn record_attempt(&mut self, version: &str, completed: bool, now: Instant) {
        if completed {
            self.reset();

            return;
        }

        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        let doublings = (self.consecutive_failures - 1).min(u32::BITS - 1);
        let delay = self
            .base_delay
            .saturating_mul(1 << doublings)
            .min(MAX_UPDATE_RETRY_DELAY);
        self.retry_not_before = Some(now + delay);
        self.failed_version = Some(version.to_string());
    }

    /// Forgets recorded failures.
    fn reset(&mut self) {
        self.consecutive_failures = 0;
        self.retry_not_before = None;
        self.failed_version = None;
    }
}

/// Production version task runner backed by registry and installer
/// infrastructure.
pub(crate) struct RealVersionTaskRunner;

#[async_trait]
impl VersionTaskRunner for RealVersionTaskRunner {
    async fn latest_version_tag(&self) -> Option<String> {
        version::latest_npm_version_tag().await
    }

    async fn run_update(&self) -> Result<version::UpdateOutcome, version::VersionError> {
        version::run_update().await
    }

    /// Probes the executable a restart would run. Agentty never changes its
    /// working directory or `PATH`, so resolving the launch here names the
    /// same file as resolving it at startup.
    async fn installed_version_tag(&self) -> Option<String> {
        version::installed_version_tag(RestartCommand::capture().executable()).await
    }
}

/// Payload needed to load comments for a linked session review request.
pub(super) struct SessionReviewCommentSnapshotTask {
    /// Provider display id such as GitHub `#123` or GitLab `!123`.
    pub(super) display_id: String,
    /// Repository URL reconstructed from the persisted review-request link.
    pub(super) fallback_repo_url: Option<String>,
    /// The store holding the session's recorded remote, whose repository
    /// the comments are read from.
    pub(super) repositories: crate::infra::db::AppRepositories,
    /// Session whose comments should receive the completed snapshot.
    pub(super) session_id: SessionId,
}

/// Source used by one background session-diff load.
pub(super) enum SessionDiffTaskSource {
    /// Load a retained diff after a managed session worktree was reclaimed.
    Archived {
        repositories: crate::infra::db::AppRepositories,
    },
    /// Report no changes for an unstarted session whose worktree does not
    /// exist yet.
    Empty,
    /// Compute a live worktree diff against the session base branch.
    Worktree {
        /// Archived diff used when managed merge cleanup wins the live-load
        /// race.
        archived_fallback: Option<crate::infra::db::AppRepositories>,
        base_branch: String,
        git_client: Arc<dyn GitClient>,
    },
}

/// Inputs needed to load one session diff without blocking the foreground UI.
pub(super) struct SessionDiffTaskInput {
    pub(super) app_event_tx: mpsc::UnboundedSender<AppEvent>,
    pub(super) folder: PathBuf,
    pub(super) session_id: SessionId,
    pub(super) source: SessionDiffTaskSource,
}

/// Inputs needed to capture one clipboard image without blocking the
/// foreground UI.
pub(super) struct PromptImagePasteTaskInput {
    pub(super) app_event_tx: mpsc::UnboundedSender<AppEvent>,
    /// One-based image placeholder number used in the persisted file name.
    pub(super) attachment_number: usize,
    pub(super) clipboard_image_client: Arc<dyn ClipboardImageClient>,
    pub(super) session_id: SessionId,
}

/// Inputs needed to generate review assist text in the background.
pub(super) struct ReviewAssistTaskInput {
    pub(super) app_event_tx: mpsc::UnboundedSender<AppEvent>,
    /// Hash of the diff that triggered this review, threaded back in the
    /// completion event so the reducer can store it without re-reading cache.
    pub(super) diff_hash: u64,
    pub(super) fs_client: Arc<dyn FsClient>,
    /// Graph persistence, Env gates, and recorded runs shared with the app.
    pub(super) graph_host: ReviewGraphHost,
    pub(super) reasoning_level: ReasoningLevel,
    /// Unique invocation token propagated to checkpoint writes and events.
    pub(super) request_id: uuid::Uuid,
    pub(super) review_diff: String,
    pub(super) review_selection: AgentSelection,
    pub(super) session_chat_history: Option<String>,
    pub(super) session_folder: PathBuf,
    pub(super) session_id: SessionId,
    pub(super) speed_mode: crate::domain::agent::SpeedMode,
}

/// One review generation's captured inputs, independent of event delivery.
pub(super) struct ReviewAssistLaunch {
    /// Total elapsed time shared by every review phase and provider call.
    pub(super) deadline: Duration,
    /// Reads the changed files a review whose whole diff fits one batch
    /// carries in its shared prompt.
    pub(super) fs_client: Arc<dyn FsClient>,
    /// Unique graph identity for this generation.
    pub(super) graph_id: String,
    pub(super) review_agent: crate::app::review::ReviewAgent,
    pub(super) review_diff: String,
    pub(super) session_chat_history: Option<String>,
    pub(super) session_folder: PathBuf,
    pub(super) session_id: SessionId,
}

/// Askama view model for rendering review assist prompts.
#[derive(Template)]
#[template(path = "review_assist_prompt.md", escape = "none")]
struct ReviewAssistPromptTemplate<'a> {
    /// Section holding the current text of small changed files, or empty.
    changed_files: &'a str,
    /// Full diff payload wrapped in a Markdown fence sized for its content.
    fenced_diff: &'a str,
    /// Criteria selected from the captured file set, encoded as JSON data.
    review_rules: &'a str,
    /// Transcript context wrapped in a Markdown fence sized for its content.
    session_chat_history: &'a str,
}

/// Stateless helpers for app-scoped one-shot background tasks and app-server
/// session execution.
pub(crate) struct TaskService;

impl TaskService {
    /// Loads one session's unified diff from `source`: the retained archive,
    /// nothing, or the live worktree in `folder` against its base branch,
    /// falling back to the archive when merge cleanup removed the worktree.
    pub(super) async fn load_session_diff(
        folder: PathBuf,
        session_id: &SessionId,
        source: SessionDiffTaskSource,
    ) -> Result<String, String> {
        match source {
            SessionDiffTaskSource::Archived { repositories } => repositories
                .sessions()
                .load_session_archived_diff(session_id)
                .await
                .map(Option::unwrap_or_default)
                .map_err(|error| format!("Failed to load archived diff: {error}")),
            SessionDiffTaskSource::Empty => Ok(String::new()),
            SessionDiffTaskSource::Worktree {
                archived_fallback,
                base_branch,
                git_client,
            } => match git_client.diff(folder, base_branch).await {
                Ok(diff) => Ok(diff),
                Err(error @ ag_git::GitError::RepositoryUnavailable { .. }) => {
                    let archived_diff_result = if let Some(repositories) = archived_fallback {
                        repositories
                            .sessions()
                            .load_session_archived_diff(session_id)
                            .await
                            .map_err(|error| format!("Failed to load archived diff: {error}"))
                    } else {
                        Ok(None)
                    };

                    archived_diff_result.and_then(|archived_diff| {
                        archived_diff.ok_or_else(|| format!("Failed to run git diff: {error}"))
                    })
                }
                Err(error) => Err(format!("Failed to run git diff: {error}")),
            },
        }
    }

    /// Spawns one session-diff load and returns its stale-safe request
    /// generation without waiting for Git or persistence I/O.
    pub(super) fn spawn_session_diff_task(input: SessionDiffTaskInput) -> u64 {
        let request_id = NEXT_SESSION_DIFF_REQUEST_ID.fetch_add(1, Ordering::Relaxed);
        spawn::spawn_detached(async move {
            let result =
                Self::load_session_diff(input.folder, &input.session_id, input.source).await;
            let _ = input.app_event_tx.send(AppEvent::SessionDiffLoaded {
                request_id,
                result,
                session_id: input.session_id,
            });
        });

        request_id
    }

    /// Spawns one clipboard-image capture and returns its stale-safe request
    /// id and task handle without waiting for clipboard or filesystem I/O.
    pub(super) fn spawn_prompt_image_paste_task(
        input: PromptImagePasteTaskInput,
    ) -> (u64, JoinHandle<()>) {
        let request_id = NEXT_PROMPT_IMAGE_PASTE_REQUEST_ID.fetch_add(1, Ordering::Relaxed);
        let capture_task = spawn::spawn_detached(async move {
            let result = input
                .clipboard_image_client
                .persist_clipboard_image(
                    input.session_id.as_str().to_string(),
                    input.attachment_number,
                )
                .await
                .map(|persisted_image| persisted_image.local_image_path)
                .map_err(|error| clipboard_image::normalize_clipboard_image_error(&error));
            let _ = input.app_event_tx.send(AppEvent::PromptImagePasted {
                update: PromptImagePasteUpdate {
                    request_id,
                    result,
                    session_id: input.session_id,
                },
            });
        });

        (request_id, capture_task)
    }

    /// Publishes cached `@`-mention entries immediately or starts one
    /// debounced filesystem-index task for a cache miss.
    pub(crate) fn spawn_at_mention_entries_task(
        app_event_tx: mpsc::UnboundedSender<AppEvent>,
        cached_entries: Option<Vec<FileEntry>>,
        lookup_root: PathBuf,
        session_id: SessionId,
    ) {
        if let Some(entries) = cached_entries {
            Self::publish_at_mention_entries(&app_event_tx, entries, &session_id, "cached");

            return;
        }

        let request_id = NEXT_AT_MENTION_REQUEST_ID.fetch_add(1, Ordering::Relaxed);
        let tracked_session_id = session_id.clone();
        let task_session_id = session_id.clone();
        let handle = spawn::spawn_detached(async move {
            tokio::time::sleep(AT_MENTION_LOAD_DEBOUNCE).await;

            let entries = Self::load_at_mention_entries(lookup_root, &session_id).await;

            Self::publish_at_mention_entries(&app_event_tx, entries, &session_id, "loaded");
            at_mention_task::finish_pending_load(&task_session_id, request_id);
        });

        at_mention_task::track_pending_load(tracked_session_id, request_id, handle);
    }

    /// Lists the files and directories under `lookup_root` on a blocking
    /// worker, so the filesystem walk never blocks the async runtime.
    pub(super) async fn load_at_mention_entries(
        lookup_root: PathBuf,
        session_id: &SessionId,
    ) -> Vec<FileEntry> {
        let load_handle =
            spawn::spawn_blocking_detached(move || file_index::list_files(&lookup_root));

        Self::join_at_mention_entries(load_handle, session_id).await
    }

    /// Resolves one blocking file-index task, falling back to an empty index
    /// when the worker cannot be joined.
    async fn join_at_mention_entries(
        load_handle: tokio::task::JoinHandle<Vec<FileEntry>>,
        session_id: &SessionId,
    ) -> Vec<FileEntry> {
        match load_handle.await {
            Ok(entries) => entries,
            Err(error) => {
                warn!(
                    session_id = %session_id,
                    error = %error,
                    "failed to join at-mention file index task"
                );

                Vec::new()
            }
        }
    }

    /// Publishes one at-mention index snapshot through the app event bus.
    fn publish_at_mention_entries(
        app_event_tx: &mpsc::UnboundedSender<AppEvent>,
        entries: Vec<FileEntry>,
        session_id: &SessionId,
        source: &str,
    ) {
        if app_event_tx
            .send(AppEvent::AtMentionEntriesLoaded {
                entries,
                session_id: session_id.clone(),
            })
            .is_err()
        {
            warn!(
                session_id = %session_id,
                source,
                "failed to publish at-mention entries because the app event receiver is closed"
            );
        }
    }

    /// Reads descriptions for visible `@`-mention files and publishes them for
    /// the open lookup.
    ///
    /// Each file contributes at most [`FILE_DESCRIPTION_PREFIX_BYTES`];
    /// unreadable or undocumented files publish `None`.
    pub(crate) fn spawn_at_mention_descriptions_task(
        app_event_tx: mpsc::UnboundedSender<AppEvent>,
        fs_client: Arc<dyn FsClient>,
        lookup_root: PathBuf,
        session_id: SessionId,
        paths: Vec<String>,
    ) -> JoinHandle<()> {
        spawn::spawn_detached(async move {
            let mut descriptions = Vec::with_capacity(paths.len());
            for path in paths {
                let description =
                    Self::read_file_description(fs_client.as_ref(), &lookup_root, &path).await;
                descriptions.push((path, description));
            }

            // A closed receiver means the app is exiting; descriptions are
            // optional decoration, so nothing needs reporting.
            let _ = app_event_tx.send(AppEvent::AtMentionDescriptionsLoaded {
                descriptions,
                session_id,
            });
        })
    }

    /// Reads the leading bytes of one file and extracts its description.
    async fn read_file_description(
        fs_client: &dyn FsClient,
        lookup_root: &Path,
        path: &str,
    ) -> Option<String> {
        let syntax = FileDescriptionSyntax::from_path(path)?;
        let prefix = fs_client
            .read_file_prefix(lookup_root.join(path), FILE_DESCRIPTION_PREFIX_BYTES)
            .await
            .ok()?;

        syntax.describe(&String::from_utf8_lossy(&prefix))
    }

    /// Loads one fresh machine-scoped snapshot of locally runnable agent
    /// kinds without probing CLI versions.
    pub(super) async fn load_agent_availability(
        availability_probe: Arc<dyn ag_session::AgentAvailabilityProbe>,
    ) -> Vec<AgentKind> {
        spawn::spawn_blocking_detached(move || availability_probe.available_agent_kinds())
            .await
            .unwrap_or_else(|_| AgentKind::ALL.to_vec())
    }

    /// Loads one fresh machine-scoped snapshot of locally runnable agent CLIs
    /// after running their startup update commands behind the injected
    /// availability boundary.
    pub(super) async fn load_agent_cli_availability(
        availability_probe: Arc<dyn ag_session::AgentAvailabilityProbe>,
        fallback_agent_kinds: Vec<AgentKind>,
    ) -> Vec<AgentCliInfo> {
        spawn::spawn_blocking_detached(move || availability_probe.available_agent_clis())
            .await
            .unwrap_or_else(|_| AgentCliInfo::from_kinds(&fallback_agent_kinds))
    }

    /// Spawns background agent CLI update/version refresh and emits the
    /// completed snapshot through the app event bus.
    pub(super) fn spawn_agent_cli_version_task(
        app_event_tx: &mpsc::UnboundedSender<AppEvent>,
        availability_probe: Arc<dyn ag_session::AgentAvailabilityProbe>,
        fallback_agent_kinds: Vec<AgentKind>,
    ) {
        let app_event_tx = app_event_tx.clone();
        spawn::spawn_detached(async move {
            let agent_clis =
                Self::load_agent_cli_availability(availability_probe, fallback_agent_kinds).await;
            let _ = app_event_tx.send(AppEvent::AgentCliVersionsUpdated { agent_clis });
        });
    }

    /// Spawns one linked session review-comment load without blocking terminal
    /// input or redraws and returns its stale-completion request generation.
    pub(super) fn spawn_session_review_comment_snapshot_task(
        task: SessionReviewCommentSnapshotTask,
        app_event_tx: mpsc::UnboundedSender<AppEvent>,
        review_request_client: Arc<dyn ReviewRequestClient>,
    ) -> u64 {
        let request_id = NEXT_REVIEW_COMMENT_REQUEST_ID.fetch_add(1, Ordering::Relaxed);
        spawn::spawn_detached(async move {
            let result = Self::load_session_review_comment_snapshot(
                (&task.repositories, task.session_id.as_str()),
                task.fallback_repo_url,
                task.display_id,
                review_request_client.as_ref(),
            )
            .await;
            let _ = app_event_tx.send(AppEvent::SessionReviewCommentSnapshotLoaded {
                request_id,
                result,
                session_id: task.session_id,
            });
        });

        request_id
    }

    /// Loads comments for one linked session review request from the
    /// repository the session's recorded remote names, falling back to its
    /// persisted forge URL when that remote cannot be resolved.
    async fn load_session_review_comment_snapshot(
        session: (&crate::infra::db::AppRepositories, &str),
        fallback_repo_url: Option<String>,
        display_id: String,
        review_request_client: &dyn ReviewRequestClient,
    ) -> Result<ReviewCommentSnapshot, String> {
        let remote = match review_request_remote(session, review_request_client).await {
            Ok(remote) => remote,
            Err(remote_error) => {
                let Some(repo_url) = fallback_repo_url else {
                    return Err(remote_error);
                };

                review_request_client
                    .detect_remote(repo_url)
                    .map_err(|error| error.detail_message())?
            }
        };

        load_review_comment_snapshot(remote, display_id, review_request_client).await
    }

    /// Spawns an immediate and then hourly background check for newer
    /// `agentty` versions on npmjs, optionally followed by an automatic
    /// update through the original installer.
    ///
    /// A failed update is retried after one interval, then after twice as
    /// long for each further consecutive failure, up to one day (see
    /// [`UpdateBackoff`]); a newer release is attempted at its next check.
    ///
    /// The task emits [`AppEvent::VersionAvailabilityUpdated`] with
    /// `Some("vX.Y.Z")` only when a newer version is detected. A newer
    /// version first probes the binary on disk: when another command already
    /// installed it, the task emits `Complete` and installs nothing. When
    /// `auto_update` is `true` and a newer version exists, the task
    /// subsequently emits [`AppEvent::UpdateStatusChanged`] with
    /// `InProgress`, then `Complete`, `NpxRun`, or `Failed` depending on the
    /// install outcome.
    ///
    /// The injected runner controls external lookups and updates; unit tests
    /// supply an offline runner.
    ///
    /// The task stops once `update_gate` is closed, and holds it while it
    /// installs, so a restart never cuts an install short.
    pub(super) fn spawn_version_check_task(
        app_event_tx: &mpsc::UnboundedSender<AppEvent>,
        auto_update: bool,
        version_task_runner: Arc<dyn VersionTaskRunner>,
        update_gate: UpdateGate,
    ) {
        std::mem::drop(Self::spawn_version_check_task_with_interval(
            app_event_tx,
            auto_update,
            Self::version_check_interval(),
            version_task_runner,
            update_gate,
        ));
    }

    /// Spawns a task that turns each OTLP export failure `failures`
    /// delivers into [`AppEvent::ExportFailed`].
    ///
    /// The subscription delivers each signal and reason once and holds a
    /// bounded number of them; the task ends when it ends after the export
    /// shut down. Events sent after the app stopped are dropped.
    pub(super) fn spawn_export_failure_task(
        app_event_tx: &mpsc::UnboundedSender<AppEvent>,
        mut failures: mpsc::Receiver<ExportFailure>,
    ) -> JoinHandle<()> {
        let app_event_tx = app_event_tx.clone();
        spawn::spawn_detached(async move {
            while let Some(failure) = failures.recv().await {
                let _ = app_event_tx.send(AppEvent::ExportFailed {
                    notice: ExportFailureNotice::from(&failure),
                });
            }
        })
    }

    /// Resolves the production interval with an optional E2E-only override.
    fn version_check_interval() -> Duration {
        let override_value = std::env::var(VERSION_CHECK_INTERVAL_MS_ENV_VAR).ok();

        Self::version_check_interval_from_override(override_value.as_deref())
    }

    /// Parses a positive millisecond override or returns the hourly default.
    fn version_check_interval_from_override(override_value: Option<&str>) -> Duration {
        override_value
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|milliseconds| *milliseconds > 0)
            .map_or(VERSION_CHECK_INTERVAL, Duration::from_millis)
    }

    /// Spawns recurring version checks at one caller-provided interval.
    fn spawn_version_check_task_with_interval(
        app_event_tx: &mpsc::UnboundedSender<AppEvent>,
        auto_update: bool,
        check_interval: Duration,
        version_task_runner: Arc<dyn VersionTaskRunner>,
        update_gate: UpdateGate,
    ) -> JoinHandle<()> {
        let app_event_tx = app_event_tx.clone();
        spawn::spawn_detached(async move {
            let mut completed_update_version = None;
            let mut update_backoff = UpdateBackoff::new(check_interval);
            let mut tick = tokio::time::interval(check_interval);
            tick.set_missed_tick_behavior(MissedTickBehavior::Delay);

            loop {
                // A restart closed the gate: check and install no more.
                let tick_instant = tokio::select! {
                    biased;
                    () = update_gate.closed() => break,
                    tick_instant = tick.tick() => tick_instant,
                };

                let latest_version_tag = version_task_runner.latest_version_tag().await;

                let version_event = Self::version_availability_event(latest_version_tag);
                let newer_version = match &version_event {
                    AppEvent::VersionAvailabilityUpdated {
                        latest_available_version: Some(version),
                    } => Some(version.clone()),
                    _ => None,
                };

                // The receiver closes when the app shuts down, so there is no
                // further work for this task to schedule.
                if app_event_tx.send(version_event).is_err() {
                    break;
                }

                let Some(newer_version) = newer_version.filter(|newer_version| {
                    completed_update_version.as_deref() != Some(newer_version.as_str())
                }) else {
                    continue;
                };
                // Held through the probe and the install; a restart confirmed
                // meanwhile closed the gate instead, so nothing starts. Each
                // settled status is sent only after the gate is released, so
                // a restart confirmed on seeing it is never refused as an
                // update check.
                let Some(installing) = update_gate.hold() else {
                    break;
                };
                let replaced =
                    Self::replaced_binary_status(&newer_version, version_task_runner.as_ref())
                        .await;
                if let Some((update_status, is_current)) = replaced {
                    if is_current {
                        drop(installing);
                        Self::send_update_status(&app_event_tx, update_status);
                        completed_update_version = Some(newer_version);

                        continue;
                    }
                    Self::send_update_status(&app_event_tx, update_status);
                }
                if auto_update && update_backoff.may_attempt(&newer_version, tick_instant) {
                    let update_status = Self::run_background_update(
                        &app_event_tx,
                        &newer_version,
                        version_task_runner.as_ref(),
                    )
                    .await;
                    let update_completed = !matches!(update_status, UpdateStatus::Failed { .. });
                    drop(installing);
                    Self::send_update_status(&app_event_tx, update_status);
                    update_backoff.record_attempt(&newer_version, update_completed, tick_instant);

                    if update_completed {
                        completed_update_version = Some(newer_version);
                    }
                }
            }
        })
    }

    /// Sends `update_status` to the app.
    fn send_update_status(
        app_event_tx: &mpsc::UnboundedSender<AppEvent>,
        update_status: UpdateStatus,
    ) {
        // Fire-and-forget: receiver may be dropped during shutdown.
        let _ = app_event_tx.send(AppEvent::UpdateStatusChanged { update_status });
    }

    /// Returns a binary on disk newer than this process, which another
    /// command, such as `agentty self update` or the user's package manager,
    /// installed since launch, as a completed update a restart runs.
    ///
    /// Also returns whether that binary is already at least
    /// `newer_version`, so no install is needed. The probe runs the local
    /// binary only.
    async fn replaced_binary_status(
        newer_version: &str,
        version_task_runner: &dyn VersionTaskRunner,
    ) -> Option<(UpdateStatus, bool)> {
        let installed_version =
            version_task_runner
                .installed_version_tag()
                .await
                .filter(|installed_version| {
                    version::is_newer_than_current_version(
                        env!("CARGO_PKG_VERSION"),
                        installed_version,
                    )
                })?;
        let is_current = !version::is_newer_than_current_version(&installed_version, newer_version);

        Some((
            UpdateStatus::Complete {
                version: installed_version,
            },
            is_current,
        ))
    }

    /// Runs the original installer in a bounded background task, after
    /// emitting its progress, and returns the settled status for the caller
    /// to emit: anything but `Failed` settles the version, including an
    /// `npx` run, which installs nothing and has nothing to retry.
    async fn run_background_update(
        app_event_tx: &mpsc::UnboundedSender<AppEvent>,
        newer_version: &str,
        version_task_runner: &dyn VersionTaskRunner,
    ) -> UpdateStatus {
        Self::send_update_status(
            app_event_tx,
            UpdateStatus::InProgress {
                version: newer_version.to_string(),
            },
        );

        let version = newer_version.to_string();
        match version_task_runner.run_update().await {
            Ok(version::UpdateOutcome::Installed) => {
                Self::installed_update_status(version, version_task_runner).await
            }
            Ok(version::UpdateOutcome::AlwaysLatest) => UpdateStatus::NpxRun { version },
            Err(_) => UpdateStatus::Failed { version },
        }
    }

    /// Returns the status of a finished install of `version`, offering an
    /// in-app restart only when the binary a restart runs reports `version`.
    ///
    /// An installer can succeed without putting the new version at that path:
    /// a `pnpm` global install keeps each version in its own directory and
    /// removes the old one, and `pnpm` and Bun skip the install script that
    /// places the binary. Running that path could fail or start the old
    /// version, which would update and ask to restart again.
    async fn installed_update_status(
        version: String,
        version_task_runner: &dyn VersionTaskRunner,
    ) -> UpdateStatus {
        let restart_runs_version = version_task_runner
            .installed_version_tag()
            .await
            .is_some_and(|installed_version| {
                !version::is_newer_than_current_version(&installed_version, &version)
            });
        if restart_runs_version {
            return UpdateStatus::Complete { version };
        }

        UpdateStatus::RestartManually { version }
    }

    /// Requeues one failed focused-review persistence write after a bounded
    /// delay so transient database errors cannot strand a pending review.
    pub(crate) fn spawn_focused_review_persistence_retry(
        app_event_tx: mpsc::UnboundedSender<AppEvent>,
        retry: FocusedReviewPersistenceRetry,
    ) {
        spawn::spawn_detached(async move {
            tokio::time::sleep(Self::focused_review_persistence_retry_delay(retry.attempt)).await;

            // Fire-and-forget: receiver may be dropped during shutdown.
            let _ = app_event_tx.send(AppEvent::FocusedReviewPersistenceRetry { retry });
        });
    }

    /// Requeues one failed automatic-review deferral write after a bounded
    /// delay so transient database errors cannot drop the trigger.
    pub(crate) fn spawn_deferred_auto_review_persistence_retry(
        app_event_tx: mpsc::UnboundedSender<AppEvent>,
        retry: DeferredAutoReviewPersistenceRetry,
    ) {
        spawn::spawn_detached(async move {
            tokio::time::sleep(Self::focused_review_persistence_retry_delay(retry.attempt)).await;

            // Fire-and-forget: receiver may be dropped during shutdown.
            let _ = app_event_tx.send(AppEvent::DeferredAutoReviewPersistenceRetry { retry });
        });
    }

    /// Returns exponential focused-review persistence backoff for one bounded
    /// retry attempt.
    fn focused_review_persistence_retry_delay(attempt: u8) -> Duration {
        let exponent = attempt.saturating_sub(1).min(2);

        FOCUSED_REVIEW_PERSISTENCE_RETRY_BASE_DELAY.saturating_mul(1_u32 << exponent)
    }

    /// Admits the generation in foreground creation order before spawning
    /// provider work. Callers must await admission on the serialized app path.
    pub(super) async fn spawn_review_assist_task_with_client(
        input: ReviewAssistTaskInput,
        run_client: Arc<dyn RunClient>,
    ) {
        let ReviewAssistTaskInput {
            request_id,
            app_event_tx,
            diff_hash,
            fs_client,
            graph_host,
            reasoning_level,
            review_diff,
            review_selection,
            session_chat_history,
            session_folder,
            session_id,
            speed_mode,
        } = input;

        // Replayed evidence cites diff positions, so bind it to the exact
        // diff rather than the rebase-tolerant freshness hash.
        let client = crate::app::review_resume::ReviewResumeClient::new(
            run_client,
            &graph_host.repositories,
            &session_id,
            crate::app::review::text_hash(&review_diff),
            session_chat_history.as_deref().unwrap_or_default(),
            request_id,
        )
        .await;

        spawn::spawn_detached(async move {
            let rules =
                super::review_rules::ReviewRules::load(fs_client.as_ref(), &session_folder).await;
            let review_result = match (client, rules) {
                (Ok(client), Ok(rules)) => {
                    let progress_session_id = session_id.clone();
                    let progress_tx = app_event_tx.clone();
                    Self::review_assist_text_with_client(
                        &graph_host,
                        ReviewAssistLaunch {
                            deadline: REVIEW_DEADLINE,
                            fs_client,
                            graph_id: format!("focused-review:{request_id}"),
                            review_agent: (review_selection, reasoning_level, speed_mode),
                            review_diff,
                            session_chat_history,
                            session_folder,
                            session_id: session_id.clone(),
                        },
                        rules,
                        Arc::new(client),
                        move |progress| {
                            let _ = progress_tx.send(AppEvent::ReviewProgressUpdated {
                                request_id,
                                diff_hash,
                                progress,
                                session_id: progress_session_id.clone(),
                            });
                        },
                    )
                    .await
                }
                (Err(error), _) | (_, Err(error)) => Err(error.into()),
            };

            let app_event =
                Self::review_app_event(diff_hash, request_id, review_result, session_id);
            // Fire-and-forget: receiver may be dropped during shutdown.
            let _ = app_event_tx.send(app_event);
        });
    }

    /// Converts a raw version lookup result into the reducer event consumed by
    /// app state.
    fn version_availability_event(latest_version_tag: Option<String>) -> AppEvent {
        let latest_available_version = latest_version_tag.filter(|latest_version| {
            version::is_newer_than_current_version(env!("CARGO_PKG_VERSION"), latest_version)
        });

        AppEvent::VersionAvailabilityUpdated {
            latest_available_version,
        }
    }

    /// Generates review assist text through a provider-enforced read-only
    /// worker boundary so review generation cannot modify the worktree. The
    /// review runs as a static graph whose phases share one deadline.
    async fn review_assist_text_with_client(
        graph_host: &ReviewGraphHost,
        launch: ReviewAssistLaunch,
        rules: super::review_rules::ReviewRules,
        run_client: Arc<dyn RunClient>,
        progress: impl Fn(crate::app::review::ReviewProgress) + Send + Sync + 'static,
    ) -> Result<String, AppError> {
        let ReviewAssistLaunch {
            deadline,
            fs_client,
            graph_id,
            review_agent: (review_selection, reasoning_level, speed_mode),
            review_diff,
            session_chat_history,
            session_folder,
            session_id,
        } = launch;
        let client = Arc::new(ReviewDeadlineClient::new(run_client, deadline));
        let deadline = client.deadline();
        let all_criteria = rules.for_diff(&review_diff)?;
        // Changed files are read only into the room the whole diff, with its
        // full history, leaves within one discovery batch, so they never
        // split the diff or summarize the history.
        let without_files = crate::app::diff_prompt::render_result(Self::review_assist_prompt(
            &review_diff,
            session_chat_history.as_deref(),
            &all_criteria,
            "",
        ))?;
        let room = crate::app::diff_prompt::PROMPT_BUDGET
            .saturating_sub(without_files.len() + super::review_files::PASS_INSTRUCTION_ROOM);
        let changed_files =
            super::review_files::section(fs_client.as_ref(), &session_folder, &review_diff, room)
                .await;
        let captured_diff = review_diff.clone();
        // The graph decides which prompts carry the changed files: a whole
        // single-batch discovery and its reduction, never split parts or the
        // cross-file pass.
        let render = move |diff: &str, history: &str, criteria_diff: &str, carry_files: bool| {
            let criteria = if criteria_diff == captured_diff
                || crate::app::review_diff::paths(criteria_diff).is_empty()
            {
                all_criteria.clone()
            } else {
                rules.for_diff(criteria_diff)?
            };
            let files = if carry_files {
                changed_files.as_str()
            } else {
                ""
            };
            crate::app::diff_prompt::render_result(super::review_files::render_with(
                files,
                |files| Self::review_assist_prompt(diff, Some(history), &criteria, files),
            ))
        };
        let review = graph_host
            .submit(
                client,
                ReviewGraphRequest {
                    agent: review_selection,
                    context: session_chat_history.unwrap_or_default(),
                    deadline,
                    diff: review_diff,
                    graph_id,
                    provider_call_limit: MAX_REVIEW_PROVIDER_CALLS,
                    request: ag_contracts::OneShotRequest {
                        activity_tx: None,
                        attachments: Vec::new(),
                        execution_policy: ag_contracts::ExecutionPolicy::default(),
                        provider_call_budget: None,
                        harness: (review_selection.kind()).to_string(),
                        instruction: None,
                        child_pid: None,
                        folder: session_folder,
                        model: (review_selection.model()).as_str().to_string(),
                        permission_mode: ag_contracts::PermissionMode::ReadOnly,
                        prompt: String::new(),
                        request_kind: ag_contracts::AgentRequestKind::FocusedReview,
                        reasoning_level,
                        speed_mode,
                    },
                    session_id: session_id.to_string(),
                },
                Arc::new(render),
                Arc::new(progress),
            )
            .await?;
        Ok(review)
    }

    /// Builds the final reducer event for one review-assist task outcome.
    ///
    /// Converts the typed [`AppError`] to a display string at the event
    /// boundary because [`AppEvent`] requires `Clone` + `Eq`, which
    /// [`AppError`] cannot satisfy due to non-cloneable inner IO errors.
    fn review_app_event(
        diff_hash: u64,
        request_id: uuid::Uuid,
        review_result: Result<String, AppError>,
        session_id: SessionId,
    ) -> AppEvent {
        match review_result {
            Ok(review_text) => AppEvent::ReviewPrepared {
                request_id,
                diff_hash,
                review_text,
                session_id,
            },
            Err(error) => AppEvent::ReviewPreparationFailed {
                request_id,
                diff_hash,
                error: error.to_string(),
                session_id,
            },
        }
    }

    /// Renders the review assist prompt from the markdown template, with the
    /// changed-file section `changed_files` before the diff.
    ///
    /// # Errors
    /// Returns the Askama error when template rendering fails.
    fn review_assist_prompt(
        review_diff: &str,
        session_chat_history: Option<&str>,
        review_rules: &str,
        changed_files: &str,
    ) -> Result<String, askama::Error> {
        let trimmed_diff = review_diff.trim();
        let fence = ag_protocol::diff_fence(trimmed_diff);
        let fenced_diff = format!("{fence}diff\n{trimmed_diff}\n{fence}");
        let session_chat_history = session_chat_history.map_or("", str::trim_end);
        let history_fence = ag_protocol::diff_fence(session_chat_history);
        let fenced_session_chat_history =
            format!("{history_fence}text\n{session_chat_history}\n{history_fence}");
        let template = ReviewAssistPromptTemplate {
            changed_files,
            fenced_diff: &fenced_diff,
            review_rules,
            session_chat_history: &fenced_session_chat_history,
        };

        template.render()
    }
}

/// Resolves the forge remote of the session `session_id` for review-comment
/// loading, from the fetch address the host recorded for it, never from
/// the worktree's configuration.
async fn review_request_remote(
    (db, session_id): (&crate::infra::db::AppRepositories, &str),
    review_request_client: &dyn ReviewRequestClient,
) -> Result<ForgeRemote, String> {
    let repo_url = crate::app::node_pull_request::session_repo_url(db, session_id)
        .await
        .map_err(|error| format!("Failed to resolve repository remote: {error}"))?;

    review_request_client
        .detect_remote(repo_url)
        .map_err(|error| error.detail_message())
}

/// Fetches and normalizes one review-comment snapshot from an already
/// resolved forge remote.
async fn load_review_comment_snapshot(
    remote: ForgeRemote,
    display_id: String,
    review_request_client: &dyn ReviewRequestClient,
) -> Result<ReviewCommentSnapshot, String> {
    review_request_client
        .fetch_review_comment_snapshot(remote, display_id)
        .await
        .map(sorted_review_comment_snapshot)
        .map_err(|error| error.detail_message())
}

/// Sorts inline review-comment threads once before storing them for rendering.
fn sorted_review_comment_snapshot(
    mut review_comment_snapshot: ReviewCommentSnapshot,
) -> ReviewCommentSnapshot {
    review_comment_snapshot.threads.sort_by(|left, right| {
        (
            left.path.as_str(),
            left.line.unwrap_or(u32::MAX),
            review_comment_anchor_side_order(left.anchor_side),
        )
            .cmp(&(
                right.path.as_str(),
                right.line.unwrap_or(u32::MAX),
                review_comment_anchor_side_order(right.anchor_side),
            ))
    });

    review_comment_snapshot
}

/// Returns a deterministic sort order for comment anchor sides.
fn review_comment_anchor_side_order(anchor_side: ReviewCommentAnchorSide) -> u8 {
    match anchor_side {
        ReviewCommentAnchorSide::File => 0,
        ReviewCommentAnchorSide::Old => 1,
        ReviewCommentAnchorSide::New => 2,
    }
}

#[cfg(test)]
#[path = "task_test.rs"]
pub(crate) mod tests;
