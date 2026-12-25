//! Background sync orchestration for remote git and forge status.
//!
//! One [`SyncOrchestrator`] task per app owns all recurring remote
//! interaction for the active project: the periodic read-only status pass
//! (`git fetch`, branch tracking statuses, review-request refreshes) and the
//! user-triggered mutating main-branch sync. Commands arrive through one
//! queue. Each main-branch sync runs its Git work in its own task, so syncs
//! of different projects proceed independently, and the background fetch of
//! a syncing project pauses until its sync finishes.
//!
//! The app publishes versioned [`SyncContext`] snapshots through a
//! `tokio::sync::watch` channel, so target changes (new sessions, linked
//! review requests, project switches) take effect on the next pass without
//! restarting the task. Emitted status events carry the context generation so
//! the reducer can discard completions computed from stale targets.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ag_forge::ReviewRequestClient;
use ag_git::{BranchTrackingMap, GitClient};
use ag_telemetry::{FutureExt as _, KeyValue, Outcome, Span};
use tokio::sync::{mpsc, watch};
use tokio::time::MissedTickBehavior;

use crate::app::core::SyncReviewRequestTaskResult;
use crate::app::node_pull_request_sync::{NodePullRequestPoller, NodePullRequestSources};
use crate::app::poll_schedule::{FailureBackoff, PollOutcome, PollPolicy, PollSchedule};
use crate::app::project_remote::{ProjectRemoteCheck, check_project_remote, project_sync_remote};
use crate::app::review_watch_config::ReviewWatchConfig;
use crate::app::session_state::SessionGitStatus;
use crate::app::{AppEvent, session, spawn};
use crate::domain::agent::AgentModel;
use crate::domain::session::{ReviewRequestState, SessionId};
use crate::infra::db::AppRepositories;
use crate::infra::fs::FsClient;

/// Seconds between background read-only sync passes.
const SYNC_TICK_INTERVAL_SECONDS: u64 = 30;
/// Duration terminal project-sync results remain visible in the status bar.
pub(crate) const PROJECT_SYNC_STATUS_VISIBLE_DURATION: Duration = Duration::from_secs(10);
/// Number of ticks between review-request refresh passes, so forge CLIs are
/// polled at half the git-status cadence.
const REVIEW_REQUEST_PASS_TICKS: u64 = 2;
/// Consecutive per-target failures after which one workflow notice is
/// surfaced to the session transcript.
const REVIEW_SYNC_FAILURE_NOTICE_THRESHOLD: u32 = 3;
/// Upper bound of review passes one failing target is skipped between
/// retries.
pub(super) const REVIEW_SYNC_MAX_BACKOFF_PASSES: u64 = 7;
/// Upper bound of status passes the background fetch of one failing project
/// is skipped between retries, so an unreachable remote is retried about
/// every eight minutes at the periodic cadence.
pub(super) const FETCH_MAX_BACKOFF_PASSES: u64 = 15;
/// Consecutive review passes that must return the previous result again
/// before a target drops to the idle cadence.
const REVIEW_SYNC_IDLE_AFTER_UNCHANGED_PASSES: u32 = 3;
/// Review passes between two polls of an idle target.
///
/// Review passes run about once a minute, so an external merge, close, new
/// review comment, or check result on an idle review request is seen at most
/// five passes, about five minutes, late. Watched review requests with running
/// checks keep the full cadence, and explicit refreshes poll idle targets at
/// once.
const REVIEW_SYNC_IDLE_INTERVAL_PASSES: u64 = 5;
/// Pass counts of the review-request targets' poll schedule.
const REVIEW_POLL_POLICY: PollPolicy = PollPolicy {
    idle_after_unchanged: REVIEW_SYNC_IDLE_AFTER_UNCHANGED_PASSES,
    idle_interval: REVIEW_SYNC_IDLE_INTERVAL_PASSES,
    max_backoff: REVIEW_SYNC_MAX_BACKOFF_PASSES,
};

/// Starts project sync work and emits operation-scoped progress events.
#[cfg_attr(test, mockall::automock)]
pub(crate) trait SyncMainRunner: Send + Sync {
    /// Starts sync for one project and emits one
    /// [`AppEvent::SyncMainCompleted`] when work finishes.
    fn start_sync_main(
        &self,
        app_event_tx: mpsc::UnboundedSender<AppEvent>,
        operation: ProjectSyncContext,
        session_model: AgentModel,
        sync_context: SyncContext,
    );
}

/// Production [`SyncMainRunner`] that routes manual sync through the
/// orchestrator command queue so the mutating pull/push phases serialize with
/// background status passes instead of racing them.
pub(crate) struct OrchestratorSyncMainRunner {
    command_tx: mpsc::UnboundedSender<SyncCommand>,
}

impl OrchestratorSyncMainRunner {
    /// Creates a runner that forwards sync requests to the orchestrator
    /// command queue.
    pub(crate) fn new(command_tx: mpsc::UnboundedSender<SyncCommand>) -> Self {
        Self { command_tx }
    }
}

impl SyncMainRunner for OrchestratorSyncMainRunner {
    fn start_sync_main(
        &self,
        app_event_tx: mpsc::UnboundedSender<AppEvent>,
        operation: ProjectSyncContext,
        session_model: AgentModel,
        sync_context: SyncContext,
    ) {
        // Fire-and-forget: the orchestrator only stops at app shutdown.
        let _ = self
            .command_tx
            .send(SyncCommand::SyncMain(Box::new(SyncMainRequest {
                app_event_tx,
                operation,
                session_model,
                sync_context,
            })));
    }
}

/// App-side handle for the background sync orchestrator.
///
/// Owns the command queue sender plus the versioned context publisher used to
/// hand fresh polling targets to the running task.
pub(crate) struct SyncHandle {
    command_tx: mpsc::UnboundedSender<SyncCommand>,
    context_tx: watch::Sender<SyncContext>,
}

impl SyncHandle {
    /// Returns the app-side handle and the orchestrator it controls, which
    /// does not run until [`SyncOrchestrator::spawn`].
    ///
    /// Contexts published and commands sent before the spawn wait for the
    /// orchestrator, so the app can finish startup reconciliation first. Its
    /// first pass then reads the reconciled polling targets instead of the
    /// initial ones.
    pub(crate) fn unstarted(
        app_event_tx: mpsc::UnboundedSender<AppEvent>,
        db: AppRepositories,
        initial_context: SyncContext,
    ) -> (Self, SyncOrchestrator) {
        let (command_tx, command_rx) = mpsc::unbounded_channel();
        let (context_tx, context_rx) = watch::channel(initial_context);
        let orchestrator = SyncOrchestrator::new((app_event_tx, db), command_rx, context_rx);

        (Self::new(command_tx, context_tx), orchestrator)
    }

    /// Creates a handle around the orchestrator command and context channels.
    pub(crate) fn new(
        command_tx: mpsc::UnboundedSender<SyncCommand>,
        context_tx: watch::Sender<SyncContext>,
    ) -> Self {
        Self {
            command_tx,
            context_tx,
        }
    }

    /// Returns the generation of the currently published sync context.
    ///
    /// The reducer compares this against the generation carried by status
    /// events to discard completions computed from stale targets.
    pub(crate) fn current_generation(&self) -> u64 {
        self.context_tx.borrow().generation
    }

    /// Returns one immutable snapshot for an explicitly requested sync.
    ///
    /// Unlike recurring polling, a manual sync must keep using the project
    /// selected when the user pressed `s`, even if the visible project changes
    /// before the queued command runs.
    pub(crate) fn context_snapshot(&self) -> SyncContext {
        self.context_tx.borrow().clone()
    }

    /// Builds the production sync-main runner backed by this handle's
    /// orchestrator command sender.
    pub(crate) fn sync_main_runner(&self) -> Arc<dyn SyncMainRunner> {
        Arc::new(OrchestratorSyncMainRunner::new(self.command_tx.clone()))
    }

