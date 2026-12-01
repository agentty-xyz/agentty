//! App state definitions and workflow glue for the app core module.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use ag_forge::{RealReviewRequestClient, ReviewRequestClient};
use ag_git::{GitClient, GitError, RealGitClient};
use ag_session::AgentAvailabilityProbe;
use ag_telemetry::Span;
use ag_worker::{HarnessCostCap, RealAgentAvailabilityProbe, RuntimeConfig};
use app::branch_publish::{
    BranchPublishTaskContext, BranchPublishTaskFailure, BranchPublishTaskSession,
    run_branch_publish_action,
};
use app::command_gateway::ReviewRequestCommand;
use app::merge_queue::{MergeQueue, MergeQueueProgress, MergeQueueStart};
use app::node_pull_request_sync::NodePullRequestSources;
use app::project::ProjectManager;
use app::review::{
    FocusedReviewPersistence, ReviewCacheEntry, mark_session_agent_review, review_failure_message,
    review_loading_message, review_view_text, start_review_assist as spawn_review_assist,
};
use app::service::{AppServices, RealSessionRunFactory, SessionRunFactory};
use app::session::{SessionManager, SessionPage};
use app::session_runtime::SessionRuntime;
use app::setting::SettingsManager;
use app::sync::{
    PROJECT_SYNC_STATUS_VISIBLE_DURATION, ProjectSyncContext, ProjectSyncPhase, ProjectSyncStatus,
    SyncMainCompletion, SyncMainRequest, SyncMainRunner,
};
use app::tab::{Tab, TabManager};
use app::{sync, task};
use session::StatusTransition;
use tokio::sync::mpsc;
use tracing::warn;

use super::event::AppEvent;
use crate::analytics::Analytics;
use crate::app;
use crate::app::graph_question::{GraphQuestionState, GraphQuestionTarget};
use crate::app::prompt_intent::DeferredSessionSettings;
use crate::app::session_diff::{OpenDiffRefresh, PendingSessionDiffRequest};
use crate::app::{AppError, session, spawn};
use crate::domain::agent::{AgentKind, AgentModel, ReasoningLevel};
use crate::domain::input::InputState;
use crate::domain::question::{
    QuestionAttachmentState, QuestionItem, QuestionProgress, default_option_index,
};
use crate::domain::session::{PublishBranchAction, Session, SessionDiffStats, SessionId, Status};
use crate::domain::session_message::SessionTranscript;
use crate::domain::setting::SettingName;
use crate::domain::subagent::SubagentLimit;
use crate::domain::transcript_notice::TranscriptNotice;
use crate::domain::transient_message::{
    GeneratedTurnLabels, TransientMessage, TransientMessageAnchor, TransientMessageBody,
    TransientMessageLifecycle, TransientMessageSlot,
};
use crate::domain::turn_prompt::TurnPrompt;
use crate::infra::agent_profile::{AgentCatalogClient, RealAgentCatalogClient};
use crate::infra::browser::{BrowserClient, RealBrowserClient};
use crate::infra::build_host::BuildHost;
use crate::infra::cargo_cache::{CargoCacheClient, RealCargoCacheClient};
use crate::infra::fs::{FsClient, RealFsClient};
use crate::infra::project_discovery::{ProjectDiscoveryClient, RealProjectDiscoveryClient};
use crate::infra::remote_control::{RealRemoteControlLauncher, RemoteControlLauncher};
use crate::infra::resource::{RealResourceClient, ResourceClient};
use crate::infra::terminal_clipboard::{TerminalClipboard, TmuxAwareClipboard};
use crate::infra::tmux::{self, RealTmuxClient, TmuxClient};
use crate::presentation::app_mode::{
    AppMode, ChatFocus, ConfirmationViewMode, DiffLineComments, DiffReviewComments,
    PromptModeSnapshot,
};
use crate::presentation::graph_chat::GraphChatCache;
use crate::presentation::remote_confirmation::RemoteConfirmedAction;
use crate::presentation::setting::SettingsPresentationState;

/// Relative directory name used for session git worktrees within the
/// `agentty` home directory.
pub const AGENTTY_WT_DIR: &str = "wt";

/// Relative directory name holding each Harness session's durable history
/// within the `agentty` home directory.
pub const AGENTTY_HARNESS_DIR: &str = "harness";

/// Relative directory holding the per-project Cargo caches Harness sessions
/// copy from within the `agentty` home directory.
const CARGO_CACHE_DIRECTORY: &str = "cache/cargo";

/// Relative directory holding the empty directories the forge CLIs run in,
/// within the `agentty` home directory. It sits under `tmp/`, which the
/// harness sandbox hides from commands and no agent sandbox grants for
/// writing, unlike the system temporary directory.
const FORGE_SCRATCH_DIRECTORY: &str = "tmp/forge";

/// Cargo executable the cache fetch runs, found on the user's `PATH`.
const CARGO_EXECUTABLE: &str = "cargo";

/// Background auto-update progress state for the status bar.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdateStatus {
    /// A background update through the original installer is running.
    InProgress {
        /// Version currently being installed.
        version: String,
    },
    /// The binary on disk is a newer version than this process, installed
    /// by this app or another command; a restart runs it.
    Complete {
        /// Version that was installed.
        version: String,
    },
    /// The installer finished, but the binary a restart runs does not report
    /// the new version, so only a manual restart picks it up.
    RestartManually {
        /// Version that was installed.
        version: String,
    },
    /// Update failed; fall back to manual update hint.
    Failed {
        /// Version whose installation failed.
        version: String,
    },
    /// This is an `npx` run, which installs nothing in place: running the
    /// `npx` command again fetches the newer version.
    NpxRun {
        /// Newer version the next `npx` run fetches.
        version: String,
    },
}

/// Source-session context needed to create a seeded continuation draft.
#[derive(Clone, Debug, Eq, PartialEq)]
struct TerminalContinuationDraft {
    /// Base branch copied from the terminal source session.
    base_branch: String,
    /// Persisted project identifier copied from the terminal source session.
    project_id: i64,
    /// Initial draft message that gives the new session prior context.
    prompt_seed: String,
}

/// Background sync task result carrying the normalized summary for
/// persistence alongside the UI outcome.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SyncReviewRequestTaskResult {
    /// Forge facts that may need automatic follow-up, or why they could not
    /// be loaded, reported only for an open review request of a session
    /// resting in `Watching`.
    pub(crate) attention: Option<Result<ag_forge::ReviewRequestAttention, String>>,
    pub(crate) outcome: session::SyncReviewRequestOutcome,
    /// Normalized summary to persist when a review request was found or
    /// refreshed.
    pub(crate) summary: Option<crate::domain::session::ReviewRequestSummary>,
}

/// External clients used to compose [`App`] startup dependencies.
pub(crate) struct AppClients {
    pub(super) agent_availability_probe: Arc<dyn AgentAvailabilityProbe>,
    /// Whether startup should spawn background CLI version detection.
    pub(super) agent_cli_version_task_enabled: bool,
    /// Opens sign-in pages and clicked links in the user's browser.
    pub(super) browser_client: Arc<dyn BrowserClient>,
    /// Host cores and user environment that size graph build work.
    pub(super) build_host: BuildHost,
    /// Refreshes the read-only Cargo cache Harness sessions reuse, when
    /// this launch keeps one.
    pub(super) cargo_cache_client: Option<Arc<dyn CargoCacheClient>>,
    pub(super) fs_client: Arc<dyn FsClient>,
    pub(super) git_client: Arc<dyn GitClient>,
    pub(super) is_tmux_session: bool,
    pub(super) agent_profile_catalog_client: Arc<dyn AgentCatalogClient>,
    pub(super) project_discovery_home: Option<PathBuf>,
    pub(super) project_discovery_client: Arc<dyn ProjectDiscoveryClient>,
    /// Starts the remote-control server behind the Platform tab.
    pub(super) remote_control_launcher: Arc<dyn RemoteControlLauncher>,
    /// Copies remote-control pairing links and mouse selections through the
    /// terminal.
    pub(super) terminal_clipboard: Arc<dyn TerminalClipboard>,
    /// Samples the host process table for the tab-bar resource stats.
    pub(super) resource_client: Arc<dyn ResourceClient>,
    pub(super) review_request_client: Arc<dyn ReviewRequestClient>,
    pub(super) runtime_config: RuntimeConfig,
    pub(super) session_run_factory: Arc<dyn SessionRunFactory>,
    pub(super) sync_main_runner: Option<Arc<dyn SyncMainRunner>>,
    pub(super) tmux_client: Arc<dyn TmuxClient>,
    pub(super) version_task_runner: Arc<dyn task::VersionTaskRunner>,
}

impl AppClients {
    /// Builds one client bundle with real implementations for each external
    /// boundary. The forge CLIs run from directories under the `agentty`
    /// home directory `agentty_root`, never from a session worktree.
    pub(crate) fn new(agentty_root: &Path) -> Self {
        Self {
            agent_availability_probe: Arc::new(RealAgentAvailabilityProbe),
            agent_cli_version_task_enabled: true,
            browser_client: Arc::new(RealBrowserClient::new()),
            build_host: BuildHost::from_process(),
            cargo_cache_client: None,
            runtime_config: RuntimeConfig::default(),
            fs_client: Arc::new(RealFsClient),
            git_client: Arc::new(RealGitClient),
            is_tmux_session: tmux::is_tmux_session(),
            agent_profile_catalog_client: Arc::new(RealAgentCatalogClient),
            project_discovery_home: RealProjectDiscoveryClient::home_directory(),
            project_discovery_client: Arc::new(RealProjectDiscoveryClient),
            remote_control_launcher: Arc::new(RealRemoteControlLauncher),
            terminal_clipboard: Arc::new(TmuxAwareClipboard::stdout()),
            resource_client: Arc::new(RealResourceClient),
            review_request_client: Arc::new(RealReviewRequestClient::in_scratch_root(
                agentty_root.join(FORGE_SCRATCH_DIRECTORY),
            )),
            session_run_factory: Arc::new(RealSessionRunFactory::new(RuntimeConfig::default())),
            sync_main_runner: None,
            tmux_client: Arc::new(RealTmuxClient),
            version_task_runner: Arc::new(task::RealVersionTaskRunner),
        }
    }

    /// Runs Harness sessions in process, keeping their durable history under
    /// `harness_data_root`.
    #[must_use]
    pub(crate) fn with_harness_data_root(mut self, harness_data_root: PathBuf) -> Self {
        self.runtime_config = self.runtime_config.with_native_harness(harness_data_root);
        self.session_run_factory =
            Arc::new(RealSessionRunFactory::new(self.runtime_config.clone()));

        self
    }

    /// Keeps the per-project Cargo caches Harness sessions copy from under
    /// `agentty_root`: the same root names where the fetch outside the
    /// sandbox stores packages and where session turns copy them from.
    /// Call it after [`Self::with_harness_data_root`].
    #[must_use]
    pub(crate) fn with_trusted_cargo_cache(mut self, agentty_root: &Path) -> Self {
        let cache_root = agentty_root.join(CARGO_CACHE_DIRECTORY);
        self.cargo_cache_client = Some(Arc::new(RealCargoCacheClient::new(
            cache_root.clone(),
            CARGO_EXECUTABLE,
        )));
        self.runtime_config = self.runtime_config.with_trusted_cargo_cache(cache_root);
        self.session_run_factory =
            Arc::new(RealSessionRunFactory::new(self.runtime_config.clone()));

        self
    }

    /// Caps concurrent provider-native subagents for every session and
    /// utility worker this bundle composes.
    #[must_use]
    pub(crate) fn with_max_concurrent_subagents(mut self, limit: SubagentLimit) -> Self {
        self.runtime_config = self
            .runtime_config
            .with_max_concurrent_subagents(limit.limit());
        self.session_run_factory =
            Arc::new(RealSessionRunFactory::new(self.runtime_config.clone()));

        self
    }

    /// Draws every model request of the Harness session turns and utility
    /// runs this bundle composes from `cap`; `None` leaves them uncapped.
    /// Call it after [`Self::with_harness_data_root`].
    #[must_use]
    pub(crate) fn with_harness_cost_cap(mut self, cap: Option<HarnessCostCap>) -> Self {
        let Some(cap) = cap else {
            return self;
        };
        self.runtime_config = self.runtime_config.with_harness_cost_cap(cap);
        self.session_run_factory =
            Arc::new(RealSessionRunFactory::new(self.runtime_config.clone()));

        self
    }
}

// SessionState definition moved to session_state.rs

