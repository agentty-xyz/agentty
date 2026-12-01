//! Explicit graph launch and wakeups; execution remains owned by workers.

use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use ag_contracts::{OneShotError, PermissionMode, ProviderCallBudget};
use ag_session::{
    ContinueGraphNodeRequest, EnvId, ExecutionGraph, ExecutionGraphProgress, ExecutionGraphStatus,
    GraphBlockedReason, GraphContext, GraphControlRequest, GraphExecutionRef, GraphNode,
    GraphNodeStatus, GraphResult, GraphResultRef, ResumeExecutionGraphRequest,
    StartExecutionGraphRequest, TranscriptNotice,
};
use ag_worker::{
    GraphDispatch, GraphEnvDemand, GraphEnvLocation, GraphEnvResolver, GraphExecutionRecord,
    GraphExecutor, GraphNodeRunner, GraphRunRequest, GraphUtilityRunner,
};
use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use crate::app::command_gateway::{CommandInitiator, DiscardTaskWorktreeRequest};
use crate::app::graph_activity::GraphActivity;
use crate::app::graph_budget::GraphBudgetLedger;
use crate::app::review_graph::ReviewGraphHost;
use crate::app::session::{DISK_WAIT_RESCAN, SessionTaskService};
use crate::app::{App, AppServices, SessionManager, SessionRuntimeHandle, spawn};
use crate::domain::graph_resource::format_gib;
use crate::domain::session::{SessionId, Status};
use crate::domain::session_message::SessionTranscript;
use crate::infra::db::GraphEvidence;
use crate::presentation::execution_graph::{
    GraphViewOutput, is_focused_review_graph, outputs_awaiting_acceptance, takes_revision_guidance,
};
use crate::presentation::graph_chat::{output_approval_notice, withdrawn_approval_notice};

/// Launches retain their executor and budgets even after dispatch stops.
pub(super) struct GraphDriver {
    cancellation: CancellationToken,
    executor: Arc<GraphExecutor>,
    /// Whether the graph does the session's own work, which automatic review
    /// can wait for. Host-driven graphs, such as the review itself, do not.
    is_session_work: bool,
    /// Status leases the executor's runner takes, kept so a relaunched
    /// driver settles them.
    leases: GraphNodeLeases,
    request: StartExecutionGraphRequest,
    running: Arc<AtomicBool>,
}

impl GraphDriver {
    /// Whether this driver still dispatches newly admitted work.
    fn is_live(&self) -> bool {
        self.running.load(Ordering::Acquire) && !self.cancellation.is_cancelled()
    }
}

/// Waits out one interval before the driver places a node waiting for disk
/// space again; tests replace it with ticks they release.
pub(super) type DiskRescanTimer = Arc<dyn Fn() -> DiskRescanTick + Send + Sync>;

/// One interval of a [`DiskRescanTimer`].
pub(super) type DiskRescanTick = std::pin::Pin<Box<dyn Future<Output = ()> + Send>>;

/// Returns a [`DiskRescanTimer`] that waits `interval`.
pub(super) fn disk_rescan_every(interval: std::time::Duration) -> DiskRescanTimer {
    Arc::new(move || Box::pin(tokio::time::sleep(interval)))
}

/// Whether a node of a driver's graph waits for disk space, which the
/// session heard once, and the armed timer that places it again.
#[derive(Default)]
struct DiskWait {
    timer: Option<DiskRescanTick>,
    waited: bool,
}

/// What a driver does after it settled a dispatch pass.
enum PassOutcome {
    /// The graph failed for good, so the driver stops.
    Stop,
    /// A failed pass was asked for a rescan it ignored, so the driver
    /// passes again at once.
    PassAgain,
    /// The driver checks the graph and waits for a change.
    Settled,
}

/// What a running dispatch pass told its driver.
enum PassEvent {
    /// A scan of the pass ended.
    Scanned,
    /// A graph node settled, perhaps one of the pass.
    Settled,
    /// The driver asked the pass for a rescan.
    Forwarded,
}

/// The executions of a running pass its driver has seen admitted, and those
/// it already announced as settled, so it reports a settled node while the
/// pass still runs other nodes and never twice.
#[derive(Default)]
struct PassFollow {
    announced: Vec<GraphExecutionRef>,
    /// Whether the driver asked the pass for a rescan.
    forwarded: bool,
    seen: Vec<GraphExecutionRef>,
}

impl PassFollow {
    /// Records the executions `executor` still settles, after a scan
    /// admitted them.
    fn observe(&mut self, executor: &GraphExecutor) {
        for execution in executor.unsettled_executions() {
            if !self.seen.contains(&execution) {
                self.seen.push(execution);
            }
        }
    }

    /// Returns, and marks announced, the seen executions `executor` no
    /// longer settles. A node that settles before the scan that admitted it
    /// ends is never seen; the pass's receipts report it.
    fn settled(&mut self, executor: &GraphExecutor) -> Vec<GraphExecutionRef> {
        let unsettled = executor.unsettled_executions();
        let settled: Vec<GraphExecutionRef> = self
            .seen
            .iter()
            .filter(|execution| {
                !unsettled.contains(execution) && !self.announced.contains(execution)
            })
            .cloned()
            .collect();
        self.announced.extend(settled.iter().cloned());

        settled
    }

    /// The executions of `receipts` not announced yet.
    fn unannounced(&self, receipts: &[GraphExecutionRecord]) -> Vec<GraphExecutionRef> {
        receipts
            .iter()
            .map(|receipt| receipt.execution.clone())
            .filter(|execution| !self.announced.contains(execution))
            .collect()
    }
}

/// Session state a graph driver works in and reports to.
pub(super) struct GraphDriverSession {
    /// Paces how often the driver places a node waiting for disk space
    /// again.
    pub(super) disk_rescan: DiskRescanTimer,
    /// Places each of the graph's nodes in its Env.
    pub(super) environments: Arc<dyn GraphEnvResolver>,
    /// Status leases the driver settles after each dispatch pass.
    pub(super) leases: GraphNodeLeases,
    /// Live session chat that receives the driver's notices.
    pub(super) transcript: Arc<Mutex<SessionTranscript>>,
}

/// Locates every node in its session's worktree, the only Env a focused
/// review names. Session setup provisions that worktree and session cleanup
/// removes it, so preparing a node changes nothing.
pub(super) struct SessionWorktreeEnvs {
    env: EnvId,
    folder: PathBuf,
}

impl SessionWorktreeEnvs {
    /// Locates `session_id`'s worktree at `folder`, the session's own.
    pub(super) fn resolver(session_id: SessionId, folder: PathBuf) -> Arc<dyn GraphEnvResolver> {
        Arc::new(Self {
            env: EnvId::SessionWorktree(session_id),
            folder,
        })
    }
}

#[async_trait]
impl GraphEnvResolver for SessionWorktreeEnvs {
    async fn locate(
        &self,
        _graph_id: &str,
        node: &GraphNode,
    ) -> Result<Option<GraphEnvLocation>, OneShotError> {
        if node.env_id != self.env {
            return Err(OneShotError::new(format!(
                "Graph node {} names an Env other than its session worktree",
                node.id
            )));
        }

        Ok(Some(GraphEnvLocation::Folder(self.folder.clone())))
    }

    async fn prepare(
        &self,
        _dispatch: &GraphDispatch,
        _location: &GraphEnvLocation,
    ) -> Result<(), OneShotError> {
        Ok(())
    }
}

/// Places a session graph's nodes in the session worktree or in one of the
/// session's task worktrees, a sibling directory on its own branch.
///
/// `locate` only derives the folder; the store reserves a task worktree
/// inside the node's claim. `prepare` creates a reserved worktree, under a
/// session status lease so the session shows busy while it is created,
/// and says so in session chat.
///
/// A worktree is created only while the volume keeps the disk floor and
/// twice the largest measured worktree of the project free: `locate`
/// samples the free space of a worktree it would create, and
/// `admit_new_env` decides inside the claim, so a refused node stays
/// unclaimed, its `GraphBlockedReason::DiskSpace` reaches graph progress
/// through [`GraphDriverReport`] as writer waits do, and the project's
/// unmeasured worktrees are measured in the background so a later pass
/// counts what they take. Nothing is deleted to make room unless the user
/// asks from the graph inspector.
pub(super) struct SessionEnvs {
    /// Free bytes `locate` sampled for each node whose worktree it would
    /// create, by node; a failed sample leaves none, which admits.
    free_space: Mutex<HashMap<String, u64>>,
    leases: GraphNodeLeases,
    services: AppServices,
    session: SessionWorktreeEnvs,
    status: Arc<Mutex<Status>>,
    transcript: Arc<Mutex<SessionTranscript>>,
}

impl SessionEnvs {
    /// Locates the nodes of `session_id`, whose own worktree is `folder`.
    /// Preparation holds the session's status through `leases` and reports
    /// to its chat `transcript`.
    pub(super) fn resolver(
        services: AppServices,
        (session_id, folder): (SessionId, PathBuf),
        leases: GraphNodeLeases,
        status: Arc<Mutex<Status>>,
        transcript: Arc<Mutex<SessionTranscript>>,
    ) -> Arc<dyn GraphEnvResolver> {
        Arc::new(Self {
            free_space: Mutex::default(),
            leases,
            services,
            session: SessionWorktreeEnvs {
                env: EnvId::SessionWorktree(session_id),
                folder,
            },
            status,
            transcript,
        })
    }
}