    /// Publishes one fresh sync context for the next orchestrator pass.
    ///
    /// The generation is bumped only when the polling inputs actually
    /// changed, so client-only refreshes do not invalidate in-flight results.
    pub(crate) fn publish_context(&self, mut context: SyncContext) {
        self.publish_context_with_policy(&mut context, false);
    }

    /// Publishes one fresh sync context while forcing a generation bump.
    ///
    /// Used for explicit refresh requests after mutating workflows so queued
    /// status events computed before the requested refresh cannot overwrite
    /// the post-mutation snapshot.
    pub(crate) fn publish_refresh_context(&self, mut context: SyncContext) {
        self.publish_context_with_policy(&mut context, true);
    }

    /// Publishes `context`, optionally forcing a generation bump even when
    /// the comparable polling inputs are unchanged.
    fn publish_context_with_policy(&self, context: &mut SyncContext, force_generation_bump: bool) {
        let (previous_generation, same_inputs) = {
            let current_context = self.context_tx.borrow();

            (
                current_context.generation,
                current_context.same_polling_inputs(context),
            )
        };
        context.generation = if same_inputs && !force_generation_bump {
            previous_generation
        } else {
            previous_generation.saturating_add(1)
        };

        // Fire-and-forget: the orchestrator only stops at app shutdown.
        let _ = self.context_tx.send(context.clone());
    }

    /// Requests one immediate read-only refresh pass outside the periodic
    /// cadence.
    pub(crate) fn request_refresh(&self) {
        // Fire-and-forget: the orchestrator only stops at app shutdown.
        let _ = self.command_tx.send(SyncCommand::RefreshNow);
    }
}

/// Versioned polling inputs published by the app to the orchestrator.
///
/// The cache key for emitted status events is `generation`; the app bumps it
/// whenever the comparable polling inputs change and the reducer discards
/// events carrying an older generation.
#[derive(Clone)]
pub(crate) struct SyncContext {
    /// Worker submission handle captured with this project snapshot.
    pub(crate) run_client: Arc<dyn ag_worker::RunClient>,
    /// Monotonic snapshot version used for stale-completion rejection.
    pub(crate) generation: u64,
    /// Filesystem boundary used to read the project's review-watch
    /// configuration.
    pub(crate) fs_client: Arc<dyn FsClient>,
    /// Git boundary used for fetch, ahead/behind, and merge-conflict queries.
    pub(crate) git_client: Arc<dyn GitClient>,
    /// Where the node pull requests of the active page's sessions are read
    /// from.
    pub(crate) node_pull_requests: NodePullRequestSources,
    /// Project branch, or `None` when the project has no git branch and
    /// polling should be skipped.
    pub(crate) project_branch_name: Option<String>,
    /// Stable identifier of the project that owns this context.
    pub(crate) project_id: i64,
    /// User-visible project name captured with this context.
    pub(crate) project_name: String,
    /// Forge boundary used for review-request refreshes.
    pub(crate) review_request_client: Arc<dyn ReviewRequestClient>,
    /// Review-request refresh targets for active sessions.
    pub(crate) review_request_sync_targets: Vec<ReviewRequestSyncTarget>,
    /// Runs the checkout's commit hooks inside the native sandbox after
    /// assisted conflict resolution.
    pub(crate) session_commands: Arc<dyn ag_contracts::SessionCommandClient>,
    /// Ahead/behind polling targets for active session branches.
    pub(crate) session_git_status_targets: Vec<SessionGitStatusTarget>,
    /// Project working directory used to resolve the repository root.
    pub(crate) working_dir: PathBuf,
}

impl SyncContext {
    /// Returns whether two contexts describe the same polling inputs.
    ///
    /// Review-request targets are compared through their stable polling keys
    /// so refresh-timestamp churn on linked review requests does not bump the
    /// generation on every successful pass.
    fn same_polling_inputs(&self, other: &SyncContext) -> bool {
        self.project_id == other.project_id
            && self.project_branch_name == other.project_branch_name
            && self.working_dir == other.working_dir
            && self.session_git_status_targets == other.session_git_status_targets
            && review_target_polling_keys(&self.review_request_sync_targets)
                == review_target_polling_keys(&other.review_request_sync_targets)
            && self.node_pull_requests.session_ids == other.node_pull_requests.session_ids
    }
}

/// Commands accepted by the orchestrator task.
pub(crate) enum SyncCommand {
    /// Runs one immediate read-only status refresh pass.
    RefreshNow,
    /// Runs the user-triggered mutating main-branch sync.
    SyncMain(Box<SyncMainRequest>),
}

/// Inputs for one user-triggered main-branch sync.
pub(crate) struct SyncMainRequest {
    /// Event sender used to emit [`AppEvent::SyncMainCompleted`].
    pub(crate) app_event_tx: mpsc::UnboundedSender<AppEvent>,
    /// Immutable user-request identity and display context.
    pub(crate) operation: ProjectSyncContext,
    /// Model used for agent-assisted conflict resolution.
    pub(crate) session_model: AgentModel,
    /// Immutable project and review-target snapshot captured at enqueue time.
    pub(crate) sync_context: SyncContext,
}

/// Stable identity and display context for one explicit project sync.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ProjectSyncContext {
    /// Branch updated by this operation.
    pub(crate) default_branch: String,
    /// Monotonic app-local operation identifier used to reject stale events.
    pub(crate) operation_id: u64,
    /// Project that owns the target checkout and any follow-up reconciliation.
    pub(crate) project_id: i64,
    /// User-visible project label retained across project switches.
    pub(crate) project_name: String,
}

/// Current user-visible phase of the latest explicit project sync.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ProjectSyncPhase {
    /// Pull/rebase/push and preflight work is running.
    Running,
    /// Assisted conflict resolution is running for the reported file count.
    ResolvingConflicts { conflicted_file_count: usize },
    /// The project branch was synchronized successfully.
    Complete {
        pulled_commits: Option<u32>,
        pushed_commits: Option<u32>,
        resolved_conflict_count: usize,
    },
    /// A recoverable project policy prevented sync from starting.
    Blocked { message: String },
    /// Git, authentication, or assisted conflict resolution failed.
    Failed { message: String },
}

/// Non-modal project sync state rendered independently from the active app
/// mode.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ProjectSyncStatus {
    /// Immutable project and operation identity.
    pub(crate) context: ProjectSyncContext,
    /// Latest accepted lifecycle phase.
    pub(crate) phase: ProjectSyncPhase,
}

impl ProjectSyncStatus {
    /// Returns whether another base-checkout operation must wait.
    pub(crate) fn is_running(&self) -> bool {
        matches!(
            self.phase,
            ProjectSyncPhase::Running | ProjectSyncPhase::ResolvingConflicts { .. }
        )
    }
}

/// One review refresh computed from the project snapshot owned by a manual
/// sync.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SyncMainReviewUpdate {
    pub(crate) result: Result<SyncReviewRequestTaskResult, String>,
    pub(crate) session_id: SessionId,
}

/// Terminal payload for one operation-scoped project sync.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SyncMainCompletion {
    pub(crate) operation: ProjectSyncContext,
    pub(crate) result: Result<session::SyncMainOutcome, session::SyncSessionStartError>,
    pub(crate) review_request_updates: Vec<SyncMainReviewUpdate>,
}

/// Event channel and operation identity used by assisted sync progress.
#[derive(Clone)]
pub(crate) struct SyncMainEventContext {
    pub(crate) app_event_tx: mpsc::UnboundedSender<AppEvent>,
    pub(crate) operation: ProjectSyncContext,
}

