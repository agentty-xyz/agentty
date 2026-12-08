//! Graph executor that admits and runs ready nodes, scanning again as each
//! settles, under shared capacity, Env, writer, and budget limits.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::future::{Future, poll_fn};
use std::num::{NonZeroU64, NonZeroUsize};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, Weak};
use std::task::Poll;

use ag_contracts::{OneShotError, PermissionMode, ProviderCallBudget};
use ag_session::{
    EnvId, ExecutionGraph, GraphBlockedReason, GraphExecutionRef, GraphNode, GraphWorkspaceAccess,
};
use tokio::sync::{Notify, OwnedSemaphorePermit, RwLock, Semaphore, oneshot, watch};
use tokio::task::JoinSet;

use super::{
    GraphAdmission, GraphAdmissionGate, GraphClaimDemand, GraphDispatchRepository,
    GraphEnvLocation, GraphEnvResolver, GraphExecutionRecord, GraphNodeRunner, GraphRunRequest,
};
use crate::scope::{RunContext, in_context};

/// Shared across graph coordinators and other host work using the same Envs.
pub struct GraphResources {
    background_readers: Arc<Mutex<HashMap<EnvId, Arc<RwLock<()>>>>>,
    budgets: HashMap<String, ProviderCallBudget>,
    capacity: Arc<Semaphore>,
    capacity_waiters: Arc<Mutex<Vec<Weak<Notify>>>>,
    environment_waiters: EnvironmentWaiters,
    environments: Arc<Mutex<HashMap<EnvId, Arc<RwLock<()>>>>>,
    releases: watch::Sender<u64>,
    writers: Arc<GraphWriterPool>,
}

/// How much of the shared writer pool is in use.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GraphWriterUse {
    /// Slots of the pool.
    pub limit: usize,
    /// Writers holding a slot.
    pub running: usize,
}

impl GraphResources {
    /// Captures host-owned budgets and an additional graph concurrency ceiling.
    /// Existing worker capacity and execution policy remain independent
    /// ceilings. Writers share a pool of `capacity` slots and get no build
    /// job cap until [`Self::with_writers`] sizes the pool.
    pub fn new(capacity: NonZeroUsize, budgets: HashMap<String, ProviderCallBudget>) -> Self {
        Self {
            background_readers: Arc::default(),
            budgets,
            capacity: Arc::new(Semaphore::new(capacity.get())),
            capacity_waiters: Arc::default(),
            environment_waiters: Arc::default(),
            environments: Arc::default(),
            releases: watch::channel(0).0,
            writers: Arc::new(GraphWriterPool::new(capacity, None)),
        }
    }

    /// Lets at most `limit` writer nodes, which hold
    /// [`GraphWorkspaceAccess::ExclusiveWrite`], run at once across every
    /// executor sharing these resources, whatever their Env. Each admitted
    /// writer's run carries a build job cap of `cores / limit`, at least one.
    /// Readers never take a slot.
    #[must_use]
    pub fn with_writers(mut self, limit: NonZeroUsize, cores: NonZeroUsize) -> Self {
        self.writers = Arc::new(GraphWriterPool::new(limit, Some(cores)));

        self
    }

    /// Resizes the shared writer pool. Running writers keep their slots, so
    /// a smaller pool admits no writer until enough of them settle; a larger
    /// one wakes the first driver queued for a slot.
    pub fn set_writer_limit(&self, limit: NonZeroUsize) {
        self.writers.set_limit(limit);
    }

    /// Reports how many writers hold a slot of the shared writer pool now,
    /// and how many slots it has.
    #[must_use]
    pub fn writer_use(&self) -> GraphWriterUse {
        let state = self.writers.lock();

        GraphWriterUse {
            limit: state.limit.get(),
            running: state.running,
        }
    }

    /// Captures graph-local budgets while sharing the application's Env gates
    /// and graph capacity. Budget identities are local to this graph driver.
    #[must_use]
    pub fn with_budgets(&self, budgets: HashMap<String, ProviderCallBudget>) -> Self {
        Self {
            background_readers: Arc::clone(&self.background_readers),
            budgets,
            capacity: Arc::clone(&self.capacity),
            capacity_waiters: Arc::clone(&self.capacity_waiters),
            environment_waiters: Arc::clone(&self.environment_waiters),
            environments: Arc::clone(&self.environments),
            releases: self.releases.clone(),
            writers: Arc::clone(&self.writers),
        }
    }

    /// Observes each admitted node's durable settlement and subsequent release
    /// of capacity and Env leases, including failures. Shared across drivers
    /// created with `with_budgets`; unclaimed scans do not signal releases.
    pub fn subscribe_releases(&self) -> watch::Receiver<u64> {
        self.releases.subscribe()
    }

    /// Host work sharing an Env uses this same read/write gate. Hold writers
    /// through ordered effects and resource cleanup, not just provider return.
    pub fn environment(&self, id: &EnvId) -> Arc<RwLock<()>> {
        self.environments
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(id.clone())
            .or_default()
            .clone()
    }

    /// Legacy background readers may overlap ordinary host mutations. They
    /// hold this gate for reading instead of `environment`. Graph writers,
    /// including host-managed nodes, must acquire this gate for writing before
    /// acquiring the ordinary Env writer and retain both through settlement.
    pub fn background_readers(&self, id: &EnvId) -> Arc<RwLock<()>> {
        self.background_readers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(id.clone())
            .or_default()
            .clone()
    }

    /// Takes both gates of Env `id` for writing, as a host step that changes
    /// the Env outside any graph node does, such as removing a task
    /// worktree. Dropping the lease wakes the executors that found the Env
    /// taken meanwhile, as the end of a node's lease does, so a node that
    /// waits for it is placed again.
    pub async fn write_environment(&self, id: &EnvId) -> GraphEnvironmentLease {
        let background = self.background_readers(id).write_owned().await;
        let lease = self.environment(id).write_owned().await;

        GraphEnvironmentLease {
            _lease: EnvironmentLease {
                guard: Some(EnvironmentGuard::Write {
                    _background: background,
                    _lease: lease,
                }),
                id: id.clone(),
                waiters: Arc::clone(&self.environment_waiters),
            },
        }
    }

