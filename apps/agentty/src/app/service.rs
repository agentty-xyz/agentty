//! Shared app dependency container for managers and background workflows.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ag_contracts::Delegation;
use ag_forge::ReviewRequestClient;
use ag_git::GitClient;
use ag_session::{AgentAvailabilityProbe, StaticAgentAvailabilityProbe};
use ag_worker::{RunClient, RunWorker, RuntimeConfig, SessionRunClient, SessionWorkerTask};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{self, Instant};
use tracing::{debug, warn};

use crate::analytics::{Analytics, SessionType, TurnOutcome, TurnSelection};
use crate::app::cargo_cache::CargoCacheWarmer;
use crate::app::platform_sync::SyncAccessSlot;
use crate::app::prompt_intent::PromptImagePasteUpdate;
use crate::app::session::SessionManager;
use crate::app::session_usage::UsageReportingRunRepository;
use crate::app::{AppEvent, spawn};
use crate::db::AppRepositories;
use crate::domain::agent::{
    AgentCliInfo, AgentKind, AgentModel, AgentSelection, HarnessModelOption,
};
use crate::domain::graph_resource::{DiskSpaceFloor, GraphWriterLimit};
use crate::domain::harness::{HarnessAvailability, HarnessModelCatalog};
use crate::domain::session::SessionId;
use crate::infra::agent_profile::{AgentCatalogClient, RealAgentCatalogClient};
use crate::infra::build_host::BuildHost;
use crate::infra::cargo_cache::CargoCacheClient;
use crate::infra::clipboard_image::{ClipboardImageClient, RealClipboardImageClient};
use crate::infra::clock::Clock;
use crate::infra::fs::FsClient;

/// Shared app dependencies used by managers and background workflows.
#[derive(Clone)]
pub struct AppServices {
    /// Background graph work that holds its session `InProgress`.
    pub(crate) graph_activity: crate::app::graph_activity::GraphActivityRegistry,
    /// Graphs whose budget writers still hold spending the store lacks.
    pub(super) graph_budget_writers: crate::app::graph_budget::GraphBudgetWriters,
    pub(super) graph_drivers: crate::app::execution_graph::GraphDrivers,
    pub(super) graph_resources: Arc<ag_worker::GraphResources>,
    pub(super) graph_wake: tokio::sync::watch::Sender<u64>,
    /// Publishing runs per session and what they found.
    pub(super) node_publish_statuses: crate::app::node_pull_request::NodePublishStatuses,
    /// Settlement reconciles in flight per orchestrated session.
    pub(super) orchestration_reconciles:
        crate::app::orchestration_reconcile::OrchestrationReconciles,
    /// Graph outputs whose chat reply is waiting for its background decision.
    pub(super) output_reply_decisions: super::graph_reply_decision::ReplyDecisions,
    /// Confirmed cancels and reported outcomes of task worktree removal.
    pub(crate) task_worktree_ledger: crate::app::session::TaskWorktreeLedger,
    /// Background size walks and reclaims of standalone worktrees.
    pub(crate) task_worktree_space: crate::app::session::TaskWorktreeSpace,
    pub(super) proposal_generations:
        Arc<Mutex<HashMap<String, super::graph_proposal::ProposalGeneration>>>,
    /// Proposals whose chat reply is waiting for its background decision.
    pub(super) proposal_reply_decisions: super::graph_reply_decision::ReplyDecisions,
    /// Agentty's data directory, holding pasted images and Harness history.
    agentty_root: PathBuf,
    analytics: Option<Analytics>,
    available_agent_clis: Arc<Mutex<Vec<AgentCliInfo>>>,
    available_agent_kinds: Arc<[AgentKind]>,
    base_path: PathBuf,
    build_host: Arc<BuildHost>,
    cargo_cache: CargoCacheWarmer,
    cleanup_task_handles: Arc<Mutex<Vec<JoinHandle<()>>>>,
    clipboard_image_client: Arc<dyn ClipboardImageClient>,
    /// Free space the volume of the worktrees keeps: no standalone worktree
    /// is created below it.
    disk_space_floor: Arc<Mutex<DiskSpaceFloor>>,
    clock: Arc<dyn Clock>,
    creation_task_handles: Arc<Mutex<HashMap<String, JoinHandle<()>>>>,
    event_tx: mpsc::UnboundedSender<AppEvent>,
    fs_client: Arc<dyn FsClient>,
    git_client: Arc<dyn GitClient>,
    harness_model_probe: Arc<dyn AgentAvailabilityProbe>,
    harness_models: HarnessModels,
    agent_profile_catalog_client: Arc<dyn AgentCatalogClient>,
    repositories: AppRepositories,
    review_request_client: Arc<dyn ReviewRequestClient>,
    run_client: Arc<dyn RunClient>,
    run_worker: Arc<RunWorker>,
    /// Sessions whose chat turns offer the experimental `delegate` tool, as
    /// a headless run asked for its own session. It is never stored, so a
    /// later launch that opens such a session runs it without the tool.
    session_delegations: Arc<Mutex<HashMap<SessionId, Delegation>>>,
    session_run_factory: Arc<dyn SessionRunFactory>,
    session_update_versions: SessionUpdateVersionMap,
    session_worker_tasks: Arc<Mutex<Vec<(String, SessionWorkerTask)>>>,
    sync_access: SyncAccessSlot,
    telemetry_task_handles: Arc<Mutex<Vec<JoinHandle<()>>>>,
    /// Closed while a restart waits for running work, and for good once a
    /// restart is confirmed.
    work_hold: WorkHold,
    /// Set once the app stops taking new session work before shutdown.
    work_stopped: Arc<AtomicBool>,
    worktree_cleanup_lane: Arc<tokio::sync::Mutex<()>>,
}

