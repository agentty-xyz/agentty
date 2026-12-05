//! Graph inspector reads and snapshot-bound mutations through shared admission.

use std::collections::{BTreeMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

use ag_session::{
    CancelGraphNodeRequest, ContinueGraphNodeRequest, EnvId, ExecutionGraph,
    ExecutionGraphProgress, ExtendGraphBudgetRequest, ForgeKind, GraphControlRequest, GraphNode,
    GraphNodeContinuation, GraphNodeProgress, GraphNodeStatus, GraphProposalState, NodePublishWait,
    NodePullRequest, NodePullRequestLine, NodePullRequestState, NodeStackPlace,
    ResumeExecutionGraphRequest, STACK_LINK_KEY, STACK_UNAVAILABLE_KEY_PREFIX,
    WithdrawGraphNodeRequest, node_stack_places, records_in_graph_order,
};
use uuid::Uuid;

use super::command_gateway::{
    CommandDelivery, CommandInitiator, DiscardTaskWorktreeRequest, OrchestrationSwitch,
    SessionCallPoolExtension, SessionCommand, SessionMutation,
};
use super::{App, SessionManager};
use crate::app::service::AppServices;
use crate::app::session::RECLAIM_MIN_BYTES;
use crate::domain::graph_resource::{ReclaimOffer, format_size};
use crate::domain::node_commit::NodeCommitProgress;
use crate::domain::session::SessionId;
use crate::infra::db::{AppRepositories, TaskWorktreeState};
use crate::presentation::app_mode::{AppMode, ConfirmationViewMode};
use crate::presentation::execution_graph::{
    GraphActionTarget, GraphEditKind, GraphEditor, GraphView, GraphViewOutput, KeptWorktree,
};
use crate::presentation::graph_names::GraphNames;

/// What `v` says when the session has no recorded remote to check the
/// stored address against.
const UNREADABLE_REMOTE: &str = "Not opened: this session has no remote recorded from when it \
                                 started, so its address cannot be checked";

/// What `v` says when the repository's remote is on no supported forge.
const NO_FORGE: &str = "Not opened: this repository's remote is not on a supported forge";

/// What the inspector says of node worktrees held back by `wait`, with the
/// key that asks about publishing, when the user's decision holds them.
pub(crate) fn publish_hold_text(wait: &NodePublishWait) -> Option<String> {
    let wording = match wait {
        NodePublishWait::AwaitingConsent => "waits for your OK to publish",
        NodePublishWait::Declined => "publishing is off",
        NodePublishWait::NotConsented => "waits for your OK for the new remote",
        _ => return None,
    };

    Some(format!("{wording} (P)"))
}

impl App {
    pub(crate) async fn open_graph_view(&mut self, restore: ConfirmationViewMode) {
        let mut view = GraphView::new(restore);
        if let Err(error) = self.load_graph_view(&mut view).await {
            view.notice = error;
        }
        self.mode = AppMode::ExecutionGraph(Box::new(view));
    }

    /// Refresh is explicit so an action always targets what the user inspected.
    pub(crate) async fn load_graph_view(&self, view: &mut GraphView) -> Result<(), String> {
        let graph_id = view.graph().map(|graph| graph.id.clone());
        let snapshot = self
            .load_graph_snapshot(
                &view.restore.session_id,
                GraphSelection {
                    follows_approval: view.is_proposal_selected,
                    graph_id: graph_id.as_deref(),
                    keeps_proposal: view.is_proposal_selected,
                    node: if view.selects_first_node {
                        GraphNodeChoice::First
                    } else {
                        GraphNodeChoice::Index(view.selected_node)
                    },
                },
            )
            .await?;
        view.task_worktrees =
            SessionManager::task_worktree_usage(&self.services, &view.restore.session_id).await;
        (view.orchestrator_calls, view.is_orchestrating) =
            Self::orchestrator_state(self.services.db(), &view.restore.session_id).await;
        view.selects_first_node = false;
        view.selected_output = view
            .selected_output
            .min(snapshot.outputs.len().saturating_sub(1));
        view.selected_graph = snapshot.selected_graph;
        view.selected_node = snapshot.selected_node;
        view.graphs = snapshot.graphs;
        view.labels = snapshot.labels;
        view.names = snapshot.names;
        view.is_proposal_selected = snapshot.is_proposal_selected;
        view.proposal = snapshot.proposal;
        view.progress = snapshot.progress;
        view.outputs = snapshot.outputs;
        view.kept_worktree = self.selected_kept_worktree(view).await;
        view.pull_requests = self.graph_pull_requests(view).await;
        view.publish_hold = self.publish_hold(&view.restore.session_id);
        view.commits = Self::graph_commits(&self.services, view);

        Ok(())
    }

    /// What holds the node worktrees of `session_id` back while they wait
    /// for the user's decision to publish them, with the key that opens it.
    fn publish_hold(&self, session_id: &SessionId) -> Option<String> {
        publish_hold_text(
            &self
                .services
                .node_publish_statuses
                .session_wait(session_id.as_str())?,
        )
    }

    /// Whether the forge linked `record`'s pull request into a stack without
    /// a number: its ledger keeps the link key and no unavailable reason. An
    /// unreadable ledger counts as not linked, since the lines are
    /// informational.
    async fn is_linked_unnumbered(&self, record: &NodePullRequest) -> bool {
        let ledger = self
            .services
            .db()
            .node_pull_requests()
            .load_node_follow_up(&record.worktree, record.generation)
            .await
            .ok()
            .flatten()
            .unwrap_or_default();

        ledger.handled_keys.iter().any(|key| key == STACK_LINK_KEY)
            && !ledger
                .handled_keys
                .iter()
                .any(|key| key.starts_with(STACK_UNAVAILABLE_KEY_PREFIX))
    }

    /// The commits the selected graph's nodes are making, by node id.
    fn graph_commits(
        services: &AppServices,
        view: &GraphView,
    ) -> BTreeMap<String, NodeCommitProgress> {
        view.graph().map_or_default(|graph| {
            services
                .graph_activity
                .node_commits()
                .of_graph(&view.restore.session_id, &graph.id)
        })
    }

    /// The pull requests of the selected graph's standalone nodes, by node
    /// id, as the host stored them, each in its place among the graph's
    /// stacks. A worktree the host has not decided to publish has no record,
    /// so its node has none; unreadable records show none, since the lines
    /// are informational.
    async fn graph_pull_requests(&self, view: &GraphView) -> BTreeMap<String, NodePullRequestLine> {
        let Some(graph) = view.graph() else {
            return BTreeMap::new();
        };
        let records = self
            .session_node_pull_requests(&view.restore.session_id)
            .await;

        self.node_pull_request_lines(graph, &records)
            .await
            .into_iter()
            .map(|(record, line)| (record.node_id.clone(), line))
            .collect()
    }

    /// Every node pull request record of `session_id`; unreadable records
    /// read as none, since what shows them is informational.
    pub(crate) async fn session_node_pull_requests(
        &self,
        session_id: &str,
    ) -> Vec<NodePullRequest> {
        self.services
            .db()
            .node_pull_requests()
            .list_node_pull_requests(session_id)
            .await
            .unwrap_or_default()
    }

    /// The records of `graph`'s nodes among `records`, in the order `graph`
    /// lists its nodes, each with its line in its place among the graph's
    /// stacks.
    pub(crate) async fn node_pull_request_lines<'records>(
        &self,
        graph: &ExecutionGraph,
        records: &'records [NodePullRequest],
    ) -> Vec<(&'records NodePullRequest, NodePullRequestLine)> {
        let ordered = records_in_graph_order(graph, records);
        let mut linked_unnumbered = HashSet::new();
        for record in &ordered {
            if record.state == NodePullRequestState::Open
                && record.stack_number.is_none()
                && self.is_linked_unnumbered(record).await
            {
                linked_unnumbered.insert(record.worktree.clone());
            }
        }
        let places = node_stack_places(&ordered, &linked_unnumbered);

        ordered
            .into_iter()
            .map(|record| {
                let place = places.get(&record.worktree).copied().unwrap_or_default();

                (record, NodePullRequestLine::of(record, place))
            })
            .collect()
    }

    /// The sentence a confirmation adds to say which open pull requests of
    /// `session_id` stay open when it removes work: all of the session's, or
    /// only the one of `node`, a graph and node id, when that alone is
    /// removed. Empty when there is none. Unreadable records say nothing,
    /// since the sentence is informational and removal never touches them.
    pub(crate) async fn stay_open_clause(
        &self,
        session_id: &str,
        node: Option<(&str, &str)>,
    ) -> String {
        let records = self
            .services
            .db()
            .node_pull_requests()
            .list_node_pull_requests(session_id)
            .await
            .unwrap_or_default();
        let lines = records
            .iter()
            .filter(|record| {
                node.is_none_or(|(graph_id, node_id)| {
                    record.graph_id == graph_id && record.node_id == node_id
                })
            })
            // The clause names pull requests only, so their stack place is
            // not read.
            .map(|record| NodePullRequestLine::of(record, NodeStackPlace::Alone))
            .collect::<Vec<_>>();

        NodePullRequestLine::stay_open_clause(&lines)
    }

    /// Opens the pull request of the selected node in the browser and says
    /// what it did. The stored address opens only when it is exactly the
    /// one this repository's remote composes for the pull request's number
    /// on its forge, so a record never sends the user anywhere else.
    pub(crate) async fn open_node_pull_request(&self, view: &GraphView) -> String {
        let Some(line) = view.selected_pull_request() else {
            return "This node has no pull request yet".into();
        };
        let (Some(display_id), Some(url)) = (&line.display_id, &line.url) else {
            return format!(
                "Its {} has no address to open yet",
                line.forge
                    .map_or("pull request", ForgeKind::review_request_name)
            );
        };
        let Ok(repo_url) = crate::app::node_pull_request::session_repo_url(
            self.services.db(),
            &view.restore.session_id,
        )
        .await
        else {
            return UNREADABLE_REMOTE.into();
        };
        let Ok(remote) = self
            .services
            .review_request_client()
            .detect_remote(repo_url)
        else {
            return NO_FORGE.into();
        };
        if remote.review_request_url(display_id).as_deref() != Some(url.as_str()) {
            return format!(
                "Not opened: the address stored for {display_id} is not on this repository's \
                 remote"
            );
        }
        self.open_screen_link(url);

        format!("Opening {display_id} in the browser")
    }

    /// The worktree the selected node of `view` owns, kept ready or with a
    /// removal that keeps failing, with what it holds that exists nowhere
    /// else. Unreadable records show none.
    async fn selected_kept_worktree(&self, view: &GraphView) -> Option<KeptWorktree> {
        let node = view.graph()?.nodes.get(view.selected_node)?;
        let EnvId::TaskWorktree(id) = &node.env_id else {
            return None;
        };
        let row = self
            .services
            .db()
            .task_worktrees()
            .load_task_worktree(id)
            .await
            .ok()
            .flatten()
            .filter(|row| node.parent_id.is_none() && row.state != TaskWorktreeState::Creating)?;
        let work = SessionManager::task_worktree_work(&self.services, &row).await;

        Some(KeptWorktree {
            holds_commits: work.commits,
            holds_uncommitted: work.uncommitted,
            id: id.clone(),
            session_ended: SessionManager::session_has_ended(
                &self.services,
                id.session_id.as_str(),
            )
            .await,
        })
    }

    /// Refreshes the open notes panel or graph inspector of one of
    /// `session_ids` after their sessions changed.
    pub(crate) async fn refresh_panels(&mut self, session_ids: &HashSet<SessionId>) {
        self.refresh_notes_panel(session_ids).await;
        self.refresh_graph_worktree_use(session_ids).await;
    }

    /// Updates the open inspector's worktree use and node commits when one
    /// of `session_ids` is its session, as a worktree notice or removal, or
    /// a commit step, reports it. The rest of the snapshot stays as the user
    /// inspected it, since actions target it.
    pub(crate) async fn refresh_graph_worktree_use(&mut self, session_ids: &HashSet<SessionId>) {
        if let AppMode::ExecutionGraph(view) = &mut self.mode
            && session_ids.contains(view.restore.session_id.as_str())
        {
            view.task_worktrees =
                SessionManager::task_worktree_usage(&self.services, &view.restore.session_id).await;
            view.commits = Self::graph_commits(&self.services, view);
        }
    }

    /// Returns what the graph view shows of the orchestrator of
    /// `session_id`: the provider calls it allotted and its pool, or `None`
    /// when it is off or its state cannot be read, since the count is
    /// informational; and whether it is on, or `None` when the session never
    /// orchestrated, so `O` has nothing to switch.
    pub(super) async fn orchestrator_state(
        db: &AppRepositories,
        session_id: &str,
    ) -> (Option<(u64, u64)>, Option<bool>) {
        let orchestration = db
            .session_orchestration()
            .load_session_orchestration(session_id)
            .await
            .ok()
            .flatten();
        let calls = orchestration
            .as_ref()
            .filter(|orchestration| orchestration.is_enabled)
            .map(|orchestration| {
                (
                    orchestration.provider_call_allotted_count,
                    orchestration.provider_call_pool_limit,
                )
            });

        (
            calls,
            orchestration.map(|orchestration| orchestration.is_enabled),
        )
    }

    /// Starts measuring, off the key handler, what freeing disk space in
    /// the standalone worktrees of `view`'s session would delete; the view
    /// says so until [`Self::apply_reclaim_offer`] opens the confirmation.
    pub(crate) fn start_reclaim_offer(&self, view: &mut GraphView) {
        view.reclaim_loading = true;
        view.notice = "Measuring what can be freed...".into();
        let services = self.services.clone();
        let session_id = view.restore.session_id.clone();
        self.services
            .track_cleanup_task(crate::app::spawn::spawn_detached(async move {
                let offer = SessionManager::reclaim_offer(&services, session_id.as_str()).await;
                let _ = services
                    .event_sender()
                    .send(crate::app::AppEvent::ReclaimOfferLoaded(session_id, offer));
            }));
    }

    /// Opens the confirmation of the open inspector of `session_id` that
    /// waits for `offer`, keeping only what its listing can show, or says
    /// there is nothing to free. Any other mode is left alone.
    pub(crate) fn apply_reclaim_offer(&mut self, session_id: &SessionId, offer: ReclaimOffer) {
        let AppMode::ExecutionGraph(view) = &mut self.mode else {
            return;
        };
        if &view.restore.session_id != session_id || !view.reclaim_loading {
            return;
        }
        view.reclaim_loading = false;
        if offer.is_empty() {
            view.notice = format!(
                "Nothing to free: no parked worktree of this session has an ignored directory of \
                 at least {} that its tracked .gitignore files name",
                format_size(RECLAIM_MIN_BYTES)
            );

            return;
        }
        let offer = offer.fit(GraphView::RECLAIM_LISTING_ROWS);
        view.reclaim_shown.set(false);
        view.notice.clear();
        view.notice_scroll = 0;
        view.editor = Some(GraphEditor {
            input: crate::domain::input::InputState::default(),
            kind: GraphEditKind::ReclaimSpace,
            needs_reconciliation: false,
        });
        view.reclaim_offer = Some(offer);
    }

    /// Reads a session's graphs, its latest proposal, and the selected
    /// graph's live progress and selected-node outputs in one pass, which
    /// fails as a whole. The terminal inspector and the session API share
    /// it, so both show the same snapshot.
    pub(crate) async fn load_graph_snapshot(
        &self,
        session_id: &str,
        selection: GraphSelection<'_>,
    ) -> Result<GraphSnapshot, String> {
        let graphs = self.services.db().graphs();
        let mut selected_id = selection.graph_id.map(str::to_string);
        let proposal = self
            .services
            .db()
            .graph_proposals()
            .latest(session_id)
            .await
            .map_err(|error| error.to_string())?;
        let is_proposal_selected = selection.keeps_proposal
            && proposal
                .as_ref()
                .is_some_and(|state| state.version.approval.is_none());
        if selection.follows_approval
            && let Some(approval) = proposal
                .as_ref()
                .and_then(|state| state.version.approval.as_ref())
        {
            selected_id = Some(approval.graph_id.clone());
        }
        let definitions = graphs
            .list_graphs(session_id)
            .await
            .map_err(|error| error.to_string())?;
        let labels = graphs
            .graph_labels(session_id)
            .await
            .map_err(|error| error.to_string())?;
        let names = GraphNames::new(
            &definitions,
            &self.services.launched_graph_ids(session_id).await?,
            &labels,
        );
        let selected_graph = selected_id
            .and_then(|id| definitions.iter().position(|graph| graph.id == id))
            .unwrap_or(0);
        let progress = match definitions
            .get(selected_graph)
            .filter(|_| !is_proposal_selected)
        {
            Some(graph) => self
                .services
                .execution_graph_progress(&graph.id)
                .await
                .map_err(|error| error.to_string())?,
            None => None,
        };
        let selected_node = selection.node.index(
            definitions
                .get(selected_graph)
                .filter(|_| !is_proposal_selected),
            progress.as_ref(),
        );
        let mut outputs = Vec::new();
        if let Some(node) = progress
            .as_ref()
            .and_then(|progress| progress.nodes.get(selected_node))
        {
            for result in &node.results {
                if let Some(stored) = graphs
                    .load_result(&result.reference.id)
                    .await
                    .map_err(|error| error.to_string())?
                {
                    outputs.push(GraphViewOutput::new(result.clone(), stored.body));
                }
            }
        }

        Ok(GraphSnapshot {
            graphs: definitions,
            is_proposal_selected,
            labels,
            names,
            outputs,
            progress,
            proposal,
            selected_graph,
            selected_node,
        })
    }

    /// Refreshes a rejected draft only while its original target remains
    /// actionable.
    pub(crate) async fn reconcile_graph_editor(&self, view: &mut GraphView) -> Result<(), String> {
        let mut refreshed = view.clone();
        self.load_graph_view(&mut refreshed).await?;
        if !view.can_reconcile_editor(&refreshed) {
            return Err(
                "The original target changed or no longer accepts this action. Draft retained; \
                 Esc discards it."
                    .into(),
            );
        }
        refreshed
            .editor
            .as_mut()
            .ok_or("No graph editor")?
            .needs_reconciliation = false;
        *view = refreshed;

        Ok(())
    }

    /// Reject a superseded graph/execution/output before admitting an action.
    pub(crate) async fn apply_graph_view_action(
        &mut self,
        view: &GraphView,
        action: GraphViewAction,
    ) -> Result<(), String> {
        // Freeing space acts on the session's worktrees, not on the graph
        // snapshot, and only on what the user saw listed.
        if matches!(action, GraphViewAction::ReclaimSpace) {
            let offer = view.reclaim_offer.clone().ok_or(ACTION_UNAVAILABLE)?;
            if !view.reclaim_shown.get() {
                return Err(
                    "Make the terminal taller so every listed directory shows, then confirm again"
                        .into(),
                );
            }
            SessionManager::spawn_reclaim(
                &self.services,
                &view.restore.session_id,
                offer,
                view.disk_needed(),
            );

            return Ok(());
        }
        let graph = view.graph().ok_or("No graph selected")?;
        let current = self
            .services
            .execution_graph_progress(&graph.id)
            .await
            .map_err(|error| error.to_string())?
            .ok_or("Graph no longer exists")?;
        let snapshot = view.progress.as_ref().ok_or("No graph progress")?;
        if snapshot.graph_id != graph.id
            || snapshot.revision != graph.revision
            || current.session_id != graph.session_id
            || current.revision != graph.revision
            || current.nodes != snapshot.nodes
            || current.status != snapshot.status
        {
            return Err(GRAPH_CHANGED.into());
        }
        let confirmed_cancel = matches!(
            action,
            GraphViewAction::Cancel | GraphViewAction::CancelNode
        );
        let request = action.mutation(view.action_target())?;
        if confirmed_cancel {
            self.confirm_worktree_cancels(view);
        }
        self.admit_session_command(SessionCommand::new(
            CommandInitiator::SessionView,
            CommandDelivery::Admission {
                request,
                response_tx: None,
            },
        ))
        .await
        .map_err(|error| error.to_string())
    }

    /// Switches the orchestrator of `view`'s session, and its automatic
    /// turns with it, on or off, whatever graph or proposal the view shows.
    pub(crate) async fn switch_orchestrator(
        &mut self,
        view: &GraphView,
        is_enabled: bool,
    ) -> Result<(), String> {
        self.admit_session_command(SessionCommand::new(
            CommandInitiator::SessionView,
            CommandDelivery::Admission {
                request: SessionMutation::SetOrchestration(OrchestrationSwitch {
                    is_enabled,
                    session_id: view.restore.session_id.clone(),
                }),
                response_tx: None,
            },
        ))
        .await
        .map_err(|error| error.to_string())
    }

    /// Records that the user confirmed, through a prompt that said so,
    /// canceling the running standalone owners of `view` that the cancel
    /// stops: the selected one for a node cancel, every one for a graph
    /// cancel. Their worktrees may then go with their uncommitted changes.
    fn confirm_worktree_cancels(&self, view: &GraphView) {
        let (Some(graph), Some(progress)) = (view.graph(), view.progress.as_ref()) else {
            return;
        };
        let editing_node = view
            .editor
            .as_ref()
            .is_some_and(|editor| editor.kind == GraphEditKind::CancelNode);
        for (index, (node, state)) in graph.nodes.iter().zip(&progress.nodes).enumerate() {
            if !editing_node || index == view.selected_node {
                self.confirm_owner_cancel(node, state);
            }
        }
    }

    /// Records that the user confirmed canceling `node`, as `state` shows
    /// it, through a prompt that said what the cancel drops: when `node`
    /// owns a standalone worktree and its latest execution is queued or
    /// running, that execution's worktree may then go with its uncommitted
    /// changes. The inspector and the chat's cancel both record here.
    pub(crate) fn confirm_owner_cancel(&self, node: &GraphNode, state: &GraphNodeProgress) {
        if let (EnvId::TaskWorktree(worktree), None, Some(execution)) =
            (&node.env_id, &node.parent_id, state.executions.last())
            && matches!(
                state.status,
                GraphNodeStatus::Queued | GraphNodeStatus::Running
            )
        {
            self.services
                .task_worktree_ledger
                .confirm_cancel(worktree.clone(), execution.clone());
        }
    }

    pub(crate) fn graph_editor_action(view: &GraphView) -> Result<GraphViewAction, String> {
        let editor = view.editor.as_ref().ok_or("No graph editor")?;
        let text = editor.input.text().trim();
        match editor.kind {
            GraphEditKind::Cancel if text == "cancel" => Ok(GraphViewAction::Cancel),
            GraphEditKind::Cancel => Err("Type cancel to confirm graph cancellation".into()),
            GraphEditKind::Withdraw => Ok(GraphViewAction::Withdraw),
            GraphEditKind::CancelNode if text == "cancel" => Ok(GraphViewAction::CancelNode),
            GraphEditKind::CancelNode => Err(format!(
                "Type cancel to confirm stopping node {}",
                view.node().map_or_default(|node| node.node_id.as_str())
            )),
            GraphEditKind::DiscardWorktree if text == "discard" => {
                Ok(GraphViewAction::DiscardWorktree { confirmed: true })
            }
            GraphEditKind::DiscardWorktree => {
                Err("Type discard to confirm deleting the worktree with the work it holds".into())
            }
            GraphEditKind::ReclaimSpace if text == "reclaim" => Ok(GraphViewAction::ReclaimSpace),
            GraphEditKind::ReclaimSpace => {
                Err("Type reclaim to confirm deleting the directories listed".into())
            }
            GraphEditKind::ExtendBudget => text
                .parse::<usize>()
                .map_err(|_| GraphViewAction::budget_range_error())
                .and_then(GraphViewAction::extend_budget),
            GraphEditKind::ExtendPool => text
                .parse::<usize>()
                .map_err(|_| GraphViewAction::budget_range_error())
                .and_then(GraphViewAction::extend_pool),
            GraphEditKind::Reply => GraphViewAction::reply(text),
        }
    }
}