    /// Register contention under the same lock as permit return, preventing a
    /// release between a failed acquire and registration from losing a wakeup.
    fn try_capacity(&self, wake: &Arc<Notify>) -> Option<GraphCapacityLease> {
        let mut waiters = self
            .capacity_waiters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Ok(permit) = self.capacity.clone().try_acquire_owned() {
            return Some(GraphCapacityLease {
                permit: Some(permit),
                waiters: self.capacity_waiters.clone(),
            });
        }
        waiters.retain(|waiter| waiter.strong_count() > 0);
        let waiter = Arc::downgrade(wake);
        if !waiters.iter().any(|existing| existing.ptr_eq(&waiter)) {
            waiters.push(waiter);
        }

        None
    }
}

/// Runs arbitrary static graphs, scanning in stable declaration order and
/// again whenever an admitted node settles.
///
/// No automatic retry, acceptance, task completion, or restart replay occurs.
/// A call drains currently reachable nodes; blocked gates remain persisted.
pub struct GraphExecutor {
    /// Says whether the host holds new admissions; see
    /// [`Self::with_admission_hold`].
    admission_hold: Option<AdmissionHold>,
    capacity_wake: Arc<Notify>,
    /// Nodes the Env resolver refused a new Env during the current scan,
    /// such as for disk space; they hold no place in the writer queue.
    env_refused: RefusedWriters,
    environment_wake: Arc<Notify>,
    repository: Arc<dyn GraphDispatchRepository>,
    /// Why each node the latest scans left unclaimed waits for a shared
    /// resource, by node. Code that holds both locks takes this one before
    /// `writer_refused`, here and in [`WriterGate`].
    resource_waits: ResourceWaits,
    resources: Arc<GraphResources>,
    runner: Arc<dyn GraphNodeRunner>,
    /// Counts the scans that ended, after each recorded its resource waits.
    scans: watch::Sender<u64>,
    /// Nodes this executor admitted whose tasks have not ended.
    running: Arc<std::sync::atomic::AtomicUsize>,
    /// Counts settlements of the nodes this executor admitted and the
    /// host's [`Self::rescan`] requests, so a running call scans again after
    /// each.
    rescans: watch::Sender<u64>,
    unsettled: UnsettledExecutions,
    wave_limit: Option<NonZeroUsize>,
    /// Nodes the writer pool refused during the current scan.
    writer_refused: RefusedWriters,
}