impl AppServices {
    /// Creates a shared service container with versioned agent CLI
    /// availability captured at startup.
    pub(crate) fn new_with_agent_clis(
        base_path: PathBuf,
        clock: Arc<dyn Clock>,
        event_tx: mpsc::UnboundedSender<AppEvent>,
        deps: AppServiceDeps,
        available_agent_clis: Vec<AgentCliInfo>,
    ) -> Self {
        let AppServiceDeps {
            agentty_root,
            runtime_config,
            available_agent_kinds,
            build_host,
            clipboard_image_client_override,
            fs_client,
            git_client,
            run_client_override,
            agent_profile_catalog_client_override,
            repositories,
            review_request_client,
            session_run_factory,
        } = deps;
        let clipboard_image_client = clipboard_image_client_override.unwrap_or_else(|| {
            Arc::new(RealClipboardImageClient::new(
                agentty_root.clone(),
                Arc::clone(&clock),
                Arc::clone(&fs_client),
            ))
        });
        let run_worker = Arc::new(RunWorker::new(
            &runtime_config,
            Arc::new(UsageReportingRunRepository::new(
                repositories.runs(),
                event_tx.clone(),
            )),
            Arc::new(ag_worker::HeartbeatClock),
            NonZeroUsize::new(8).unwrap_or(NonZeroUsize::MIN),
        ));
        let run_client = run_client_override.unwrap_or_else(|| run_worker.clone());
        let agent_profile_catalog_client = agent_profile_catalog_client_override
            .unwrap_or_else(|| Arc::new(RealAgentCatalogClient));

        let cores = build_host.cores();

        Self {
            graph_activity: crate::app::graph_activity::GraphActivityRegistry::default(),
            graph_resources: Arc::new(
                ag_worker::GraphResources::new(
                    crate::domain::graph_resource::GRAPH_DISPATCH_CAPACITY,
                    HashMap::new(),
                )
                .with_writers(GraphWriterLimit::default().resolve(cores), cores),
            ),
            graph_wake: tokio::sync::watch::channel(0).0,
            graph_budget_writers: crate::app::graph_budget::GraphBudgetWriters::default(),
            graph_drivers: Arc::default(),
            node_publish_statuses: crate::app::node_pull_request::NodePublishStatuses::default(),
            orchestration_reconciles:
                crate::app::orchestration_reconcile::OrchestrationReconciles::default(),
            output_reply_decisions: Arc::default(),
            task_worktree_ledger: crate::app::session::TaskWorktreeLedger::default(),
            task_worktree_space: crate::app::session::TaskWorktreeSpace::default(),
            proposal_generations: Arc::default(),
            proposal_reply_decisions: Arc::default(),
            agentty_root,
            analytics: None,
            available_agent_clis: Arc::new(Mutex::new(available_agent_clis)),
            available_agent_kinds: Arc::<[AgentKind]>::from(available_agent_kinds),
            base_path,
            build_host: Arc::new(build_host),
            cargo_cache: CargoCacheWarmer::default(),
            cleanup_task_handles: Arc::default(),
            creation_task_handles: Arc::default(),
            clipboard_image_client,
            disk_space_floor: Arc::default(),
            clock,
            event_tx,
            fs_client,
            git_client,
            harness_model_probe: Arc::new(StaticAgentAvailabilityProbe {
                available_agent_kinds: Vec::new(),
            }),
            harness_models: HarnessModels::default(),
            run_client,
            run_worker,
            session_run_factory,
            agent_profile_catalog_client,
            repositories,
            review_request_client,
            session_delegations: Arc::default(),
            session_update_versions: Arc::default(),
            session_worker_tasks: Arc::default(),
            sync_access: Arc::default(),
            telemetry_task_handles: Arc::default(),
            work_hold: WorkHold::default(),
            work_stopped: Arc::default(),
            worktree_cleanup_lane: Arc::default(),
        }
    }

    /// Refreshes the read-only Cargo cache of Harness sessions through
    /// `client`; without it, sessions download their own dependencies.
    pub(crate) fn set_cargo_cache_client(&mut self, client: Arc<dyn CargoCacheClient>) {
        self.cargo_cache = CargoCacheWarmer::new(client);
    }

    /// Returns the starter of trusted Cargo cache refreshes.
    pub(crate) fn cargo_cache(&self) -> CargoCacheWarmer {
        self.cargo_cache.clone()
    }

    /// Records the harness models this launch offers and the probe that
    /// refreshes them.
    pub(crate) fn set_harness_models(
        &mut self,
        catalog: HarnessModelCatalog,
        probe: Arc<dyn AgentAvailabilityProbe>,
    ) {
        self.with_harness_models(|current| *current = catalog);
        self.harness_model_probe = probe;
    }

    /// Returns the probe that lists harness models and runs provider
    /// sign-ins.
    pub(crate) fn harness_model_probe(&self) -> Arc<dyn AgentAvailabilityProbe> {
        Arc::clone(&self.harness_model_probe)
    }

    /// Returns the shared harness model list, which background workflows read
    /// when they start utility work.
    pub(crate) fn harness_models(&self) -> HarnessModels {
        self.harness_models.clone()
    }

    /// Returns whether and on which model this launch offers Harness
    /// sessions.
    pub(crate) fn harness_availability(&self) -> HarnessAvailability {
        self.with_harness_models(|catalog| catalog.availability())
    }