#[async_trait]
impl GraphEnvResolver for SessionEnvs {
    async fn locate(
        &self,
        graph_id: &str,
        node: &GraphNode,
    ) -> Result<Option<GraphEnvLocation>, OneShotError> {
        match &node.env_id {
            EnvId::TaskWorktree(worktree)
                if worktree.session_id == *self.session.env.session_id() =>
            {
                let folder =
                    SessionManager::task_worktree_folder(self.services.base_path(), worktree);
                self.sample_free_space(&node.id, &folder).await;

                Ok(Some(GraphEnvLocation::Folder(folder)))
            }
            _ => self.session.locate(graph_id, node).await,
        }
    }

    fn admit_new_env(
        &self,
        node: &GraphNode,
        demand: &GraphEnvDemand,
    ) -> Result<(), GraphBlockedReason> {
        let Some(free) = self
            .free_space
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&node.id)
        else {
            return Ok(());
        };
        // Nothing is freed here: the driver tells the session, and the user
        // chooses what to free from the graph view. Worktrees not measured
        // yet are measured in the background, so a later pass counts what
        // they take instead of a guess.
        let admission = self.services.disk_space_floor().admit(
            free,
            demand.largest_sibling_bytes,
            demand.unmeasured_siblings,
        );
        if admission.is_err() && demand.unmeasured_siblings > 0 {
            SessionManager::measure_unmeasured_task_worktrees(
                &self.services,
                Some(self.session.env.session_id().to_string()),
            );
        }

        admission
    }

    async fn prepare(
        &self,
        dispatch: &GraphDispatch,
        _location: &GraphEnvLocation,
    ) -> Result<(), OneShotError> {
        let EnvId::TaskWorktree(worktree) = &dispatch.node.env_id else {
            return Ok(());
        };
        let session_id = self.session.env.session_id();
        let activity = self
            .services
            .begin_graph_node_activity(session_id, Some(Arc::clone(&self.status)));
        activity.record(&self.services).await;
        self.leases.hold(activity);
        let notice = SessionManager::prepare_task_worktree(
            &self.services,
            &self.session.folder,
            worktree,
            &dispatch.node,
        )
        .await
        .map_err(|error| OneShotError::new(error.to_string()))?;
        if let Some(notice) = notice {
            SessionTaskService::append_workflow_notice(
                &self.transcript,
                self.services.db(),
                &self.services.event_sender(),
                &self.services.session_update_versions(),
                session_id,
                &notice,
            )
            .await;
        }

        Ok(())
    }
}

impl SessionEnvs {
    /// Samples the free space of the worktree volume for `node_id` when its
    /// worktree at `folder` does not exist yet, so its claim would create
    /// it; otherwise forgets any earlier sample.
    async fn sample_free_space(&self, node_id: &str, folder: &std::path::Path) {
        let fs_client = self.services.fs_client();
        let free = if fs_client.is_dir(folder.to_path_buf()) {
            None
        } else {
            match fs_client
                .available_space(self.services.base_path().to_path_buf())
                .await
            {
                Ok(free) => Some(free),
                Err(error) => {
                    tracing::warn!(%error, "failed to read the free space of the worktree volume");

                    None
                }
            }
        };
        let mut samples = self
            .free_space
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match free {
            Some(free) => samples.insert(node_id.to_string(), free),
            None => samples.remove(node_id),
        };
    }
}

/// Status leases taken by one driver's running nodes.
///
/// The driver finishes them only after a dispatch pass settles every node it
/// admitted, so a session whose graph still runs nodes stays `InProgress`,
/// including between a node and the dependent node it unblocks.
#[derive(Clone, Default)]
pub(super) struct GraphNodeLeases(Arc<Mutex<Vec<GraphActivity>>>);

impl GraphNodeLeases {
    fn hold(&self, activity: GraphActivity) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(activity);
    }

    async fn finish(&self, services: &AppServices) {
        let leases = std::mem::take(
            &mut *self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for lease in leases {
            lease.finish(services).await;
        }
    }
}

/// Holds the session `InProgress` from the moment one of its graph's nodes
/// starts until the driver settles the dispatch pass that ran it.
///
/// Utility nodes never pass through the session worker, so nothing else
/// reports their work in the session status.
struct SessionStatusGraphRunner {
    leases: GraphNodeLeases,
    runner: Arc<dyn GraphNodeRunner>,
    services: AppServices,
    session_id: SessionId,
    status: Arc<Mutex<Status>>,
}

#[async_trait]
impl GraphNodeRunner for SessionStatusGraphRunner {
    fn supports(&self, node: &GraphNode) -> bool {
        self.runner.supports(node)
    }

    fn manages_environment(&self, node: &GraphNode) -> bool {
        self.runner.manages_environment(node)
    }

    async fn run(&self, request: GraphRunRequest) -> Result<String, OneShotError> {
        let activity = self
            .services
            .begin_graph_node_activity(&self.session_id, Some(Arc::clone(&self.status)));
        activity.record(&self.services).await;
        self.leases.hold(activity);

        self.runner.run(request).await
    }
}

/// What one live driver adds to its graph's persisted progress: the
/// executions it still settles, the nodes whose shared budget it has spent,
/// and the nodes it left waiting for a shared resource. Graph progress
/// projects from it, and remote clients compare it.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct GraphDriverReport {
    /// Nodes whose shared provider-call budget has no calls left, with that
    /// budget, in definition order.
    exhausted_nodes: Vec<(String, String)>,
    graph_id: String,
    /// Nodes the driver's last scans left unclaimed for a shared resource,
    /// such as the writer pool, with why, by node.
    resource_waits: Vec<(String, GraphBlockedReason)>,
    /// Executions that ended but whose settlement is not stored yet.
    unsettled_executions: Vec<GraphExecutionRef>,
}

impl GraphDriverReport {
    /// Reports `driver`, which runs `graph_id`, or nothing when it is not
    /// live: a driver that is not live adds the same as no driver.
    fn of(graph_id: &str, driver: &GraphDriver) -> Option<Self> {
        if !driver.is_live() {
            return None;
        }

        let exhausted_nodes = driver
            .request
            .graph
            .nodes
            .iter()
            .filter_map(|definition| {
                let budget = definition.execution.shared_budget_id.as_ref()?;

                (driver.executor.remaining_provider_calls(budget) == Some(0))
                    .then(|| (definition.id.clone(), budget.clone()))
            })
            .collect();

        Some(Self {
            exhausted_nodes,
            graph_id: graph_id.to_string(),
            resource_waits: driver.executor.resource_waits(),
            unsettled_executions: driver.executor.unsettled_executions(),
        })
    }

    /// Returns the spent shared budget of `node_id`, when it has one. Graph
    /// validation keeps node identities unique.
    fn exhausted_budget(&self, node_id: &str) -> Option<&str> {
        self.exhausted_nodes
            .iter()
            .find(|(exhausted_node_id, _)| exhausted_node_id == node_id)
            .map(|(_, budget)| budget.as_str())
    }

    /// Returns why `node_id` waits for a shared resource, when it does.
    fn resource_wait(&self, node_id: &str) -> Option<&GraphBlockedReason> {
        self.resource_waits
            .iter()
            .find(|(waiting_node_id, _)| waiting_node_id == node_id)
            .map(|(_, reason)| reason)
    }
}

/// Active graph drivers keyed by graph identity, shared with lifecycle
/// controls and session cleanup.
pub(super) type GraphDrivers = Arc<Mutex<HashMap<String, GraphDriver>>>;

/// Publishes a host-driven graph to lifecycle cancellation and session
/// cleanup while it dispatches. Dropping it unregisters the driver.
pub(super) struct GraphDriverRegistration {
    /// Canceled by `cancel_execution_graph` or by stopping the session.
    pub(super) cancellation: CancellationToken,
    drivers: GraphDrivers,
    graph_id: String,
}

impl GraphDriverRegistration {
    /// Registers a running driver without provider limits; host phases
    /// enforce their own budgets.
    pub(super) fn register(
        drivers: &GraphDrivers,
        graph: &ExecutionGraph,
        executor: Arc<GraphExecutor>,
    ) -> Self {
        let cancellation = CancellationToken::new();
        drivers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                graph.id.clone(),
                GraphDriver {
                    cancellation: cancellation.clone(),
                    executor,
                    is_session_work: false,
                    leases: GraphNodeLeases::default(),
                    request: StartExecutionGraphRequest {
                        graph: graph.clone(),
                        provider_call_limits: std::collections::BTreeMap::new(),
                    },
                    running: Arc::new(AtomicBool::new(true)),
                },
            );

        Self {
            cancellation,
            drivers: drivers.clone(),
            graph_id: graph.id.clone(),
        }
    }
}

impl Drop for GraphDriverRegistration {
    fn drop(&mut self) {
        self.drivers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.graph_id);
    }
}

impl AppServices {
    /// Whether a live driver dispatches the graph's admitted continuations;
    /// otherwise they wait for an explicit resume.
    pub(super) fn has_live_graph_driver(&self, graph_id: &str) -> bool {
        self.graph_drivers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(graph_id)
            .is_some_and(GraphDriver::is_live)
    }