/// Stores application state and coordinates session/project workflows.
pub struct App {
    /// Tracks the currently active UI mode and its transient state.
    pub mode: AppMode,
    /// Stores persisted and in-memory application settings for the active
    /// project.
    pub settings: SettingsManager,
    /// Manages the selected top-level list tab.
    pub tabs: TabManager,
    /// Counts automatic focused-review remediation turns in the current
    /// user-initiated cycle for each session.
    pub(crate) auto_address_review_iterations: HashMap<SessionId, u8>,
    /// Owns the browser boundary and running `ChatGPT` plan sign-in.
    pub(crate) chatgpt_sign_in: crate::app::chatgpt_sign_in::ChatGptSignIn,
    /// Store copy of the unsent composer drafts, which a restart restores.
    pub(crate) composer_drafts: crate::app::composer_draft::ComposerDrafts,
    /// Version label projected to the status bar by frontend snapshots.
    pub(crate) current_version_display_text: String,
    /// Retains automatic focused-review triggers for completed sessions whose
    /// owning project is not currently loaded.
    pub(crate) deferred_auto_review_session_ids: HashSet<SessionId>,
    /// Model and speed changes selected while each session's worker was
    /// busy, applied once that worker becomes idle.
    pub(crate) deferred_session_settings: HashMap<SessionId, DeferredSessionSettings>,
    /// Keeps role-owned review suppression, keyed to the owning role attempt
    /// identifier, until a new ordinary turn or explicit review is admitted or
    /// that Implementer attempt succeeds, regardless of stale reducer events.
    pub(crate) role_review_suppression: HashMap<SessionId, String>,
    /// Saves completed file and inline comments per session while Diff mode is
    /// closed. Entries are consumed when the diff reopens and cleared when a
    /// turn starts or the session is deleted.
    pub(crate) diff_comment_progress: HashMap<SessionId, DiffLineComments>,
    /// Latest proposal and execution snapshot for the visible session.
    pub(crate) graph_chat: GraphChatCache,
    /// Graph work answered by the open question panel and pending graph
    /// question checks for the viewed session.
    pub(crate) graph_questions: GraphQuestionState,
    /// Receives app events emitted by background tasks and workflows.
    pub(super) event_rx: mpsc::UnboundedReceiver<AppEvent>,
    /// Whether Agentty was launched from inside a `tmux` session.
    pub(super) is_tmux_session: bool,
    /// Tracks the last reduced observable-handle version for each session so
    /// stale `SessionUpdated` events do not trigger redundant redraws.
    pub(crate) last_seen_session_update_versions: HashMap<SessionId, u64>,
    /// Stores the latest available stable `agentty` version when one is
    /// detected.
    pub(crate) latest_available_version: Option<String>,
    /// Records the newest explicit sync operation requested for each project
    /// so delayed completions cannot apply superseded reconciliation work.
    pub(crate) latest_project_sync_operation_ids: HashMap<i64, u64>,
    /// Serializes local merge requests so only one merge workflow runs at a
    /// time.
    pub(crate) merge_queue: MergeQueue,
    /// Tracks whether the foreground runtime should render a fresh frame.
    pub(crate) needs_redraw: bool,
    /// Monotonic identifier assigned to the next explicit project sync.
    pub(crate) next_sync_operation_id: u64,
    /// Node worktrees the forge is being asked to change, such as to rerun
    /// failed checks or to mark a draft ready, which the checks follow-up does
    /// not plan for until the forge has answered.
    pub(crate) node_forge_requests: crate::app::node_check_follow_up::NodeForgeRequests,
    /// Schedules live re-reads of the open Diff page and holds a newer diff
    /// until the runtime applies it.
    pub(crate) open_diff_refresh: OpenDiffRefresh,
    /// Retains focused-review cache generations until their durable writes
    /// settle so project-scoped refreshes cannot discard off-project output.
    pub(crate) pending_focused_review_persistence: HashMap<SessionId, FocusedReviewPersistence>,
    /// Retains completed sync reconciliation until its owning project is
    /// active.
    pub(crate) pending_project_sync_completions: HashMap<i64, SyncMainCompletion>,
    /// Pending creation responses, completed only after foreground refresh.
    pub(crate) pending_session_creations:
        HashMap<String, crate::app::session_creation::PendingSessionCreation>,
    /// Tracks background session-diff loads by request generation so stale
    /// completions cannot change the active mode or review generation.
    pub(crate) pending_session_diff_requests: HashMap<u64, PendingSessionDiffRequest>,
    /// Owns the Platform tab's sign-in, account, and access token.
    pub(crate) platform: crate::app::platform::Platform,
    /// Deadlines after which each project's terminal sync result is removed.
    pub(crate) project_sync_status_expirations: HashMap<i64, Instant>,
    /// Latest non-modal explicit sync lifecycle state of each project, so
    /// one project's sync neither blocks nor shows up in another project.
    pub(crate) project_sync_statuses: HashMap<i64, ProjectSyncStatus>,
    /// Owns project selection state, project metadata, and git status
    /// snapshots.
    pub(crate) project_catalog: Box<crate::app::project_catalog::ProjectCatalog>,
    pub(crate) projects: ProjectManager,
    /// Saves prompt composers per session so leaving chat focus with `q` and
    /// reopening the session restores the complete typed draft. Entries are
    /// consumed on restore and removed when their session is deleted.
    /// Startup fills it with the drafts an earlier run saved.
    pub(crate) prompt_progress: HashMap<SessionId, PromptModeSnapshot>,
    /// Saves partially answered clarification progress per session so
    /// already-submitted answers survive leaving question mode with `q` and
    /// reopening the session. Entries are consumed on restore and cleared
    /// when a new turn result replaces the session's question list.
    pub(crate) question_progress: HashMap<SessionId, QuestionProgress>,
    /// Records the session for which `reconcile_open_session_question_mode`
    /// already reloaded detail and still found no persisted questions, so the
    /// per-frame reconciliation does not reissue that database load every
    /// render cycle. Cleared once the open view leaves `Status::Question` or
    /// `AppMode::View`, or once the panel opens, so a later legitimate
    /// transition reloads again.
    pub(crate) question_reconcile_reload_attempted: Option<SessionId>,
    /// Owns the remote-control server and its paired-device view.
    pub(crate) remote_control: crate::app::remote_control::RemoteControl,
    /// Why Agentty cancelled the pending restart itself, shown in the status
    /// bar until the user presses `R` again.
    pub(crate) restart_cancel_notice: Option<String>,
    /// The restart the user asked for once running work ends, while it
    /// waits.
    pub(crate) restart_pending: Option<crate::app::restart::PendingRestart>,
    /// Shared with the periodic update task, which holds it while it
    /// installs; a confirmed restart closes it for good, and the runtime
    /// performs the restart once its loop has stopped.
    pub(crate) update_gate: crate::app::task::UpdateGate,
    /// Caches generated focused review text per session so it survives mode
    /// switches, is hydrated after restart, and is ready when the user presses
    /// `f`.
    pub(crate) review_cache: HashMap<SessionId, ReviewCacheEntry>,
    /// Sessions whose pull request merges on its forge now, held in
    /// `Queued` until the merge settles, whichever project page is loaded.
    pub(crate) review_request_merges: HashSet<SessionId>,
    /// Caches the persisted review diff baseline across turns and project
    /// switches independently of visible output. Lazily recovered after
    /// restart and removed when the session is deleted.
    pub(crate) review_diff_hashes: HashMap<SessionId, u64>,
    /// Tracks watched review requests, their attempted automatic follow-ups,
    /// and pending watch offers for newly created review requests.
    pub(crate) review_watch: crate::app::review_watch::ReviewWatchState,
    /// Opens links the user clicks on screen.
    pub(super) screen_browser: Arc<dyn BrowserClient>,
    /// Copies screen text the user selects with the mouse.
    pub(super) screen_clipboard: Arc<dyn TerminalClipboard>,
    /// Shares application-wide services and external clients across workflows.
    pub(crate) services: AppServices,
    /// Cumulative usage of each running turn, reported live and dropped once
    /// the store records it or the turn stops.
    pub(crate) session_live_usage:
        HashMap<crate::domain::session_usage::LiveUsageKey, ag_contracts::TurnUsage>,
    /// Tracks per-session thinking text rendered while background work is
    /// active.
    pub(crate) session_progress_messages: HashMap<SessionId, String>,
    /// Recorded usage of each session the live readout has shown, loaded
    /// when the session first becomes visible and reloaded whenever the store
    /// records usage for it.
    pub(crate) session_usage_totals: HashMap<SessionId, crate::domain::session_usage::SessionUsage>,
    /// Owns session state, worker coordination, and the bounded control
    /// mailbox used by frontend-neutral callers.
    pub(crate) sessions: SessionRuntime,
    /// Owns frontend-neutral selection and editor state for the settings tab.
    pub(crate) settings_presentation: SettingsPresentationState,
    /// Owns the active-project sync orchestrator command and context
    /// channels.
    pub(crate) sync_handle: sync::SyncHandle,
    /// Runs sync-to-main workflows behind an injectable boundary.
    pub(crate) sync_main_runner: Arc<dyn SyncMainRunner>,
    /// Interacts with tmux panes for session-specific terminal workflows.
    pub(super) tmux_client: Arc<dyn TmuxClient>,
    /// Stores the current auto-update progress state when an update is running.
    pub(crate) update_status: Option<UpdateStatus>,
    /// Probes the installed binary again when a pending restart is due.
    pub(crate) version_task_runner: Arc<dyn task::VersionTaskRunner>,
    /// OTLP export failures, one per signal and reason, in the order they
    /// first happened; the status bar shows them as one notice.
    pub(crate) export_failure_notices: Vec<ag_telemetry::otlp::ExportFailureNotice>,
    /// Signals the OTLP endpoint cannot route, shown in the status bar for
    /// the whole launch.
    pub(crate) export_route_notice: Option<crate::domain::export_route_notice::ExportRouteNotice>,
}

impl App {
    /// Warns in the status bar about the signals `routes` does not export.
    /// A launch that exports every signal shows nothing.
    pub fn show_export_routes(&mut self, routes: &ag_telemetry::otlp::ExportRoutes) {
        self.export_route_notice =
            crate::domain::export_route_notice::ExportRouteNotice::new(routes);
    }

    /// Shows each failure `failures` delivers in the status bar while the
    /// app runs. The failures reach the event loop like other background
    /// events; the forwarding task ends when the subscription ends, after
    /// the export shut down.
    pub fn show_export_failures(
        &self,
        failures: tokio::sync::mpsc::Receiver<ag_telemetry::otlp::ExportFailure>,
    ) {
        std::mem::drop(crate::app::task::TaskService::spawn_export_failure_task(
            &self.services.event_sender(),
            failures,
        ));
    }

    /// Configures optional lifecycle telemetry. New apps start with it
    /// disabled. Call this before running the app so background workflows
    /// share the sender.
    pub fn set_analytics(&mut self, analytics: Option<Analytics>) {
        self.services.set_analytics(analytics);
    }

    /// Returns an advisory message when the active project declares
    /// pre-commit validation without an executable Git hook.
    pub(crate) async fn pre_commit_hook_warning(&self) -> Option<String> {
        let git_client = self.services.git_client();
        let working_dir = self.projects.working_dir().to_path_buf();
        let repo_root = git_client.find_git_repo_root(working_dir).await?;

        match git_client.check_pre_commit_hook_ready(repo_root).await {
            Ok(()) => None,
            Err(error @ GitError::PreCommitHookMissing { .. }) => Some(error.to_string()),
            Err(error) => {
                warn!(
                    error = %error,
                    "failed to inspect pre-commit hook readiness before session creation"
                );

                None
            }
        }
    }

    /// Marks the app as needing one fresh terminal frame.
    pub(crate) fn mark_dirty(&mut self) {
        self.needs_redraw = true;
    }

    /// Returns whether the runtime should render a fresh frame immediately.
    pub(crate) fn needs_redraw(&self) -> bool {
        self.needs_redraw
    }

    /// Clears the pending redraw request after one frame is rendered.
    pub(crate) fn clear_redraw(&mut self) {
        self.needs_redraw = false;
    }

    /// Returns whether tmux-only session actions are available.
    pub(crate) fn is_tmux_session(&self) -> bool {
        self.is_tmux_session
    }

    /// Copies screen text the user selected with the mouse.
    ///
    /// The `tmux` step runs in the background, because it waits for a `tmux`
    /// command and this is called from the render loop. When `tmux` does not
    /// take the text, [`AppEvent::ScreenCopyDeclined`] hands it back so the
    /// foreground asks the terminal.
    pub(crate) fn copy_screen_text(&self, text: &str) {
        let clipboard = Arc::clone(&self.screen_clipboard);
        let event_tx = self.services.event_sender();
        let text = text.to_string();
        spawn::spawn_blocking_detached(move || {
            if !clipboard.copy_through_tmux(&text) {
                // The app owns the event channel, so a closed one only drops
                // the copy.
                let _ = event_tx.send(AppEvent::ScreenCopyDeclined { text });
            }
        });
    }

    /// Asks the terminal to copy screen text that `tmux` did not take.
    ///
    /// Only the foreground calls this, between frames, because it writes to
    /// the terminal.
    pub(super) fn copy_screen_text_through_terminal(&self, text: &str) {
        // Best-effort: a terminal that cannot copy leaves the text on screen
        // to select again.
        self.screen_clipboard.copy_through_terminal(text);
    }

    /// Opens a link the user clicked on screen.
    pub(crate) fn open_screen_link(&self, link: &str) {
        self.screen_browser.open(link);
    }

    /// Cycles the active list tab forward.
    pub fn next_tab(&mut self) {
        self.tabs.next();
        self.show_current_tab();
    }

    /// Cycles the active list tab backward.
    pub fn previous_tab(&mut self) {
        self.tabs.previous();
        self.show_current_tab();
    }