/// Refusal of an action chosen from a graph snapshot that no longer holds.
pub(crate) const GRAPH_CHANGED: &str =
    "Graph changed; refresh the view and inspect it before acting again.";

/// Refusal of an action its target does not take.
pub(crate) const ACTION_UNAVAILABLE: &str = "Action unavailable for this snapshot";

/// Who the terminal records as withdrawing a node.
const USER_ACTOR: &str = "user";

pub(crate) enum GraphViewAction {
    Accept,
    Cancel,
    /// Cancels the selected node's running execution after its typed
    /// confirmation.
    CancelNode,
    Continue(GraphNodeContinuation),
    /// Discards the worktree of the selected parked standalone node.
    DiscardWorktree {
        /// Whether the user confirmed deleting the commits on its branch.
        /// Whether the user typed `discard` for what it holds.
        confirmed: bool,
    },
    /// Adds this many provider calls to the exhausted budget.
    ExtendBudget(usize),
    /// Frees the ignored worktree directories the inspector listed.
    ReclaimSpace,
    /// Adds this many provider calls to the session's pool.
    ExtendPool(usize),
    Resume,
    /// Switches the session's orchestrator on or off, which the session API
    /// asks for; the terminal switches it with its own key.
    SetOrchestrator(bool),
    /// Withdraws the selected node, which never started, with its unstarted
    /// dependents.
    Withdraw,
}