/// Per-session git-status polling target for one active session branch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SessionGitStatusTarget {
    /// Base branch the session branch should be compared against, for example
    /// `main`.
    pub(crate) base_branch: String,
    /// Local branch name tracked for the session, for example
    /// `wt/1234abcd`.
    pub(crate) branch_name: String,
    /// Stable session identifier used as the reducer map key.
    pub(crate) session_id: SessionId,
}

/// Per-session forge-sync polling target for one active review-request
/// candidate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReviewRequestSyncTarget {
    /// Session worktree directory used to resolve the repository remote and
    /// forge command working directory.
    pub(crate) folder: PathBuf,
    /// Whether the session rests in `Watching`, so each pass also reports the
    /// forge facts that may need automatic follow-up.
    pub(crate) is_watched: bool,
    /// Previously linked review request, when Agentty already knows the forge
    /// display id.
    pub(crate) linked_review_request: Option<crate::domain::session::ReviewRequest>,
    /// Published upstream branch tracked by the session, used to discover an
    /// externally created review request when no link has been persisted yet.
    pub(crate) published_upstream_ref: Option<String>,
    /// Stable session identifier used to route reducer updates.
    pub(crate) session_id: SessionId,
}

impl ReviewRequestSyncTarget {
    /// Returns the stable polling identity of this target.
    ///
    /// Excludes the linked review request's refresh timestamp and status text
    /// so routine refreshes do not register as target changes.
    fn polling_key(&self) -> ReviewTargetPollingKey<'_> {
        (
            self.folder.as_path(),
            self.session_id.as_str(),
            self.is_watched,
            self.published_upstream_ref.as_deref(),
            self.linked_review_request
                .as_ref()
                .map(|linked| (linked.summary.display_id.as_str(), linked.summary.state)),
        )
    }
}

/// Stable comparable identity for one review-request polling target.
type ReviewTargetPollingKey<'a> = (
    &'a Path,
    &'a str,
    bool,
    Option<&'a str>,
    Option<(&'a str, ReviewRequestState)>,
);

/// Returns the stable polling keys for one target list, used for generation
/// comparisons.
fn review_target_polling_keys(
    review_request_sync_targets: &[ReviewRequestSyncTarget],
) -> Vec<ReviewTargetPollingKey<'_>> {
    review_request_sync_targets
        .iter()
        .map(ReviewRequestSyncTarget::polling_key)
        .collect()
}

/// Single background task owning all recurring remote sync work.
///
/// Driven by a command queue plus one tick interval. Periodic passes stay
/// read-only (fetch and forge queries); the mutating main-branch sync runs
/// only for explicit [`SyncCommand::SyncMain`] requests. Each such sync runs
/// its Git phases in a detached task, so later commands and periodic passes
/// keep running alongside it. Only the syncing project's background fetch is
/// skipped until the task reports back on the finished channel.
pub(crate) struct SyncOrchestrator {
    app_event_tx: mpsc::UnboundedSender<AppEvent>,
    base_comparison_cache: BaseComparisonCache,
    command_rx: mpsc::UnboundedReceiver<SyncCommand>,
    context_rx: watch::Receiver<SyncContext>,
    /// The store holding the remote the user confirmed for each project, which
    /// the background fetch and the sync reach, and each session's recorded
    /// remote, which the forge lookups of the review-request passes act on.
    db: AppRepositories,
    fetch_failures: HashMap<i64, FailureBackoff>,
    /// Index of the next git-status pass, counted once per pass for the
    /// fetch backoff of every project.
    fetch_pass_index: u64,
    /// Polls of the active page's node pull requests, one pass beside each
    /// review-request pass.
    node_pull_requests: NodePullRequestPoller,
    review_pass_index: u64,
    review_schedule: PollSchedule<SessionId, ReviewPollFingerprint>,
    sync_main_tasks: SyncMainTasks,
    tick_index: u64,
    /// Projects whose background fetch skipped for want of a confirmed remote
    /// and told the app, until a fetch of theirs goes through again.
    unconfirmed_remote_told: HashSet<i64>,
}

impl SyncOrchestrator {
    /// Creates an orchestrator that reads commands from `command_rx`, the
    /// active project's polling context from `context_rx`, and sessions'
    /// recorded remotes from `db`, and reports to `app_event_tx`.
    fn new(
        (app_event_tx, db): (mpsc::UnboundedSender<AppEvent>, AppRepositories),
        command_rx: mpsc::UnboundedReceiver<SyncCommand>,
        context_rx: watch::Receiver<SyncContext>,
    ) -> Self {
        Self {
            app_event_tx,
            base_comparison_cache: BaseComparisonCache::default(),
            command_rx,
            context_rx,
            db,
            fetch_failures: HashMap::new(),
            fetch_pass_index: 0,
            node_pull_requests: NodePullRequestPoller::default(),
            review_pass_index: 0,
            review_schedule: PollSchedule::new(REVIEW_POLL_POLICY),
            sync_main_tasks: SyncMainTasks::default(),
            tick_index: 0,
            unconfirmed_remote_told: HashSet::new(),
        }
    }

    /// Spawns the orchestrator loop on the runtime.
    ///
    /// The first pass starts at once and reads the latest published context.
    /// The task exits when the command channel closes, which happens when the
    /// app drops its [`SyncHandle`] at shutdown. The host execution context
    /// follows the task so conflict assistance retains its capture policy.
    pub(crate) fn spawn(self) {
        spawn::spawn_traced(self.run());
    }