impl GraphExecutor {
    /// Lists, by node, why the nodes this executor's scans last left
    /// unclaimed wait for a shared resource, such as
    /// [`GraphBlockedReason::WriterCapacity`] with the writers that hold a
    /// slot. A node is listed only when its claim in the latest scan that
    /// reached it got as far as asking for the resource, so it could
    /// otherwise run; a scan that reaches it without that refusal, or claims
    /// it, drops it from the list, while a scan cut short before it keeps it.
    pub fn resource_waits(&self) -> Vec<(String, GraphBlockedReason)> {
        self.resource_waits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|(node_id, reason)| (node_id.clone(), reason.clone()))
            .collect()
    }

    /// Lists the executions this executor admitted and has not finished
    /// settling. Settlement stores the graph response, or records the failure,
    /// only after the run itself is terminal, so an unsettled execution may
    /// already read as finished without a response.
    ///
    /// Take this snapshot before reading persisted progress: an execution
    /// leaves the list only after its settlement is stored, so any read that
    /// follows the snapshot sees the settlement of every execution missing
    /// from it.
    pub fn unsettled_executions(&self) -> Vec<GraphExecutionRef> {
        self.unsettled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Reads a named live budget without replenishing it or reserving calls.
    pub fn remaining_provider_calls(&self, id: &str) -> Option<usize> {
        self.resources
            .budgets
            .get(id)
            .map(ProviderCallBudget::remaining)
    }

    /// Adds `calls` to a named live budget; unknown names are ignored. The
    /// host records the extension first; the next dispatch pass can admit
    /// nodes that were waiting for credit.
    pub fn extend_provider_calls(&self, id: &str, calls: usize) {
        if let Some(budget) = self.resources.budgets.get(id) {
            budget.extend(calls);
        }
    }

    /// Composes durable admission, shared resources, and a trusted worker
    /// adapter.
    pub fn new(
        repository: Arc<dyn GraphDispatchRepository>,
        resources: Arc<GraphResources>,
        runner: Arc<dyn GraphNodeRunner>,
    ) -> Self {
        Self {
            admission_hold: None,
            capacity_wake: Arc::default(),
            env_refused: Arc::default(),
            environment_wake: Arc::default(),
            repository,
            resource_waits: Arc::default(),
            resources,
            runner,
            running: Arc::default(),
            rescans: watch::channel(0).0,
            scans: watch::channel(0).0,
            unsettled: Arc::default(),
            wave_limit: None,
            writer_refused: Arc::default(),
        }
    }

    /// Runs the graph in waves of at most `limit` nodes, below the shared
    /// graph capacity, instead of starting each node as soon as it is ready:
    /// each wave settles before the next begins, so a failure stops later
    /// waves after draining its admitted peers, as a review of bounded
    /// batches needs.
    #[must_use]
    pub fn with_wave_limit(mut self, limit: NonZeroUsize) -> Self {
        self.wave_limit = Some(limit);

        self
    }

    /// Asks `is_held` before each scan whether the host holds new
    /// admissions, such as while it waits for running work to end before a
    /// restart. A held scan admits nothing and leaves the writer queue, while
    /// nodes admitted earlier run on and settle; a call then ends as soon as
    /// none of them runs. Once the hold ends, the host asks for a scan through
    /// [`Self::rescan`] or calls again.
    #[must_use]
    pub fn with_admission_hold(
        mut self,
        is_held: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        self.admission_hold = Some(Arc::new(is_held));

        self
    }

    /// Returns whether the host holds new admissions now.
    fn admissions_held(&self) -> bool {
        self.admission_hold
            .as_ref()
            .is_some_and(|is_held| is_held())
    }

    /// Dispatches ready branches concurrently and scans again whenever one of
    /// them settles, a shared resource it waited for frees, or the host asks
    /// through [`Self::rescan`], so a node that becomes ready starts without
    /// waiting for its peers. Returns only newly admitted receipts, once
    /// nothing it admitted still runs and a scan admits nothing more, never
    /// an inferred graph-complete status. Nodes
    /// with exhausted shared budgets, writers that find the shared writer pool
    /// full, and nodes whose Env `environments` cannot offer yet remain
    /// unclaimed for a later call. Each scan reloads the graph that `revision`
    /// addresses, so nodes an expansion appended dispatch in the same call.
    ///
    /// A writer takes a pool slot inside its durable claim, through
    /// [`GraphDispatchRepository::claim_gated`], so only a node that can run
    /// holds one. Executors that the pool refused wait in arrival order: a
    /// later one is refused while an earlier one still waits. An executor
    /// keeps its place only after a scan that reached every node and was
    /// refused a slot, since it then scans again on its own: when one of its
    /// nodes settles, on the pool's wakeup while it awaits them, or, once
    /// nothing of it runs, on the host's next call, which follows the pool's
    /// wakeup. Every other scan and every early return leave the queue. A
    /// host that stops calling while it holds a place calls
    /// [`Self::leave_writer_queue`].
    ///
    /// It returns only after a scan that admitted nothing while nothing it
    /// admitted still runs and nothing settled or asked for a rescan during
    /// that scan. Once its run scope is canceled, or a node or a scan fails,
    /// it starts nothing more, leaves the writer queue, since it no longer
    /// follows the pool's wakeup, and returns after every admitted node
    /// settled.
    ///
    /// # Errors
    /// Rejects stale graphs, unsupported profiles, unknown budgets,
    /// storage, Env, and worker failures, the first one found. Already
    /// admitted nodes settle before it is returned. Hosts invoke again after
    /// gate or resource changes; previously admitted nodes are never
    /// replayed. Hosts wait on `GraphResources::subscribe_releases`,
    /// `Self::capacity_released` and `Self::environment_released` to observe
    /// settlement and unclaimed returns.
    pub async fn run_ready(
        &self,
        graph_id: &str,
        revision: NonZeroU64,
        environments: &Arc<dyn GraphEnvResolver>,
        session_permissions: PermissionMode,
    ) -> Result<Vec<GraphExecutionRecord>, OneShotError> {
        let pass = self
            .run_ready_pass(graph_id, revision, environments, session_permissions)
            .await;

        pass.result.map(|()| pass.receipts)
    }

    /// Like [`Self::run_ready`], keeping the receipts of the nodes it
    /// admitted when it fails, so a host can still report the nodes that
    /// succeeded.
    pub async fn run_ready_pass(
        &self,
        graph_id: &str,
        revision: NonZeroU64,
        environments: &Arc<dyn GraphEnvResolver>,
        session_permissions: PermissionMode,
    ) -> GraphPass {
        let context = RunContext::current();
        let mut settlements = self.rescans.subscribe();
        // Set before a failed node task signals its end, so no scan starts
        // after a failure the join set has not reported yet.
        let failing = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut receipts = Vec::new();
        let mut work = GraphWave(JoinSet::new());
        let mut failure = None;
        loop {
            // Finished node tasks are reaped while the call awaits a rescan;
            // `failing` tells of a failure before its task is reaped.
            let failed = |failure: &Option<OneShotError>| {
                failure.is_some() || failing.load(std::sync::atomic::Ordering::SeqCst)
            };
            if !failed(&failure) && !context.is_cancelled() {
                // Settlements and rescan requests from here on start the
                // next scan.
                settlements.borrow_and_update();
                let scan = self
                    .scan_unless_held(
                        (graph_id, revision),
                        environments,
                        session_permissions,
                        (&mut work, &mut receipts, &failing),
                    )
                    .await;
                match scan {
                    // Nothing it admitted still runs, nothing more could
                    // start, and nothing settled or asked for a rescan during
                    // the scan, so the call ends, keeping any place it kept.
                    // A node settles before it stops counting as running.
                    Ok(false) if self.running_count() == 0 => {
                        // Every node task has ended or is ending; awaiting
                        // them misses no failure, and a settlement or rescan
                        // request during the scan or the drain scans again.
                        Self::drain(&mut work, &mut failure).await;
                        if !failed(&failure) && !matches!(settlements.has_changed(), Ok(true)) {
                            return GraphPass {
                                receipts,
                                result: Ok(()),
                            };
                        }
                    }
                    Ok(_) => {}
                    Err(error) => failure = Some(error),
                }
            }
            if failed(&failure) || context.is_cancelled() {
                // Start nothing more. Leave the queue first: the drain does
                // not follow the pool's wakeup, and nothing queues again.
                self.leave_writer_queue();
                Self::drain(&mut work, &mut failure).await;

                return GraphPass {
                    receipts,
                    result: failure.map_or(Ok(()), Err),
                };
            }
            if self.wave_limit.is_some() {
                // A wave settles whole before the next one starts.
                Self::drain(&mut work, &mut failure).await;
            } else {
                self.await_rescan(&context, &mut work, &mut settlements, &mut failure)
                    .await;
            }
        }
    }

    /// Waits until a node this executor admitted settles, a shared resource
    /// it waited for frees, the host asks for a rescan, or its run scope is
    /// canceled, reaping finished
    /// node tasks meanwhile into `failure`. Node tasks that ended without a
    /// claim start no scan, so an unclaimed node never makes the executor
    /// scan again on its own.
    async fn await_rescan(
        &self,
        context: &RunContext,
        work: &mut GraphWave,
        settlements: &mut watch::Receiver<u64>,
        failure: &mut Option<OneShotError>,
    ) {
        loop {
            tokio::select! {
                biased;
                Some(result) = work.0.join_next() => {
                    Self::record_failure(failure, result);
                    if failure.is_some() {
                        return;
                    }
                }
                _ = settlements.changed() => return,
                () = context.cancelled() => return,
                () = self.capacity_wake.notified() => return,
                () = self.environment_wake.notified() => return,
            }
        }
    }

    /// Awaits every node task in `work`, keeping the first failure among
    /// them in `failure`.
    async fn drain(work: &mut GraphWave, failure: &mut Option<OneShotError>) {
        while let Some(result) = work.0.join_next().await {
            Self::record_failure(failure, result);
        }
    }

    /// How many nodes this executor admitted whose tasks have not ended.
    fn running_count(&self) -> usize {
        self.running.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Keeps the first failure among node task results. A node task turns
    /// its own panic into a failure and is never aborted, so it ends in a
    /// join error only when the runtime shuts down, which ends this call
    /// too; such a result carries no failure to keep.
    fn record_failure(
        failure: &mut Option<OneShotError>,
        result: Result<Result<(), OneShotError>, tokio::task::JoinError>,
    ) {
        if let Ok(Err(error)) = result {
            failure.get_or_insert(error);
        }
    }

    /// Runs [`Self::scan`] unless the host holds new admissions. A held scan
    /// admits nothing, returning `Ok(false)`, and no longer follows the
    /// pool's wakeup.
    ///
    /// # Errors
    /// Fails as [`Self::scan`] does.
    async fn scan_unless_held(
        &self,
        graph: (&str, NonZeroU64),
        environments: &Arc<dyn GraphEnvResolver>,
        session_permissions: PermissionMode,
        progress: (
            &mut GraphWave,
            &mut Vec<GraphExecutionRecord>,
            &Arc<std::sync::atomic::AtomicBool>,
        ),
    ) -> Result<bool, OneShotError> {
        if self.admissions_held() {
            self.leave_writer_queue();

            return Ok(false);
        }

        self.scan(graph, environments, session_permissions, progress)
            .await
    }

    /// Scans `graph_id` at `revision` once in declaration order, starting in
    /// `work` every node that can run now and recording its receipt, and
    /// returns whether it admitted any. It keeps this executor's place in the
    /// writer queue only when it reached every node and the pool refused a
    /// slot.
    ///
    /// # Errors
    /// Fails for a stale or unsupported graph or a failed admission; nodes
    /// it started keep running in `work`.
    async fn scan(
        &self,
        (graph_id, revision): (&str, NonZeroU64),
        environments: &Arc<dyn GraphEnvResolver>,
        session_permissions: PermissionMode,
        (work, receipts, failing): (
            &mut GraphWave,
            &mut Vec<GraphExecutionRecord>,
            &Arc<std::sync::atomic::AtomicBool>,
        ),
    ) -> Result<bool, OneShotError> {
        // Any exit below, including an error, gives up this executor's queue
        // place unless the scan ends waiting only for a slot.
        let place = WriterQueuePlace::new(self);
        // Reload every scan: an expansion appended since the last one adds
        // nodes, and `revision` keeps addressing the current one.
        let graph = self.repository.graph(graph_id, revision).await?;
        self.check_supported(&graph)?;
        let initial_receipt_count = receipts.len();
        let mut reusable_capacity = None;
        let mut cut_short = false;
        // Nodes from here on were not reached, so they keep their waits.
        let mut unreached_from = graph.nodes.len();
        self.refused_writers().clear();
        Self::refused(&self.env_refused).clear();
        for (index, node) in graph.nodes.iter().enumerate() {
            // A hold that starts during the scan admits nothing more, as a
            // full wave does.
            if self.admissions_held()
                || self
                    .wave_limit
                    .is_some_and(|limit| receipts.len() - initial_receipt_count >= limit.get())
            {
                cut_short = true;
                unreached_from = index;
                break;
            }
            let Some(capacity) = reusable_capacity
                .take()
                .or_else(|| self.resources.try_capacity(&self.capacity_wake))
            else {
                cut_short = true;
                unreached_from = index;
                break;
            };
            let Ok(lease) = self.try_environment(node) else {
                reusable_capacity = Some(capacity);
                continue;
            };
            let (admitted, admission) = oneshot::channel();
            let (node_work, admitted_node) = self.admit_and_run(
                &graph,
                node,
                environments,
                session_permissions,
                admitted,
                GraphNodeLease {
                    capacity: Some(capacity),
                    claimed: false,
                    environment: lease,
                    releases: self.resources.releases.clone(),
                    writer: None,
                },
            );
            let context = RunContext::current();
            let failing_node = Arc::clone(failing);
            work.0.spawn(in_context(context, async move {
                let result = Self::unwinding(node_work, "Graph node task panicked").await;
                if result.is_err() {
                    failing_node.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                // Its end is signaled only once its failure is visible, and
                // after every lease of the node returned.
                drop(admitted_node);

                result
            }));
            // Acknowledge claims in declaration order. The owned task keeps
            // admission and settlement alive if this receiver drops.
            match admission.await {
                Ok(GraphNodeAdmission::Claimed(record)) => receipts.push(record),
                Ok(GraphNodeAdmission::Unclaimed(mut lease)) => {
                    reusable_capacity = lease.capacity.take();
                }
                Err(_) => {
                    // The node task failed before it answered.
                    failing.store(true, std::sync::atomic::Ordering::SeqCst);
                    cut_short = true;
                    unreached_from = index + 1;
                    break;
                }
            }
        }
        drop(reusable_capacity);
        let refused = self.forget_unrefused_waits(&graph.nodes[unreached_from..]);
        self.scans
            .send_modify(|count| *count = count.wrapping_add(1));
        // The executor scans again on its own after a scan that saw every
        // node and was refused a slot; any other scan leaves the queue.
        // A wave executor that admitted a node awaits its whole wave without
        // following the pool's wakeup, so it leaves the queue.
        let follows_wakeups = self.wave_limit.is_none() || receipts.len() == initial_receipt_count;
        if refused && !cut_short && follows_wakeups {
            place.keep();
        }

        Ok(receipts.len() > initial_receipt_count)
    }

    fn refused_writers(&self) -> std::sync::MutexGuard<'_, BTreeSet<String>> {
        Self::refused(&self.writer_refused)
    }

    fn refused(nodes: &RefusedWriters) -> std::sync::MutexGuard<'_, BTreeSet<String>> {
        nodes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Drops, once at the end of each scan, the resource waits of nodes the
    /// scan reached that neither the pool nor the Env resolver refused, and
    /// returns whether the pool refused any. A node in `unreached`, which a
    /// scan cut short never asked, keeps the wait an earlier scan recorded,
    /// as does every node the scan refused. Only the gates of this scan's
    /// claims write the waits, and the scan awaits each claim before the
    /// next, so a running turn cannot change them meanwhile.
    fn forget_unrefused_waits(&self, unreached: &[GraphNode]) -> bool {
        let mut waits = self
            .resource_waits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let refused = self.refused_writers();
        let env_refused = Self::refused(&self.env_refused);
        waits.retain(|node_id, _| {
            refused.contains(node_id)
                || env_refused.contains(node_id)
                || unreached.iter().any(|node| node.id == *node_id)
        });

        !refused.is_empty()
    }

    /// Waits for a permit return after this executor found full capacity, or
    /// for its turn at a writer slot after the pool refused it: a returned
    /// slot or a larger pool wakes only the first executor in the pool's
    /// queue, and that one taking a slot wakes the next while slots remain.
    /// The wakeup survives a release racing the host's wait. Only contending
    /// executors are notified, including releases from unclaimed checks;
    /// idle scans do not broadcast wakeups to one another.
    pub async fn capacity_released(&self) {
        self.capacity_wake.notified().await;
    }

    /// Makes a running [`Self::run_ready`] call scan once more, for a change
    /// it cannot observe itself, such as a freed worktree, an accepted
    /// output, or disk space another program freed. A request made while
    /// a scan runs, or while no call runs, is covered by that scan or by the
    /// next call's first one, so it costs at most one scan and registers no
    /// wakeup of its own.
    pub fn rescan(&self) {
        self.rescans
            .send_modify(|count| *count = count.wrapping_add(1));
    }

    /// Subscribes to the end of each scan, which follows the update of
    /// [`Self::resource_waits`], so a host can act on a wait a running call
    /// recorded.
    pub fn subscribe_scans(&self) -> watch::Receiver<u64> {
        self.scans.subscribe()
    }

    /// Gives up this executor's place in the writer pool's queue. A host that
    /// stops calling [`Self::run_ready`] while one of its writers waits calls
    /// this, so the pool serves the executors behind it; a later refusal
    /// queues it again at the back.
    pub fn leave_writer_queue(&self) {
        self.resources.writers.withdraw(&self.capacity_wake);
    }

    /// Waits for an Env release after this executor encountered a conflicting
    /// lease. Registration and release are synchronized, and the wakeup is
    /// retained until observed. Unclaimed checks wake only Env contenders.
    pub async fn environment_released(&self) {
        self.environment_wake.notified().await;
    }

    fn try_environment(
        &self,
        node: &GraphNode,
    ) -> Result<Option<EnvironmentLease>, tokio::sync::TryLockError> {
        if matches!(
            node.execution.context,
            ag_session::GraphContext::TaskConversation { .. }
        ) && self.runner.manages_environment(node)
        {
            return Ok(None);
        }
        let mut waiters = self
            .resources
            .environment_waiters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let guard = match EnvironmentGuard::try_acquire(&self.resources, node) {
            Ok(guard) => guard,
            Err(contention) => {
                let waiting = waiters.entry(node.env_id.clone()).or_default();
                waiting.retain(|waiter| waiter.wake.strong_count() > 0);
                let waiter = Arc::downgrade(&self.environment_wake);
                if !waiting.iter().any(|existing| {
                    existing.wake.ptr_eq(&waiter)
                        && Arc::ptr_eq(&existing.gate, &contention.gate)
                        && existing.writer == contention.writer
                }) {
                    waiting.push(EnvironmentWaiter {
                        gate: contention.gate,
                        wake: waiter,
                        writer: contention.writer,
                    });
                }

                return Err(contention.error);
            }
        };
        let lease = EnvironmentLease {
            guard: Some(guard),
            id: node.env_id.clone(),
            waiters: self.resources.environment_waiters.clone(),
        };

        Ok(Some(lease))
    }

    /// Returns the gate an `ExclusiveWrite` node's claim asks: room for an
    /// Env the claim would create, which `environments` decides, then a
    /// writer slot. Other nodes take no writer slot and, since only a
    /// writer owns an Env of its own, create no Env.
    fn writer_gate(
        &self,
        node: &GraphNode,
        environments: &Arc<dyn GraphEnvResolver>,
    ) -> Option<Arc<WriterGate>> {
        (node.execution.workspace_access == GraphWorkspaceAccess::ExclusiveWrite).then(|| {
            Arc::new(WriterGate {
                env_refused: Arc::clone(&self.env_refused),
                environments: Arc::clone(environments),
                lease: Mutex::new(None),
                node: node.clone(),
                pool: Arc::clone(&self.resources.writers),
                refused: Arc::clone(&self.writer_refused),
                waits: Arc::clone(&self.resource_waits),
                wake: Arc::clone(&self.capacity_wake),
            })
        })
    }

    /// Claims `node` of graph revision `graph` at `location` under a fresh
    /// execution ID, asking `writer_gate` inside the claim for a writer.
    async fn claim(
        repository: &dyn GraphDispatchRepository,
        (graph_id, revision, node_id): (&str, NonZeroU64, &str),
        location: &GraphEnvLocation,
        writer_gate: Option<&Arc<WriterGate>>,
    ) -> Result<GraphAdmission, OneShotError> {
        let execution_id = uuid::Uuid::new_v4().to_string();
        match writer_gate {
            Some(gate) => {
                let gate: Arc<dyn GraphAdmissionGate> = gate.clone();
                repository
                    .claim_gated(graph_id, revision, node_id, &execution_id, location, gate)
                    .await
            }
            None => {
                repository
                    .claim(graph_id, revision, node_id, &execution_id, location)
                    .await
            }
        }
    }

    /// Captures owned admission inputs before spawning. The same task owns
    /// commit, execution and settlement, independently of driver cancellation.
    fn admit_and_run(
        &self,
        graph: &ExecutionGraph,
        node: &GraphNode,
        environments: &Arc<dyn GraphEnvResolver>,
        session_permissions: PermissionMode,
        admitted: oneshot::Sender<GraphNodeAdmission>,
        lease: GraphNodeLease,
    ) -> (
        impl Future<Output = Result<(), OneShotError>> + Send + 'static,
        AdmittedNode,
    ) {
        let graph_id = graph.id.clone();
        let revision = graph.revision;
        let node = node.clone();
        let environments = Arc::clone(environments);
        let permission_mode = node
            .execution
            .permission_mode(&node.definition, session_permissions);
        let provider_call_budget = node
            .execution
            .shared_budget_id
            .as_ref()
            .and_then(|id| self.resources.budgets.get(id))
            .cloned();
        let writer_gate = self.writer_gate(&node, &environments);
        let repository = self.repository.clone();
        let runner = self.runner.clone();
        let unsettled = self.unsettled.clone();
        let admitted_node = AdmittedNode {
            armed: Arc::default(),
            running: Arc::clone(&self.running),
            settled: self.rescans.clone(),
        };
        let claimed_node = admitted_node.claim_handle();

        let work = async move {
            let mut resource_lease = lease;
            let provider_call_budget = match provider_call_budget {
                Some(budget) => {
                    let Ok(reserved) = budget.reserve() else {
                        let _ = admitted.send(GraphNodeAdmission::Unclaimed(resource_lease));

                        return Ok(());
                    };

                    Some(reserved)
                }
                None => None,
            };
            // Like the first provider call, an unavailable Env leaves the
            // node unclaimed. Refund the call before the driver moves on, so
            // a later node sharing the budget can reserve it.
            let Some(location) = environments.locate(&graph_id, &node).await? else {
                drop(provider_call_budget);
                let _ = admitted.send(GraphNodeAdmission::Unclaimed(resource_lease));

                return Ok(());
            };
            let admission = Self::claim(
                repository.as_ref(),
                (&graph_id, revision, &node.id),
                &location,
                writer_gate.as_ref(),
            )
            .await;
            let dispatch = match admission {
                Ok(GraphAdmission::Claimed(dispatch)) => *dispatch,
                unclaimed => {
                    drop(provider_call_budget);
                    // Dropping the gate returns any slot a failed claim took.
                    drop(writer_gate);
                    // A failed claim fails the pass; nothing was admitted.
                    unclaimed?;
                    let _ = admitted.send(GraphNodeAdmission::Unclaimed(resource_lease));

                    return Ok(());
                }
            };
            resource_lease.writer = writer_gate.and_then(|gate| gate.take_lease());
            let build_jobs = resource_lease
                .writer
                .as_ref()
                .and_then(|writer| writer.build_jobs);
            resource_lease.claimed = true;
            let record = dispatch.record.clone();
            let _unsettled = UnsettledExecution::track(unsettled, record.execution.clone());
            claimed_node.claimed();
            let _ = admitted.send(GraphNodeAdmission::Claimed(record.clone()));
            let prepared = Self::unwinding(
                async { environments.prepare(&dispatch, &location).await },
                "Graph node Env preparation panicked",
            )
            .await;
            let result = match prepared {
                Ok(()) => {
                    let request = GraphRunRequest {
                        build_jobs,
                        dispatch: dispatch.clone(),
                        location,
                        permission_mode,
                        provider_call_budget,
                    };

                    Self::unwinding(
                        async { runner.run(request).await },
                        "Graph node runner panicked",
                    )
                    .await
                }
                Err(error) => Err(error),
            };
            match result {
                Ok(body) => repository.finish(&dispatch, &body).await,
                Err(error) => {
                    repository.fail(&record, &error.to_string()).await?;

                    Err(error)
                }
            }
        };

        (work, admitted_node)
    }

    fn check_supported(&self, graph: &ExecutionGraph) -> Result<(), OneShotError> {
        for node in &graph.nodes {
            if !self.runner.supports(node) {
                return Err(OneShotError::new(format!(
                    "Unsupported graph execution profile: {}",
                    node.id
                )));
            }
            if let Some(id) = &node.execution.shared_budget_id {
                self.resources.budgets.get(id).ok_or_else(|| {
                    OneShotError::new(format!("Unknown graph provider budget: {id}"))
                })?;
            }
        }

        Ok(())
    }

    /// Runs `work` with its construction and every poll inside one unwind
    /// boundary, turning a panic into `panic` as the error. The panicked
    /// future is dropped before this returns, so before its claim settles.
    async fn unwinding<T>(
        work: impl Future<Output = Result<T, OneShotError>>,
        panic: &'static str,
    ) -> Result<T, OneShotError> {
        tokio::pin!(work);

        poll_fn(|context| {
            catch_unwind(AssertUnwindSafe(|| work.as_mut().poll(context)))
                .unwrap_or_else(|_| Poll::Ready(Err(OneShotError::new(panic))))
        })
        .await
    }
}

/// Dropping a driver leaves admitted work owned until settlement. Inherited
/// cancellation still reaches workers; leases outlive their runtime cleanup.
struct GraphWave(JoinSet<Result<(), OneShotError>>);

impl Drop for GraphWave {
    fn drop(&mut self) {
        self.0.detach_all();
    }
}

/// Unclaimed checks lend their permit to the rest of this scan. Returning it
/// between idle prefixes could make contending drivers restart one another.
enum GraphNodeAdmission {
    Claimed(GraphExecutionRecord),
    Unclaimed(GraphNodeLease),
}

/// Executions an executor admitted and has not finished settling.
type UnsettledExecutions = Arc<Mutex<Vec<GraphExecutionRef>>>;

/// Host predicate saying whether new admissions are held.
type AdmissionHold = Arc<dyn Fn() -> bool + Send + Sync>;

/// Lists one admitted execution as unsettled until its node task ends,
/// including on panic or cancellation.
struct UnsettledExecution {
    execution: GraphExecutionRef,
    unsettled: UnsettledExecutions,
}

/// Counts one node task among the executor's running nodes once it claims
/// its node, and when dropped at the task's end, after its result is known
/// and every lease of the node returned, signals the executor's running call
/// to scan again before it stops counting the node, so a call that sees no
/// running node also sees the signal.
struct AdmittedNode {
    /// Whether the node was claimed, so it counts.
    armed: Arc<std::sync::atomic::AtomicBool>,
    /// The executor's count of admitted nodes whose tasks have not ended.
    running: Arc<std::sync::atomic::AtomicUsize>,
    /// The executor's settlement signal.
    settled: watch::Sender<u64>,
}

impl AdmittedNode {
    /// The handle the node's work counts its claim with.
    fn claim_handle(&self) -> ClaimedNode {
        ClaimedNode {
            armed: Arc::clone(&self.armed),
            running: Arc::clone(&self.running),
        }
    }
}

impl Drop for AdmittedNode {
    fn drop(&mut self) {
        if self.armed.load(std::sync::atomic::Ordering::SeqCst) {
            self.settled
                .send_modify(|count| *count = count.wrapping_add(1));
            self.running
                .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

/// Counts a node of an [`AdmittedNode`] as running once its claim admitted
/// it.
struct ClaimedNode {
    armed: Arc<std::sync::atomic::AtomicBool>,
    running: Arc<std::sync::atomic::AtomicUsize>,
}

impl ClaimedNode {
    fn claimed(&self) {
        self.running
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.armed.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// What one [`GraphExecutor::run_ready_pass`] call admitted and how it
/// ended.
#[derive(Debug)]
pub struct GraphPass {
    /// Receipts of the nodes the call admitted, also when it failed.
    pub receipts: Vec<GraphExecutionRecord>,
    /// The first failure the call found, returned once every node it
    /// admitted settled.
    pub result: Result<(), OneShotError>,
}

impl UnsettledExecution {
    fn track(unsettled: UnsettledExecutions, execution: GraphExecutionRef) -> Self {
        unsettled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(execution.clone());

        Self {
            execution,
            unsettled,
        }
    }
}

impl Drop for UnsettledExecution {
    fn drop(&mut self) {
        self.unsettled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|execution| *execution != self.execution);
    }
}

/// One task retains every guard from before admission through settlement.
struct GraphNodeLease {
    capacity: Option<GraphCapacityLease>,
    claimed: bool,
    environment: Option<EnvironmentLease>,
    releases: watch::Sender<u64>,
    writer: Option<GraphWriterLease>,
}

impl Drop for GraphNodeLease {
    fn drop(&mut self) {
        drop(self.environment.take());
        drop(self.writer.take());
        drop(self.capacity.take());
        if self.claimed {
            self.releases
                .send_modify(|version| *version = version.wrapping_add(1));
        }
    }
}

/// Every permit return wakes only coordinators whose scans lacked capacity.
/// Weak registrations do not retain canceled drivers or grow without bound.
struct GraphCapacityLease {
    permit: Option<OwnedSemaphorePermit>,
    waiters: Arc<Mutex<Vec<Weak<Notify>>>>,
}

impl Drop for GraphCapacityLease {
    fn drop(&mut self) {
        let mut waiters = self
            .waiters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        drop(self.permit.take());
        for waiter in waiters.drain(..).filter_map(|waiter| waiter.upgrade()) {
            waiter.notify_one();
        }
    }
}

/// Writer slots shared by every executor of one host, counted under the same
/// lock as the queue of refused executors, so no release is lost between a
/// refusal and its registration.
struct GraphWriterPool {
    cores: Option<NonZeroUsize>,
    state: Mutex<GraphWriterPoolState>,
}

struct GraphWriterPoolState {
    limit: NonZeroUsize,
    running: usize,
    /// Refused executors' wakes in arrival order; only the first may take a
    /// slot while any of them lives.
    waiters: VecDeque<Weak<Notify>>,
}

impl GraphWriterPool {
    fn new(limit: NonZeroUsize, cores: Option<NonZeroUsize>) -> Self {
        Self {
            cores,
            state: Mutex::new(GraphWriterPoolState {
                limit,
                running: 0,
                waiters: VecDeque::new(),
            }),
        }
    }

    /// Takes a slot for the executor of `wake` when one is free and no
    /// earlier waiter is queued, leaving the queue if it was first. Otherwise
    /// queues it, once, and returns the pool's use.
    fn try_acquire(
        self: &Arc<Self>,
        wake: &Arc<Notify>,
    ) -> Result<GraphWriterLease, GraphBlockedReason> {
        let mut state = self.lock();
        state.waiters.retain(|waiter| waiter.strong_count() > 0);
        let waiter = Arc::downgrade(wake);
        let is_first = state
            .waiters
            .front()
            .is_none_or(|first| first.ptr_eq(&waiter));
        if state.running < state.limit.get() && is_first {
            state.running += 1;
            state.waiters.pop_front();
            let build_jobs = self.cores.map(|cores| {
                NonZeroUsize::new(cores.get() / state.limit).unwrap_or(NonZeroUsize::MIN)
            });
            Self::wake_first(&state);

            return Ok(GraphWriterLease {
                build_jobs,
                pool: Arc::clone(self),
            });
        }
        if !state
            .waiters
            .iter()
            .any(|existing| existing.ptr_eq(&waiter))
        {
            state.waiters.push_back(waiter);
        }

        Err(GraphBlockedReason::WriterCapacity {
            limit: state.limit.get(),
            running: state.running,
        })
    }

    fn set_limit(&self, limit: NonZeroUsize) {
        let mut state = self.lock();
        state.limit = limit;
        Self::wake_first(&state);
    }

    fn release(&self) {
        let mut state = self.lock();
        state.running = state.running.saturating_sub(1);
        Self::wake_first(&state);
    }

    /// Removes the executor of `wake` from the queue, waking the next one.
    fn withdraw(&self, wake: &Arc<Notify>) {
        let mut state = self.lock();
        let waiter = Arc::downgrade(wake);
        state
            .waiters
            .retain(|existing| existing.strong_count() > 0 && !existing.ptr_eq(&waiter));
        Self::wake_first(&state);
    }

    /// Wakes the first live waiter while a slot is free; only it can take
    /// the slot, and taking it wakes the next.
    fn wake_first(state: &GraphWriterPoolState) {
        if state.running >= state.limit.get() {
            return;
        }
        if let Some(first) = state.waiters.iter().find_map(Weak::upgrade) {
            first.notify_one();
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, GraphWriterPoolState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Asks the Env resolver for room for a new Env, then the writer pool for a
/// slot, inside one writer's durable claim, and records why the node waits
/// when either refuses.
struct WriterGate {
    env_refused: RefusedWriters,
    environments: Arc<dyn GraphEnvResolver>,
    lease: Mutex<Option<GraphWriterLease>>,
    node: GraphNode,
    pool: Arc<GraphWriterPool>,
    refused: RefusedWriters,
    waits: ResourceWaits,
    wake: Arc<Notify>,
}

impl WriterGate {
    /// Takes the slot the claim took, if the gate admitted it.
    fn take_lease(&self) -> Option<GraphWriterLease> {
        self.lease
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }
}

impl GraphAdmissionGate for WriterGate {
    fn admit(&self, demand: &GraphClaimDemand) -> bool {
        // Room first: a node waiting for it must not hold a writer slot or
        // a place in the writer queue.
        if let Some(env) = &demand.new_env
            && let Err(reason) = self.environments.admit_new_env(&self.node, env)
        {
            self.waits
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(self.node.id.clone(), reason);
            GraphExecutor::refused(&self.env_refused).insert(self.node.id.clone());

            return false;
        }
        let acquired = self.pool.try_acquire(&self.wake);
        let mut waits = self
            .waits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match acquired {
            Ok(lease) => {
                waits.remove(&self.node.id);
                *self
                    .lease
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(lease);

                true
            }
            Err(wait) => {
                waits.insert(self.node.id.clone(), wait);
                self.refused
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(self.node.id.clone());

                false
            }
        }
    }
}

/// Why each pending node of one executor waits for a shared resource.
type ResourceWaits = Arc<Mutex<BTreeMap<String, GraphBlockedReason>>>;

/// Nodes the writer pool refused during an executor's current scan.
type RefusedWriters = Arc<Mutex<BTreeSet<String>>>;

/// An executor's place in the writer pool's queue during one scan, which it
/// gives up when dropped unless [`Self::keep`] marks that the executor will
/// scan again on its own once a slot frees.
struct WriterQueuePlace<'a> {
    executor: &'a GraphExecutor,
    kept: bool,
}

impl<'a> WriterQueuePlace<'a> {
    fn new(executor: &'a GraphExecutor) -> Self {
        Self {
            executor,
            kept: false,
        }
    }

    /// Keeps the place for the host's next scan.
    fn keep(mut self) {
        self.kept = true;
    }
}

impl Drop for WriterQueuePlace<'_> {
    fn drop(&mut self) {
        if !self.kept {
            self.executor.leave_writer_queue();
        }
    }
}

/// One writer slot, returned to its pool on drop, with the build job cap its
/// node's run receives.
struct GraphWriterLease {
    build_jobs: Option<NonZeroUsize>,
    pool: Arc<GraphWriterPool>,
}

impl Drop for GraphWriterLease {
    fn drop(&mut self) {
        self.pool.release();
    }
}

type EnvironmentWaiters = Arc<Mutex<HashMap<EnvId, Vec<EnvironmentWaiter>>>>;

/// Remember the exact conflicting gate and access, so releasing one reader
/// cannot restart writer scans while other readers still exclude them.
struct EnvironmentWaiter {
    gate: Arc<RwLock<()>>,
    wake: Weak<Notify>,
    writer: bool,
}

impl EnvironmentWaiter {
    fn retain_until_available(&self) -> bool {
        let Some(wake) = self.wake.upgrade() else {
            return false;
        };
        let available = if self.writer {
            self.gate.try_write().is_ok()
        } else {
            self.gate.try_read().is_ok()
        };
        if available {
            wake.notify_one();
        }

        !available
    }
}

/// Both gates of an Env a host step holds for writing, from
/// [`GraphResources::write_environment`].
pub struct GraphEnvironmentLease {
    /// Held only for its release, which wakes the Env's waiters.
    _lease: EnvironmentLease,
}

/// Registration and guard release share one lock so no release can race past
/// a coordinator that has just observed contention.
struct EnvironmentLease {
    guard: Option<EnvironmentGuard>,
    id: EnvId,
    waiters: EnvironmentWaiters,
}

impl Drop for EnvironmentLease {
    fn drop(&mut self) {
        let mut waiters = self
            .waiters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        drop(self.guard.take());
        if let Some(waiting) = waiters.get_mut(&self.id) {
            waiting.retain(EnvironmentWaiter::retain_until_available);
            if waiting.is_empty() {
                waiters.remove(&self.id);
            }
        }
    }
}

/// Both lease kinds live through worker settlement and result persistence.
enum EnvironmentGuard {
    Read {
        _lease: tokio::sync::OwnedRwLockReadGuard<()>,
    },
    Write {
        _background: tokio::sync::OwnedRwLockWriteGuard<()>,
        _lease: tokio::sync::OwnedRwLockWriteGuard<()>,
    },
}

impl EnvironmentGuard {
    fn try_acquire(
        resources: &GraphResources,
        node: &GraphNode,
    ) -> Result<Self, EnvironmentContention> {
        let environment = resources.environment(&node.env_id);

        match node.execution.workspace_access {
            GraphWorkspaceAccess::SharedRead => Ok(Self::Read {
                _lease: EnvironmentContention::acquire_reader(environment)?,
            }),
            GraphWorkspaceAccess::BackgroundRead => Ok(Self::Read {
                _lease: EnvironmentContention::acquire_reader(
                    resources.background_readers(&node.env_id),
                )?,
            }),
            GraphWorkspaceAccess::ExclusiveWrite => Ok(Self::Write {
                _background: EnvironmentContention::acquire_writer(
                    resources.background_readers(&node.env_id),
                )?,
                _lease: EnvironmentContention::acquire_writer(environment)?,
            }),
        }
    }
}

struct EnvironmentContention {
    error: tokio::sync::TryLockError,
    gate: Arc<RwLock<()>>,
    writer: bool,
}

impl EnvironmentContention {
    fn acquire_reader(
        gate: Arc<RwLock<()>>,
    ) -> Result<tokio::sync::OwnedRwLockReadGuard<()>, Self> {
        gate.clone().try_read_owned().map_err(|error| Self {
            error,
            gate,
            writer: false,
        })
    }

    fn acquire_writer(
        gate: Arc<RwLock<()>>,
    ) -> Result<tokio::sync::OwnedRwLockWriteGuard<()>, Self> {
        gate.clone().try_write_owned().map_err(|error| Self {
            error,
            gate,
            writer: true,
        })
    }
}

#[cfg(test)]
#[path = "executor_test.rs"]
mod tests;

#[cfg(test)]
#[path = "executor_writer_test.rs"]
mod writer_tests;