    /// Prepares the tab that was just selected for display.
    fn show_current_tab(&mut self) {
        let shows_remote_control = match self.tabs.current() {
            Tab::Platform => self.platform.view().is_registered(),
            Tab::Projects | Tab::Sessions | Tab::Settings => false,
        };
        if shows_remote_control {
            self.show_remote_control();
        }
    }

    /// Persists the active list tab for startup restoration.
    pub(crate) async fn persist_current_tab(&self) {
        let _ = self
            .services
            .db()
            .settings()
            .upsert_setting(SettingName::ActiveTab, self.tabs.current().as_str())
            .await;
    }

    /// Starts loading linked forge review comments for the unified diff
    /// workspace.
    pub(crate) fn start_session_review_comment_load(
        &mut self,
        session_id: &SessionId,
    ) -> Option<DiffReviewComments> {
        let session = self.sessions.session_for_id(session_id)?;
        let review_request = session.review_request.as_ref()?;
        let display_id = review_request.summary.display_id.clone();
        let fallback_repo_url = SessionManager::review_request_repo_url(review_request);

        let request_id = task::TaskService::spawn_session_review_comment_snapshot_task(
            task::SessionReviewCommentSnapshotTask {
                display_id,
                fallback_repo_url,
                repositories: self.services.db().clone(),
                session_id: session_id.clone(),
            },
            self.services.event_sender(),
            self.services.review_request_client(),
        );

        Some(DiffReviewComments::loading(request_id))
    }

    /// Moves selection to the next session in the list.
    pub fn next(&mut self) {
        self.sessions.next();
    }

    /// Moves selection to the previous session in the list.
    pub fn previous(&mut self) {
        self.sessions.previous();
    }

    /// Moves selection to the next project in the projects list.
    pub fn next_project(&mut self) {
        self.projects.next_project();
    }

    /// Moves selection to the previous project in the projects list.
    pub fn previous_project(&mut self) {
        self.projects.previous_project();
    }

    /// Selects the currently selected project in the projects list.
    ///
    /// # Errors
    /// Returns an error if there is no selected project or project switching
    /// fails.
    pub async fn switch_selected_project(&mut self) -> Result<(), AppError> {
        let selected_project_id = self
            .projects
            .selected_project_id()
            .ok_or_else(|| AppError::Workflow("No project selected".to_string()))?;

        self.switch_project(selected_project_id).await
    }

    /// Switches app context to one persisted project id.
    ///
    /// Legacy subdirectory projects retain their ids, sessions, and settings
    /// after validating the containing repository on explicit access.
    ///
    /// # Errors
    /// Returns an error if the project does not exist or session refresh fails.
    pub async fn switch_project(&mut self, project_id: i64) -> Result<(), AppError> {
        let project = self
            .services
            .db()
            .projects()
            .get_project(project_id)
            .await?
            .map(Self::project_from_row)
            .ok_or_else(|| {
                AppError::Workflow(format!("Project with id `{project_id}` was not found"))
            })?;
        if !self.services.fs_client().is_dir(project.path.clone())
            || (!self.services.fs_client().exists(project.path.join(".git"))
                && self
                    .services
                    .git_client()
                    .find_git_repo_root(project.path.clone())
                    .await
                    .is_none())
        {
            return Err(AppError::Workflow(
                "Project is unavailable or is not a Git repository".to_string(),
            ));
        }
        let recoverable_focused_review_session_ids =
            Self::load_recoverable_focused_review_session_ids(self.services.db(), project.id)
                .await?;
        let git_branch = self
            .services
            .git_client()
            .detect_git_info(project.path.clone())
            .await;
        let git_upstream_ref = Self::load_git_upstream_ref(
            self.services.git_client().as_ref(),
            project.path.as_path(),
            git_branch.as_deref(),
        )
        .await;
        // Best-effort: project metadata persistence is non-critical.
        let _ = self
            .services
            .db()
            .projects()
            .upsert_project(&project.path.to_string_lossy(), git_branch.clone())
            .await;
        // Best-effort: project metadata persistence is non-critical.
        let _ = self
            .services
            .db()
            .settings()
            .set_active_project_id(project.id)
            .await;
        // Best-effort: project metadata persistence is non-critical.
        let _ = self
            .services
            .db()
            .projects()
            .touch_project_last_opened(project.id)
            .await;

        // A page session-API callers view becomes the active page, and the
        // previous one stays loaded for them while its lease is live.
        let now = self.services.clock().now_instant();
        let is_previous_page_viewed = self
            .sessions
            .state_mut()
            .switch_active_page(project.id, now);
        let previous_context = self.projects.update_active_project_context(
            project.id,
            project.display_label(),
            git_branch,
            git_upstream_ref,
            project.path,
        );
        if is_previous_page_viewed {
            self.projects.set_viewed_context(previous_context);
        }
        self.settings = SettingsManager::from_repositories(
            self.services.db().clone(),
            self.services.available_agent_kinds(),
            self.services.harness_model_options(),
            project.id,
        )
        .await;
        self.settings_presentation = SettingsPresentationState::default();
        let default_session_model = SessionManager::load_default_session_model(
            &self.services,
            Some(project.id),
            AgentKind::Antigravity.default_model(),
        )
        .await;
        self.sessions
            .set_default_session_model(default_session_model);
        self.hydrate_focused_review_cache(project.id).await;
        self.reload_projects().await;
        self.sessions.reset_archive_page();
        self.refresh_sessions_now().await;
        self.apply_pending_project_sync_completion(project.id).await;
        self.resume_deferred_auto_reviews(recoverable_focused_review_session_ids)
            .await;
        self.recover_graph_proposal_replies().await;
        self.recover_graph_output_replies().await;

        Ok(())
    }

    /// Creates a blank session and schedules list refresh through events.
    ///
    /// # Errors
    /// Returns an error if worktree or persistence setup fails.
    pub async fn create_session(&mut self) -> Result<String, AppError> {
        self.ensure_project_checkout_available(self.projects.active_project_id())?;
        let session_id = self
            .sessions
            .create_session(&self.projects, &self.services)
            .await?;
        self.process_pending_app_events().await;
        self.reload_projects().await;
        self.finish_session_creation(&session_id).await;

        Ok(session_id)
    }

    /// Creates a blank draft session and schedules list refresh through
    /// events.
    ///
    /// # Errors
    /// Returns an error if worktree or persistence setup fails.
    pub async fn create_draft_session(&mut self) -> Result<String, AppError> {
        self.ensure_project_checkout_available(self.projects.active_project_id())?;
        let base_branch = self
            .projects
            .git_branch()
            .ok_or_else(|| {
                AppError::Workflow("Git branch is required to create a session".to_string())
            })?
            .to_string();

        self.create_finalized_draft_session_for_project(
            self.projects.active_project_id(),
            &base_branch,
        )
        .await
    }

    /// Forks one review-ready session and opens the forked session
    /// view.
    ///
    /// The new session starts on a fresh worktree branch that points at the
    /// source session branch tip, with persisted transcript history copied at
    /// fork time and provider-native conversation identifiers reset.
    ///
    /// # Errors
    /// Returns an error when the source session is missing, not root
    /// review-ready, lacks project metadata, or the forked session cannot be
    /// created.
    pub async fn fork_session(&mut self, source_session_id: &str) -> Result<String, AppError> {
        let session_id = self
            .sessions
            .reserve_fork_session(&self.services, source_session_id)
            .await?;
        self.finish_session_creation(&session_id).await;
        self.sessions
            .load_session_detail_into_state(self.services.db(), &session_id)
            .await;
        self.open_session(&session_id);
        self.retry_workspace_preparation(&session_id, "session.fork")
            .await?;

        Ok(session_id)
    }

    /// Creates one fresh draft session, stages the continuation context as
    /// its first draft message, and opens an empty composer for follow-up
    /// notes.
    ///
    /// # Errors
    /// Returns an error if the source session is missing, is not terminal, has
    /// neither a merged commit hash nor persisted continuation context, or if
    /// the new draft session cannot be created.
    pub async fn continue_terminal_session(
        &mut self,
        source_session_id: &str,
    ) -> Result<String, AppError> {
        let continuation_draft = self
            .terminal_session_continuation_draft(source_session_id)
            .await?;
        let session_id = self
            .create_finalized_draft_session_for_project(
                continuation_draft.project_id,
                &continuation_draft.base_branch,
            )
            .await?;
        self.stage_draft_message(&session_id, continuation_draft.prompt_seed)
            .await?;

        self.mode = AppMode::Prompt {
            at_mention_state: None,
            attachment_state: crate::presentation::prompt::PromptAttachmentState::default(),
            focus: ChatFocus::Input,
            history_state: crate::presentation::prompt::PromptHistoryState::new(Vec::new()),
            slash_state: self.prompt_slash_state(),
            session_id: SessionId::from(session_id.as_str()),
            input: InputState::default(),
            scroll_offset: None,
        };

        Ok(session_id)
    }

    /// Creates one draft session for a project and runs the shared app-level
    /// post-create refresh/selection flow before returning.
    ///
    /// # Errors
    /// Returns an error if draft persistence or app refresh fails.
    async fn create_finalized_draft_session_for_project(
        &mut self,
        project_id: i64,
        base_branch: &str,
    ) -> Result<String, AppError> {
        let session_id = self
            .sessions
            .create_draft_session_for_project(&self.services, project_id, base_branch)
            .await?;
        self.finish_session_creation(&session_id).await;

        Ok(session_id)
    }

    /// Applies the shared post-create refresh and selection flow for a new
    /// session.
    async fn finish_session_creation(&mut self, session_id: &str) {
        self.finish_api_session_creation(session_id).await;

        let index = self.session_index_for_id(session_id).unwrap_or(0);
        self.sessions.select_session_index(Some(index));
    }

    /// Returns the persisted continuation draft context for one terminal
    /// session.
    ///
    /// # Errors
    /// Returns an error if the source session is missing, not terminal, or has
    /// neither a stored merged commit hash nor usable persisted continuation
    /// context.
    async fn terminal_session_continuation_draft(
        &self,
        source_session_id: &str,
    ) -> Result<TerminalContinuationDraft, AppError> {
        let source_session = self
            .sessions
            .session_for_id(source_session_id)
            .ok_or_else(|| AppError::Workflow("Session not found".to_string()))?;
        if !source_session.allows_terminal_continuation() {
            return Err(AppError::Workflow(
                "Only `Done` or `Canceled` sessions can be continued".to_string(),
            ));
        }

        let project_id = self
            .services
            .db()
            .sessions()
            .load_session_project_id(source_session_id)
            .await?
            .ok_or_else(|| {
                AppError::Workflow(
                    "Source session has no project association. Restart Agentty from this project \
                     to backfill legacy sessions, then continue the session again."
                        .to_string(),
                )
            })?;
        let merged_commit_hash = self
            .services
            .db()
            .sessions()
            .load_session_merged_commit_hash(source_session_id)
            .await?;
        let prompt_seed = if source_session.status == Status::Done
            && let Some(merged_commit_hash) = merged_commit_hash
        {
            Self::merged_commit_continuation_prompt(source_session, &merged_commit_hash)
        } else {
            source_session.continuation_prompt_seed().ok_or_else(|| {
                AppError::Workflow(
                    "Terminal continuation requires a merged commit hash or persisted context"
                        .to_string(),
                )
            })?
        };

        Ok(TerminalContinuationDraft {
            base_branch: source_session.base_branch.clone(),
            project_id,
            prompt_seed,
        })
    }

    /// Builds the initial continuation draft message that asks the agent to use
    /// one merged session commit as context.
    fn merged_commit_continuation_prompt(
        _source_session: &Session,
        merged_commit_hash: &str,
    ) -> String {
        format!("Use {merged_commit_hash} commit as an initial context for this session")
    }

    /// Submits the initial prompt for a newly created session.
    ///
    /// Starting a new turn clears cached and persisted focused-review output
    /// for that session so review text does not bleed into the next prompt
    /// cycle.
    ///
    /// # Errors
    /// Returns an error if the session is missing or task enqueue fails.
    pub async fn start_session(
        &mut self,
        session_id: &str,
        prompt: impl Into<TurnPrompt>,
    ) -> Result<(), AppError> {
        let prompt = prompt.into();
        // Once workspace preparation or the first turn holds the prompt, a
        // copy the platform's Sync kept goes.
        if self.queue_preparation_prompt(session_id, &prompt).await? {
            self.forget_platform_task_prompt(session_id).await;

            return Ok(());
        }
        if self.platform_task_holds_start(session_id, &prompt).await {
            return self.save_platform_task_prompt(session_id, &prompt).await;
        }
        if self
            .sessions
            .session_for_id(session_id)
            .is_some_and(Session::is_draft_session)
        {
            let session_project_id = self.session_project_id(session_id).await?;
            self.ensure_project_checkout_available(session_project_id)?;
        }
        self.clear_review_output(session_id);
        self.services
            .db()
            .sessions()
            .update_session_focused_review(session_id, None, None, None)
            .await?;

        let was_available =
            self.sessions.state().session_worktree_available(session_id) == Some(true);
        self.sessions
            .start_session(&self.services, session_id, prompt)
            .await?;
        self.report_platform_task_branch_if_newly_ready(session_id, was_available)
            .await;
        self.forget_platform_task_prompt(session_id).await;
        self.clear_review_output_for_new_turn(session_id);
        self.clear_diff_comment_progress(session_id);

        Ok(())
    }