impl GraphViewAction {
    /// Adds `additional_calls` provider calls, refusing a number outside
    /// `1..=`[`ExtendGraphBudgetRequest::MAX_ADDITIONAL_CALLS`].
    pub(crate) fn extend_budget(additional_calls: usize) -> Result<Self, String> {
        if (1..=ExtendGraphBudgetRequest::MAX_ADDITIONAL_CALLS).contains(&additional_calls) {
            return Ok(Self::ExtendBudget(additional_calls));
        }

        Err(Self::budget_range_error())
    }

    /// Adds `additional_calls` provider calls to the session's pool, refusing
    /// a number outside the range of a budget extension.
    pub(crate) fn extend_pool(additional_calls: usize) -> Result<Self, String> {
        if (1..=ExtendGraphBudgetRequest::MAX_ADDITIONAL_CALLS).contains(&additional_calls) {
            return Ok(Self::ExtendPool(additional_calls));
        }

        Err(Self::budget_range_error())
    }

    /// Replies with `text` as revision guidance, refusing a blank reply.
    pub(crate) fn reply(text: &str) -> Result<Self, String> {
        let message = text.trim();
        if message.is_empty() {
            return Err("Enter a reply".into());
        }

        Ok(Self::Continue(GraphNodeContinuation::Reply {
            attachments: Vec::new(),
            message: message.to_string(),
        }))
    }