    /// Runs the command/tick loop until the command channel closes.
    ///
    /// Reports from finished syncs come first, so a sync requested in
    /// reaction to one finishing stays marked running. Commands take priority
    /// over ticks, and every command-triggered pass resets the tick timer so
    /// one refresh is never immediately duplicated by the periodic cadence.
    async fn run(mut self) {
        let mut tick = tokio::time::interval(Duration::from_secs(SYNC_TICK_INTERVAL_SECONDS));
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                biased;
                Some(finished) = self.sync_main_tasks.finished_rx.recv() => {
                    self.finish_sync_main(&finished);
                }
                command = self.command_rx.recv() => {
                    let Some(command) = command else {
                        break;
                    };

                    match command {
                        SyncCommand::RefreshNow => self.run_refresh_pass(ReviewPass::Forced).await,
                        SyncCommand::SyncMain(request) => self.run_sync_main(*request).await,
                    }
                    tick.reset();
                }
                _ = tick.tick() => {
                    let review_pass = ReviewPass::for_tick(self.tick_index);
                    self.tick_index = self.tick_index.wrapping_add(1);
                    self.run_refresh_pass(review_pass).await;
                }
            }
        }
    }

    /// Runs one read-only status pass over the current context snapshot as
    /// one independent `sync.refresh` trace.
    ///
    /// Skips entirely, without a trace, when the active project has no git
    /// branch. The phases are `git.fetch`, `sync.branch_status`,
    /// `sync.review_requests`, and `sync.node_pull_requests`. The trace
    /// fails when any phase failed and is canceled when newer polling
    /// targets superseded the pass.
    async fn run_refresh_pass(&mut self, review_pass: ReviewPass) {
        let context = self.context_rx.borrow().clone();
        if context.project_branch_name.is_none() {
            return;
        }

        let refresh = Span::root(
            "sync.refresh",
            vec![KeyValue::new(
                "agentty.sync.review_pass",
                review_pass != ReviewPass::Skip,
            )],
        );
        let trace = refresh.context();
        let mut outcome = self
            .run_git_status_pass(&context)
            .with_context(trace.clone())
            .await;
        if review_pass != ReviewPass::Skip {
            let is_forced = review_pass == ReviewPass::Forced;
            let review_outcome = self
                .run_review_request_pass(&context, is_forced)
                .with_context(trace.clone())
                .await;
            outcome = combined_outcome(outcome, review_outcome);
        }
        // Node pull requests keep the scheduled cadence: a forced refresh,
        // as after every turn, would multiply their forge reads, and the
        // publisher reads its own pull request after each push.
        if review_pass == ReviewPass::Scheduled {
            let context_rx = &self.context_rx;
            let node_outcome = self
                .node_pull_requests
                .run_pass(
                    &context,
                    || context_rx.borrow().generation != context.generation,
                    &self.app_event_tx,
                )
                .with_context(trace)
                .await;
            outcome = combined_outcome(outcome, node_outcome);
        }
        refresh.finish(outcome);
    }

    /// Fetches the remote and emits one combined ahead/behind snapshot for
    /// the project branch plus all active session branches.
    ///
    /// A failed fetch or tracking-status query still emits the snapshot
    /// computed from the remaining data, but fails its `git.fetch` or
    /// `sync.branch_status` phase and the returned outcome. A fetch skipped
    /// by failure backoff does not fail the pass. Session base comparisons
    /// whose commits did not move since the previous pass are reused without
    /// spawning Git.
    async fn run_git_status_pass(&mut self, context: &SyncContext) -> Outcome {
        let fetch_pass_index = self.fetch_pass_index;
        self.fetch_pass_index = self.fetch_pass_index.wrapping_add(1);
        let repo_root = repo_root(context).await;

        // Background fetch failure is non-critical: tracking statuses still
        // compare against the last fetched remote refs.
        let fetch_plan = self.fetch_plan(context.project_id, fetch_pass_index);
        let (fetch_outcome, fetch_result) =
            run_fetch_plan(context, &self.db, &repo_root, fetch_plan).await;
        self.record_fetch_result(context.project_id, fetch_pass_index, fetch_result);

        let (status, session_statuses, status_outcome) =
            branch_status_snapshot(context, &repo_root, &mut self.base_comparison_cache).await;
        let outcome = combined_outcome(fetch_outcome, status_outcome);
        if self.context_is_stale(context) {
            return combined_outcome(outcome, Outcome::Canceled);
        }

        // Fire-and-forget: receiver may be dropped during shutdown.
        let _ = self.app_event_tx.send(AppEvent::GitStatusUpdated {
            generation: context.generation,
            session_statuses,
            status,
        });

        outcome
    }

    /// Decides whether fetch pass `fetch_pass_index` fetches `project_id`'s
    /// remote: not while the project's explicit sync runs, so two Git
    /// transfers of one project never overlap, and not while repeated
    /// failures keep the project in backoff.
    fn fetch_plan(&self, project_id: i64, fetch_pass_index: u64) -> FetchPlan {
        if self
            .sync_main_tasks
            .running_project_ids
            .contains(&project_id)
        {
            return FetchPlan::DeferredForSync;
        }

        let backoff = self.fetch_failures.get(&project_id);
        if backoff.is_some_and(|backoff| backoff.is_backed_off(fetch_pass_index)) {
            return FetchPlan::BackedOff;
        }

        FetchPlan::Fetch {
            consecutive_failures: backoff.map_or(0, |backoff| backoff.consecutive_failures),
        }
    }

    /// Records the result of `project_id`'s fetch during fetch pass
    /// `fetch_pass_index`: a success clears the project's backoff and the
    /// notice that its remote is not confirmed, a failure clears that notice
    /// too, since the remote was confirmed, and extends its window
    /// exponentially, and a fetch skipped for want of a confirmed remote
    /// tells the app once, until a fetch goes through again.
    fn record_fetch_result(&mut self, project_id: i64, fetch_pass_index: u64, result: FetchResult) {
        match result {
            FetchResult::Skipped => {}
            FetchResult::Succeeded => {
                self.fetch_failures.remove(&project_id);
                self.unconfirmed_remote_told.remove(&project_id);
            }
            FetchResult::Failed => {
                self.unconfirmed_remote_told.remove(&project_id);
                self.fetch_failures
                    .entry(project_id)
                    .or_default()
                    .record_failure(fetch_pass_index, FETCH_MAX_BACKOFF_PASSES);
            }
            FetchResult::Unconfirmed => {
                if self.unconfirmed_remote_told.insert(project_id) {
                    // Fire-and-forget: receiver may be dropped during
                    // shutdown.
                    let _ = self
                        .app_event_tx
                        .send(AppEvent::ProjectRemoteUnconfirmed { project_id });
                }
            }
        }
    }

    /// Refreshes linked or published review-request state for all targets in
    /// the context snapshot.
    ///
    /// Emits one [`AppEvent::ReviewRequestStatusUpdated`] per target so the
    /// reducer can persist refreshed summaries and transition externally
    /// merged or closed sessions. Targets in failure backoff are skipped
    /// until their retry pass, and idle targets until their next idle poll
    /// unless `poll_idle_targets` is set. Returns the outcome of the
    /// `sync.review_requests` phase.
    async fn run_review_request_pass(
        &mut self,
        context: &SyncContext,
        poll_idle_targets: bool,
    ) -> Outcome {
        let updates = self
            .collect_review_request_pass_updates(context, true, poll_idle_targets)
            .await;
        let outcome = self.review_request_pass_outcome(context, true, &updates);

        self.emit_review_request_pass_updates(context, updates);

        outcome
    }

    /// Refreshes review-request status for all eligible targets in one
    /// `sync.review_requests` phase and returns reducer-ready updates without
    /// emitting them yet.
    ///
    /// Manual main sync uses this to defer merged/closed session transitions
    /// until after the local default branch has been updated successfully.
    async fn collect_review_request_pass_updates(
        &mut self,
        context: &SyncContext,
        reject_stale_context: bool,
        poll_idle_targets: bool,
    ) -> Vec<ReviewRequestPassUpdate> {
        let phase = Span::child("sync.review_requests");
        phase.attribute(
            "agentty.sync.targets",
            attribute_count(context.review_request_sync_targets.len()),
        );
        let (updates, idle_targets) = self
            .collect_review_request_updates(context, reject_stale_context, poll_idle_targets)
            .with_context(phase.context())
            .await;
        phase.attribute("agentty.sync.idle_targets", attribute_count(idle_targets));
        phase.attribute(
            "agentty.sync.failures",
            attribute_count(
                updates
                    .iter()
                    .filter(|update| update.result.is_err())
                    .count(),
            ),
        );
        phase.finish(self.review_request_pass_outcome(context, reject_stale_context, &updates));

        updates
    }

    /// Classifies one review-request pass: canceled when newer polling
    /// targets superseded it, failed when any target failed to refresh.
    fn review_request_pass_outcome(
        &self,
        context: &SyncContext,
        reject_stale_context: bool,
        updates: &[ReviewRequestPassUpdate],
    ) -> Outcome {
        if reject_stale_context && self.context_is_stale(context) {
            Outcome::Canceled
        } else if updates.iter().any(|update| update.result.is_err()) {
            Outcome::Failed
        } else {
            Outcome::Completed
        }
    }

    /// Refreshes review-request status for every eligible target, stopping
    /// early when `reject_stale_context` is set and newer targets arrive.
    /// A completed pass with `reject_stale_context` set, a polling pass,
    /// also forgets the cadence and backoff of targets it no longer holds.
    ///
    /// Returns the updates with the number of idle targets left for a later
    /// pass.
    async fn collect_review_request_updates(
        &mut self,
        context: &SyncContext,
        reject_stale_context: bool,
        poll_idle_targets: bool,
    ) -> (Vec<ReviewRequestPassUpdate>, usize) {
        let review_pass_index = self.review_pass_index;
        self.review_pass_index = self.review_pass_index.wrapping_add(1);
        let mut idle_targets = 0;
        let mut updates = Vec::new();
        let review_watch_config = if context
            .review_request_sync_targets
            .iter()
            .any(|target| target.is_watched)
        {
            ReviewWatchConfig::load(context.fs_client.as_ref(), &context.working_dir).await
        } else {
            Ok(ReviewWatchConfig::default())
        };

        for review_request_sync_target in &context.review_request_sync_targets {
            if reject_stale_context && self.context_is_stale(context) {
                return (updates, idle_targets);
            }
            if self.is_target_backed_off(&review_request_sync_target.session_id, review_pass_index)
            {
                continue;
            }
            if !poll_idle_targets
                && self.is_target_idle(review_request_sync_target, review_pass_index)
            {
                idle_targets += 1;

                continue;
            }

            let result = sync_review_request_status(
                review_request_sync_target,
                (&self.db, context.git_client.as_ref()),
                context.review_request_client.as_ref(),
                &review_watch_config,
            )
            .await;

            if reject_stale_context && self.context_is_stale(context) {
                return (updates, idle_targets);
            }

            self.record_review_sync_outcome(review_request_sync_target, &result, review_pass_index);
            updates.push(ReviewRequestPassUpdate {
                result,
                target: review_request_sync_target.clone(),
            });
        }

        // Only a polling pass, the one that rejects a stale context, holds
        // every polled target. A project sync may hold another project's
        // targets, so it keeps the polled targets' states.
        if reject_stale_context {
            self.retain_active_target_states(&context.review_request_sync_targets);
        }

        (updates, idle_targets)
    }

    /// Emits previously collected review-request updates.
    fn emit_review_request_pass_updates(
        &self,
        context: &SyncContext,
        updates: Vec<ReviewRequestPassUpdate>,
    ) {
        for update in updates {
            let ReviewRequestPassUpdate { result, target } = update;
            // Fire-and-forget: receiver may be dropped during shutdown.
            let _ = self
                .app_event_tx
                .send(AppEvent::ReviewRequestStatusUpdated {
                    generation: context.generation,
                    result,
                    session_id: target.session_id,
                });
        }
    }

    /// Starts one user-triggered main-branch sync.
    ///
    /// Review-request state is refreshed before the mutating git phases, but
    /// successful terminal updates are emitted only after the main branch
    /// sync succeeds. That keeps externally merged session finalization behind
    /// the updated local default branch for the manual `s` workflow.
    ///
    /// The Git phases, which can wait minutes on assisted conflict
    /// resolution, run in their own task so periodic passes and syncs of
    /// other projects continue. The project's background fetch pauses until
    /// that task reports back to [`Self::finish_sync_main`].
    ///
    /// Both phases and any conflict-assistance utilities nest beneath one
    /// independent `project.sync_main` trace, which fails with the sync.
    async fn run_sync_main(&mut self, request: SyncMainRequest) {
        let SyncMainRequest {
            app_event_tx,
            operation,
            session_model,
            sync_context,
        } = request;
        let trace = Span::root("project.sync_main", Vec::new());
        let review_request_updates = self
            .collect_review_request_pass_updates(&sync_context, false, true)
            .with_context(trace.context())
            .await;
        self.sync_main_tasks
            .running_project_ids
            .insert(sync_context.project_id);
        let finished_tx = self.sync_main_tasks.finished_tx.clone();
        let db = self.db.clone();

        spawn::spawn_detached(async move {
            let result = async {
                // The sync reaches the remote the user confirmed, never the
                // one `origin` names now.
                let remote = project_sync_remote(&db, sync_context.project_id)
                    .await
                    .map_err(session::SyncSessionStartError::Other)?;
                // Scoping inside the trace parents conflict assistance beneath
                // it.
                let run_client = ag_worker::scoped_client(
                    Arc::clone(&sync_context.run_client),
                    ag_worker::RunScope {
                        project_id: Some(sync_context.project_id),
                        parent_id: Some(format!(
                            "sync-{}-{}",
                            operation.project_id, operation.operation_id
                        )),
                        purpose: Some("sync conflict assistance".to_string()),
                        ..ag_worker::RunScope::default()
                    },
                );

                session::SessionManager::sync_main_for_project(
                    sync_context.project_branch_name.clone(),
                    (sync_context.working_dir.clone(), remote),
                    Some(SyncMainEventContext {
                        app_event_tx: app_event_tx.clone(),
                        operation: operation.clone(),
                    }),
                    Arc::clone(&sync_context.git_client),
                    session_model,
                    run_client,
                    Arc::clone(&sync_context.session_commands),
                )
                .await
            }
            .with_context(trace.context())
            .await;
            trace.finish(if result.is_ok() {
                Outcome::Completed
            } else {
                Outcome::Failed
            });
            let review_request_updates = if result.is_ok() {
                review_request_updates
                    .into_iter()
                    .map(|update| SyncMainReviewUpdate {
                        result: update.result,
                        session_id: update.target.session_id,
                    })
                    .collect()
            } else {
                Vec::new()
            };

            // Fire-and-forget: the orchestrator and the app may stop at
            // shutdown. The orchestrator hears first so a sync requested in
            // reaction to this completion cannot be marked finished early.
            let _ = finished_tx.send(SyncMainFinished {
                project_id: sync_context.project_id,
                succeeded: result.is_ok(),
            });
            let _ = app_event_tx.send(AppEvent::SyncMainCompleted {
                completion: SyncMainCompletion {
                    operation,
                    result,
                    review_request_updates,
                },
            });
        });
    }

    /// Resumes the project's background fetch after its explicit sync.
    ///
    /// A successful sync shows the remote is reachable again, so it also
    /// clears the fetch backoff and the next status pass fetches at once.
    fn finish_sync_main(&mut self, finished: &SyncMainFinished) {
        self.sync_main_tasks
            .running_project_ids
            .remove(&finished.project_id);
        if finished.succeeded {
            self.fetch_failures.remove(&finished.project_id);
        }
    }

    /// Returns whether the app published a newer context since this pass
    /// started, in which case remaining work targets stale inputs.
    fn context_is_stale(&self, context: &SyncContext) -> bool {
        self.context_rx.borrow().generation != context.generation
    }

    /// Returns whether one failing target is still inside its backoff window.
    fn is_target_backed_off(&self, session_id: &SessionId, review_pass_index: u64) -> bool {
        self.review_schedule
            .is_backed_off(session_id, review_pass_index)
    }

    /// Returns whether one unchanged target waits for its next idle poll.
    ///
    /// A changed polling key, such as a toggled watch or a newly linked
    /// review request, polls the target at once.
    fn is_target_idle(
        &self,
        review_request_sync_target: &ReviewRequestSyncTarget,
        review_pass_index: u64,
    ) -> bool {
        self.review_schedule.is_idle(
            &review_request_sync_target.session_id,
            review_pass_index,
            |fingerprint| {
                fingerprint.target.polling_key() == review_request_sync_target.polling_key()
            },
        )
    }

    /// Updates per-target failure and cadence tracking after one
    /// review-request sync.
    ///
    /// Successes clear the failure state and update the idle cadence.
    /// Failures restart the cadence, extend the backoff window exponentially,
    /// and surface one workflow notice when the consecutive failure count
    /// reaches the notice threshold, instead of retrying at full rate forever
    /// with no user-visible signal.
    fn record_review_sync_outcome(
        &mut self,
        review_request_sync_target: &ReviewRequestSyncTarget,
        result: &Result<SyncReviewRequestTaskResult, String>,
        review_pass_index: u64,
    ) {
        let session_id = &review_request_sync_target.session_id;
        match result {
            Ok(task_result) => {
                self.review_schedule.record(
                    session_id,
                    review_pass_index,
                    PollOutcome::Succeeded {
                        fingerprint: ReviewPollFingerprint {
                            result: task_result.clone(),
                            target: review_request_sync_target.clone(),
                        },
                        has_imminent_change: has_imminent_change(task_result),
                    },
                );
            }
            Err(error) => {
                let consecutive_failures =
                    self.review_schedule
                        .record(session_id, review_pass_index, PollOutcome::Failed);

                tracing::warn!(
                    session_id = %session_id,
                    consecutive_failures,
                    "review request sync failed: {error}",
                );
                if consecutive_failures == REVIEW_SYNC_FAILURE_NOTICE_THRESHOLD {
                    // Fire-and-forget: receiver may be dropped during
                    // shutdown.
                    let _ = self
                        .app_event_tx
                        .send(AppEvent::SessionWorkflowNoticeUpdated {
                            notice: format!(
                                "[Review request sync] {consecutive_failures} consecutive \
                                 failures; retrying with backoff. Last error: {error}",
                            ),
                            session_id: session_id.clone(),
                        });
                }
            }
        }
    }

    /// Drops failure and cadence tracking for sessions no longer in the
    /// target list.
    fn retain_active_target_states(
        &mut self,
        review_request_sync_targets: &[ReviewRequestSyncTarget],
    ) {
        let is_active = |session_id: &SessionId| {
            review_request_sync_targets
                .iter()
                .any(|target| &target.session_id == session_id)
        };
        self.review_schedule.retain(is_active);
    }
}