    /// Reports what each live driver adds to persisted graph progress, as
    /// [`Self::execution_graph_progress`] projects it, ordered by graph.
    pub(super) fn live_graph_driver_reports(&self) -> Vec<GraphDriverReport> {
        let drivers = self
            .graph_drivers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut reports = drivers
            .iter()
            .filter_map(|(graph_id, driver)| GraphDriverReport::of(graph_id, driver))
            .collect::<Vec<_>>();
        reports.sort_unstable_by(|left, right| left.graph_id.cmp(&right.graph_id));

        reports
    }

    /// The executions of `graph_id` whose settlement is not stored yet, by
    /// its retained executor, live or not: a paused driver's settlements
    /// still finish.
    pub(super) fn settling_executions(&self, graph_id: &str) -> Vec<GraphExecutionRef> {
        self.graph_drivers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(graph_id)
            .map_or_else(Vec::new, |driver| driver.executor.unsettled_executions())
    }

    /// The executions of every graph whose settlement is not stored yet,
    /// as [`Self::settling_executions`] gives them for one graph.
    pub(super) fn all_settling_executions(&self) -> Vec<GraphExecutionRef> {
        self.graph_drivers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .flat_map(|driver| driver.executor.unsettled_executions())
            .collect()
    }

    /// Reports what the live driver of `graph_id` adds to its persisted
    /// progress, or nothing when no live driver runs it.
    fn live_graph_driver_report(&self, graph_id: &str) -> Option<GraphDriverReport> {
        self.graph_drivers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(graph_id)
            .and_then(|driver| GraphDriverReport::of(graph_id, driver))
    }

    /// Whether automatic review of `session_id` waits for a graph: a live
    /// driver dispatches a graph that does the session's own work, and that
    /// graph can still finish. The review then covers the finished graph
    /// instead of a diff between two nodes.
    ///
    /// A paused graph has no live driver, and a graph that failed or whose
    /// pending node spent its budget cannot finish until the user retries or
    /// cancels it. Neither holds a review, so work the user continues outside
    /// them is still reviewed.
    pub(super) async fn graph_holds_automatic_review(&self, session_id: &str) -> bool {
        for graph_id in self.live_session_work_graphs(session_id) {
            let progress = self.execution_graph_progress(&graph_id).await;
            crate::diag!(
                "graph_holds session={session_id} graph={graph_id} status={:?} nodes={:?}",
                progress
                    .as_ref()
                    .ok()
                    .and_then(|progress| progress.as_ref().map(|progress| progress.status)),
                progress
                    .as_ref()
                    .ok()
                    .and_then(|progress| progress.as_ref().map(|progress| progress
                        .nodes
                        .iter()
                        .map(|node| format!(
                            "{}:{:?}:{:?}",
                            node.node_id, node.status, node.blocked
                        ))
                        .collect::<Vec<_>>()))
            );
            let can_finish =
                progress.is_ok_and(|progress| progress.as_ref().is_some_and(can_still_finish));
            crate::diag!("graph_holds session={session_id} graph={graph_id} holds={can_finish}");
            if can_finish {
                return true;
            }
        }
        crate::diag!("graph_holds session={session_id} holds=false");

        false
    }

    /// Projects persisted graph progress with the live driver's state: nodes
    /// it is still settling stay running, pending nodes report spent budgets
    /// and the shared resource they wait for, and a graph without a live
    /// driver is paused. The store asks for a writer slot only once every
    /// dependency, Env, and existing-execution check passed, so a resource
    /// wait is projected only onto a pending node that waits for no
    /// dependency.
    ///
    /// A run turns terminal before its settlement stores the graph response,
    /// so the persisted projection alone reads a settling node as failed. Only
    /// a settlement no live executor owns, such as one interrupted by a
    /// restart or one that failed to store, remains failed.
    pub(super) async fn execution_graph_progress(
        &self,
        graph_id: &str,
    ) -> Result<Option<ExecutionGraphProgress>, ag_session::SessionError> {
        // Sampled before the read, so the read reflects the settlement of any
        // execution missing from the sample.
        let unsettled = self
            .live_graph_driver_report(graph_id)
            .map(|report| report.unsettled_executions);
        let Some(mut progress) = self
            .db()
            .graphs()
            .progress(graph_id)
            .await
            .map_err(|error| ag_session::SessionError::Operation(error.to_string()))?
        else {
            return Ok(None);
        };
        let driver = self.live_graph_driver_report(graph_id);
        if let Some(unsettled) = &unsettled {
            project_unsettled_nodes_running(&mut progress, unsettled);
        }
        for node in &mut progress.nodes {
            if node.status != GraphNodeStatus::Pending {
                continue;
            }
            if let Some(driver) = &driver {
                if let Some(id) = driver.exhausted_budget(&node.node_id) {
                    node.blocked
                        .push(GraphBlockedReason::BudgetExhausted(id.to_string()));
                }
                let waits_for_dependency = node
                    .blocked
                    .iter()
                    .any(|reason| matches!(reason, GraphBlockedReason::Dependency { .. }));
                if let Some(wait) = driver.resource_wait(&node.node_id)
                    && !waits_for_dependency
                {
                    node.blocked.push(wait.clone());
                }
            } else {
                node.blocked.push(GraphBlockedReason::ResumeRequired);
            }
        }
        if matches!(
            progress.status,
            ExecutionGraphStatus::Running | ExecutionGraphStatus::Blocked
        ) {
            if driver.is_none() {
                progress.status = ExecutionGraphStatus::Paused;
            } else if progress.nodes.iter().all(|node| {
                // A writer slot frees on its own, as dispatch capacity does.
                node.status != GraphNodeStatus::Pending
                    || node.blocked.iter().any(|reason| {
                        !matches!(
                            reason,
                            GraphBlockedReason::AwaitingDispatch
                                | GraphBlockedReason::WriterCapacity { .. }
                        )
                    })
            }) && !progress.nodes.iter().any(|node| {
                matches!(
                    node.status,
                    GraphNodeStatus::Queued | GraphNodeStatus::Running
                )
            }) {
                progress.status = ExecutionGraphStatus::Blocked;
            }
        }

        Ok(Some(progress))
    }

    /// Whether `graph` ran before provider-call spending was recorded, as
    /// [`ran_before_spending_ledger`] decides from its stored limits.
    pub(super) async fn predates_spending_ledger(
        &self,
        graph: &ExecutionGraph,
    ) -> Result<bool, ag_session::SessionError> {
        let limits = self
            .db()
            .graphs()
            .budget_limits(&graph.id)
            .await
            .map_err(|error| ag_session::SessionError::Operation(error.to_string()))?;

        Ok(ran_before_spending_ledger(graph, &limits))
    }
}

impl App {
    pub(super) async fn cancel_api_execution_graph(
        &mut self,
        request: GraphControlRequest,
    ) -> Result<(), ag_session::SessionError> {
        self.services
            .db()
            .graphs()
            .cancel(&request)
            .await
            .map_err(|error| ag_session::SessionError::Operation(error.to_string()))?;
        if let Some(driver) = self
            .services
            .graph_drivers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&request.graph_id)
        {
            driver.cancellation.cancel();
        }
        self.services.wake_graphs();
        // A graph no driver runs settles nothing, so its session looks again.
        let cancelled = self
            .services
            .execution_graph_progress(&request.graph_id)
            .await?
            .ok_or(ag_session::SessionError::Operation(
                "Graph no longer exists".to_string(),
            ))?;
        self.look_again(&cancelled.session_id);