    /// A retry of a node whose work is done and uncommitted runs only its
    /// commit; guidance on it, like any other continuation, runs its turn
    /// again.
    fn retry_commit_when_uncommitted(
        kind: GraphNodeContinuation,
        status: GraphNodeStatus,
    ) -> GraphNodeContinuation {
        match kind {
            GraphNodeContinuation::Retry if status == GraphNodeStatus::Uncommitted => {
                GraphNodeContinuation::RetryCommit
            }
            kind => kind,
        }
    }

    /// Builds the mutation that applies this action to `target`, refusing
    /// an action `target` does not take. Every frontend admits the same
    /// mutation for the same action.
    pub(crate) fn mutation(self, target: GraphActionTarget<'_>) -> Result<SessionMutation, String> {
        let graph = target.graph.ok_or("No graph selected")?;
        let control = GraphControlRequest {
            graph_id: graph.id.clone(),
            revision: graph.revision,
        };

        Ok(match self {
            Self::Accept if let Some(output) = target.output.filter(|_| target.can_accept()) => {
                SessionMutation::AcceptExecutionGraphResult {
                    reference: Box::new(output.result.reference.clone()),
                }
            }
            Self::Cancel if target.can_cancel() => {
                SessionMutation::CancelExecutionGraph { request: control }
            }
            Self::Withdraw
                if let Some(node) = target.node_progress().filter(|_| target.can_withdraw()) =>
            {
                SessionMutation::WithdrawExecutionGraphNode {
                    request: WithdrawGraphNodeRequest {
                        action_id: Uuid::new_v4().to_string(),
                        actor: USER_ACTOR.to_string(),
                        graph: control,
                        node_id: node.node_id.clone(),
                    },
                }
            }
            Self::CancelNode
                if let Some((node, execution)) = target
                    .node_progress()
                    .filter(|_| target.can_cancel_node())
                    .and_then(|node| Some((node, node.executions.last()?))) =>
            {
                SessionMutation::CancelExecutionGraphNode {
                    request: Box::new(CancelGraphNodeRequest {
                        execution: execution.clone(),
                        graph: control,
                        node_id: node.node_id.clone(),
                    }),
                }
            }
            Self::DiscardWorktree { confirmed }
                if let Some(worktree) = target.discardable_worktree() =>
            {
                SessionMutation::DiscardTaskWorktree {
                    request: Box::new(DiscardTaskWorktreeRequest {
                        confirmed,
                        graph: control,
                        node_id: graph.nodes[target.node].id.clone(),
                        worktree: worktree.clone(),
                    }),
                }
            }
            Self::Resume if target.can_resume() => SessionMutation::ResumeExecutionGraph {
                request: ResumeExecutionGraphRequest { graph: control },
            },
            Self::ExtendBudget(additional_calls)
                if let Some(budget_id) = target
                    .exhausted_budget()
                    .filter(|_| target.can_extend_budget()) =>
            {
                SessionMutation::ExtendExecutionGraphBudget {
                    request: ExtendGraphBudgetRequest {
                        action_id: Uuid::new_v4().to_string(),
                        additional_calls,
                        budget_id: budget_id.to_string(),
                        graph: control,
                    },
                }
            }
            Self::ExtendPool(additional_calls) => {
                SessionMutation::ExtendSessionCallPool(SessionCallPoolExtension {
                    action_id: Uuid::new_v4().to_string(),
                    additional_calls,
                    session_id: graph.session_id.clone(),
                })
            }
            Self::SetOrchestrator(is_enabled) => {
                SessionMutation::SetOrchestration(OrchestrationSwitch {
                    is_enabled,
                    session_id: graph.session_id.clone(),
                })
            }
            Self::Continue(kind) => Self::continue_mutation(kind, target, graph)?,
            _ => return Err(ACTION_UNAVAILABLE.into()),
        })
    }