    /// Returns the cached harness models in picker order.
    pub(crate) fn harness_model_options(&self) -> Vec<HarnessModelOption> {
        self.with_harness_models(|catalog| catalog.options().to_vec())
    }

    /// Replaces the cached harness models after a background refresh.
    pub(crate) fn replace_harness_model_options(&self, options: Vec<HarnessModelOption>) {
        self.with_harness_models(|catalog| catalog.replace_options(options));
    }

    /// Records the user's explicit harness model choice for new sessions.
    pub(crate) fn remember_harness_model(&self, model: AgentModel) {
        self.with_harness_models(|catalog| catalog.remember(model));
    }

    /// Lists the harness models again without blocking the caller and emits
    /// [`AppEvent::HarnessModelsUpdated`] when the listing completes.
    pub(crate) fn refresh_harness_models(&self) {
        let probe = Arc::clone(&self.harness_model_probe);
        let event_tx = self.event_tx.clone();
        spawn::spawn_detached(async move {
            let options = probe.native_harness_models().await;
            let _ = event_tx.send(AppEvent::HarnessModelsUpdated { options });
        });
    }

    /// Runs `action` on the shared harness catalog.
    fn with_harness_models<T>(&self, action: impl FnOnce(&mut HarnessModelCatalog) -> T) -> T {
        self.harness_models.with_catalog(action)
    }

    /// Replaces the optional telemetry sender before session work starts.
    pub(crate) fn set_analytics(&mut self, analytics: Option<Analytics>) {
        self.analytics = analytics;
    }

    /// Reports a session reservation without delaying the lifecycle workflow.
    pub(crate) fn record_session_start(&self, session_type: SessionType, agent: AgentSelection) {
        if let Some(analytics) = self.analytics.clone() {
            self.track_telemetry_task(spawn::spawn_detached(async move {
                analytics.record_session_start(session_type, agent).await;
            }));
        }
    }

    /// Reports an accepted turn without delaying foreground event reduction.
    pub(crate) fn record_turn_start(&self, turn: TurnSelection) {
        if let Some(analytics) = self.analytics.clone() {
            self.track_telemetry_task(spawn::spawn_detached(async move {
                analytics.record_turn_start(turn).await;
            }));
        }
    }

    /// Reports a settled turn without delaying foreground event reduction.
    pub(crate) fn record_turn_end(&self, turn: TurnSelection, outcome: TurnOutcome) {
        if let Some(analytics) = self.analytics.clone() {
            self.track_telemetry_task(spawn::spawn_detached(async move {
                analytics.record_turn_end(turn, outcome).await;
            }));
        }
    }

    /// Makes the chat turns of session `session_id` follow `delegation`.
    /// Call it before the session's first message: its worker reads the
    /// choice once, when it starts.
    pub(crate) fn set_session_delegation(&self, session_id: &SessionId, delegation: Delegation) {
        self.session_delegations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(session_id.clone(), delegation);
    }