/// Explicit project syncs whose Git work runs beside the orchestrator loop.
struct SyncMainTasks {
    /// Reports from finished sync tasks, read by the orchestrator loop.
    finished_rx: mpsc::UnboundedReceiver<SyncMainFinished>,
    /// Sender cloned into each spawned sync task.
    finished_tx: mpsc::UnboundedSender<SyncMainFinished>,
    /// Projects whose sync is still running, so their background fetch
    /// cannot race the sync's own pull and push.
    running_project_ids: HashSet<i64>,
}

impl Default for SyncMainTasks {
    fn default() -> Self {
        let (finished_tx, finished_rx) = mpsc::unbounded_channel();

        Self {
            finished_rx,
            finished_tx,
            running_project_ids: HashSet::new(),
        }
    }
}

/// Report one spawned project sync sends back to the orchestrator.
struct SyncMainFinished {
    project_id: i64,
    succeeded: bool,
}

/// What one pass does about its project's remote before reading branch
/// statuses.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FetchPlan {
    /// Fetches after `consecutive_failures` failed fetches in a row.
    Fetch { consecutive_failures: u32 },
    /// Skips the fetch while the project's explicit sync runs.
    DeferredForSync,
    /// Skips the fetch while repeated failures keep the project in backoff.
    BackedOff,
}