    /// The mutation that retries a node or answers it with guidance, when
    /// `target` takes that continuation.
    fn continue_mutation(
        kind: GraphNodeContinuation,
        target: GraphActionTarget<'_>,
        graph: &ExecutionGraph,
    ) -> Result<SessionMutation, String> {
        let is_offered = match &kind {
            GraphNodeContinuation::Retry => target.can_retry(),
            _ => target.can_continue(),
        };
        if !is_offered {
            return Err(ACTION_UNAVAILABLE.into());
        }
        let node = target.node_progress().ok_or("No node selected")?;

        Ok(SessionMutation::ContinueExecutionGraphNode {
            request: Box::new(ContinueGraphNodeRequest {
                action_id: Uuid::new_v4().to_string(),
                execution: node
                    .executions
                    .last()
                    .ok_or("No execution selected")?
                    .clone(),
                graph_id: graph.id.clone(),
                kind: Self::retry_commit_when_uncommitted(kind, node.status),
                node_id: node.node_id.clone(),
                revision: graph.revision,
            }),
        })
    }

    fn budget_range_error() -> String {
        format!(
            "Enter a whole number of provider calls from 1 to {}",
            ExtendGraphBudgetRequest::MAX_ADDITIONAL_CALLS
        )
    }
}

/// Which graph and node [`App::load_graph_snapshot`] selects.
pub(crate) struct GraphSelection<'a> {
    /// Selects the latest proposal's approved graph instead of `graph_id`
    /// once that proposal is approved.
    pub(crate) follows_approval: bool,
    /// Graph to select; a graph the session does not have, or `None`,
    /// selects its first graph.
    pub(crate) graph_id: Option<&'a str>,
    /// Keeps the latest proposal selected while it is unapproved, without
    /// reading graph progress.
    pub(crate) keeps_proposal: bool,
    /// Node of the selected graph to select.
    pub(crate) node: GraphNodeChoice<'a>,
}