    /// Persists one staged draft message for a `Draft` session without
    /// launching the agent.
    ///
    /// # Errors
    /// Returns an error if the session cannot accept more staged drafts.
    pub async fn stage_draft_message(
        &mut self,
        session_id: &str,
        prompt: impl Into<TurnPrompt>,
    ) -> Result<(), AppError> {
        if self
            .services
            .db()
            .sessions()
            .load_session_preparation(session_id)
            .await?
            .is_some_and(|preparation| preparation.prompt.is_some())
        {
            return Err(AppError::Workflow(
                "The staged prompt is already waiting for workspace setup".to_string(),
            ));
        }
        Ok(self
            .sessions
            .stage_draft_message(&self.services, session_id, prompt)
            .await?)
    }

    /// Starts a `Draft` session from its persisted staged draft bundle.
    ///
    /// # Errors
    /// Returns an error if the project checkout is unavailable, the session is
    /// missing, has no staged drafts, or launch enqueueing fails.
    pub async fn start_staged_session(&mut self, session_id: &str) -> Result<(), AppError> {
        if self
            .sessions
            .session_for_id(session_id)
            .is_some_and(|session| {
                session
                    .transient_messages
                    .get(TransientMessageSlot::WorkspacePreparation)
                    .is_some()
            })
        {
            return self
                .retry_workspace_preparation(session_id, "session.create")
                .await;
        }
        let session_project_id = self.session_project_id(session_id).await?;
        self.ensure_project_checkout_available(session_project_id)?;
        let session = self
            .sessions
            .session_for_id(session_id)
            .ok_or(session::SessionError::NotFound)?;
        if !self.sessions.can_start_staged_session(session_id) || session.prompt.is_empty() {
            return Err(AppError::Workflow(
                "Stage at least one draft before starting the session".to_string(),
            ));
        }
        let prompt = TurnPrompt {
            attachments: session.draft_attachments.clone(),
            text: session.prompt.clone(),
            text_source: crate::domain::turn_prompt::TurnPromptTextSource::UserPrompt,
        };
        let base_branch = session.base_branch.clone();
        self.services
            .db()
            .sessions()
            .insert_session_preparation(session_id, &base_branch)
            .await?;
        if self.queue_preparation_prompt(session_id, &prompt).await? {
            self.retry_workspace_preparation(session_id, "session.create")
                .await?;
            return Ok(());
        }
        // The staged drafts stay until the platform's Sync answers, which
        // starts them again.
        if self.platform_task_holds_start(session_id, &prompt).await {
            return Ok(());
        }
        self.clear_review_output(session_id);
        self.services
            .db()
            .sessions()
            .update_session_focused_review(session_id, None, None, None)
            .await?;

        let was_available =
            self.sessions.state().session_worktree_available(session_id) == Some(true);
        self.sessions
            .start_staged_session(&self.services, session_id)
            .await?;
        self.report_platform_task_branch_if_newly_ready(session_id, was_available)
            .await;
        self.clear_review_output_for_new_turn(session_id);
        self.clear_diff_comment_progress(session_id);

        Ok(())
    }

    /// Submits a follow-up prompt the host composed, such as `/apply` or an
    /// automatic fix, for an existing session.
    ///
    /// Starting a new turn clears cached and persisted focused-review output
    /// for that session so review text does not persist past prompt
    /// submission. Returns `true` when the reply command was enqueued on the
    /// session worker.
    pub async fn reply(&mut self, session_id: &str, prompt: impl Into<TurnPrompt>) -> bool {
        self.reply_with_author(session_id, prompt.into(), ReplyTurn::Host)
            .await
    }

    /// Submits a follow-up chat message the user wrote, as [`Self::reply`]
    /// does; only its turn may read an orchestrated session's status brief.
    pub(crate) async fn reply_to_user_message(
        &mut self,
        session_id: &str,
        prompt: impl Into<TurnPrompt>,
    ) -> bool {
        self.reply_with_author(session_id, prompt.into(), ReplyTurn::User)
            .await
    }

    /// Queues `prompt` behind workspace preparation, or else submits it as
    /// a `turn` reply.
    async fn reply_with_author(
        &mut self,
        session_id: &str,
        prompt: TurnPrompt,
        turn: ReplyTurn,
    ) -> bool {
        match self.queue_preparation_prompt(session_id, &prompt).await {
            Ok(true) => return true,
            Ok(false) => {}
            Err(_) => return false,
        }

        self.reply_turn(session_id, prompt, turn).await
    }

    /// Submits an Agentty-generated follow-up prompt for an existing session.
    ///
    /// Unlike [`App::reply`], the prompt never appears as a user message: as
    /// for review-comment resolution, `labels` show the turn in the shared
    /// worker queue and then replace the working indicator while it runs.
    /// Returns `true` when the reply command was enqueued on the session
    /// worker.
    pub(crate) async fn reply_with_generated_prompt(
        &mut self,
        session_id: &str,
        prompt: TurnPrompt,
        labels: GeneratedTurnLabels,
    ) -> bool {
        self.reply_turn(session_id, prompt, ReplyTurn::Generated(labels))
            .await
    }

    /// Clears focused-review state and enqueues one follow-up `turn`.
    async fn reply_turn(&mut self, session_id: &str, prompt: TurnPrompt, turn: ReplyTurn) -> bool {
        if self
            .sessions
            .session_or_err(session_id)
            .is_ok_and(|session| session.status.is_read_only())
        {
            return false;
        }

        self.clear_review_output(session_id);
        let _ = self
            .services
            .db()
            .sessions()
            .update_session_focused_review(session_id, None, None, None)
            .await;

        let enqueued = match turn {
            ReplyTurn::Generated(labels) => {
                self.sessions
                    .reply_with_generated_prompt(&self.services, session_id, prompt, labels)
                    .await
            }
            ReplyTurn::Host => {
                self.sessions
                    .reply(&self.services, session_id, prompt)
                    .await
            }
            ReplyTurn::User => {
                self.sessions
                    .reply_to_user_message(&self.services, session_id, prompt)
                    .await
            }
        };
        if enqueued {
            self.clear_review_output_for_new_turn(session_id);
            self.clear_diff_comment_progress(session_id);
        }

        enqueued
    }

    /// Queues one chat prompt for an existing `InProgress` or `Rebasing`
    /// session so the session worker dispatches it as the next turn once the
    /// active operation finishes.
    ///
    /// # Errors
    /// Returns the underlying [`crate::app::session::SessionError`] when
    /// the session does not exist or the payload is empty.
    pub fn enqueue_message(
        &mut self,
        session_id: &str,
        prompt: impl Into<TurnPrompt>,
    ) -> Result<(), crate::app::session::SessionError> {
        self.sessions
            .enqueue_message(&self.services, session_id, prompt)?;

        Ok(())
    }

    /// Sends a running session's queued chat prompts into its current turn
    /// when the harness accepts mid-turn input; undelivered prompts stay
    /// queued. Returns whether any prompt was sent for delivery.
    pub(crate) fn steer_queued_messages(&mut self, session_id: &str) -> bool {
        self.sessions
            .steer_queued_messages(&self.services, session_id)
    }

    /// Returns the active agent profile used for focused review generation.
    pub(crate) fn review_agent(&self) -> app::review::ReviewAgent {
        (
            self.settings.default_review_selection,
            self.settings.default_review_reasoning_level,
            self.settings.default_review_speed_mode,
        )
    }

    /// Returns the focused-review output state that should be shown when one
    /// session view is reopened.
    pub(crate) fn review_view_state(&self, session_id: &str) -> (Option<String>, Option<&str>) {
        let status_message = match self.review_cache.get(session_id) {
            Some(ReviewCacheEntry::Loading {
                review_agent,
                progress,
                ..
            }) => Some(app::review::review_progress_message(
                *review_agent,
                *progress,
            )),
            Some(ReviewCacheEntry::Failed { error, .. }) => Some(review_failure_message(error)),
            Some(ReviewCacheEntry::Ready { .. } | ReviewCacheEntry::Suppressed) | None => None,
        };

        (
            status_message,
            review_view_text(&self.review_cache, session_id),
        )
    }

    /// Returns whether focused-review generation is already running for one
    /// session without inspecting user-visible status copy.
    pub(crate) fn review_is_loading(&self, session_id: &str) -> bool {
        matches!(
            self.review_cache.get(session_id),
            Some(ReviewCacheEntry::Loading { .. })
        )
    }

    /// Restores one session's cache-backed focused review into its visible
    /// output slot when the session is reopened.
    pub(crate) fn restore_review_output(&mut self, session_id: &str) {
        app::review::hydrate_review_transient(
            &self.review_cache,
            self.sessions.state_mut(),
            session_id,
        );
    }

    /// Releases role ownership only for an explicitly admitted ordinary turn.
    pub(crate) fn clear_review_output_for_new_turn(&mut self, session_id: &str) {
        self.role_review_suppression.remove(session_id);
        self.clear_review_output(session_id);
    }

    /// Releases role ownership when the Implementer attempt that owns it
    /// succeeds, returning whether the completion was current.
    ///
    /// Completions from an older, superseded, or already released attempt keep
    /// the current ownership unchanged, so duplicate or stale events cannot
    /// start review twice or on behalf of another attempt.
    pub(crate) fn release_role_review_for_implementer(
        &mut self,
        session_id: &SessionId,
        attempt_id: &str,
    ) -> bool {
        if self
            .role_review_suppression
            .get(session_id)
            .is_none_or(|owner| owner != attempt_id)
        {
            return false;
        }
        self.clear_review_output_for_new_turn(session_id);

        true
    }

    /// Clears cached focused-review state, invalidates pending `/apply`
    /// continuations, and retracts its display slot.
    ///
    /// A finished review keeps its diff as the baseline for automatic review
    /// of the next turn. An interrupted generation discards the baseline it
    /// claimed, so a following turn without changes still reviews that diff.
    #[track_caller]
    pub(crate) fn clear_review_output(&mut self, session_id: &str) {
        let session_id = SessionId::from(session_id);
        let caller = std::panic::Location::caller();
        crate::diag!(
            "clear_review_output session={session_id} cache={} baseline={:?} at {caller}",
            crate::app::review::diag_cache_kind(self.review_cache.get(&session_id)),
            self.review_diff_hashes.get(&session_id)
        );
        self.discard_pending_apply_review_diff_loads(&session_id);
        match self.review_cache.remove(&session_id) {
            Some(ReviewCacheEntry::Loading { .. }) => {
                self.review_diff_hashes.remove(&session_id);
            }
            Some(entry) => {
                if let Some(diff_hash) = entry.diff_hash() {
                    self.review_diff_hashes
                        .entry(session_id.clone())
                        .or_insert(diff_hash);
                }
            }
            None => {}
        }
        if let Some(session) = self.sessions.state_mut().session_mut_for_id(&session_id) {
            session
                .transient_messages
                .retract(TransientMessageSlot::Review);
        }
    }

    /// Stores completed focused-review text and posts it to the stable review
    /// display slot, returning the invocation token for subsequent persistence.
    pub(crate) fn set_review_ready_output(
        &mut self,
        session_id: &str,
        diff_hash: u64,
        text: String,
    ) -> uuid::Uuid {
        let request_id = uuid::Uuid::new_v4();
        self.review_cache.insert(
            SessionId::from(session_id),
            ReviewCacheEntry::Ready {
                request_id,
                diff_hash,
                text: text.clone(),
            },
        );
        if let Some(session) = self.sessions.state_mut().session_mut_for_id(session_id) {
            let anchor = app::review::focused_review_result_anchor(session);
            session.transient_messages.upsert(TransientMessage {
                anchor,
                body: TransientMessageBody::Markdown(text),
                lifecycle: TransientMessageLifecycle::ClearOnNewTurn,
                slot: TransientMessageSlot::Review,
                turn_position: session.latest_user_prompt_position(),
            });
        }

        request_id
    }

    /// Suppresses automatic focused review and removes any previous review
    /// display slot for the stopped turn.
    pub(crate) fn suppress_review_output(&mut self, session_id: &str) {
        self.review_cache
            .insert(SessionId::from(session_id), ReviewCacheEntry::Suppressed);
        if let Some(session) = self.sessions.state_mut().session_mut_for_id(session_id) {
            session
                .transient_messages
                .retract(TransientMessageSlot::Review);
        }
    }

    /// Persists and applies an agent/model selection for a session.
    ///
    /// # Errors
    /// Returns an error if persistence fails.
    pub async fn set_session_model(
        &mut self,
        session_id: &str,
        session_agent: crate::domain::agent::AgentSelection,
    ) -> Result<(), AppError> {
        self.sessions
            .set_session_model(&self.services, session_id, session_agent)
            .await?;
        self.process_pending_app_events().await;

        Ok(())
    }

    /// Persists and applies a reasoning level for a session.
    ///
    /// # Errors
    /// Returns an error if persistence fails.
    pub async fn set_session_reasoning_level(
        &mut self,
        session_id: &str,
        reasoning_level: ReasoningLevel,
    ) -> Result<(), AppError> {
        self.sessions
            .set_session_reasoning_level(&self.services, session_id, reasoning_level)
            .await?;
        self.process_pending_app_events().await;

        Ok(())
    }