        Ok(())
    }

    /// Records the withdrawal of a node that never started, with its
    /// unstarted dependents, then wakes the graph's driver, which completes
    /// the graph once nothing else is left to run. The revision does not
    /// change, so a retained driver keeps its graph. The session's
    /// settlement events are reconciled here too, so a graph without a live
    /// driver that the withdrawal completed records it.
    ///
    /// An output whose only waiting dependents went with the withdrawal no
    /// longer awaits approval, so the chat says a reply now reaches the
    /// session instead.
    pub(super) async fn withdraw_api_execution_graph_node(
        &mut self,
        request: ag_session::WithdrawGraphNodeRequest,
    ) -> Result<(), ag_session::SessionError> {
        let graph_id = &request.graph.graph_id;
        let progress = self.graph_node_control_progress(graph_id).await?;
        let awaited = Self::awaited_producers(&progress);
        // A withdrawn node never started, so it holds no work to discard.
        self.services
            .db()
            .graphs()
            .withdraw_node(&request)
            .await
            .map_err(|error| ag_session::SessionError::Operation(error.to_string()))?;
        self.services.wake_graphs();
        let still_awaited = self
            .services
            .execution_graph_progress(graph_id)
            .await?
            .map_or_default(|progress| Self::awaited_producers(&progress));
        let released = awaited.difference(&still_awaited).collect::<Vec<_>>();
        if let Some((_, transcript)) = self.reply_session_handles(&progress.session_id) {
            if !released.is_empty() {
                let graph_name = self
                    .services
                    .graph_name(&progress.session_id, graph_id)
                    .await;
                for node_id in released {
                    SessionTaskService::append_workflow_notice(
                        &transcript,
                        self.services.db(),
                        &self.services.event_sender(),
                        &self.services.session_update_versions(),
                        &progress.session_id,
                        &withdrawn_approval_notice(&graph_name, node_id),
                    )
                    .await;
                }
            }
            // A graph whose driver is not live completes here.
            self.services
                .record_orchestration_events(&progress.session_id, graph_id, &transcript)
                .await;
        }
        self.look_again(&progress.session_id);

        Ok(())
    }

    /// Records cancellation of one node's running execution, then interrupts
    /// its task turn. The worker settles it as canceled and releases its
    /// leases; the graph's other nodes keep running.
    pub(super) async fn cancel_api_execution_graph_node(
        &mut self,
        request: ag_session::CancelGraphNodeRequest,
    ) -> Result<(), ag_session::SessionError> {
        self.graph_node_control_progress(&request.graph.graph_id)
            .await?;
        let flagged = self
            .services
            .db()
            .graphs()
            .cancel_node(&request)
            .await
            .map_err(|error| ag_session::SessionError::Operation(error.to_string()))?;
        // A redelivery finds the operation flagged and its turn interrupted.
        if let Some(operation_id) = flagged {
            self.sessions.cancel_agent_task_attempt(&operation_id);
        }
        // Once the canceled node settles, its driver's pass reconciles the
        // session's worktrees: a canceled owner's worktree goes with its
        // uncommitted changes, as the confirmation says, unless it holds
        // commits or unstarted nodes still need it.
        self.services.wake_graphs();

        Ok(())
    }

    /// Discards the worktree of a parked standalone node, as the terminal
    /// inspector's `d` asks: its directory, its branch, and, only when the
    /// user confirmed it, the commits on that branch. Refused while unstarted
    /// nodes still need the worktree; the chat reports the removal.
    /// Starts discarding the worktree of a parked standalone node, as the
    /// terminal inspector's `d` asks, once its graph still shows the node
    /// owning it; the session's chat reports the outcome.
    pub(super) async fn discard_api_task_worktree(
        &mut self,
        request: DiscardTaskWorktreeRequest,
    ) -> Result<(), ag_session::SessionError> {
        let progress = self
            .graph_node_control_progress(&request.graph.graph_id)
            .await?;
        let check = SessionManager::discard_check(&self.services, &progress, &request)
            .await
            .map_err(|error| ag_session::SessionError::Operation(error.to_string()))?;
        let transcript = self
            .reply_session_handles(&progress.session_id)
            .map(|(_, transcript)| transcript);
        SessionManager::spawn_task_worktree_discard(
            &self.services,
            progress.session_id.clone(),
            (request, check),
            transcript,
        );

        Ok(())
    }

    /// Reads the progress of a graph whose nodes a caller withdraws or
    /// cancels, refusing a missing graph and a focused review, which only
    /// its review workflow drives.
    async fn graph_node_control_progress(
        &self,
        graph_id: &str,
    ) -> Result<ExecutionGraphProgress, ag_session::SessionError> {
        let invalid = ag_session::SessionError::Operation;
        let graph = self
            .services
            .db()
            .graphs()
            .load_graph(graph_id, None)
            .await
            .map_err(|error| invalid(error.to_string()))?;
        let progress = self.services.execution_graph_progress(graph_id).await?;

        match (graph, progress) {
            (Some(graph), _) if is_focused_review_graph(&graph) => Err(invalid(
                "Focused-review graphs follow their review; regenerate the review instead".into(),
            )),
            (Some(_), Some(progress)) => Ok(progress),
            _ => Err(invalid("Graph does not exist".into())),
        }
    }

    /// Producers whose validated output a pending dependent waits for the
    /// user to accept.
    fn awaited_producers(progress: &ExecutionGraphProgress) -> BTreeSet<String> {
        outputs_awaiting_acceptance(progress)
            .into_iter()
            .map(|(producer, _)| producer.node_id.clone())
            .collect()
    }

    pub(super) async fn resume_api_execution_graph(
        &mut self,
        request: ResumeExecutionGraphRequest,
    ) -> Result<(), ag_session::SessionError> {
        let graph = self
            .services
            .db()
            .graphs()
            .load_graph(&request.graph.graph_id, None)
            .await
            .map_err(|error| ag_session::SessionError::Operation(error.to_string()))?
            .filter(|graph| graph.revision == request.graph.revision)
            .ok_or_else(|| ag_session::SessionError::Operation("Missing or stale graph".into()))?;
        // Limits were fixed at first launch; the executor resumes from the
        // credit left after recorded spending.
        let provider_call_limits = self
            .services
            .db()
            .graphs()
            .budget_limits(&graph.id)
            .await
            .map_err(|error| ag_session::SessionError::Operation(error.to_string()))?;
        if ran_before_spending_ledger(&graph, &provider_call_limits) {
            return Err(ag_session::SessionError::Operation(
                "This graph ran before provider-call spending was recorded; cancel it and start a \
                 new one"
                    .into(),
            ));
        }
        self.start_api_execution_graph(StartExecutionGraphRequest {
            graph,
            provider_call_limits,
        })
        .await
    }

    /// Records an explicit budget extension, then adds its calls to a
    /// retained driver's live budget and wakes dispatch. Recording comes
    /// first, so spending charged against the new calls stays within the
    /// stored limit; a graph without a driver picks the credit up when it is
    /// resumed. A redelivered extension adds nothing.
    pub(super) async fn extend_api_execution_graph_budget(
        &mut self,
        request: ag_session::ExtendGraphBudgetRequest,
    ) -> Result<(), ag_session::SessionError> {
        let invalid = ag_session::SessionError::Operation;
        let status = self
            .services
            .db()
            .graphs()
            .progress(&request.graph.graph_id)
            .await
            .map_err(|error| invalid(error.to_string()))?
            .ok_or_else(|| invalid("Graph is missing".into()))?
            .status;
        if status == ExecutionGraphStatus::Completed {
            return Err(invalid(
                "Completed graphs need no more provider calls".into(),
            ));
        }
        let is_recorded = self
            .services
            .db()
            .graphs()
            .extend_budget(&request)
            .await
            .map_err(|error| invalid(error.to_string()))?;
        if is_recorded {
            self.services.add_live_budget_calls(
                &request.graph.graph_id,
                &request.budget_id,
                request.additional_calls,
            );
        } else {
            self.services.wake_graphs();
        }

        Ok(())
    }

    pub(super) async fn continue_api_execution_graph_node(
        &mut self,
        request: ContinueGraphNodeRequest,
    ) -> Result<(), ag_session::SessionError> {
        self.services
            .db()
            .graphs()
            .continue_node(&request)
            .await
            .map_err(|error| ag_session::SessionError::Operation(error.to_string()))?;
        // Durable intent survives restart. Dispatch only wakes an explicitly
        // launched driver; recording a retry cannot recreate budgets on its
        // own.
        self.services.wake_graphs();

        Ok(())
    }

    /// Runs the nodes an approved expansion appended to `graph`, its new
    /// current revision. A retained driver adopts the revision and is woken,
    /// and a stopped one is resumed from its recorded credit, because the
    /// approval asked for the added nodes to run.
    pub(super) async fn continue_expanded_graph(
        &mut self,
        graph: &ExecutionGraph,
    ) -> Result<(), ag_session::SessionError> {
        if let Some(driver) = self
            .services
            .graph_drivers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(&graph.id)
        {
            driver.request.graph = graph.clone();
        }
        self.resume_api_execution_graph(ResumeExecutionGraphRequest {
            graph: GraphControlRequest {
                graph_id: graph.id.clone(),
                revision: graph.revision,
            },
        })
        .await?;
        self.services.wake_graphs();

        Ok(())
    }

    pub(super) async fn start_api_execution_graph(
        &mut self,
        request: StartExecutionGraphRequest,
    ) -> Result<(), ag_session::SessionError> {
        let invalid = ag_session::SessionError::Operation;
        self.validate_proposal_launch(&request).await?;
        request
            .graph
            .validate()
            .map_err(|error| invalid(error.to_string()))?;
        if self
            .services
            .db()
            .graphs()
            .progress(&request.graph.id)
            .await
            .map_err(|error| invalid(error.to_string()))?
            .is_some_and(|progress| progress.status == ExecutionGraphStatus::Cancelled)
        {
            return Err(invalid("Canceled graphs cannot be resumed".into()));
        }
        self.sessions
            .sync_session_from_handle(&request.graph.session_id);
        let (session, handles) = self
            .sessions
            .session_and_handles_or_err(&request.graph.session_id)
            .map_err(|error| invalid(error.to_string()))?;
        if !matches!(
            session.status,
            Status::Draft
                | Status::Review
                | Status::AgentReview
                | Status::Watching
                | Status::InProgress
        ) || session.is_draft_session()
        {
            return Err(invalid(
                "Graph execution requires a prepared, active session".into(),
            ));
        }
        let status = Arc::clone(&handles.status);
        let transcript = Arc::clone(&handles.transcript);
        let cancellation = CancellationToken::new();
        let runner = Arc::new(SessionGraphRunner {
            cancellation: cancellation.clone(),
            runtime: self.sessions.handle(),
            utility: GraphUtilityRunner::new(self.services.graph_run_worker()),
        });
        runner.validate_launch(&request)?;
        let previous = {
            let drivers = self
                .services
                .graph_drivers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(driver) = drivers.get(&request.graph.id) {
                if driver.request != request {
                    return Err(invalid(
                        "Active graph launch has different inputs or budgets".into(),
                    ));
                }

                Some((
                    driver.cancellation.clone(),
                    driver.executor.clone(),
                    driver.leases.clone(),
                    driver.running.clone(),
                ))
            } else {
                None
            }
        };
        let leases = previous
            .as_ref()
            .map_or_else(GraphNodeLeases::default, |(_, _, leases, _)| leases.clone());
        let environments = SessionEnvs::resolver(
            self.services.clone(),
            (session.id.clone(), session.folder.clone()),
            leases.clone(),
            Arc::clone(&status),
            Arc::clone(&transcript),
        );
        let session = GraphDriverSession {
            disk_rescan: disk_rescan_every(DISK_WAIT_RESCAN),
            environments,
            leases,
            transcript,
        };
        if let Some((cancellation, executor, _, running)) = previous {
            self.services.spawn_graph_driver_task(
                request.graph,
                cancellation,
                executor,
                running,
                session,
            );

            return Ok(());
        }
        self.services
            .launch_graph_driver(request, cancellation, runner, status, session)
            .await
    }

    /// Acknowledges handoff only after the serial mailbox owns its completion.
    pub(super) async fn enqueue_graph_node(
        &mut self,
        request: GraphRunRequest,
        cancellation: CancellationToken,
        admitted_tx: tokio::sync::oneshot::Sender<()>,
        response_tx: tokio::sync::oneshot::Sender<Result<String, OneShotError>>,
    ) {
        self.sessions
            .enqueue_claimed_graph_task(&self.services, request, cancellation, response_tx)
            .await;
        let _ = admitted_tx.send(());
    }

    pub(super) async fn accept_api_execution_graph_result(
        &mut self,
        reference: GraphResultRef,
        initiator: CommandInitiator,
    ) -> Result<(), ag_session::SessionError> {
        // The evidence says whether the session's orchestrator accepted the
        // output for the user's message rather than the user directly.
        let actor = if initiator == CommandInitiator::Orchestrator {
            crate::app::orchestrator::ORCHESTRATOR_ACTOR
        } else {
            "session-api"
        };
        // The store accepts outputs produced under the current revision or
        // an earlier one that only expansions followed.
        self.services
            .db()
            .graphs()
            .accept_result(
                &reference,
                &GraphEvidence {
                    actor: actor.into(),
                    reason: "Explicit acceptance of exact graph output".into(),
                },
            )
            .await
            .map_err(|error| ag_session::SessionError::Operation(error.to_string()))?;
        self.services.wake_graphs();

        Ok(())
    }
}