    /// Returns whether the chat turns of session `session_id` delegate:
    /// what [`Self::set_session_delegation`] chose for it, and off for every
    /// other session.
    pub(crate) fn session_delegation(&self, session_id: &SessionId) -> Delegation {
        self.session_delegations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(session_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Returns the session base path.
    pub(crate) fn base_path(&self) -> &Path {
        self.base_path.as_path()
    }

    /// Returns Agentty's data directory, which holds pasted prompt images
    /// under `tmp/` and Harness session history.
    pub(crate) fn agentty_root(&self) -> &Path {
        self.agentty_root.as_path()
    }

    /// Returns the host's cores and the user's environment, which size the
    /// build work of graph writers.
    pub(crate) fn build_host(&self) -> &BuildHost {
        &self.build_host
    }

    /// Returns the free space the volume of the worktrees keeps.
    pub(crate) fn disk_space_floor(&self) -> DiskSpaceFloor {
        *self
            .disk_space_floor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Resizes the writer pool every graph of this application shares to
    /// `writers` on this host, where running writers keep their slots, and
    /// keeps `floor` free on the volume of the worktrees from the next
    /// standalone worktree a node asks for.
    pub(crate) fn set_graph_resource_limits(
        &self,
        writers: GraphWriterLimit,
        floor: DiskSpaceFloor,
    ) {
        self.graph_resources
            .set_writer_limit(writers.resolve(self.build_host.cores()));
        *self
            .disk_space_floor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = floor;
    }

    /// Returns the cached locally runnable agent kinds.
    pub(crate) fn available_agent_kinds(&self) -> Vec<AgentKind> {
        self.available_agent_kinds.as_ref().to_vec()
    }

    /// Returns whether any agent CLI can run new sessions.
    ///
    /// Reads the startup-validated agent kinds that session defaults and
    /// `/model` use, not the refreshed CLI rows, which also list an `agy`
    /// too old to run.
    pub(crate) fn has_agent_cli(&self) -> bool {
        !self.available_agent_kinds.is_empty()
    }

    /// Returns the cached locally runnable agent CLIs and detected versions.
    pub(crate) fn available_agent_clis(&self) -> Vec<AgentCliInfo> {
        self.available_agent_clis
            .lock()
            .map_or_default(|agent_clis| agent_clis.clone())
    }

    /// Replaces the cached CLI rows after background version detection
    /// completes.
    pub(crate) fn replace_available_agent_clis(&self, available_agent_clis: Vec<AgentCliInfo>) {
        if let Ok(mut agent_clis) = self.available_agent_clis.lock() {
            *agent_clis = available_agent_clis;
        }
    }

    /// Returns the application repository bundle.
    pub(crate) fn db(&self) -> &AppRepositories {
        &self.repositories
    }

    /// Returns the shared Sync access slot published by
    /// [`super::platform::Platform`].
    pub(crate) fn sync_access_slot(&self) -> SyncAccessSlot {
        Arc::clone(&self.sync_access)
    }

    /// Returns the shared wall-clock used by session workflows.
    pub(crate) fn clock(&self) -> Arc<dyn Clock> {
        Arc::clone(&self.clock)
    }

    /// Returns the shared clipboard-image client for pasted image capture.
    pub(crate) fn clipboard_image_client(&self) -> Arc<dyn ClipboardImageClient> {
        Arc::clone(&self.clipboard_image_client)
    }

    /// Obtains a worker execution handle without accessing its runtime adapter.
    pub(crate) fn session_run(&self, session_id: &SessionId, kind: AgentKind) -> SessionRunClient {
        self.session_run_factory.create(session_id, kind)
    }

    /// Prepares the selected provider's resources in one session workspace.
    ///
    /// # Errors
    /// Returns the runtime's normalized setup error.
    pub(crate) fn setup_session_backend(
        &self,
        kind: AgentKind,
        folder: &Path,
    ) -> Result<(), ag_contracts::AgentError> {
        self.session_run_factory.setup_backend(kind, folder)
    }

    /// Captures task runtime composition for serialized execution.
    pub(crate) fn task_run_factory(&self) -> Arc<dyn SessionRunFactory> {
        Arc::clone(&self.session_run_factory)
    }

    /// Stops detached and nested utility runs owned by a canceled session.
    pub(crate) fn cancel_agent_runs(&self, session_id: &str) {
        self.stop_graph_drivers(Some(session_id));
        self.cancel_graph_reply_decisions(Some(session_id));
        self.run_worker.cancel_session(session_id);
        let worker = Arc::clone(&self.run_worker);
        let session_id = session_id.to_string();
        self.track_cleanup_task(spawn::spawn_detached(async move {
            worker.cancel_session_and_wait(&session_id).await;
        }));
    }

    /// Stops the owning serial worker and utilities before removing resources.
    pub(crate) async fn finish_session_agent_runs(&self, session_id: &str) {
        self.stop_graph_drivers(Some(session_id));
        self.cancel_graph_reply_decisions(Some(session_id));
        let tasks: Vec<_> = self
            .session_worker_tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|(owner, _)| owner == session_id)
            .map(|(_, task)| task.clone())
            .collect();
        for task in &tasks {
            task.request_shutdown();
        }
        for task in tasks {
            task.shutdown().await;
        }
        self.run_worker.cancel_session_and_wait(session_id).await;
    }

    /// Returns the worker submission handle for isolated agent runs.
    pub(crate) fn run_client(&self) -> Arc<dyn RunClient> {
        Arc::clone(&self.run_client)
    }

    pub(super) fn graph_run_worker(&self) -> Arc<RunWorker> {
        Arc::clone(&self.run_worker)
    }

    /// Returns how many isolated agent runs, such as title generation or
    /// graph replies, are queued or running in the worker.
    pub(crate) fn active_agent_runs(&self) -> usize {
        self.run_worker.active_runs()
    }

    /// Captures session ownership before handing work to a background task.
    pub(crate) fn session_run_client(&self, session_id: &str) -> Arc<dyn RunClient> {
        ag_worker::scoped_client(
            self.run_client(),
            ag_worker::RunScope {
                session_id: Some(session_id.to_string()),
                usage_purpose: Some(ag_contracts::UsagePurpose::Other),
                ..ag_worker::RunScope::default()
            },
        )
    }

    /// Returns the workspace agent discovery client.
    pub(crate) fn agent_profile_catalog_client(&self) -> Arc<dyn AgentCatalogClient> {
        Arc::clone(&self.agent_profile_catalog_client)
    }

    /// Enqueues an app event onto the internal event bus with debug
    /// instrumentation for producer-side event volume.
    pub(crate) fn emit_app_event(&self, event: AppEvent) {
        let event_label = Self::app_event_label(&event);
        debug!(
            event = event_label,
            "enqueueing app event through app services"
        );

        // Fire-and-forget: receiver may be dropped during shutdown.
        if self.event_tx.send(event).is_err() {
            warn!(
                event = event_label,
                "failed to send app event because the receiver is closed"
            );
        }
    }

    /// Enqueues refresh events for workflows that changed both session
    /// snapshots and project-level session aggregates.
    pub(crate) fn emit_session_and_project_refresh_events(&self) {
        self.emit_app_event(AppEvent::RefreshSessions);
        self.emit_app_event(AppEvent::RefreshProjects);
    }

    /// Tracks worktree creation, which must settle before cleanup because its
    /// blocking Git operation cannot safely be canceled midway through setup.
    pub(crate) fn track_session_creation_task(
        &self,
        request_id: String,
        join_handle: JoinHandle<()>,
    ) {
        self.creation_task_handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(request_id, join_handle);
    }

    /// Releases a completed request's handle before acknowledging its result.
    /// Completion is emitted after external work, so joining only settles the
    /// task's return. Other requests remain tracked for shutdown.
    pub(crate) async fn finish_session_creation_task(&self, request_id: &str) {
        let task = self
            .creation_task_handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(request_id);
        if let Some(task) = task
            && let Err(error) = task.await
        {
            warn!(error = %error, "session creation task failed during completion");
        }
    }

    /// Tracks one best-effort cleanup task that should complete before the app
    /// finishes graceful shutdown, reaping already completed tasks.
    pub(crate) fn track_cleanup_task(&self, join_handle: JoinHandle<()>) {
        if let Ok(mut cleanup_task_handles) = self.cleanup_task_handles.lock() {
            cleanup_task_handles.retain(|task| !task.is_finished());
            cleanup_task_handles.push(join_handle);
        }
    }

    /// Retains shutdown ownership even after a session mailbox is removed.
    ///
    /// A worker started after [`Self::stop_accepting_work`] stops at once, so
    /// it admits no command.
    pub(crate) fn track_session_worker(&self, session_id: &str, task: SessionWorkerTask) {
        let mut tasks = self
            .session_worker_tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.work_stopped.load(Ordering::Acquire) {
            task.request_shutdown();
        }
        tasks.retain(|(_, task)| !task.is_finished());
        tasks.push((session_id.to_string(), task));
    }

    /// Returns the gate on new session work that a restart closes.
    pub(crate) fn work_hold(&self) -> WorkHold {
        self.work_hold.clone()
    }

    /// Closes the gate on new session work while a restart waits for running
    /// work, and wakes graph drivers so a running pass sees the hold before
    /// it starts another node; see [`WorkHold`].
    pub(crate) fn hold_new_work(&self) {
        self.work_hold.set(true);
        self.wake_graphs();
    }

    /// Reopens the gate on new session work after the user cancelled a
    /// pending restart, and wakes graph drivers so they pass again. The
    /// caller wakes session workers, whose queued prompts may now start.
    /// Changes nothing once a restart was confirmed.
    pub(crate) fn release_new_work(&self) {
        if self.work_stopped.load(Ordering::Acquire) {
            return;
        }
        self.work_hold.set(false);
        self.wake_graphs();
    }

    /// Stops taking new session work ahead of a shutdown, such as a restart
    /// the user confirmed: the gate on new work closes for good, graph
    /// drivers and pending graph reply decisions stop, and every session
    /// worker, current or later, refuses new commands while the one it runs,
    /// if any, finishes.
    pub(crate) fn stop_accepting_work(&self) {
        let tasks = self
            .session_worker_tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.work_stopped.store(true, Ordering::Release);
        self.work_hold.set(true);
        for (_, task) in tasks.iter() {
            task.request_shutdown();
        }
        drop(tasks);
        self.stop_graph_drivers(None);
        self.cancel_graph_reply_decisions(None);
    }

    /// Settles worker execution, worktree creation, cleanup, and telemetry
    /// tasks within one deadline. Escalates worker shutdown when grace expires.
    /// When supplied, pending app events are drained for turn telemetry after
    /// background work settles, before waiting for telemetry delivery.
    /// Clipboard images captured but never applied to a composer are removed.
    /// Other events are discarded so shutdown cannot start new workflow work.
    ///
    /// The task list is drained before awaiting so the synchronous mutex guard
    /// is never held across an `.await`. The loop repeats in case a cleanup
    /// task registers additional cleanup work before it exits. Cleanup tasks
    /// share one shutdown deadline; unfinished tasks are canceled after it
    /// expires.
    pub(crate) async fn wait_for_cleanup_tasks(
        &self,
        pending_events: Option<&mut mpsc::UnboundedReceiver<AppEvent>>,
    ) {
        self.stop_graph_drivers(None);
        self.cancel_graph_reply_decisions(None);
        let deadline = Instant::from_std(self.clock.now_instant()) + CLEANUP_TASK_SHUTDOWN_TIMEOUT;
        let session_tasks = std::mem::take(
            &mut *self
                .session_worker_tasks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for (_, task) in &session_tasks {
            task.request_shutdown();
        }
        for (_, task) in session_tasks {
            if time::timeout_at(deadline, task.clone().shutdown())
                .await
                .is_err()
            {
                task.force_shutdown().await;
                warn!("session worker exceeded the shutdown deadline; dropping stuck execution");
            }
        }
        if time::timeout_at(deadline, self.run_worker.shutdown())
            .await
            .is_err()
        {
            self.run_worker.force_shutdown();
            warn!("agent run worker exceeded the shutdown deadline; forcing runtime shutdown");
        }
        let creation_tasks = self
            .creation_task_handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain()
            .map(|(_, task)| task)
            .collect::<Vec<_>>();
        Self::wait_for_cleanup_task_handles(&Mutex::new(creation_tasks), deadline).await;

        Self::wait_for_cleanup_task_handles(self.cleanup_task_handles.as_ref(), deadline).await;

        if let Some(event_rx) = pending_events {
            let mut unapplied_image_paths = Vec::new();
            while let Ok(event) = event_rx.try_recv() {
                match event {
                    AppEvent::SessionTurnStarted { turn, .. } => self.record_turn_start(turn),
                    AppEvent::SessionTurnEnded {
                        outcome: Some(outcome),
                        turn,
                        ..
                    } => self.record_turn_end(turn, outcome),
                    AppEvent::PromptImagePasted {
                        update:
                            PromptImagePasteUpdate {
                                result: Ok(local_image_path),
                                ..
                            },
                    } => unapplied_image_paths.push(local_image_path),
                    _ => {}
                }
            }
            SessionManager::cleanup_prompt_attachment_paths(
                self.fs_client(),
                self.agentty_root(),
                unapplied_image_paths,
            )
            .await;
        }

        Self::wait_for_cleanup_task_handles(self.telemetry_task_handles.as_ref(), deadline).await;
    }

    /// Returns a clone of the app event sender.
    pub(crate) fn event_sender(&self) -> mpsc::UnboundedSender<AppEvent> {
        self.event_tx.clone()
    }

    /// Returns the shared filesystem client for async filesystem operations.
    pub(crate) fn fs_client(&self) -> Arc<dyn FsClient> {
        Arc::clone(&self.fs_client)
    }

    /// Returns the shared git client for async git operations.
    pub(crate) fn git_client(&self) -> Arc<dyn GitClient> {
        Arc::clone(&self.git_client)
    }

    /// Returns the shared forge review-request client.
    pub(crate) fn review_request_client(&self) -> Arc<dyn ReviewRequestClient> {
        Arc::clone(&self.review_request_client)
    }

    /// Returns the lane that serializes removal of archived and deleted
    /// session worktrees.
    ///
    /// Holders remove one worktree at a time, so large deletions never slow
    /// each other down and the startup sweep of archived sessions never
    /// overlaps another removal. The lock is fair, so queued removals run in
    /// the order they were requested.
    pub(crate) fn worktree_cleanup_lane(&self) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(&self.worktree_cleanup_lane)
    }

    /// Returns the shared per-app session update version counters.
    pub(crate) fn session_update_versions(&self) -> SessionUpdateVersionMap {
        Arc::clone(&self.session_update_versions)
    }

    /// Reaps completed telemetry before retaining new work for graceful
    /// shutdown.
    fn track_telemetry_task(&self, join_handle: JoinHandle<()>) {
        if let Ok(mut telemetry_task_handles) = self.telemetry_task_handles.lock() {
            telemetry_task_handles.retain(|task| !task.is_finished());
            telemetry_task_handles.push(join_handle);
        }
    }

    /// Returns a stable instrumentation label for one app event variant.
    fn app_event_label(event: &AppEvent) -> &'static str {
        match event {
            AppEvent::ProjectDiscoveryCompleted { .. } => "ProjectDiscoveryCompleted",
            AppEvent::SessionCreationCompleted { .. } => "SessionCreationCompleted",
            AppEvent::AtMentionEntriesLoaded { .. } => "AtMentionEntriesLoaded",
            AppEvent::AtMentionDescriptionsLoaded { .. } => "AtMentionDescriptionsLoaded",
            AppEvent::PromptImagePasted { .. } => "PromptImagePasted",
            AppEvent::DiffPreviewLoaded { .. } => "DiffPreviewLoaded",
            AppEvent::SessionDiffLoaded { .. } => "SessionDiffLoaded",
            AppEvent::SessionTranscriptLoaded { .. } => "SessionTranscriptLoaded",
            AppEvent::ReclaimOfferLoaded(..) => "ReclaimOfferLoaded",
            AppEvent::GitStatusUpdated { .. } => "GitStatusUpdated",
            AppEvent::VersionAvailabilityUpdated { .. } => "VersionAvailabilityUpdated",
            AppEvent::RemoteControlStatusUpdated { .. } => "RemoteControlStatusUpdated",
            AppEvent::RemoteLinkCopied { .. } => "RemoteLinkCopied",
            AppEvent::PlatformLinkCopied { .. } => "PlatformLinkCopied",
            AppEvent::PlatformUpdated { .. } => "PlatformUpdated",
            AppEvent::PlatformTaskUpdated { .. } => "PlatformTaskUpdated",
            AppEvent::ScreenCopyDeclined { .. } => "ScreenCopyDeclined",
            AppEvent::AgentCliVersionsUpdated { .. } => "AgentCliVersionsUpdated",
            AppEvent::HarnessModelsUpdated { .. } => "HarnessModelsUpdated",
            AppEvent::ChatGptSignInUpdated { .. } => "ChatGptSignInUpdated",
            AppEvent::UpdateStatusChanged { .. } => "UpdateStatusChanged",
            AppEvent::ExportFailed { .. } => "ExportFailed",
            AppEvent::SessionModelUpdated { .. } => "SessionModelUpdated",
            AppEvent::SessionReasoningLevelUpdated { .. } => "SessionReasoningLevelUpdated",
            AppEvent::SessionResponseStyleUpdated { .. } => "SessionResponseStyleUpdated",
            AppEvent::SessionSpeedModeUpdated { .. } => "SessionSpeedModeUpdated",
            AppEvent::RefreshSessions => "RefreshSessions",
            AppEvent::RefreshProjects => "RefreshProjects",
            AppEvent::RefreshGitStatus => "RefreshGitStatus",
            AppEvent::SessionReviewCommentSnapshotLoaded { .. } => {
                "SessionReviewCommentSnapshotLoaded"
            }
            AppEvent::SessionTurnReady { .. } => "SessionTurnReady",
            AppEvent::SessionTurnCleared { .. } => "SessionTurnCleared",
            AppEvent::SessionProgressUpdated { .. } => "SessionProgressUpdated",
            AppEvent::SessionUsageUpdated { .. } => "SessionUsageUpdated",
            AppEvent::SessionUsageRecorded { .. } => "SessionUsageRecorded",
            AppEvent::SyncMainCompleted { .. } => "SyncMainCompleted",
            AppEvent::SyncMainConflictResolutionStarted { .. } => {
                "SyncMainConflictResolutionStarted"
            }
            AppEvent::ProjectRemoteUnconfirmed { .. } => "ProjectRemoteUnconfirmed",
            AppEvent::SessionDiffStatsUpdated { .. } => "SessionDiffStatsUpdated",
            AppEvent::SessionTitleGenerationFinished { .. } => "SessionTitleGenerationFinished",
            AppEvent::BranchPublishActionCompleted { .. } => "BranchPublishActionCompleted",
            AppEvent::BranchPublishActionResolved { .. } => "BranchPublishActionResolved",
            AppEvent::BranchPublishActionStarted { .. } => "BranchPublishActionStarted",
            AppEvent::SessionQueuedSyncResolved { .. } => "SessionQueuedSyncResolved",
            AppEvent::SessionRebaseReviewInvalidated { .. } => "SessionRebaseReviewInvalidated",
            AppEvent::SessionGeneratedTurnUpdated { .. } => "SessionGeneratedTurnUpdated",
            AppEvent::SessionTurnStarted { .. } => "SessionTurnStarted",
            AppEvent::SessionTurnEnded { .. } => "SessionTurnEnded",
            AppEvent::ReviewPrepared { .. } => "ReviewPrepared",
            AppEvent::ReviewProgressUpdated { .. } => "ReviewProgressUpdated",
            AppEvent::ReviewPreparationFailed { .. } => "ReviewPreparationFailed",
            AppEvent::DeferredAutoReviewPersistenceRetry { .. } => {
                "DeferredAutoReviewPersistenceRetry"
            }
            AppEvent::FocusedReviewPersistenceRetry { .. } => "FocusedReviewPersistenceRetry",
            AppEvent::SessionUpdated { .. } => "SessionUpdated",
            AppEvent::AgentResponseReceived { .. } => "AgentResponseReceived",
            AppEvent::ImplementerAttemptSucceeded { .. } => "ImplementerAttemptSucceeded",
            AppEvent::OrchestratorDirectivesRecorded(_) => "OrchestratorDirectivesRecorded",
            AppEvent::SessionWorkflowNoticeUpdated { .. } => "SessionWorkflowNoticeUpdated",
            AppEvent::SessionWorkflowNoticeWritten { .. } => "SessionWorkflowNoticeWritten",
            AppEvent::PublishedBranchSyncUpdated { .. } => "PublishedBranchSyncUpdated",
            AppEvent::ReviewRequestStatusUpdated { .. } => "ReviewRequestStatusUpdated",
            AppEvent::NodePullRequestPolled { .. } => "NodePullRequestPolled",
            AppEvent::NodeRestackFixerAdded(_) => "NodeRestackFixerAdded",
            AppEvent::ReviewWatchRerunFinished { .. } => "ReviewWatchRerunFinished",
            AppEvent::ReviewRequestMergeCompleted { .. } => "ReviewRequestMergeCompleted",
        }
    }

    /// Waits for tracked cleanup tasks until one shared deadline, then cancels
    /// every unfinished task so terminal shutdown can continue.
    async fn wait_for_cleanup_task_handles(
        cleanup_task_handles: &Mutex<Vec<JoinHandle<()>>>,
        deadline: Instant,
    ) {
        loop {
            let task_handles = cleanup_task_handles
                .lock()
                .map_or_default(|mut task_handles| task_handles.drain(..).collect::<Vec<_>>());

            if task_handles.is_empty() {
                break;
            }

            for mut task_handle in task_handles {
                match time::timeout_at(deadline, &mut task_handle).await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => {
                        warn!(
                            error = %error,
                            "background cleanup task failed during shutdown"
                        );
                    }
                    Err(_) => {
                        task_handle.abort();
                        warn!(
                            "background cleanup task exceeded the shutdown deadline and was \
                             canceled"
                        );

                        if let Err(error) = task_handle.await
                            && !error.is_cancelled()
                        {
                            warn!(
                                error = %error,
                                "background cleanup task failed while being canceled"
                            );
                        }
                    }
                }
            }
        }
    }
}