    /// Persists and applies a response style for a session.
    ///
    /// # Errors
    /// Returns an error if persistence fails.
    pub async fn set_session_response_style(
        &mut self,
        session_id: &str,
        response_style: crate::domain::agent::ResponseStyle,
    ) -> Result<(), AppError> {
        self.sessions
            .set_session_response_style(&self.services, session_id, response_style)
            .await?;
        self.process_pending_app_events().await;

        Ok(())
    }

    /// Returns the currently selected session, if any.
    pub fn selected_session(&self) -> Option<&Session> {
        self.sessions.selected_session()
    }

    /// Returns the session snapshot for one list index, if it still exists.
    pub fn session_at(&self, session_index: usize) -> Option<&Session> {
        self.sessions.session_at(session_index)
    }

    /// Returns session id by list index.
    pub fn session_id_for_index(&self, session_index: usize) -> Option<SessionId> {
        self.sessions.session_id_for_index(session_index)
    }

    /// Resolves a session id to current list index.
    pub fn session_index_for_id(&self, session_id: &str) -> Option<usize> {
        self.sessions.session_index_for_id(session_id)
    }

    /// Returns compact live thinking text for a session, if available.
    pub fn session_progress_message(&self, session_id: &str) -> Option<&str> {
        self.session_progress_messages
            .get(session_id)
            .map(std::string::String::as_str)
    }

    /// Returns the latest reduced observable update version for a session.
    pub fn session_update_version(&self, session_id: &str) -> u64 {
        self.last_seen_session_update_versions
            .get(session_id)
            .copied()
            .unwrap_or_default()
    }

    /// Returns whether one session has multiple follow-up tasks to cycle
    /// through in session view.
    pub(crate) fn has_multiple_follow_up_tasks(&self, session_id: &str) -> bool {
        self.sessions.has_multiple_follow_up_tasks(session_id)
    }

    /// Moves the selected follow-up task forward within one session.
    pub(crate) fn select_next_follow_up_task(&mut self, session_id: &str) {
        self.sessions.select_next_follow_up_task(session_id);
    }

    /// Moves the selected follow-up task backward within one session.
    pub(crate) fn select_previous_follow_up_task(&mut self, session_id: &str) {
        self.sessions.select_previous_follow_up_task(session_id);
    }

    /// Launches the selected follow-up task into a sibling session or opens
    /// the already launched sibling when one is linked.
    ///
    /// # Errors
    /// Returns an error if creating or starting the sibling session fails.
    pub(crate) async fn launch_or_open_selected_follow_up_task(
        &mut self,
        session_id: &str,
    ) -> Result<(), AppError> {
        let Some((position, task_text, launched_session_id)) =
            self.selected_follow_up_task_snapshot(session_id)
        else {
            return Ok(());
        };

        if let Some(launched_session_id) = launched_session_id {
            if self.session_index_for_id(&launched_session_id).is_some() {
                self.sessions
                    .load_session_detail_into_state(self.services.db(), &launched_session_id)
                    .await;
                self.open_session(&launched_session_id);

                return Ok(());
            }

            self.set_follow_up_task_launched_session_id(session_id, position, None);
        }

        if self
            .sessions
            .session_or_err(session_id)?
            .status
            .is_read_only()
        {
            return Err(AppError::Workflow(
                "Merged sessions cannot launch new follow-up tasks".to_string(),
            ));
        }

        let sibling_session_id = self.create_session().await?;
        self.start_session(&sibling_session_id, TurnPrompt::from_text(task_text))
            .await?;
        self.set_follow_up_task_launched_session_id(
            session_id,
            position,
            Some(sibling_session_id.clone().into()),
        );
        self.open_session(&sibling_session_id);

        Ok(())
    }

    /// Deletes the selected session, clears transient review and `@`-mention
    /// state for that session, and schedules list refresh.
    pub async fn delete_selected_session(&mut self) {
        let session_id = self.selected_session().map(|session| session.id.clone());
        if let Some(session_id) = &session_id {
            self.release_platform_task_before_delete(session_id).await;
        }
        self.sessions
            .delete_selected_session(&self.projects, &self.services)
            .await;

        if let Some(session_id) = session_id {
            app::at_mention_task::clear_pending_load(&session_id);
            self.discard_prompt_progress(&session_id).await;
            self.discard_deleted_session_diff_state(&session_id);
            self.review_cache.remove(&session_id);
        }

        self.process_pending_app_events().await;
        self.reload_projects().await;
    }

    /// Deletes the selected session while deferring worktree filesystem cleanup
    /// to a background task, and clears transient review and `@`-mention
    /// state for that session.
    pub async fn delete_selected_session_deferred_cleanup(&mut self) {
        let session_id = self.selected_session().map(|session| session.id.clone());
        if let Some(session_id) = &session_id
            && self
                .services
                .db()
                .sessions()
                .load_session_preparation(session_id)
                .await
                .is_ok_and(|preparation| {
                    preparation.is_some_and(|row| {
                        row.state == crate::infra::db::SessionPreparationState::Preparing
                    })
                })
        {
            let _ = self.cancel_session(session_id).await;
            return;
        }
        if let Some(session_id) = &session_id {
            self.release_platform_task_before_delete(session_id).await;
        }
        self.sessions
            .delete_selected_session_deferred_cleanup(&self.projects, &self.services)
            .await;

        if let Some(session_id) = session_id {
            app::at_mention_task::clear_pending_load(&session_id);
            self.discard_prompt_progress(&session_id).await;
            self.discard_deleted_session_diff_state(&session_id);
            self.review_cache.remove(&session_id);
        }

        self.process_pending_app_events().await;
        self.reload_projects().await;
    }

    /// Cancels a session that is running, in review, or an unstarted draft.
    ///
    /// # Errors
    /// Returns an error if the session is not found or not cancelable.
    pub async fn cancel_session(&self, session_id: &str) -> Result<(), AppError> {
        Ok(self
            .sessions
            .cancel_session(&self.services, session_id)
            .await?)
    }

    /// Stops the running turn of an `InProgress` session and returns the
    /// session to `Review`, keeping its worktree and changes.
    ///
    /// The terminal's `Ctrl+C` and the session API both use this workflow.
    /// Cancels queued operations in the database, then fires the per-turn
    /// cancellation token so the worker's `select!` branch triggers graceful
    /// channel shutdown. The worker owns process termination: CLI channels
    /// receive `SIGTERM` inside the cancellation branch (where the child is
    /// guaranteed alive because `run_turn` has not returned yet), and
    /// app-server channels shut down through `shutdown_session`. Both paths
    /// converge on the worker returning a `[Stopped]` error. Background graph
    /// work, such as proposal generation or a reply decision, is stopped too,
    /// and so are task attempts, including graph readers running beside the
    /// worker. After signalling, the persisted status is updated to `Review`,
    /// the in-memory snapshot and shared handle are refreshed, automatic
    /// focused review is suppressed for the partial turn, and UI events are
    /// emitted so the user can inspect or continue the session instead of
    /// treating it as canceled.
    ///
    /// # Errors
    /// Returns an error when the session does not exist, has no running
    /// turn, or its `Review` status cannot be persisted.
    pub(crate) async fn stop_session_turn(&mut self, session_id: &str) -> Result<(), AppError> {
        let status = self
            .sessions
            .session_for_id(session_id)
            .ok_or(session::SessionError::NotFound)?
            .status;
        if status != Status::InProgress {
            return Err(AppError::Workflow(format!(
                "Session `{session_id}` has no running turn in status `{status}`"
            )));
        }
        let timestamp_seconds =
            session::unix_timestamp_from_system_time(self.services.clock().now_system_time());

        self.services.stop_graph_activity(session_id).await;

        if let Err(error) = self
            .services
            .db()
            .operations()
            .request_cancel_for_session_operations(session_id)
            .await
        {
            warn!(
                session_id = session_id,
                error = %error,
                "failed to request cancellation for queued session operations"
            );
        }

        self.sessions.cancel_session_tasks(session_id);
        if let Some(handles) = self.sessions.session_handles().get(session_id) {
            // Cancel the current turn's token so the worker's `select!`
            // branch fires and triggers graceful channel shutdown. The
            // worker sends SIGTERM to CLI child processes inside the
            // cancellation path where the PID is guaranteed valid.
            match handles.cancel_token.lock() {
                Ok(cancel_token) => cancel_token.cancel(),
                Err(error) => {
                    warn!(
                        session_id = session_id,
                        error = %error,
                        "failed to lock session cancel token"
                    );
                }
            }
        }

        self.services
            .db()
            .sessions()
            .update_session_status_with_timing_at(
                session_id,
                &Status::Review.to_string(),
                timestamp_seconds,
            )
            .await?;

        if let Some(handles) = self.sessions.session_handles().get(session_id)
            && let Ok(mut handle_status) = handles.status.lock()
        {
            *handle_status = Status::Review;
        }

        // The status check above found the session, so this updates it.
        self.sessions
            .state_mut()
            .session_mut_for_id(session_id)
            .into_iter()
            .for_each(|session| {
                let previous_status = session.status;
                session.status = Status::Review;
                session.reconcile_status_transition(previous_status);
            });

        // The session stays review-ready, but automatic focused review should
        // not immediately start for the partially stopped turn. The marker is
        // inserted without loading a diff so the caller returns quickly; the
        // next submitted turn clears it, and a manual focused review replaces
        // it.
        self.suppress_review_output(session_id);

        self.services.emit_app_event(AppEvent::SessionUpdated {
            session_id: session_id.into(),
            version: session::SessionTaskService::next_session_update_version(
                &self.services.session_update_versions(),
                session_id,
            ),
        });
        self.services.emit_session_and_project_refresh_events();

        Ok(())
    }

    /// Settles background work and flushes queued turn telemetry before
    /// process shutdown, sharing one cleanup deadline.
    pub(crate) async fn wait_for_background_cleanup_tasks(&mut self) {
        self.services
            .wait_for_cleanup_tasks(Some(&mut self.event_rx))
            .await;
    }

    /// Opens the selected session worktree in tmux and optionally runs one
    /// provided launch configuration.
    ///
    /// Sessions without a materialized worktree and Agentty processes outside
    /// tmux are treated as a no-op. A successfully opened writable worktree
    /// invalidates cached diff presence because external edits can begin
    /// immediately.
    pub(crate) async fn open_session_worktree_in_tmux_with_command(
        &mut self,
        launch_configuration: Option<&str>,
    ) {
        if !self.is_tmux_session() {
            return;
        }

        let Some((session_folder, session_id)) = self
            .selected_session()
            .map(|session| (session.folder.clone(), session.id.clone()))
        else {
            return;
        };
        if !self.services.fs_client().is_dir(session_folder.clone()) {
            return;
        }
        if !self.invalidate_session_diff_presence(&session_id).await {
            return;
        }

        let Some(window_id) = self
            .tmux_client
            .open_window_for_folder(session_folder)
            .await
        else {
            return;
        };

        let Some(launch_configuration) = launch_configuration
            .map(str::trim)
            .filter(|command| !command.is_empty())
        else {
            return;
        };

        self.tmux_client
            .run_command_in_window(window_id, launch_configuration.to_string())
            .await;
    }

    /// Marks one writable session worktree's cached diff presence unknown in
    /// both the durable session row and loaded snapshot.
    ///
    /// Returns `false` without changing the snapshot when durable invalidation
    /// fails, allowing callers to prevent external write access.
    async fn invalidate_session_diff_presence(&mut self, session_id: &SessionId) -> bool {
        if let Err(error) = self
            .services
            .db()
            .sessions()
            .mark_session_diff_unknown(session_id)
            .await
        {
            warn!(
                session_id = %session_id,
                error = %error,
                "failed to invalidate session diff presence before opening writable worktree"
            );

            return false;
        }

        self.sessions
            .apply_session_diff_stats_updated(session_id, SessionDiffStats::Unknown);

        true
    }

    /// Starts the session-view branch-publish action flow for one session.
    ///
    /// Returns whether the action was admitted, so it reports exactly one
    /// `BranchPublishActionCompleted` or, for a queued publication that never
    /// runs, `BranchPublishActionResolved`.
    pub(crate) async fn start_publish_branch_action(
        &mut self,
        restore_view: ConfirmationViewMode,
        session_id: &str,
        publish_branch_action: PublishBranchAction,
        remote_branch_name: Option<String>,
    ) -> bool {
        if publish_branch_action == PublishBranchAction::PublishPullRequest {
            return self
                .start_review_request_publish(restore_view, session_id, remote_branch_name)
                .await
                .is_some();
        }
        let push = RemoteConfirmedAction::Push {
            remote_branch_name: remote_branch_name.clone(),
        };
        if !self
            .confirm_remote_before(&restore_view, session_id, push)
            .await
        {
            return false;
        }

        let Some(branch_publish_context) = self.branch_publish_task_context(session_id) else {
            self.mode = Self::view_info_popup_mode(
                "Branch push failed".to_string(),
                "Session is no longer available.".to_string(),
                false,
                String::new(),
                restore_view,
            );

            return false;
        };

        let loading_label = Self::branch_publish_loading_label(publish_branch_action);
        let clock = self.services.clock();
        let db = self.services.db().clone();
        let event_sender = self.services.event_sender();
        let git_client = self.services.git_client();
        let review_request_client = self.services.review_request_client();
        let event_session_id = branch_publish_context.session.id.clone();

        self.sessions
            .start_branch_publish(session_id, loading_label);
        self.mode = restore_view.into_view_mode();

        let mut trace = Span::root("session.push", Vec::new());
        trace.identify("agentty.session.id", event_session_id.to_string());
        spawn::spawn_detached(async move {
            let result = trace
                .run(
                    run_branch_publish_action(
                        publish_branch_action,
                        branch_publish_context,
                        db,
                        clock,
                        git_client,
                        review_request_client,
                        remote_branch_name,
                    ),
                    BranchPublishTaskFailure::trace_outcome,
                )
                .await;
            // Fire-and-forget: receiver may be dropped during shutdown.
            let _ = event_sender.send(AppEvent::BranchPublishActionCompleted {
                operation_id: None,
                result: Box::new(result),
                session_id: event_session_id,
            });
        });

        true
    }