/// What one pass's fetch did.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FetchResult {
    /// The fetch ran and failed.
    Failed,
    /// The fetch did not run, and nothing says why to the user: the pass
    /// deferred it, or backed off.
    Skipped,
    /// The fetch ran and succeeded.
    Succeeded,
    /// The fetch did not run, because `origin` is not the remote the user
    /// confirmed for the project.
    Unconfirmed,
}

/// Review-request work included in one read-only refresh pass.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ReviewPass {
    /// Refreshes git status only.
    Skip,
    /// Periodic pass that leaves idle targets until their next idle poll.
    Scheduled,
    /// Explicit refresh that also polls idle targets.
    Forced,
}

impl ReviewPass {
    /// Returns the review-request work of periodic tick `tick_index`, which
    /// polls forge CLIs on every [`REVIEW_REQUEST_PASS_TICKS`]th tick.
    fn for_tick(tick_index: u64) -> Self {
        if tick_index.is_multiple_of(REVIEW_REQUEST_PASS_TICKS) {
            Self::Scheduled
        } else {
            Self::Skip
        }
    }
}

/// What an unchanged review-request target repeats: its latest successful
/// result and the target that produced it.
struct ReviewPollFingerprint {
    /// Latest successful result, compared with the next one.
    result: SyncReviewRequestTaskResult,
    /// Target that produced `result`; a different polling key ends the idle
    /// cadence.
    target: ReviewRequestSyncTarget,
}

impl PartialEq for ReviewPollFingerprint {
    fn eq(&self, other: &Self) -> bool {
        self.result == other.result && self.target.polling_key() == other.target.polling_key()
    }
}

/// One review-request refresh result and its polling target.
struct ReviewRequestPassUpdate {
    /// Result emitted to the reducer for review-request persistence and
    /// terminal state transitions.
    result: Result<SyncReviewRequestTaskResult, String>,
    /// Polling target that produced this result.
    target: ReviewRequestSyncTarget,
}

/// Returns the repository root of the context's project, or its working
/// directory when Git finds none.
pub(super) async fn repo_root(context: &SyncContext) -> PathBuf {
    let working_dir = context.working_dir.clone();

    context
        .git_client
        .find_git_repo_root(working_dir.clone())
        .await
        .unwrap_or(working_dir)
}

/// Carries out `fetch_plan` for the project at `repo_root` and returns the
/// fetch outcome with what the fetch did.
///
/// The fetch reaches the addresses of the remote the user confirmed for the
/// project in `db`, never the ones `origin` names now, which an agent can
/// rewrite. It is skipped while `origin` is not that remote, and the result
/// says so, so the caller can tell the user once; a sync the user starts
/// asks.
///
/// A fetch skipped for the project's sync or backoff starts no phase and
/// completes, marking the enclosing trace with
/// `agentty.sync.fetch_deferred_for_sync` or `agentty.sync.fetch_backed_off`.
/// One skipped for want of a confirmed remote completes its `git.fetch` phase
/// and marks the trace with `agentty.sync.fetch_unconfirmed`. A failed fetch
/// ends its `git.fetch` phase with the
/// bounded [`ag_git::GitError::failure_class`] (`auth`, `network`, `timeout`,
/// or `other`) as `error.type` plus the consecutive failure count it reaches,
/// and further fetches for that project back off exponentially.
async fn run_fetch_plan(
    context: &SyncContext,
    db: &AppRepositories,
    repo_root: &Path,
    fetch_plan: FetchPlan,
) -> (Outcome, FetchResult) {
    let consecutive_failures = match fetch_plan {
        FetchPlan::Fetch {
            consecutive_failures,
        } => consecutive_failures,
        FetchPlan::DeferredForSync => {
            ag_telemetry::current_attribute("agentty.sync.fetch_deferred_for_sync", true);

            return (Outcome::Completed, FetchResult::Skipped);
        }
        FetchPlan::BackedOff => {
            ag_telemetry::current_attribute("agentty.sync.fetch_backed_off", true);

            return (Outcome::Completed, FetchResult::Skipped);
        }
    };

    let fetch = Span::child("git.fetch");
    let result = async {
        let check = check_project_remote(
            db,
            context.git_client.as_ref(),
            context.project_id,
            repo_root,
        )
        .await?;
        let ProjectRemoteCheck::Confirmed(remote) = check else {
            return Ok(false);
        };
        context
            .git_client
            .fetch_remote(repo_root.to_path_buf(), remote.fetch_url)
            .await?;

        Ok::<bool, ag_git::GitError>(true)
    }
    .with_context(fetch.context())
    .await;
    let error = match result {
        Ok(true) => {
            fetch.finish(Outcome::Completed);

            return (Outcome::Completed, FetchResult::Succeeded);
        }
        Ok(false) => {
            fetch.finish(Outcome::Completed);
            ag_telemetry::current_attribute("agentty.sync.fetch_unconfirmed", true);

            return (Outcome::Completed, FetchResult::Unconfirmed);
        }
        Err(error) => error,
    };

    let consecutive_failures = consecutive_failures.saturating_add(1);
    let failure_class = error.failure_class();
    tracing::warn!(
        project_id = context.project_id,
        consecutive_failures,
        failure_class,
        "background git fetch failed: {error}",
    );
    fetch.attribute(
        "agentty.sync.consecutive_failures",
        i64::from(consecutive_failures),
    );
    fetch.fail(failure_class);

    (Outcome::Failed, FetchResult::Failed)
}