impl AppServices {
    /// Adds `calls` recorded for `budget_id` of `graph_id` to its retained
    /// driver's live budget, then wakes dispatch; a graph without a driver
    /// picks the credit up when it is resumed.
    pub(crate) fn add_live_budget_calls(&self, graph_id: &str, budget_id: &str, calls: usize) {
        if let Some(driver) = self
            .graph_drivers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(graph_id)
        {
            driver.executor.extend_provider_calls(budget_id, calls);
        }
        self.wake_graphs();
    }

    /// Wakes resource-blocked graphs after a detached utility settles.
    ///
    /// Active session utilities hold `agent_run` rows that block graph Env
    /// claims, so their completion must wake drivers like a released lease.
    pub(super) fn graph_waking_run_client(
        &self,
        client: Arc<dyn ag_worker::RunClient>,
    ) -> Arc<dyn ag_worker::RunClient> {
        Arc::new(GraphWakeClient {
            client,
            wake: self.graph_wake.clone(),
        })
    }

    /// Saves the launch and opens its ledgered budgets from the credit the
    /// store has left.
    ///
    /// # Errors
    /// Rejects the launch when it cannot be saved, and while a stopped driver
    /// of the same graph still holds spending the store has not recorded,
    /// because the stored credit would hand those calls back.
    async fn launch_graph_budgets(
        &self,
        request: &StartExecutionGraphRequest,
    ) -> Result<HashMap<String, ProviderCallBudget>, ag_session::SessionError> {
        let graph_id = &request.graph.id;
        if self.graph_budget_writers.has_unrecorded_spending(graph_id) {
            return Err(ag_session::SessionError::Operation(
                "Earlier provider-call spending for this graph is not recorded yet; resume it \
                 again shortly"
                    .into(),
            ));
        }
        let remaining = self
            .db()
            .graphs()
            .launch_graph(&request.graph, &request.provider_call_limits)
            .await
            .map_err(|error| ag_session::SessionError::Operation(error.to_string()))?;

        Ok(remaining
            .into_iter()
            .map(|(id, calls)| {
                let budget = GraphBudgetLedger::budget(self, graph_id, &id, calls);

                (id, budget)
            })
            .collect())
    }

    /// Opens a first launch's budgets and starts its driver, whose running
    /// nodes hold the session `status` in `InProgress`.
    async fn launch_graph_driver(
        &self,
        request: StartExecutionGraphRequest,
        cancellation: CancellationToken,
        runner: Arc<dyn GraphNodeRunner>,
        status: Arc<Mutex<Status>>,
        session: GraphDriverSession,
    ) -> Result<(), ag_session::SessionError> {
        let budgets = self.launch_graph_budgets(&request).await?;
        let work_hold = self.work_hold();
        let executor = GraphExecutor::new(
            self.db().graph_dispatch(),
            Arc::new(self.graph_resources.with_budgets(budgets)),
            Arc::new(SessionStatusGraphRunner {
                leases: session.leases.clone(),
                runner,
                services: self.clone(),
                session_id: request.graph.session_id.clone(),
                status,
            }),
        )
        // A restart waiting for running work holds new nodes of a running
        // pass too; its nodes already running settle.
        .with_admission_hold(move || work_hold.is_held());
        self.spawn_graph_driver(request, cancellation, executor, session);

        Ok(())
    }