    /// Admits one review-request publication for `session_id` from session
    /// view.
    ///
    /// Returns the admitted worker operation id, which its single
    /// `BranchPublishActionCompleted` or `BranchPublishActionResolved` event
    /// reports.
    pub(crate) async fn start_review_request_publish(
        &mut self,
        restore_view: ConfirmationViewMode,
        session_id: &str,
        remote_branch_name: Option<String>,
    ) -> Option<String> {
        let publish = RemoteConfirmedAction::PublishReviewRequest {
            is_branch_pushed: false,
            remote_branch_name: remote_branch_name.clone(),
        };
        if !self
            .confirm_remote_before(&restore_view, session_id, publish)
            .await
        {
            return None;
        }
        let command = ReviewRequestCommand::new(session_id.into(), remote_branch_name);
        let operation_id = command.operation_id().to_string();
        let admission = self.admit_review_request(command, None).await;
        if matches!(admission, Err(ag_session::SessionError::NotFound)) {
            self.mode = Self::view_info_popup_mode(
                "Branch push failed".to_string(),
                "Session is no longer available.".to_string(),
                false,
                String::new(),
                restore_view,
            );
        } else {
            self.mode = restore_view.into_view_mode();
        }

        admission.is_ok().then_some(operation_id)
    }

    /// Returns all configured launch configurations in user-defined order.
    #[must_use]
    pub(crate) fn configured_launch_configurations(&self) -> Vec<String> {
        self.settings.launch_configurations()
    }

    /// Appends output text to a session stream and persists it.
    pub(crate) async fn append_output_for_session(&self, session_id: &str, output: &str) {
        self.sessions
            .append_output_for_session(&self.services, session_id, output)
            .await;
    }

    /// Removes prompt attachment files that still belong to the active
    /// composer state.
    pub(crate) async fn cleanup_prompt_attachment_files(&self, prompt: &TurnPrompt) {
        self.sessions
            .cleanup_prompt_attachment_files(&self.services, prompt)
            .await;
    }

    /// Starts squash-merge workflow for a review-ready session.
    ///
    /// # Errors
    /// Returns an error if session is not mergeable, queueing fails, or
    /// immediate merge start fails while the queue is idle.
    pub async fn merge_session(&mut self, session_id: &str) -> Result<(), AppError> {
        let session_project_id = self.session_project_id(session_id).await?;
        self.ensure_project_checkout_available(session_project_id)?;
        if self.merge_queue.is_queued_or_active(session_id) {
            return Ok(());
        }

        self.validate_merge_request(session_id)?;
        if self.merge_queue.has_work() {
            self.mark_session_as_queued_for_merge(session_id).await?;
            self.merge_queue.enqueue(SessionId::from(session_id));

            return Ok(());
        }

        self.merge_queue.enqueue(SessionId::from(session_id));

        self.start_next_merge_from_queue(true).await
    }

    /// Starts or queues a session branch rebase onto its base branch.
    ///
    /// A conflict-free rebase retains the displayed review and its durable
    /// evidence. Conflict assistance invalidates both before editing files.
    ///
    /// # Errors
    /// Returns an error if session sync cannot be admitted.
    pub async fn rebase_session(&mut self, session_id: &str) -> Result<(), AppError> {
        let session_project_id = self.session_project_id(session_id).await?;
        self.ensure_project_checkout_available(session_project_id)?;
        self.sessions
            .rebase_session(&self.services, session_id)
            .await?;
        Ok(())
    }

    /// Returns the identifiers of the active project's sessions whose status
    /// admits session sync, in list order.
    pub(crate) fn syncable_session_ids(&self) -> Vec<SessionId> {
        self.sessions
            .sessions()
            .iter()
            .filter(|session| session.status.allows_rebase_action())
            .map(|session| session.id.clone())
            .collect()
    }

    /// Starts or queues session sync for every active-project session that
    /// admits it, reporting each rejected rebase in that session's transcript.
    pub(crate) async fn rebase_syncable_sessions(&mut self) {
        for session_id in self.syncable_session_ids() {
            self.rebase_session_reporting_rejection(session_id.as_str())
                .await;
        }
    }

    /// Starts or queues one session's sync, reporting a rejected rebase in
    /// that session's transcript instead of returning it.
    pub(crate) async fn rebase_session_reporting_rejection(&mut self, session_id: &str) {
        if let Err(error) = self.rebase_session(session_id).await {
            self.append_output_for_session(
                session_id,
                &TranscriptNotice::RebaseError.format(error),
            )
            .await;
        }
    }

    /// Starts the active project's branch sync without changing the active
    /// mode, resolving conflicts with the active project's default model.
    ///
    /// Duplicate requests are coalesced while the same project's sync is
    /// running; syncs of other projects run independently. The immutable sync
    /// context prevents later navigation or a project switch from redirecting
    /// the Git and review work. The sync pulls from and pushes to the remote
    /// the user confirmed for the project and refuses to run without one; the
    /// callers that can ask the user to confirm it do so first, see
    /// [`Self::request_sync_main`].
    pub(crate) fn start_sync_main(&mut self) {
        let sync_context = self.sync_handle.context_snapshot();
        let session_model = self.sessions.default_session_model();

        self.start_sync_main_with(sync_context, session_model);
    }

    /// Starts the sync `sync_context` describes, resolving conflicts with
    /// `session_model`, the default model of the project it syncs, unless
    /// that project's sync is already running or a merge blocks it.
    ///
    /// The merge queue is global, so queued merge work in any project
    /// blocks the sync of every project.
    pub(in crate::app) fn start_sync_main_with(
        &mut self,
        sync_context: sync::SyncContext,
        session_model: AgentModel,
    ) {
        if self
            .project_sync_statuses
            .get(&sync_context.project_id)
            .is_some_and(ProjectSyncStatus::is_running)
        {
            return;
        }

        if self.merge_queue.has_work() {
            self.block_sync_main(
                sync_context,
                session_model,
                "a merge is active or queued; try again after it finishes".to_string(),
            );

            return;
        }

        let request = self.new_sync_main_request(sync_context, session_model);
        self.dispatch_sync_main_request(request);
    }

    /// Reports in the status bar that the sync `sync_context` describes
    /// cannot start, for `message`, as one more sync attempt of its project.
    pub(in crate::app) fn block_sync_main(
        &mut self,
        sync_context: sync::SyncContext,
        session_model: AgentModel,
        message: String,
    ) {
        let request = self.new_sync_main_request(sync_context, session_model);
        self.set_project_sync_status(ProjectSyncStatus {
            context: request.operation,
            phase: ProjectSyncPhase::Blocked { message },
        });
    }

    /// Reports `message` in the status bar for the project that `target`
    /// names, as a sync status of it that follows no attempt to sync.
    pub(in crate::app) fn show_project_sync_blocked(
        &mut self,
        (project_id, project_name, default_branch): (i64, String, String),
        message: String,
    ) {
        let operation_id = self.next_sync_operation_id;
        self.next_sync_operation_id = self.next_sync_operation_id.saturating_add(1);
        self.set_project_sync_status(ProjectSyncStatus {
            context: ProjectSyncContext {
                default_branch,
                operation_id,
                project_id,
                project_name,
            },
            phase: ProjectSyncPhase::Blocked { message },
        });
    }

    /// Captures one immutable request for the project `sync_context`
    /// describes, resolving conflicts with `session_model`.
    fn new_sync_main_request(
        &mut self,
        sync_context: sync::SyncContext,
        session_model: AgentModel,
    ) -> SyncMainRequest {
        let operation_id = self.next_sync_operation_id;
        self.next_sync_operation_id = self.next_sync_operation_id.saturating_add(1);
        self.latest_project_sync_operation_ids
            .insert(sync_context.project_id, operation_id);
        self.pending_project_sync_completions
            .remove(&sync_context.project_id);
        let operation = ProjectSyncContext {
            default_branch: sync_context
                .project_branch_name
                .clone()
                .unwrap_or_else(|| "not detected".to_string()),
            operation_id,
            project_id: sync_context.project_id,
            project_name: sync_context.project_name.clone(),
        };

        SyncMainRequest {
            app_event_tx: self.services.event_sender(),
            operation,
            session_model,
            sync_context,
        }
    }

    /// Returns the explicit sync state of the active project, leaving syncs
    /// of other projects out.
    pub(crate) fn active_project_sync_status(&self) -> Option<&ProjectSyncStatus> {
        self.project_sync_statuses
            .get(&self.projects.active_project_id())
    }

    /// Marks the request's project as syncing and starts its work.
    fn dispatch_sync_main_request(&mut self, request: SyncMainRequest) {
        self.set_project_sync_status(ProjectSyncStatus {
            context: request.operation.clone(),
            phase: ProjectSyncPhase::Running,
        });

        self.sync_main_runner.start_sync_main(
            request.app_event_tx,
            request.operation,
            request.session_model,
            request.sync_context,
        );
    }

    /// Replaces one project's sync status, keeping a terminal result visible
    /// for a short period and a running one until it finishes.
    pub(super) fn set_project_sync_status(&mut self, status: ProjectSyncStatus) {
        let project_id = status.context.project_id;
        if status.is_running() {
            self.project_sync_status_expirations.remove(&project_id);
        } else {
            self.project_sync_status_expirations.insert(
                project_id,
                self.services.clock().now_instant() + PROJECT_SYNC_STATUS_VISIBLE_DURATION,
            );
        }
        self.project_sync_statuses.insert(project_id, status);
        self.mark_dirty();
    }

    /// Clears terminal sync results whose visibility deadline is reached.
    pub(crate) fn expire_project_sync_status(&mut self, now: Instant) {
        let expired_project_ids = self
            .project_sync_status_expirations
            .iter()
            .filter(|(_, expires_at)| now >= **expires_at)
            .map(|(project_id, _)| *project_id)
            .collect::<Vec<_>>();
        if expired_project_ids.is_empty() {
            return;
        }

        for project_id in expired_project_ids {
            self.project_sync_status_expirations.remove(&project_id);
            self.project_sync_statuses.remove(&project_id);
        }
        self.mark_dirty();
    }

    /// Starts the next queued merge once its project's checkout is free.
    pub(super) async fn resume_base_checkout_work(&mut self) {
        if self.merge_queue.has_work() {
            // Best-effort: merge queue progression failures are surfaced in
            // session output.
            let _ = self.start_next_merge_from_queue(false).await;
        }
    }

    /// Rejects base-checkout operations that could race the project's own
    /// sync.
    pub(crate) fn ensure_project_checkout_available(
        &self,
        project_id: i64,
    ) -> Result<(), AppError> {
        let Some(sync_status) = self
            .project_sync_statuses
            .get(&project_id)
            .filter(|status| status.is_running())
        else {
            return Ok(());
        };

        Err(AppError::Workflow(format!(
            "Project `{}` is synchronizing `{}`; try this base-branch operation again after sync",
            sync_status.context.project_name, sync_status.context.default_branch,
        )))
    }

    /// Returns the project that owns one session, which can differ from the
    /// project the terminal shows.
    ///
    /// A session the store does not know belongs to the active project.
    ///
    /// # Errors
    /// Returns an error when the session's project cannot be loaded.
    pub(in crate::app) async fn session_project_id(
        &self,
        session_id: &str,
    ) -> Result<i64, AppError> {
        let session_project_id = self
            .services
            .db()
            .sessions()
            .load_session_project_id(session_id)
            .await?;

        Ok(session_project_id.unwrap_or(self.projects.active_project_id()))
    }

    /// Returns the checkout directory of one project.
    ///
    /// # Errors
    /// Returns an error when the project cannot be loaded.
    pub(in crate::app) async fn project_working_dir(
        &self,
        project_id: i64,
    ) -> Result<PathBuf, AppError> {
        if project_id == self.projects.active_project_id() {
            return Ok(self.projects.working_dir().to_path_buf());
        }

        Ok(SessionManager::load_project_path(&self.services, project_id).await?)
    }