/// Reads the project branch's ahead/behind counts against its upstream and
/// each target session's git status in one `sync.branch_status` phase.
///
/// A failed tracking-status query fails the returned outcome but still
/// compares sessions by branch name. Session base comparisons whose commits
/// did not move since `base_comparison_cache` recorded them are reused
/// without spawning Git.
async fn branch_status_snapshot(
    context: &SyncContext,
    repo_root: &Path,
    base_comparison_cache: &mut BaseComparisonCache,
) -> (
    Option<(u32, u32)>,
    HashMap<SessionId, SessionGitStatus>,
    Outcome,
) {
    let branch_status = Span::child("sync.branch_status");
    branch_status.attribute(
        "agentty.sync.targets",
        attribute_count(context.session_git_status_targets.len()),
    );
    let (branch_tracking_statuses, session_statuses, status_outcome) = async {
        let (branch_tracking_statuses, status_outcome) = match context
            .git_client
            .branch_tracking_statuses(repo_root.to_path_buf())
            .await
        {
            Ok(branch_tracking_statuses) => (branch_tracking_statuses, Outcome::Completed),
            Err(_) => (HashMap::new(), Outcome::Failed),
        };
        let session_statuses = base_comparison_cache
            .session_git_statuses(
                &branch_tracking_statuses,
                repo_root,
                &context.session_git_status_targets,
                context.git_client.as_ref(),
            )
            .await;

        (branch_tracking_statuses, session_statuses, status_outcome)
    }
    .with_context(branch_status.context())
    .await;
    branch_status.finish(status_outcome);
    let project_branch_name = context.project_branch_name.as_deref().unwrap_or_default();
    let status = branch_tracking_statuses
        .get(project_branch_name)
        .and_then(|branch_status| branch_status.upstream_status);

    (status, session_statuses, status_outcome)
}

/// Returns the more severe of two phase outcomes: any failure fails the
/// pass, otherwise any cancellation cancels it.
fn combined_outcome(first: Outcome, second: Outcome) -> Outcome {
    match (first, second) {
        (Outcome::Failed, _) | (_, Outcome::Failed) => Outcome::Failed,
        (Outcome::Canceled, _) | (_, Outcome::Canceled) => Outcome::Canceled,
        (Outcome::Completed, Outcome::Completed) => Outcome::Completed,
    }
}

/// Converts one collection size to an integer span attribute.
fn attribute_count(count: usize) -> i64 {
    i64::try_from(count).unwrap_or(i64::MAX)
}

/// Returns whether a review request is expected to change soon: a watched
/// one reported checks that are still running, whose results review watching
/// acts on once they finish, or one waits in the forge's merge queue, which
/// merges or removes it.
fn has_imminent_change(task_result: &SyncReviewRequestTaskResult) -> bool {
    let has_running_checks =
        matches!(&task_result.attention, Some(Ok(attention)) if attention.has_pending_checks);
    let is_in_merge_queue = task_result
        .summary
        .as_ref()
        .is_some_and(crate::domain::session::ReviewRequestSummary::is_github_pr_in_merge_queue);

    has_running_checks || is_in_merge_queue
}

/// Session base comparisons memoized by the commits they were computed from.
///
/// Ahead/behind counts and merge conflicts between two commits never change,
/// so a session whose branch tip and base tip did not move since the previous
/// pass reuses its comparison instead of spawning `git rev-list` and
/// `git merge-tree` again. Each pass keeps only the commit pairs it targeted,
/// and a different repository root starts from an empty cache.
#[derive(Default)]
struct BaseComparisonCache {
    /// Complete comparisons from the latest pass, keyed by commit pair.
    comparisons: HashMap<CommitPair, BaseComparison>,
    /// Repository root the cached comparisons were computed in.
    repo_root: PathBuf,
}

impl BaseComparisonCache {
    /// Resolves ahead/behind and merge-conflict snapshots for all tracked
    /// session branches, combining each branch's base comparison with any
    /// tracked-remote snapshot already available from the repo-wide status
    /// query.
    ///
    /// Branches whose tip and base tip both appear in
    /// `branch_tracking_statuses` are compared by commit and memoized;
    /// identical tips compare as even without Git. Other branches are compared
    /// by name on every pass.
    async fn session_git_statuses(
        &mut self,
        branch_tracking_statuses: &BranchTrackingMap,
        repo_root: &Path,
        session_git_status_targets: &[SessionGitStatusTarget],
        git_client: &dyn GitClient,
    ) -> HashMap<SessionId, SessionGitStatus> {
        let previous_comparisons = if self.repo_root == repo_root {
            std::mem::take(&mut self.comparisons)
        } else {
            HashMap::new()
        };
        let mut comparisons = HashMap::new();
        let mut session_git_statuses = HashMap::with_capacity(session_git_status_targets.len());

        for session_git_status_target in session_git_status_targets {
            let base_comparison =
                match CommitPair::for_target(branch_tracking_statuses, session_git_status_target) {
                    Some(commit_pair) => {
                        let cached_comparison = comparisons
                            .get(&commit_pair)
                            .or_else(|| previous_comparisons.get(&commit_pair))
                            .copied();
                        let base_comparison = match cached_comparison {
                            Some(base_comparison) => base_comparison,
                            None => commit_pair.compare(git_client, repo_root).await,
                        };
                        if base_comparison.is_complete() {
                            comparisons.insert(commit_pair, base_comparison);
                        }

                        base_comparison
                    }
                    None => {
                        BaseComparison::compute(
                            git_client,
                            repo_root,
                            &session_git_status_target.branch_name,
                            &session_git_status_target.base_branch,
                        )
                        .await
                    }
                };
            let remote_status = branch_tracking_statuses
                .get(&session_git_status_target.branch_name)
                .and_then(|branch_status| branch_status.upstream_status);
            session_git_statuses.insert(
                session_git_status_target.session_id.clone(),
                SessionGitStatus {
                    base_status: base_comparison.base_status,
                    has_merge_conflict: base_comparison.has_merge_conflict,
                    remote_status,
                },
            );
        }

        self.comparisons = comparisons;
        repo_root.clone_into(&mut self.repo_root);

        session_git_statuses
    }
}

/// Tip commits of one session branch and its base branch.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct CommitPair {
    /// Commit the base branch points to.
    base_commit: String,
    /// Commit the session branch points to.
    head_commit: String,
}

impl CommitPair {
    /// Returns the tip commits of `target`'s branch and base branch, or
    /// `None` when either is not a local branch in `branch_tracking_statuses`.
    fn for_target(
        branch_tracking_statuses: &BranchTrackingMap,
        target: &SessionGitStatusTarget,
    ) -> Option<Self> {
        let branch_status = branch_tracking_statuses.get(&target.branch_name)?;
        let base_status = branch_tracking_statuses.get(&target.base_branch)?;

        Some(Self {
            base_commit: base_status.commit_hash.clone(),
            head_commit: branch_status.commit_hash.clone(),
        })
    }

    /// Compares the two commits, treating identical commits as even without
    /// running Git.
    async fn compare(&self, git_client: &dyn GitClient, repo_root: &Path) -> BaseComparison {
        if self.head_commit == self.base_commit {
            return BaseComparison {
                base_status: Some((0, 0)),
                has_merge_conflict: Some(false),
            };
        }

        BaseComparison::compute(git_client, repo_root, &self.head_commit, &self.base_commit).await
    }
}

/// Ahead/behind counts and merge-conflict state of one session branch
/// against its base, each `None` when Git could not compute it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct BaseComparison {
    /// Commits the session branch is ahead of and behind its base.
    base_status: Option<(u32, u32)>,
    /// Whether merging the session branch into its base would conflict.
    has_merge_conflict: Option<bool>,
}