    /// Retains a launch's executor and budgets across dispatch exits. Only an
    /// explicit relaunch restarts a stopped driver.
    fn spawn_graph_driver(
        &self,
        request: StartExecutionGraphRequest,
        cancellation: CancellationToken,
        executor: GraphExecutor,
        session: GraphDriverSession,
    ) {
        let services = self.clone();
        let graph = request.graph.clone();
        let executor = Arc::new(executor);
        let running = Arc::new(AtomicBool::new(false));
        self.graph_drivers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                graph.id.clone(),
                GraphDriver {
                    cancellation: cancellation.clone(),
                    executor: executor.clone(),
                    is_session_work: true,
                    leases: session.leases.clone(),
                    request,
                    running: running.clone(),
                },
            );
        services.spawn_graph_driver_task(graph, cancellation, executor, running, session);
    }

    fn spawn_graph_driver_task(
        &self,
        graph: ExecutionGraph,
        cancellation: CancellationToken,
        executor: Arc<GraphExecutor>,
        running: Arc<AtomicBool>,
        session: GraphDriverSession,
    ) {
        if running.swap(true, Ordering::AcqRel) {
            return;
        }
        // However the driver stops, even aborted or panicking, it waits for
        // no writer slot, so the next queued session takes the one it held.
        let queue = Arc::clone(&executor);
        let activity =
            GraphDriverActivity::new(running, Box::new(move || queue.leave_writer_queue()));
        let services = self.clone();
        self.track_cleanup_task(spawn::spawn_detached(async move {
            // What settled before the app last quit, mid-pass or not.
            services
                .record_orchestration_events(&graph.session_id, &graph.id, &session.transcript)
                .await;
            drive_until_settled(
                || {
                    services.drive_graph(&graph, &cancellation, &executor, &session, || {
                        services.graph_session_permission(graph.session_id.as_str())
                    })
                },
                || activity.keeps_driving(&services, &graph.id, &cancellation),
            )
            .await;
            // The stopped driver no longer holds the session's automatic
            // review; the update lets the reducer start a deferred one.
            drop(activity);
            // A canceled graph leaves its nodes' worktrees behind.
            services.reconcile_graph_worktrees(&graph);
            SessionTaskService::emit_session_updated(
                &services.event_sender(),
                &services.session_update_versions(),
                &graph.session_id,
            );
        }));
    }

    /// Separates readiness reads from wake coordination while retaining one
    /// driver loop for production persistence and scripted host boundaries.
    /// Returns whether it stopped because the stored graph completed or was
    /// canceled.
    async fn drive_graph<F, P>(
        &self,
        graph: &ExecutionGraph,
        cancellation: &CancellationToken,
        executor: &GraphExecutor,
        session: &GraphDriverSession,
        mut load_permission: F,
    ) -> bool
    where
        F: FnMut() -> P,
        P: Future<Output = Option<PermissionMode>>,
    {
        let mut wake = self.graph_wake.subscribe();
        let mut releases = self.graph_resources.subscribe_releases();
        let mut disk = DiskWait::default();
        loop {
            wake.borrow_and_update();
            releases.borrow_and_update();
            if cancellation.is_cancelled() {
                return false;
            }
            // A restart waiting for running work holds new passes; reopening
            // the gate wakes the driver.
            let current_permission = if self.work_hold().is_held() {
                None
            } else {
                load_permission().await
            };
            let Some(permission) = current_permission else {
                // A parked driver scans again only after outside input, so it
                // holds no place in the writer queue meanwhile.
                executor.leave_writer_queue();
                tokio::select! {
                    () = cancellation.cancelled() => return false,
                    changed = wake.changed() => if changed.is_err() { return false; },
                }
                continue;
            };
            let pass = ag_worker::in_scope(
                ag_worker::RunScope {
                    cancellation: Some(cancellation.clone()),
                    session_id: Some(graph.session_id.to_string()),
                    parent_id: Some(graph.id.clone()),
                    usage_purpose: Some(ag_contracts::UsagePurpose::GraphDriver),
                    ..ag_worker::RunScope::default()
                },
                executor.run_ready_pass(
                    &graph.id,
                    graph.revision,
                    &session.environments,
                    permission,
                ),
            );
            let mut follow = PassFollow::default();
            let ag_worker::GraphPass { receipts, result } = self
                .run_pass(
                    graph,
                    executor,
                    session,
                    (&mut wake, &mut disk, &mut follow),
                    pass,
                )
                .await;
            match self
                .settle_pass(graph, executor, session, &follow, (receipts, result))
                .await
            {
                PassOutcome::Stop => return false,
                PassOutcome::PassAgain => continue,
                PassOutcome::Settled => {}
            }
            // Dispatch can be idle at an acceptance or clarification gate;
            // only a persisted complete projection proves completion.
            if self
                .db()
                .graphs()
                .progress(&graph.id)
                .await
                .ok()
                .flatten()
                .is_some_and(|progress| {
                    matches!(
                        progress.status,
                        ExecutionGraphStatus::Completed | ExecutionGraphStatus::Cancelled
                    )
                })
            {
                return true;
            }
            self.track_disk_wait(executor, graph, session, (&mut disk, false));
            tokio::select! {
                biased;
                () = cancellation.cancelled() => return false,
                changed = wake.changed() => if changed.is_err() { return false; },
                changed = releases.changed() => if changed.is_err() { return false; },
                () = executor.capacity_released() => {},
                () = executor.environment_released() => {},
                // Nothing signals space another program frees.
                () = Self::disk_rescan_due(&mut disk) => {},
            }
        }
    }

    /// Says once in the chat of `graph`'s session, from a tracked task beside
    /// any running pass, that a node of `executor` started waiting for disk
    /// space, which `waited` says it already did, and returns whether one
    /// waits. Nothing is freed on its own: the notice says where to free
    /// space, and its update releases the automatic review hold.
    fn announce_disk_wait(
        &self,
        executor: &GraphExecutor,
        graph: &ExecutionGraph,
        session: &GraphDriverSession,
        waited: bool,
    ) -> bool {
        let disk_wait = executor
            .resource_waits()
            .into_iter()
            .find_map(|(node_id, reason)| match reason {
                GraphBlockedReason::DiskSpace {
                    free,
                    needed,
                    unmeasured,
                } => Some((node_id, free, needed, unmeasured)),
                _ => None,
            });
        let waits = disk_wait.is_some();
        if let Some((node_id, free, needed, unmeasured)) = disk_wait.filter(|_| !waited) {
            let notice = TranscriptNotice::Worktree.format(format!(
                "Node {node_id} waits for disk space ({} free, {} needed{}); press f in this \
                 session's graph view (w) to see which ignored directories you can free",
                format_gib(free),
                format_gib(needed),
                crate::presentation::execution_graph::unmeasured_note(unmeasured)
            ));
            let services = self.clone();
            let session_id = graph.session_id.clone();
            let transcript = Arc::clone(&session.transcript);
            self.track_cleanup_task(spawn::spawn_detached(async move {
                SessionTaskService::append_workflow_notice(
                    &transcript,
                    services.db(),
                    &services.event_sender(),
                    &services.session_update_versions(),
                    &session_id,
                    &notice,
                )
                .await;
            }));
        }

        waits
    }

    /// Settles a dispatch pass of `graph` that ended with `receipts` and
    /// `result`: finishes its status leases, announces outputs awaiting
    /// approval that `follow` did not announce yet, also after a failure,
    /// and tidies the session's worktrees after admitted work.
    async fn settle_pass(
        &self,
        graph: &ExecutionGraph,
        executor: &GraphExecutor,
        session: &GraphDriverSession,
        follow: &PassFollow,
        (receipts, result): (Vec<GraphExecutionRecord>, Result<(), OneShotError>),
    ) -> PassOutcome {
        // The pass settled every node it admitted; a node that becomes
        // ready later takes a new lease when it starts.
        session.leases.finish(self).await;
        // Also after a failure, a node that succeeded in the pass may leave
        // an output waiting for approval.
        let unannounced = follow.unannounced(&receipts);
        let unsettled = executor.unsettled_executions();
        self.announce_outputs_awaiting_acceptance(
            graph,
            (&unannounced, &unsettled),
            &session.transcript,
        )
        .await;
        // Whether the pass succeeded or failed, from what it stored.
        self.record_orchestration_events(&graph.session_id, &graph.id, &session.transcript)
            .await;
        match result {
            Ok(()) if !receipts.is_empty() => {
                self.reconcile_graph_worktrees(graph);
                self.tidy_graph_space(graph);
                self.check_graph_node_publishing(graph);
                // Settlement stores results after the worker's own status
                // updates; refresh session views that project them.
                SessionTaskService::emit_session_updated(
                    &self.event_sender(),
                    &self.session_update_versions(),
                    &graph.session_id,
                );
                self.wake_graphs();

                PassOutcome::Settled
            }
            Ok(()) => PassOutcome::Settled,
            Err(error) => {
                tracing::warn!(graph_id = graph.id, %error, "Graph dispatch failed");
                if !self.keeps_driving_after_failed_pass(graph).await {
                    return PassOutcome::Stop;
                }
                // A failed pass ignores rescans it was asked for, and the
                // driver consumed their wakes: pass again.
                if follow.forwarded {
                    return PassOutcome::PassAgain;
                }

                PassOutcome::Settled
            }
        }
    }

    /// Settles a dispatch pass that failed: reconciles the session's task
    /// worktrees, which a failed creation leaves, and returns whether the
    /// driver keeps waiting, which it does once any node executed.
    async fn keeps_driving_after_failed_pass(&self, graph: &ExecutionGraph) -> bool {
        self.reconcile_graph_worktrees(graph);
        // Keep the driver subscribed for explicit retry intent. Existing
        // receipts still prevent automatic node replay.
        let has_execution = self
            .db()
            .graphs()
            .progress(&graph.id)
            .await
            .ok()
            .flatten()
            .is_some_and(|progress| {
                progress
                    .nodes
                    .iter()
                    .any(|node| !node.executions.is_empty())
            });
        if has_execution {
            // A failed graph no longer holds the session's automatic
            // review; the update lets the reducer start a deferred one.
            SessionTaskService::emit_session_updated(
                &self.event_sender(),
                &self.session_update_versions(),
                &graph.session_id,
            );
        }

        has_execution
    }

    /// Reconciles the task worktrees of `graph`'s session in a tracked
    /// background task once nodes of `graph` settled or it stopped, so a
    /// canceled, withdrawn, or failed owner, or a failed creation, frees
    /// its place. Graphs without task worktrees need none.
    fn reconcile_graph_worktrees(&self, graph: &ExecutionGraph) {
        if !graph
            .nodes
            .iter()
            .any(|node| matches!(node.env_id, EnvId::TaskWorktree(_)))
        {
            return;
        }
        let services = self.clone();
        let session_id = graph.session_id.to_string();
        self.track_cleanup_task(spawn::spawn_detached(async move {
            SessionManager::reconcile_task_worktrees(&services, &session_id, false).await;
        }));
    }

    /// Tidies what the nodes of `graph` that just settled left on disk, in a
    /// tracked background task: the harness directories of attempts a later
    /// attempt superseded go, and the session's worktrees are measured
    /// again.
    fn tidy_graph_space(&self, graph: &ExecutionGraph) {
        let services = self.clone();
        let session_id = graph.session_id.to_string();
        let graph_id = graph.id.clone();
        let measures = graph
            .nodes
            .iter()
            .any(|node| matches!(node.env_id, EnvId::TaskWorktree(_)));
        self.track_cleanup_task(spawn::spawn_detached(async move {
            SessionManager::remove_superseded_attempt_directories(
                &services,
                &session_id,
                &graph_id,
            )
            .await;
            if measures {
                SessionManager::measure_task_worktrees(&services, &session_id);
            }
        }));
    }

    /// Runs `executor`'s dispatch `pass` of `graph`, which lasts as long as
    /// its longest turn, and meanwhile follows the changes it cannot observe
    /// itself. A pass starts nodes as others settle until nothing more is
    /// ready, and its own update follows only its end, so the session's
    /// views are refreshed whenever a graph node settles, or remote devices
    /// would see none of the settlements before it. Each gate change on
    /// `wake`, such as a freed worktree or an accepted output, and each tick
    /// of the disk rescan timer asks the running call for one scan. After
    /// each scan of the call, `disk` tells the session once of a disk wait
    /// and keeps the timer armed while one lasts. When a node of the call
    /// settles, which `follow` tells, the driver reconciles and tidies the
    /// session's worktrees and announces an output that waits for approval
    /// at once, not after the call's longest turn.
    async fn run_pass<Output>(
        &self,
        graph: &ExecutionGraph,
        executor: &GraphExecutor,
        session: &GraphDriverSession,
        (wake, disk, follow): (
            &mut tokio::sync::watch::Receiver<u64>,
            &mut DiskWait,
            &mut PassFollow,
        ),
        pass: impl Future<Output = Output>,
    ) -> Output {
        let mut settlements = self.graph_resources.subscribe_releases();
        let mut scans = executor.subscribe_scans();
        tokio::pin!(pass);
        loop {
            let event = tokio::select! {
                biased;
                output = &mut pass => return output,
                Ok(()) = settlements.changed() => {
                    SessionTaskService::emit_session_updated(
                        &self.event_sender(),
                        &self.session_update_versions(),
                        &graph.session_id,
                    );

                    PassEvent::Settled
                }
                Ok(()) = scans.changed() => PassEvent::Scanned,
                // A closed wake channel only disables this branch.
                Ok(()) = wake.changed() => {
                    executor.rescan();
                    follow.forwarded = true;

                    PassEvent::Forwarded
                }
                () = Self::disk_rescan_due(disk) => {
                    executor.rescan();
                    follow.forwarded = true;

                    PassEvent::Forwarded
                }
            };
            match event {
                PassEvent::Scanned => {
                    follow.observe(executor);
                    self.track_disk_wait(executor, graph, session, (disk, true));
                }
                PassEvent::Settled => {
                    let settled = follow.settled(executor);
                    if !settled.is_empty() {
                        // What waits for a node to settle does not wait for
                        // the call's longest turn. It runs beside the pass,
                        // which may hold a storage connection meanwhile.
                        self.reconcile_graph_worktrees(graph);
                        self.tidy_graph_space(graph);
                        // Sampled before the progress read, so a node still
                        // settling reads as running.
                        let unsettled = executor.unsettled_executions();
                        let services = self.clone();
                        let graph = graph.clone();
                        let transcript = Arc::clone(&session.transcript);
                        self.track_cleanup_task(spawn::spawn_detached(async move {
                            services
                                .announce_outputs_awaiting_acceptance(
                                    &graph,
                                    (&settled, &unsettled),
                                    &transcript,
                                )
                                .await;
                            services
                                .record_orchestration_events(
                                    &graph.session_id,
                                    &graph.id,
                                    &transcript,
                                )
                                .await;
                        }));
                    }
                }
                PassEvent::Forwarded => {}
            }
        }
    }

    /// Tells `graph`'s session once that a node of `executor` waits for
    /// disk space, and keeps `disk`'s rescan timer armed exactly while one
    /// does, from the moment the wait began. A wait episode ends only
    /// between passes: within one, a scan that finds no disk wait, such as
    /// one that refused the node a budget first, does not let a later scan
    /// announce it again.
    fn track_disk_wait(
        &self,
        executor: &GraphExecutor,
        graph: &ExecutionGraph,
        session: &GraphDriverSession,
        (disk, within_pass): (&mut DiskWait, bool),
    ) {
        let waits = self.announce_disk_wait(executor, graph, session, disk.waited);
        disk.waited = waits || (within_pass && disk.waited);
        if !waits {
            disk.timer = None;
        } else if disk.timer.is_none() {
            disk.timer = Some((session.disk_rescan)());
        }
    }

    /// Resolves when `disk`'s rescan timer fires, which disarms it, and
    /// never while none is armed.
    async fn disk_rescan_due(disk: &mut DiskWait) {
        match disk.timer.as_mut() {
            Some(timer) => {
                timer.await;
                disk.timer = None;
            }
            None => std::future::pending().await,
        }
    }

    /// Tells the user in chat when a settled execution leaves its output
    /// waiting for their approval, showing that output with the reply
    /// guidance the sidebar gives.
    ///
    /// Only outputs of executions in `receipts` are announced, so restarting
    /// a driver never repeats an earlier notice.
    async fn announce_outputs_awaiting_acceptance(
        &self,
        graph: &ExecutionGraph,
        (executions, unsettled): (&[GraphExecutionRef], &[GraphExecutionRef]),
        transcript: &Arc<Mutex<SessionTranscript>>,
    ) {
        if executions.is_empty() {
            return;
        }
        let repository = self.db().graphs();
        // A node another one settles meanwhile is running, not failed.
        let progress = repository
            .progress(&graph.id)
            .await
            .ok()
            .flatten()
            .map(|mut progress| {
                project_unsettled_nodes_running(&mut progress, unsettled);

                progress
            });
        // An expansion may have appended dependents since the driver started.
        let current = repository.load_graph(&graph.id, None).await.ok().flatten();
        let graph = current.as_ref().unwrap_or(graph);
        let awaiting: Vec<(String, GraphResult, bool)> = progress
            .iter()
            .flat_map(|progress| {
                outputs_awaiting_acceptance(progress)
                    .into_iter()
                    .filter(|(producer, _)| {
                        producer
                            .executions
                            .last()
                            .is_some_and(|execution| executions.contains(execution))
                    })
                    .map(|(producer, result)| {
                        (
                            producer.node_id.clone(),
                            result.clone(),
                            takes_revision_guidance(&graph.nodes, progress, &producer.node_id),
                        )
                    })
            })
            .collect();
        if awaiting.is_empty() {
            return;
        }
        let graph_name = self.graph_name(&graph.session_id, &graph.id).await;
        for (node_id, result, takes_revision) in awaiting {
            let body = repository
                .load_result(&result.reference.id)
                .await
                .ok()
                .flatten()
                .map_or_default(|stored| stored.body);
            let output = GraphViewOutput::new(result, body);
            let notice =
                output_approval_notice(&graph_name, &node_id, output.display(), takes_revision);
            SessionTaskService::append_workflow_notice(
                transcript,
                self.db(),
                &self.event_sender(),
                &self.session_update_versions(),
                &graph.session_id,
                &notice,
            )
            .await;
        }
    }

    async fn graph_session_permission(&self, session_id: &str) -> Option<PermissionMode> {
        match self.db().sessions().load_session(session_id).await {
            Ok(Some(session))
                if matches!(
                    session.status.as_str(),
                    "Draft" | "Review" | "AgentReview" | "Watching" | "InProgress"
                ) =>
            {
                Some(PermissionMode::AutoEdit)
            }
            _ => None,
        }
    }

    /// Focused reviews run as background-reader graphs that overlap ordinary
    /// session work while excluding graph writers.
    pub(super) fn review_graph_host(&self) -> ReviewGraphHost {
        ReviewGraphHost {
            drivers: self.graph_drivers.clone(),
            repositories: self.db().clone(),
            resources: self.graph_resources.clone(),
            runs: self.graph_run_worker(),
            wake: self.graph_wake.clone(),
        }
    }

    pub(super) fn try_environment_write(
        &self,
        session_id: &str,
    ) -> Result<EnvironmentLease, crate::app::SessionError> {
        let writer = self
            .graph_resources
            .environment(&ag_session::EnvId::SessionWorktree(session_id.into()))
            .try_write_owned()
            .map_err(|_| crate::app::SessionError::Workflow("Session Env is busy".into()))?;

        Ok(EnvironmentLease {
            reader: None,
            writer: Some(writer),
            wake: self.graph_wake.clone(),
        })
    }

    /// Signals gate changes after persistence, including acceptance and
    /// ordinary Env release. Watch versions retain wakeups racing an
    /// in-flight drain.
    pub(super) fn wake_graphs(&self) {
        self.graph_wake
            .send_modify(|version| *version = version.wrapping_add(1));
    }

    /// Lists the graphs with a live driver that do `session_id`'s own work.
    /// Host-driven graphs, such as focused review, are never listed.
    pub(super) fn live_session_work_graphs(&self, session_id: &str) -> Vec<String> {
        self.graph_drivers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|(_, driver)| {
                driver.is_session_work
                    && driver.is_live()
                    && driver.request.graph.session_id.as_str() == session_id
            })
            .map(|(graph_id, _)| graph_id.clone())
            .collect()
    }

    pub(super) fn stop_graph_drivers(&self, session_id: Option<&str>) {
        self.graph_drivers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|_, driver| {
                let stop =
                    session_id.is_none_or(|id| driver.request.graph.session_id.as_str() == id);
                if stop {
                    driver.cancellation.cancel();
                }

                !stop
            });
    }
}