    /// Starts review assist generation for one session using the
    /// current diff text and the configured default review model.
    ///
    /// The review assist prompt enforces inspection-only review constraints
    /// and recommends verification commands instead of running them.
    pub(crate) async fn start_review_assist(
        &mut self,
        session_id: &str,
        session_folder: &Path,
        diff_hash: u64,
        review_diff: &str,
        review_agent: app::review::ReviewAgent,
    ) {
        let review_agent = app::review::normalize_review_agent(review_agent);
        let session_chat_history = self.session_chat_history(session_id).await;

        mark_session_agent_review(self.sessions.state_mut(), session_id);
        if let Some(session) = self.sessions.state_mut().session_mut_for_id(session_id) {
            session.transient_messages.upsert(TransientMessage {
                anchor: TransientMessageAnchor::Tail,
                body: TransientMessageBody::Loading(review_loading_message(review_agent)),
                lifecycle: TransientMessageLifecycle::ClearOnNewTurn,
                slot: TransientMessageSlot::Review,
                turn_position: session.latest_user_prompt_position(),
            });
        }

        let request_id = spawn_review_assist(
            &self.services,
            review_agent,
            session_id,
            session_folder,
            diff_hash,
            review_diff,
            session_chat_history.as_deref(),
        )
        .await;
        crate::diag!("start_review_assist session={session_id} req={request_id} hash={diff_hash}");
        self.review_cache.insert(
            SessionId::from(session_id),
            ReviewCacheEntry::Loading {
                request_id,
                progress: None,
                diff_hash,
                review_agent,
            },
        );
    }

    /// Returns saved conversation context from live state or persistence.
    pub(super) async fn session_chat_history(&self, session_id: &str) -> Option<String> {
        let live_history = self
            .sessions
            .session_handles()
            .get(session_id)
            .and_then(|handles| {
                handles
                    .transcript
                    .lock()
                    .ok()
                    .as_deref()
                    .and_then(SessionTranscript::conversation_replay_text)
            })
            .or_else(|| {
                self.sessions
                    .session_for_id(session_id)
                    .and_then(|session| session.transcript.as_ref())
                    .and_then(SessionTranscript::conversation_replay_text)
            });
        if live_history.is_some() {
            return live_history;
        }

        session::load_session_transcript(self.services.db(), session_id)
            .await
            .ok()
            .and_then(|transcript| transcript.conversation_replay_text())
    }

    /// Reloads sessions when metadata cache indicates changes, opens the
    /// question panel for the viewed session's pending graph questions, and
    /// schedules the open Diff page's live re-read.
    ///
    /// On the same schedule, each viewed page reloads when its own
    /// fingerprint changed, and viewed pages whose lease went idle are
    /// dropped.
    ///
    /// Returns `true` when the fallback poll refreshed render-visible session
    /// state.
    pub async fn refresh_sessions_if_needed(&mut self) -> bool {
        let now = self.services.clock().now_instant();
        self.start_open_diff_refresh_if_due(now);
        let graph_refreshed = self.refresh_graph_chat_if_needed().await;
        let graph_questions_opened = self.reconcile_graph_question_mode().await;
        let resources_refreshed = self.sessions.refresh_resources().await;
        let is_refresh_due = self.sessions.is_session_refresh_due();
        let active_refreshed = self
            .sessions
            .refresh_sessions_if_needed(&mut self.mode, &self.projects, &self.services)
            .await;
        let mut viewed_refreshed = false;
        if is_refresh_due {
            self.evict_idle_viewed_pages(now);
            viewed_refreshed = self.refresh_viewed_pages().await;
        }
        let refreshed = active_refreshed || viewed_refreshed;
        if refreshed {
            // A reload follows stored changes, which may include transcript
            // rows that the foreground fingerprint does not hold.
            self.publish_session_change();
            app::review::prune_review_cache(
                &mut self.review_cache,
                &self.pending_focused_review_persistence,
                self.sessions.state(),
            );
            app::review::hydrate_review_transients(&self.review_cache, self.sessions.state_mut());
        }

        refreshed || resources_refreshed || graph_refreshed || graph_questions_opened
    }

    /// Forces immediate reload of the active page, and reloads each viewed
    /// page whose own fingerprint changed.
    pub(crate) async fn refresh_sessions_now(&mut self) {
        self.sessions
            .refresh_sessions_now(&mut self.mode, &self.projects, &self.services)
            .await;
        self.refresh_viewed_pages().await;
        self.publish_session_change();
        app::review::prune_review_cache(
            &mut self.review_cache,
            &self.pending_focused_review_persistence,
            self.sessions.state(),
        );
        app::review::hydrate_review_transients(&self.review_cache, self.sessions.state_mut());
        self.restart_git_status_task();
        self.resume_ready_workspace_prompts(self.active_project_id())
            .await;
    }

    /// Reloads project list snapshots from persistence, and drops the viewed
    /// pages of projects that left the list.
    pub(in crate::app) async fn reload_projects(&mut self) {
        let session_worktree_root = self.services.agentty_root().join(AGENTTY_WT_DIR);
        let project_items =
            Self::load_project_items(self.services.db(), &session_worktree_root).await;
        self.projects.replace_project_items(project_items);
        self.drop_unlisted_viewed_pages();
    }

    /// Publishes the current project/session sync contexts and requests an
    /// immediate orchestrator refresh when the active project or a viewed
    /// project has a git branch.
    pub(in crate::app) fn restart_git_status_task(&mut self) {
        self.publish_sync_context_for_refresh();
        if self.projects.has_polled_git_branch() {
            self.sync_handle.request_refresh();
        }
    }

    /// Publishes fresh sync contexts, the active project's and the viewed
    /// projects', after reducer-applied session changes that may affect
    /// polling targets.
    pub(in crate::app) fn publish_sync_context(&self) {
        self.sync_handle.publish_context(Self::sync_context_for(
            &self.projects,
            &self.services,
            &self.sessions,
        ));
        self.publish_viewed_sync_contexts();
    }

    /// Publishes fresh sync contexts and forces new generations so in-flight
    /// status completions computed before the requested refresh are ignored.
    pub(in crate::app) fn publish_sync_context_for_refresh(&self) {
        self.sync_handle
            .publish_refresh_context(Self::sync_context_for(
                &self.projects,
                &self.services,
                &self.sessions,
            ));
        self.sync_handle
            .publish_refresh_viewed_contexts(self.viewed_sync_contexts());
    }

    /// Publishes the git-status polling contexts of the viewed projects, so
    /// polling follows exactly the viewed pages that are loaded.
    pub(in crate::app) fn publish_viewed_sync_contexts(&self) {
        self.sync_handle
            .publish_viewed_contexts(self.viewed_sync_contexts());
    }

    /// Builds one git-status polling context per viewed page, in ascending
    /// project order.
    ///
    /// Review requests stay polled for the active project only, so these
    /// contexts carry no review-request targets.
    pub(crate) fn viewed_sync_contexts(&self) -> Vec<sync::SyncContext> {
        self.sessions
            .state()
            .viewed_project_ids()
            .into_iter()
            .filter_map(|project_id| self.viewed_polling_context(project_id))
            .collect()
    }

    /// The active page's sessions whose node pull requests are polled,
    /// done ones included, since a node's pull request often merges after
    /// its session ends. Sorted, so a page that only reorders keeps the
    /// sync context, and its generation, unchanged.
    fn node_pull_request_session_ids(sessions: &SessionManager) -> Vec<SessionId> {
        let mut session_ids = sessions
            .state()
            .active_page()
            .sessions()
            .iter()
            .map(|session| session.id.clone())
            .collect::<Vec<_>>();
        session_ids.sort_unstable();

        session_ids
    }

    /// Builds the versioned sync context for the active project and session
    /// snapshot.
    pub(crate) fn sync_context_for(
        projects: &ProjectManager,
        services: &AppServices,
        sessions: &SessionManager,
    ) -> sync::SyncContext {
        sync::SyncContext {
            run_client: services.run_client(),
            generation: 0,
            fs_client: services.fs_client(),
            git_client: services.git_client(),
            node_pull_requests: Some(NodePullRequestSources {
                clock: services.clock(),
                db: services.db().clone(),
                session_ids: Self::node_pull_request_session_ids(sessions),
            }),
            project_branch_name: projects.git_branch().map(str::to_string),
            project_id: projects.active_project_id(),
            project_name: projects.project_name().to_string(),
            review_request_client: services.review_request_client(),
            review_request_sync_targets: Self::review_request_sync_targets(sessions),
            session_commands: services.task_run_factory().session_commands(),
            session_git_status_targets: Self::session_git_status_targets(sessions),
            working_dir: projects.working_dir().to_path_buf(),
        }
    }

    /// Builds git-status polling targets for active session branches in the
    /// current project.
    pub(crate) fn session_git_status_targets(
        sessions: &SessionManager,
    ) -> Vec<sync::SessionGitStatusTarget> {
        Self::page_git_status_targets(sessions, sessions.state().sessions())
    }

    /// Builds git-status polling targets for the active session branches
    /// among `page_sessions`, one loaded page's sessions.
    pub(in crate::app) fn page_git_status_targets(
        sessions: &SessionManager,
        page_sessions: &[crate::domain::session::Session],
    ) -> Vec<sync::SessionGitStatusTarget> {
        page_sessions
            .iter()
            .filter(|session| !matches!(session.status, Status::Canceled | Status::Done))
            .filter(|session| Self::session_has_git_status_target(sessions, session))
            .map(|session| sync::SessionGitStatusTarget {
                base_branch: session.base_branch.clone(),
                branch_name: sessions
                    .session_branch_name(&session.id)
                    .map_or_else(|| session::session_branch(&session.id), str::to_string),
                session_id: session.id.clone(),
            })
            .collect()
    }

    /// Returns whether a session has a materialized branch that can be polled
    /// for git-status comparisons.
    fn session_has_git_status_target(
        sessions: &SessionManager,
        session: &crate::domain::session::Session,
    ) -> bool {
        !session.is_draft_session()
            || sessions
                .session_worktree_available(&session.id)
                .unwrap_or(false)
    }

    /// Builds review-request polling targets for active session branches in
    /// the current project.
    pub(crate) fn review_request_sync_targets(
        sessions: &SessionManager,
    ) -> Vec<sync::ReviewRequestSyncTarget> {
        Self::page_review_request_sync_targets(sessions.state().active_page())
    }

    /// Builds review-request refresh targets for the active session
    /// branches on `page`, the loaded page of one project.
    pub(in crate::app) fn page_review_request_sync_targets(
        page: &SessionPage,
    ) -> Vec<sync::ReviewRequestSyncTarget> {
        page.sessions()
            .iter()
            .filter(|session| session.can_sync_review_request())
            .map(|session| sync::ReviewRequestSyncTarget {
                folder: session.folder.clone(),
                is_watched: session.status == Status::Watching,
                linked_review_request: session.review_request.clone(),
                published_upstream_ref: session.published_upstream_ref.clone(),
                session_id: session.id.clone(),
            })
            .collect()
    }

    /// Returns the currently selected follow-up task payload for one session.
    fn selected_follow_up_task_snapshot(
        &self,
        session_id: &str,
    ) -> Option<(usize, String, Option<SessionId>)> {
        let position = self.sessions.selected_follow_up_task_position(session_id)?;
        let session = self.sessions.session_for_id(session_id)?;
        let follow_up_task = session.follow_up_task(position)?;

        Some((
            follow_up_task.position,
            follow_up_task.text.clone(),
            follow_up_task.launched_session_id.clone(),
        ))
    }

    /// Mirrors one launched sibling-session link into the in-memory session
    /// snapshot.
    fn set_follow_up_task_launched_session_id(
        &mut self,
        session_id: &str,
        position: usize,
        launched_session_id: Option<SessionId>,
    ) {
        self.sessions.set_follow_up_task_launched_session_id(
            session_id,
            position,
            launched_session_id,
        );
    }

    /// Opens one session of the active page by id and preserves question mode
    /// for clarification sessions. Graph questions dismissed earlier open
    /// again once the view reconciles.
    fn open_session(&mut self, target_session_id: &str) {
        let Some(session) = self.sessions.active_page_session(target_session_id) else {
            return;
        };
        self.graph_questions.forget_dismissal(target_session_id);
        let questions = (session.status == Status::Question).then(|| session.questions.clone());
        let session_index = self.session_index_for_id(target_session_id);
        self.sessions.select_session_index(session_index);
        self.restore_review_output(target_session_id);

        if let Some(questions) = questions {
            self.enter_question_mode(target_session_id, questions);

            return;
        }

        self.mode = AppMode::View {
            session_id: SessionId::from(target_session_id),
            scroll_offset: None,
        };
    }

    /// Leaves input mode when its session is archived, retaining the transcript
    /// position and discarding unsent drafts and partial clarification answers.
    /// Composer-owned images are removed; late clipboard results use the normal
    /// orphan cleanup path after their pending request is dropped.
    pub(crate) async fn reconcile_terminal_session_input_mode(&mut self) {
        let (session_id, scroll_offset) = match &self.mode {
            AppMode::Prompt {
                session_id,
                scroll_offset,
                ..
            }
            | AppMode::Question {
                session_id,
                scroll_offset,
                ..
            } => (session_id.clone(), *scroll_offset),
            _ => return,
        };
        if !self
            .sessions
            .session_for_id(&session_id)
            .is_some_and(|session| matches!(session.status, Status::Done | Status::Canceled))
        {
            return;
        }

        let previous_mode = std::mem::replace(
            &mut self.mode,
            AppMode::View {
                session_id: session_id.clone(),
                scroll_offset,
            },
        );
        self.cleanup_prompt_attachments(previous_mode.into_input_attachments())
            .await;

        self.discard_prompt_progress(&session_id).await;
        self.discard_question_progress(&session_id).await;
        self.mark_dirty();
    }