/// Shared per-app session redraw version counters keyed by session id.
pub(crate) type SessionUpdateVersionMap = Arc<Mutex<HashMap<SessionId, u64>>>;

/// Gate on new session work that a restart closes: while it is closed, no
/// queued prompt or new session command starts and graph drivers start no
/// new dispatch pass, while running work goes on. A pending restart closes
/// it until the user cancels it; a confirmed restart closes it for good.
#[derive(Clone, Default)]
pub(crate) struct WorkHold {
    /// Whether the gate is closed.
    held: Arc<AtomicBool>,
}

impl WorkHold {
    /// Returns whether new work must wait.
    pub(crate) fn is_held(&self) -> bool {
        self.held.load(Ordering::Acquire)
    }

    /// Closes or reopens the gate.
    fn set(&self, held: bool) {
        self.held.store(held, Ordering::Release);
    }
}

/// Shared handle to the harness models this launch lists, refreshed in place,
/// so background workflows check a model's readiness when they use it.
#[derive(Clone, Default)]
pub(crate) struct HarnessModels(Arc<Mutex<HarnessModelCatalog>>);

impl HarnessModels {
    /// Returns the listed harness models that can run a turn now.
    pub(crate) fn ready_models(&self) -> Vec<AgentModel> {
        self.with_catalog(|catalog| {
            catalog
                .options()
                .iter()
                .filter(|option| option.is_ready())
                .map(|option| option.model)
                .collect()
        })
    }