/// Reports nodes whose latest execution is still `unsettled` as running
/// instead of failed, and recomputes a graph status that only those nodes made
/// failed.
pub(super) fn project_unsettled_nodes_running(
    progress: &mut ExecutionGraphProgress,
    unsettled: &[GraphExecutionRef],
) {
    for node in &mut progress.nodes {
        if matches!(
            node.status,
            GraphNodeStatus::Failed | GraphNodeStatus::Uncommitted
        ) && node
            .executions
            .last()
            .is_some_and(|execution| unsettled.contains(execution))
        {
            node.status = GraphNodeStatus::Running;
            node.last_error = None;
        }
    }
    if progress.status == ExecutionGraphStatus::Failed
        && !progress.nodes.iter().any(|node| {
            matches!(
                node.status,
                GraphNodeStatus::Failed | GraphNodeStatus::Cancelled
            )
        })
    {
        progress.status = ExecutionGraphStatus::Running;
    }
}

/// Runs `drive` again for as long as it stops because its graph settled and
/// `keeps_driving` then finds the graph reopened by an approval that started
/// no driver of its own.
async fn drive_until_settled<Drive, Driving, Keep, Keeping>(
    mut drive: Drive,
    mut keeps_driving: Keep,
) where
    Drive: FnMut() -> Driving,
    Driving: Future<Output = bool>,
    Keep: FnMut() -> Keeping,
    Keeping: Future<Output = bool>,
{
    while drive().await {
        if !keeps_driving().await {
            break;
        }
    }
}