/// A node chosen by declaration position, by identity, or as the first row
/// of the inspector's list.
pub(crate) enum GraphNodeChoice<'a> {
    /// The node the inspector lists first: the first top-level node, even
    /// when a child is declared before it.
    First,
    /// The node at this position, or the last one when the graph has fewer.
    Index(usize),
    /// The node with this identity, or the first one when the graph has
    /// none.
    Id(&'a str),
}

impl GraphNodeChoice<'_> {
    /// Returns the position of the chosen node of `graph` in `progress`, or
    /// zero when there is no progress.
    fn index(
        &self,
        graph: Option<&ExecutionGraph>,
        progress: Option<&ExecutionGraphProgress>,
    ) -> usize {
        let nodes = progress.map_or_default(|progress| progress.nodes.as_slice());
        match self {
            Self::First => graph
                .and_then(|graph| GraphNode::hierarchy_order(&graph.nodes).first().copied())
                .map_or(0, |placement| placement.index)
                .min(nodes.len().saturating_sub(1)),
            Self::Index(index) => (*index).min(nodes.len().saturating_sub(1)),
            Self::Id(node_id) => nodes
                .iter()
                .position(|node| node.node_id == *node_id)
                .unwrap_or(0),
        }
    }
}

/// One consistent read of a session's graphs from
/// [`App::load_graph_snapshot`].
pub(crate) struct GraphSnapshot {
    /// The session's graph definitions in creation order.
    pub(crate) graphs: Vec<ExecutionGraph>,
    /// Whether the unapproved latest proposal stays selected.
    pub(crate) is_proposal_selected: bool,
    /// Purpose labels of the labeled graphs, by graph identity.
    pub(crate) labels: BTreeMap<String, String>,
    /// How every view names the session's graphs.
    pub(crate) names: GraphNames,
    /// Outputs of the selected node with their stored bodies.
    pub(crate) outputs: Vec<GraphViewOutput>,
    /// Live progress of the selected graph, unless the proposal is selected.
    pub(crate) progress: Option<ExecutionGraphProgress>,
    /// The session's latest proposal.
    pub(crate) proposal: Option<GraphProposalState>,
    /// Position of the selected graph in `graphs`.
    pub(crate) selected_graph: usize,
    /// Position of the selected node in `progress`.
    pub(crate) selected_node: usize,
}

/// Opaque token of what an action on `graph` is checked against, as
/// [`App::apply_graph_view_action`] compares it: the graph's identity,
/// session, and revision, and its live status and node progress, and the
/// call pool limit and orchestrator switch of its session, so that an
/// extension or a switch applied from a snapshot cannot be applied again from
/// it. It is stable within one process.
pub(crate) fn graph_snapshot_token(
    graph: &ExecutionGraph,
    progress: Option<&ExecutionGraphProgress>,
    (pool_limit, is_orchestrating): (Option<u64>, Option<bool>),
) -> String {
    let mut hasher = DefaultHasher::new();
    pool_limit.hash(&mut hasher);
    is_orchestrating.hash(&mut hasher);
    graph.id.hash(&mut hasher);
    graph.session_id.as_str().hash(&mut hasher);
    graph.revision.hash(&mut hasher);
    format!(
        "{:?}",
        progress.map(|progress| (progress.status, &progress.nodes))
    )
    .hash(&mut hasher);

    format!("{:016x}", hasher.finish())
}

#[cfg(test)]
#[path = "graph_view_test.rs"]
pub(crate) mod tests;