    /// Enters the interactive clarification panel when the actively viewed
    /// session has reached [`Status::Question`] but the UI is still on the
    /// plain session view.
    ///
    /// The live transition into `AppMode::Question` is a one-shot side effect
    /// of the `AgentResponseReceived` projection, gated on the session being
    /// viewed at the instant the turn completes. When that projection is
    /// missed — an overlay was open, the projection coalesced to empty, or the
    /// worker fell back to a reload-only recovery — the durable `Question`
    /// status still reaches the snapshot, stranding the question behind the
    /// session view until a manual reopen. This reconciliation mirrors the
    /// reopen path so the panel appears without one.
    ///
    /// A session view showing `Status::Question` is always an anomaly: every
    /// path that leaves the panel (answering, `Ctrl+C`/`Esc`, or `q`) moves the
    /// session off `Question` or out of `AppMode::View`, so entering the panel
    /// here cannot fight a legitimate view state.
    pub(crate) async fn reconcile_open_session_question_mode(&mut self) {
        let AppMode::View { session_id, .. } = &self.mode else {
            self.question_reconcile_reload_attempted = None;

            return;
        };

        let session_id = session_id.clone();
        let is_pending_question = self
            .sessions
            .session_for_id(&session_id)
            .is_some_and(|session| session.status == Status::Question);
        if !is_pending_question {
            self.question_reconcile_reload_attempted = None;

            return;
        }

        let mut questions = self
            .sessions
            .session_for_id(&session_id)
            .map_or_default(|session| session.questions.clone());
        if questions.is_empty() {
            // The list snapshot only carries persisted questions for the
            // active session, so reload detail before giving up, mirroring the
            // reopen path in `open_session_by_index`. A `Question` status with
            // no persisted questions is malformed, so reload at most once per
            // stuck session: without this guard `run_cycle` would reissue the
            // async load on every render frame while the view stays stuck.
            if self.question_reconcile_reload_attempted.as_deref() == Some(session_id.as_str()) {
                return;
            }

            self.question_reconcile_reload_attempted = Some(session_id.clone());
            self.sessions
                .load_session_detail_into_state(self.services.db(), &session_id)
                .await;
            questions = self
                .sessions
                .session_for_id(&session_id)
                .map_or_default(|session| session.questions.clone());
        }
        if questions.is_empty() {
            return;
        }

        self.question_reconcile_reload_attempted = None;
        self.enter_question_mode(&session_id, questions);
    }

    /// Enters question mode for a clarification session.
    ///
    /// Consumes saved partial answers from a previous visit when they still
    /// match the session's question list, so leaving question mode with `q`
    /// does not lose already-submitted answers.
    pub(crate) fn enter_question_mode(&mut self, session_id: &str, questions: Vec<QuestionItem>) {
        self.open_question_panel(session_id, questions, None);
    }

    /// Opens the question panel for an ordinary turn (`target` is `None`) or
    /// for the graph work that asked.
    ///
    /// Saved partial answers are restored only for the same turn or graph
    /// work they were saved for and only while they match `questions`;
    /// images pasted into stale answers are removed in the background.
    pub(crate) fn open_question_panel(
        &mut self,
        session_id: &str,
        questions: Vec<QuestionItem>,
        target: Option<GraphQuestionTarget>,
    ) {
        let progress_target = self.graph_questions.take_progress_target(session_id);
        let progress = self
            .question_progress
            .remove(session_id)
            .and_then(|progress| {
                if progress_target == target && progress.applies_to(&questions) {
                    return Some(progress);
                }

                self.spawn_prompt_attachment_cleanup(progress.attachment_state.into_attachments());

                None
            });
        self.graph_questions.activate(session_id, target);
        let (attachment_state, current_index, input, responses, selected_option_index) =
            match progress {
                Some(progress) => (
                    progress.attachment_state,
                    progress.current_index,
                    progress.input,
                    progress.responses,
                    progress.selected_option_index,
                ),
                None => (
                    QuestionAttachmentState::default(),
                    0,
                    InputState::default(),
                    Vec::new(),
                    default_option_index(&questions, 0),
                ),
            };

        self.mode = AppMode::Question {
            at_mention_state: None,
            attachment_state,
            current_index,
            focus: ChatFocus::Input,
            input,
            questions,
            responses,
            scroll_offset: None,
            selected_option_index,
            session_id: SessionId::from(session_id),
        };
    }

    /// Saves one prompt composer for restoration after returning to the
    /// sessions list.
    pub(crate) fn save_prompt_progress(&mut self, snapshot: PromptModeSnapshot) {
        let session_id = snapshot.session_id.clone();

        self.prompt_progress.insert(session_id, snapshot);
    }

    /// Discards a saved prompt composer and cleans up its attachment files.
    pub(crate) async fn discard_prompt_progress(&mut self, session_id: &str) {
        let Some(snapshot) = self.prompt_progress.remove(session_id) else {
            return;
        };

        let attachments = snapshot
            .attachment_state
            .attachments
            .into_iter()
            .chain(snapshot.attachment_state.archived_attachments)
            .collect();
        self.cleanup_prompt_attachments(attachments).await;
    }

    /// Discards saved partial clarification answers and cleans up their
    /// image files.
    pub(super) async fn discard_question_progress(&mut self, session_id: &str) {
        let Some(progress) = self.question_progress.remove(session_id) else {
            return;
        };

        self.cleanup_prompt_attachments(progress.attachment_state.into_attachments())
            .await;
    }

    /// Restores and consumes the saved prompt composer for `session_id`.
    ///
    /// Returns `true` when a saved composer was found and installed as the
    /// active mode. Restored composers always focus the input panel so typing
    /// can resume immediately. Snapshots for queued, merging, or terminal
    /// sessions are discarded with their attachment files instead.
    pub(crate) async fn restore_prompt_progress(&mut self, session_id: &str) -> bool {
        let Some(status) = self
            .sessions
            .session_for_id(session_id)
            .map(|session| session.status)
        else {
            return false;
        };
        if !matches!(
            status,
            Status::Draft
                | Status::InProgress
                | Status::Review
                | Status::AgentReview
                | Status::Watching
                | Status::Rebasing
        ) {
            if matches!(
                status,
                Status::Queued | Status::Merging | Status::Merged | Status::Done | Status::Canceled
            ) {
                self.discard_prompt_progress(session_id).await;
            }

            return false;
        }

        let Some(snapshot) = self.prompt_progress.remove(session_id) else {
            return false;
        };

        self.mode = snapshot.into_prompt_mode();

        true
    }

    /// Validates whether a session is currently eligible for merge queueing.
    ///
    /// Sessions are eligible while actively under review or already marked as
    /// `Queued` (for example, after app restart). Linked forge review requests
    /// block the request so the remote review remains the only merge path.
    ///
    /// # Errors
    /// Returns an error when the session does not exist, has an ineligible
    /// status, or has a linked review request.
    fn validate_merge_request(&self, session_id: &str) -> Result<(), AppError> {
        let session = self.sessions.session_or_err(session_id)?;
        if !(session.status.allows_review_actions() || session.status == Status::Queued) {
            return Err(AppError::Workflow(
                "Session must be in review or queued status".to_string(),
            ));
        }
        if session.has_review_request() {
            return Err(AppError::Workflow(
                "Merge cannot run for linked review requests".to_string(),
            ));
        }

        Ok(())
    }

    /// Marks one session as waiting in the merge queue.
    ///
    /// # Errors
    /// Returns an error when status transition to `Queued` is invalid.
    async fn mark_session_as_queued_for_merge(&self, session_id: &str) -> Result<(), AppError> {
        let handles = self.sessions.session_handles_or_err(session_id)?;
        let status_transition =
            StatusTransition::from_services(&self.services, handles, session_id);
        let status_updated = status_transition.apply(Status::Queued).await;

        if !status_updated {
            return Err(AppError::Workflow(
                "Invalid status transition to Queued".to_string(),
            ));
        }

        Ok(())
    }

    /// Restores a queued session to `Review` if merge start fails.
    ///
    /// Reads the live handle, so a session whose project the terminal no
    /// longer shows is restored too.
    async fn restore_queued_session_to_review(&self, session_id: &str) {
        let Ok(handles) = self.sessions.session_handles_or_err(session_id) else {
            return;
        };
        if !handles
            .status
            .lock()
            .is_ok_and(|status| *status == Status::Queued)
        {
            return;
        }

        // Best-effort: status transition failure is non-critical.
        let status_transition =
            StatusTransition::from_services(&self.services, handles, session_id);
        let _ = status_transition.apply(Status::Review).await;
    }

    /// Starts the next pending merge request when no merge is currently active.
    ///
    /// Each merge runs in its own project's checkout, whichever project the
    /// terminal shows, and the queue waits while that project synchronizes.
    /// When `stop_on_failure` is `true`, returns the first start error.
    /// Otherwise, failed entries are skipped and the queue continues.
    ///
    /// # Errors
    /// Returns an error when starting a queued merge fails and
    /// `stop_on_failure` is enabled.
    async fn start_next_merge_from_queue(&mut self, stop_on_failure: bool) -> Result<(), AppError> {
        if self.merge_queue.has_active() {
            return Ok(());
        }

        while let Some(next_session_id) = self.merge_queue.peek_next().cloned() {
            match self.start_queued_merge(&next_session_id).await {
                Ok(MergeQueueStart::CheckoutBusy) => return Ok(()),
                Ok(MergeQueueStart::Started) => {
                    self.merge_queue.pop_next();
                    self.merge_queue.set_active(next_session_id);

                    return Ok(());
                }
                Err(error) => {
                    self.merge_queue.pop_next();
                    self.restore_queued_session_to_review(&next_session_id)
                        .await;

                    let merge_error = TranscriptNotice::MergeError.format(&error);
                    self.append_output_for_session(&next_session_id, &merge_error)
                        .await;

                    if stop_on_failure {
                        return Err(error);
                    }
                }
            }
        }

        Ok(())
    }

    /// Starts one queued merge in its session's project checkout unless that
    /// project is synchronizing.
    ///
    /// # Errors
    /// Returns an error when the session's project cannot be resolved or the
    /// merge cannot start.
    async fn start_queued_merge(&self, session_id: &str) -> Result<MergeQueueStart, AppError> {
        let session_project_id = self.session_project_id(session_id).await?;
        if self
            .ensure_project_checkout_available(session_project_id)
            .is_err()
        {
            return Ok(MergeQueueStart::CheckoutBusy);
        }

        let working_dir = self.project_working_dir(session_project_id).await?;
        self.sessions
            .merge_session(session_id, &working_dir, &self.services)
            .await?;

        Ok(MergeQueueStart::Started)
    }

    /// Advances queue state after reducer-applied status changes.
    ///
    /// The queue follows the active merge's live handle rather than the loaded
    /// session list, so a project switch neither advances nor stalls it. It
    /// advances when the active merge transitions away from `Merging` or the
    /// session no longer exists.
    pub(super) async fn handle_merge_queue_progress(
        &mut self,
        session_ids: &HashSet<SessionId>,
        previous_session_states: &HashMap<SessionId, Status>,
    ) {
        let current_status = self
            .merge_queue
            .active_session_id()
            .and_then(|active_session_id| {
                self.sessions.session_handles_or_err(active_session_id).ok()
            })
            .and_then(|handles| handles.status.lock().ok().map(|status| *status));
        let progress = self.merge_queue.progress_from_status_updates(
            current_status,
            session_ids,
            previous_session_states,
        );
        if progress == MergeQueueProgress::StartNext {
            self.resume_base_checkout_work().await;
        }
    }

    /// Drops thinking text for sessions that are no longer loaded on any page
    /// or no longer actively running.
    pub(super) fn retain_valid_session_progress_messages(&mut self) {
        self.session_progress_messages.retain(|session_id, _| {
            self.sessions
                .session_for_id(session_id)
                .is_some_and(|session| matches!(session.status, Status::InProgress))
        });
    }

    /// Builds one branch-publish task snapshot with its shared operation lock.
    pub(crate) fn branch_publish_task_context(
        &self,
        session_id: &str,
    ) -> Option<BranchPublishTaskContext> {
        let (session, handles) = self.sessions.session_and_handles_or_err(session_id).ok()?;
        let branch_publish_session = BranchPublishTaskSession::from_session(session);

        Some(BranchPublishTaskContext {
            app_event_tx: self.services.event_sender(),
            branch_operation_lock: Arc::clone(&handles.branch_operation_lock),
            run_client: self.services.session_run_client(session_id),
            session: branch_publish_session,
            session_agent: session.agent,
            session_update_versions: self.services.session_update_versions(),
            transcript: Arc::clone(&handles.transcript),
        })
    }
}

#[cfg(test)]
#[path = "state_test.rs"]
pub(super) mod tests;

/// Who wrote a follow-up prompt, which decides how its turn runs.
enum ReplyTurn {
    /// The host, whose prompt stays hidden behind these labels.
    Generated(GeneratedTurnLabels),
    /// The host, whose prompt is shown, such as `/apply`.
    Host,
    /// The user, in a chat message.
    User,
}

#[cfg(test)]
#[path = "state_fork_test.rs"]
mod fork_tests;