/// Whether `graph` ran before provider-call spending was recorded: its nodes
/// share a budget, but `limits`, its stored ones, are empty, so it can never
/// be resumed and is never offered for more work.
fn ran_before_spending_ledger(
    graph: &ExecutionGraph,
    limits: &std::collections::BTreeMap<String, usize>,
) -> bool {
    limits.is_empty()
        && graph
            .nodes
            .iter()
            .any(|node| node.execution.shared_budget_id.is_some())
}

/// Whether dispatch can still finish the graph soon without the user
/// acting: the graph runs or waits at a gate, and no pending node is out of
/// provider calls or waits for a worktree or disk space, which only the
/// user freeing them may bring, and no node waits uncommitted for a retry.
fn can_still_finish(progress: &ExecutionGraphProgress) -> bool {
    matches!(
        progress.status,
        ExecutionGraphStatus::Running | ExecutionGraphStatus::Blocked
    ) && !progress.nodes.iter().any(|node| {
        node.status == GraphNodeStatus::Uncommitted
            || node.blocked.iter().any(|reason| {
                matches!(
                    reason,
                    GraphBlockedReason::BudgetExhausted(_)
                        | GraphBlockedReason::WorktreeLimit { .. }
                        | GraphBlockedReason::DiskSpace { .. }
                )
            })
    })
}

struct GraphWakeClient {
    client: Arc<dyn ag_worker::RunClient>,
    wake: tokio::sync::watch::Sender<u64>,
}

#[async_trait]
impl ag_worker::RunClient for GraphWakeClient {
    async fn submit(
        &self,
        request: ag_contracts::OneShotRequest,
    ) -> Result<ag_contracts::OneShotSubmission, OneShotError> {
        let result = self.client.submit(request).await;
        self.wake
            .send_modify(|version| *version = version.wrapping_add(1));

        result
    }
}

/// One driver's hold on its graph's `running` flag and on its executor's
/// place in the writer queue.
///
/// Construct before spawning so cancellation before the first poll also
/// leaves the retained launch available for explicit restart. Only the
/// driver that owns the flag clears it and gives up the queue place when it
/// stops, even aborted or panicking; a driver that handed the graph to
/// another one leaves both to that one.
struct GraphDriverActivity {
    /// Whether this driver owns `running`; set while it drives.
    is_owned: AtomicBool,
    /// Gives up the executor's place in the writer queue.
    leave_writer_queue: Box<dyn Fn() + Send + Sync>,
    /// The graph's driver flag, shared with every later driver.
    running: Arc<AtomicBool>,
}

impl GraphDriverActivity {
    /// Holds `running`, which the spawning driver just set, and
    /// `leave_writer_queue` for when this driver stops.
    fn new(running: Arc<AtomicBool>, leave_writer_queue: Box<dyn Fn() + Send + Sync>) -> Self {
        Self {
            is_owned: AtomicBool::new(true),
            leave_writer_queue,
            running,
        }
    }

    /// Decides, once the driver of `graph_id` stopped because it read the
    /// graph settled, whether it keeps driving.
    ///
    /// An approval that appended nodes after that read found the driver still
    /// running and started none. The driver therefore gives the graph up
    /// first, its writer-queue place and then the flag, and reads the graph
    /// again: a graph that reopened is driven on only when this driver takes
    /// the flag back. Either the approval saw the flag clear and started a
    /// driver that now owns it, or this read sees its nodes. A read that
    /// fails is treated as reopened, since a driver left waiting for a graph
    /// that needs none is harmless and one that never runs added nodes is
    /// not.
    async fn keeps_driving(
        &self,
        services: &AppServices,
        graph_id: &str,
        cancellation: &CancellationToken,
    ) -> bool {
        self.release();
        if cancellation.is_cancelled() {
            return false;
        }
        let is_reopened = match services.db().graphs().progress(graph_id).await {
            Ok(progress) => progress.is_some_and(|progress| {
                !matches!(
                    progress.status,
                    ExecutionGraphStatus::Completed | ExecutionGraphStatus::Cancelled
                )
            }),
            Err(error) => {
                tracing::warn!(graph_id, %error, "Settled graph unreadable; driver kept");

                true
            }
        };
        if !is_reopened || self.running.swap(true, Ordering::AcqRel) {
            return false;
        }
        self.is_owned.store(true, Ordering::Release);

        true
    }

    /// Gives up the writer-queue place, then the flag, if this driver owns
    /// them.
    fn release(&self) {
        if self.is_owned.swap(false, Ordering::AcqRel) {
            (self.leave_writer_queue)();
            self.running.store(false, Ordering::Release);
        }
    }
}

impl Drop for GraphDriverActivity {
    fn drop(&mut self) {
        self.release();
    }
}

pub(super) struct EnvironmentLease {
    reader: Option<tokio::sync::OwnedRwLockReadGuard<()>>,
    wake: tokio::sync::watch::Sender<u64>,
    writer: Option<tokio::sync::OwnedRwLockWriteGuard<()>>,
}

impl EnvironmentLease {
    /// Holds a reader lease on an Env gate, and wakes graph drivers on
    /// release: a background reader's, which overlaps ordinary session work
    /// but excludes graph writers, or a read-only orchestrator turn's on the
    /// session worktree, which overlaps graph readers but excludes writers.
    pub(super) fn reader(
        reader: tokio::sync::OwnedRwLockReadGuard<()>,
        wake: tokio::sync::watch::Sender<u64>,
    ) -> Self {
        Self {
            reader: Some(reader),
            wake,
            writer: None,
        }
    }

    /// Releases the writer before notifying graph drivers, including when a
    /// selected command returns early or is dropped during a gate wait.
    pub(super) fn from_writer(
        writer: Option<tokio::sync::OwnedRwLockWriteGuard<()>>,
        wake: tokio::sync::watch::Sender<u64>,
    ) -> Self {
        Self {
            reader: None,
            wake,
            writer,
        }
    }
}

impl Drop for EnvironmentLease {
    fn drop(&mut self) {
        drop(self.reader.take());
        drop(self.writer.take());
        self.wake
            .send_modify(|version| *version = version.wrapping_add(1));
    }
}

struct SessionGraphRunner {
    cancellation: CancellationToken,
    runtime: SessionRuntimeHandle,
    utility: GraphUtilityRunner,
}

impl SessionGraphRunner {
    fn validate_launch(
        &self,
        request: &StartExecutionGraphRequest,
    ) -> Result<(), ag_session::SessionError> {
        for node in &request.graph.nodes {
            if !self.supports(node) {
                return Err(ag_session::SessionError::Operation(format!(
                    "Unsupported graph node: {}",
                    node.id
                )));
            }
            if let Some(id) = &node.execution.shared_budget_id
                && !request.provider_call_limits.contains_key(id)
            {
                return Err(ag_session::SessionError::Operation(format!(
                    "Unknown graph provider budget: {id}"
                )));
            }
        }

        Ok(())
    }
}

#[async_trait]
impl GraphNodeRunner for SessionGraphRunner {
    fn supports(&self, node: &GraphNode) -> bool {
        match node.execution.context {
            GraphContext::Fresh => {
                self.utility.supports(node)
                    && node.execution.workspace_access
                        == ag_session::GraphWorkspaceAccess::SharedRead
                    && matches!(
                        node.execution.response_profile,
                        ag_protocol::ProtocolRequestProfile::UtilityPrompt
                            | ag_protocol::ProtocolRequestProfile::FocusedReview
                            | ag_protocol::ProtocolRequestProfile::ReviewMetadata
                    )
            }
            GraphContext::TaskConversation { .. } => node.execution.validate().is_ok(),
        }
    }

    fn manages_environment(&self, node: &GraphNode) -> bool {
        matches!(
            node.execution.context,
            GraphContext::TaskConversation { .. }
        )
    }

    async fn run(&self, request: GraphRunRequest) -> Result<String, OneShotError> {
        match request.dispatch.node.execution.context {
            GraphContext::Fresh => self.utility.run(request).await,
            GraphContext::TaskConversation { .. } => {
                self.runtime
                    .run_graph_node(request, self.cancellation.child_token())
                    .await
            }
        }
    }
}

#[cfg(test)]
#[path = "execution_graph_test.rs"]
pub(crate) mod tests;