impl BaseComparison {
    /// Compares `head_ref` with `base_ref`, probing for merge conflicts only
    /// when the two have diverged.
    async fn compute(
        git_client: &dyn GitClient,
        repo_root: &Path,
        head_ref: &str,
        base_ref: &str,
    ) -> Self {
        let base_status = git_client
            .get_ref_ahead_behind(
                repo_root.to_path_buf(),
                head_ref.to_string(),
                base_ref.to_string(),
            )
            .await
            .ok();
        let has_merge_conflict = match base_status {
            Some((ahead, behind)) if ahead > 0 && behind > 0 => git_client
                .has_merge_conflicts(
                    repo_root.to_path_buf(),
                    head_ref.to_string(),
                    base_ref.to_string(),
                )
                .await
                .ok(),
            Some(_) => Some(false),
            None => None,
        };

        Self {
            base_status,
            has_merge_conflict,
        }
    }

    /// Returns whether every Git query succeeded, so the comparison can be
    /// reused while its commits stay unchanged. A conflict state exists only
    /// after a successful ahead/behind query.
    fn is_complete(self) -> bool {
        self.has_merge_conflict.is_some()
    }
}

/// Runs one review-request sync against the forge.
///
/// When the session has a linked review request, this refreshes it by display
/// id. Otherwise, when the branch was published, this searches for an
/// externally created review request by source branch name. An open linked
/// review request of a watched target also reports the forge facts that may
/// need automatic follow-up, trusting the review bots named by
/// `review_watch_config`. A failed lookup of those facts, or an invalid
/// configuration, is reported next to the refreshed summary instead of
/// failing the refresh.
async fn sync_review_request_status(
    target: &ReviewRequestSyncTarget,
    (db, git_client): (&AppRepositories, &dyn GitClient),
    review_request_client: &dyn ReviewRequestClient,
    review_watch_config: &Result<ReviewWatchConfig, String>,
) -> Result<SyncReviewRequestTaskResult, String> {
    let folder = target.folder.clone();
    let remote = review_request_remote(
        (db, target.session_id.as_str()),
        target.linked_review_request.as_ref(),
        review_request_client,
    )
    .await?;

    if let Some(review_request) = &target.linked_review_request {
        let display_id = review_request.summary.display_id.clone();
        let refreshed_summary = review_request_client
            .refresh_review_request(remote.clone(), display_id.clone())
            .await
            .map_err(|error| error.detail_message())?;
        let session_head_hash =
            session_head_hash_for_summary(git_client, &folder, &refreshed_summary).await;
        let attention = if target.is_watched && refreshed_summary.state == ReviewRequestState::Open
        {
            Some(match review_watch_config {
                Ok(config) => review_request_client
                    .fetch_review_request_attention(remote, display_id, config.trusted_bots.clone())
                    .await
                    .map_err(|error| error.detail_message()),
                Err(error) => Err(error.clone()),
            })
        } else {
            None
        };
        let mut task_result = sync_task_result_from_summary(refreshed_summary, session_head_hash);
        task_result.attention = attention;

        return Ok(task_result);
    }

    let upstream_ref = target
        .published_upstream_ref
        .clone()
        .ok_or_else(|| "Session branch has not been published yet".to_string())?;
    let source_branch = session::remote_branch_name_from_upstream_ref(&upstream_ref);
    let found_summary = review_request_client
        .find_by_source_branch(remote, source_branch)
        .await
        .map_err(|error| error.detail_message())?;

    match found_summary {
        Some(summary) => Ok(review_request_sync_result(git_client, &folder, summary).await),
        None => Ok(SyncReviewRequestTaskResult {
            attention: None,
            outcome: session::SyncReviewRequestOutcome::NoReviewRequest,
            summary: None,
        }),
    }
}

/// Resolves the forge remote the session `session_id` acts on.
///
/// The repository comes from the fetch address the host recorded for the
/// session (see [`crate::app::node_pull_request::session_repo_url`]), never
/// from the worktree's configuration, which an agent can write. A linked
/// review request falls back to its stored web URL when the session's remote
/// cannot be resolved, allowing terminal PR/MR state to still be observed.
pub(crate) async fn review_request_remote(
    (db, session_id): (&AppRepositories, &str),
    linked_review_request: Option<&crate::domain::session::ReviewRequest>,
    review_request_client: &dyn ReviewRequestClient,
) -> Result<ag_forge::ForgeRemote, String> {
    match crate::app::node_pull_request::session_repo_url(db, session_id).await {
        Ok(repo_url) => review_request_client
            .detect_remote(repo_url)
            .map_err(|error| error.detail_message()),
        Err(repo_url_error) => {
            let repo_url = linked_review_request
                .and_then(review_request_repo_url)
                .ok_or_else(|| format!("Failed to resolve repository remote: {repo_url_error}"))?;

            review_request_client
                .detect_remote(repo_url)
                .map_err(|error| error.detail_message())
        }
    }
}

/// Derives a repository URL from one persisted review-request web URL.
fn review_request_repo_url(
    review_request: &crate::domain::session::ReviewRequest,
) -> Option<String> {
    repository_url_of_review_request(
        review_request.summary.forge_kind,
        &review_request.summary.web_url,
    )
}

/// Derives the repository URL from `web_url`, the address of one review
/// request on `forge_kind`, or `None` when it is not one.
pub(crate) fn repository_url_of_review_request(
    forge_kind: ag_forge::ForgeKind,
    web_url: &str,
) -> Option<String> {
    let web_url = web_url.trim_end_matches('/');

    match forge_kind {
        ag_forge::ForgeKind::GitHub => web_url
            .split_once("/pull/")
            .map(|(repo_url, _)| repo_url.to_string()),
        ag_forge::ForgeKind::GitLab => web_url
            .split_once("/-/merge_requests/")
            .or_else(|| web_url.split_once("/merge_requests/"))
            .map(|(repo_url, _)| repo_url.to_string()),
    }
}

/// Builds the refresh result of `summary`, the review request of the session
/// worktree in `folder`, as the background refresh reports it, so a merged
/// review request moves its session to the same final state wherever the
/// merge was seen.
pub(crate) async fn review_request_sync_result(
    git_client: &dyn GitClient,
    folder: &Path,
    summary: crate::domain::session::ReviewRequestSummary,
) -> SyncReviewRequestTaskResult {
    let session_head_hash = session_head_hash_for_summary(git_client, folder, &summary).await;

    sync_task_result_from_summary(summary, session_head_hash)
}

/// Captures the local session branch `HEAD` hash only when the review request
/// is merged upstream so continuation can seed future work with a specific
/// commit.
async fn session_head_hash_for_summary(
    git_client: &dyn GitClient,
    folder: &Path,
    summary: &crate::domain::session::ReviewRequestSummary,
) -> Option<String> {
    if summary.state != crate::domain::session::ReviewRequestState::Merged {
        return None;
    }

    git_client.head_hash(folder.to_path_buf()).await.ok()
}

/// Builds one sync result from a normalized review-request summary.
fn sync_task_result_from_summary(
    summary: crate::domain::session::ReviewRequestSummary,
    session_head_hash: Option<String>,
) -> SyncReviewRequestTaskResult {
    let display_id = summary.display_id.clone();
    let outcome = match summary.state {
        crate::domain::session::ReviewRequestState::Open => {
            session::SyncReviewRequestOutcome::Open {
                display_id,
                status_summary: summary.status_summary.clone(),
            }
        }
        crate::domain::session::ReviewRequestState::Merged => {
            session::SyncReviewRequestOutcome::Merged {
                display_id,
                session_head_hash,
            }
        }
        crate::domain::session::ReviewRequestState::Closed => {
            session::SyncReviewRequestOutcome::Closed { display_id }
        }
    };

    SyncReviewRequestTaskResult {
        attention: None,
        outcome,
        summary: Some(summary),
    }
}

#[cfg(test)]
#[path = "sync_test.rs"]
mod tests;