    /// Returns the listed harness models a local server runs, whose usage
    /// has no marginal charge.
    pub(crate) fn local_models(&self) -> Vec<AgentModel> {
        self.with_catalog(|catalog| {
            catalog
                .options()
                .iter()
                .filter(|option| !option.cost.is_paid())
                .map(|option| option.model)
                .collect()
        })
    }

    /// Runs `action` on the shared catalog, which stays usable after a panic.
    fn with_catalog<T>(&self, action: impl FnOnce(&mut HarnessModelCatalog) -> T) -> T {
        action(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// External clients and cached machine-scoped availability injected into
/// [`AppServices`].
pub(crate) struct AppServiceDeps {
    /// Agentty's data directory, holding pasted images and Harness history.
    pub(crate) agentty_root: PathBuf,
    /// Cached locally runnable backends used to scope model selection.
    pub(crate) available_agent_kinds: Vec<AgentKind>,
    /// Host cores and user environment that size graph build work.
    pub(crate) build_host: BuildHost,
    /// Optional clipboard image client override used by tests and injected
    /// environments.
    pub(crate) clipboard_image_client_override: Option<Arc<dyn ClipboardImageClient>>,
    /// Shared filesystem client for async filesystem operations.
    pub(crate) fs_client: Arc<dyn FsClient>,
    /// Shared git client for async git operations.
    pub(crate) git_client: Arc<dyn GitClient>,
    /// Optional workspace agent catalog override used by tests.
    pub(crate) agent_profile_catalog_client_override: Option<Arc<dyn AgentCatalogClient>>,
    /// Shared repository bundle used by app workflows.
    pub(crate) repositories: AppRepositories,
    /// Shared forge review-request client.
    pub(crate) review_request_client: Arc<dyn ReviewRequestClient>,
    /// Optional isolated-prompt client override used by tests and injected
    /// environments.
    pub(crate) run_client_override: Option<Arc<dyn RunClient>>,
    /// Worker configuration shared by utility runtime composition.
    pub(crate) runtime_config: RuntimeConfig,
    /// Supplies an execution client whenever a session worker is created.
    pub(crate) session_run_factory: Arc<dyn SessionRunFactory>,
}

/// Supplies worker execution handles without exposing runtime adapters.
///
/// The caller invokes this only for a new worker. That worker owns channel
/// reuse, cancellation, and shutdown; per-turn model settings remain in its
/// requests.
#[cfg_attr(test, mockall::automock)]
pub(crate) trait SessionRunFactory: Send + Sync {
    /// Uses the durable graph claim's host UUID for isolated runtime resources.
    fn create_graph_task(
        &self,
        context_id: &str,
        session_id: &SessionId,
        kind: AgentKind,
    ) -> Result<SessionRunClient, ag_contracts::AgentError>;
    /// Creates a worker client for the session and selected provider.
    fn create(&self, session_id: &SessionId, kind: AgentKind) -> SessionRunClient;

    /// Creates a task-owned runtime retaining the owner session's admission.
    fn create_task(
        &self,
        context: &ag_session::TaskAgentContext,
    ) -> Result<SessionRunClient, ag_contracts::AgentError>;

    /// Returns the client that runs host commands, such as a repository's
    /// commit hooks, inside the sandbox of a session's own commands.
    fn session_commands(&self) -> Arc<dyn ag_contracts::SessionCommandClient>;

    /// Returns the client that reads the durable transcripts of in-process
    /// harness sessions for display. A read may first apply database
    /// migrations or settle turns whose lease expired, so callers run it
    /// off the foreground task.
    fn session_transcripts(&self) -> Arc<dyn ag_contracts::SessionTranscriptClient>;

    /// Prepares the selected provider's resources in a session workspace
    /// before work is admitted.
    fn setup_backend(&self, kind: AgentKind, folder: &Path)
    -> Result<(), ag_contracts::AgentError>;
}

/// Production worker configuration for session runtime composition.
pub(crate) struct RealSessionRunFactory {
    config: RuntimeConfig,
}

impl RealSessionRunFactory {
    /// Captures worker configuration without starting a provider process.
    pub(crate) fn new(config: RuntimeConfig) -> Self {
        Self { config }
    }
}

impl SessionRunFactory for RealSessionRunFactory {
    fn create_graph_task(
        &self,
        context_id: &str,
        session_id: &SessionId,
        kind: AgentKind,
    ) -> Result<SessionRunClient, ag_contracts::AgentError> {
        SessionRunClient::for_isolated_context(context_id, session_id, kind, &self.config)
    }

    fn create(&self, session_id: &SessionId, kind: AgentKind) -> SessionRunClient {
        SessionRunClient::new(session_id.to_string(), kind, &self.config)
    }

    fn create_task(
        &self,
        context: &ag_session::TaskAgentContext,
    ) -> Result<SessionRunClient, ag_contracts::AgentError> {
        SessionRunClient::for_task_context(context, &self.config)
    }

    fn session_commands(&self) -> Arc<dyn ag_contracts::SessionCommandClient> {
        self.config.session_commands()
    }

    fn session_transcripts(&self) -> Arc<dyn ag_contracts::SessionTranscriptClient> {
        self.config.session_transcripts()
    }

    fn setup_backend(
        &self,
        kind: AgentKind,
        folder: &Path,
    ) -> Result<(), ag_contracts::AgentError> {
        ag_worker::setup_backend(kind, folder)
    }
}

/// Maximum graceful-shutdown wait shared by all background cleanup tasks.
const CLEANUP_TASK_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(test)]
#[path = "service_test.rs"]
mod tests;

#[cfg(test)]
#[path = "service_channel_test.rs"]
mod channel_tests;

#[cfg(test)]
#[path = "service_test_support_test.rs"]
pub(crate) mod test_support;
