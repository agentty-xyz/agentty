//! Automatic orchestrator turns: turns the host starts without the user on
//! the settlement events of an orchestrated session that no turn claimed,
//! once the whole session is quiescent.
//!
//! The turn itself writes nothing: it runs read-only with its branch
//! effects withheld, makes at most three provider attempts, and runs only
//! with its own brief. The directives it may send, the ones in
//! [`AUTOMATIC_DIRECTIVE_KINDS`], do start work that writes: a graph it
//! starts or extends runs nodes that edit the session worktree, and a node
//! that does auto-commits and pushes a published branch. That work stays
//! within the session's pool, its bound on unsettled nodes, two structural
//! directives per response, and the cap on automatic turns in a row.
//!
//! A turn holds the events it shows from the moment it is queued. One that
//! fails, is stopped, or cannot start gives them to the user's next turn,
//! and no automatic turn starts on them again.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use ag_protocol::GraphDirectiveKind;
use ag_session::{GraphBlockedReason, GraphNodeStatus};
use askama::Template;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::app::orchestration_event::settlement_label;
use crate::app::service::{AppServices, SessionUpdateVersionMap};
use crate::app::session::SessionTaskService;
use crate::app::{App, AppEvent};
use crate::domain::session::{SessionId, Status};
use crate::domain::session_message::SessionTranscript;
use crate::domain::transcript_notice::TranscriptNotice;
use crate::domain::transient_message::GeneratedTurnLabels;
use crate::domain::turn_prompt::TurnPrompt;
use crate::infra::db::{
    AppRepositories, AutomaticTurnClaim, AutomaticTurnRelease, DbError,
    ORCHESTRATOR_TURN_OPERATION_KIND, OrchestrationEventRecord, OrchestratorDirectiveState,
    SessionOrchestration,
};
use crate::presentation::execution_graph::outputs_awaiting_acceptance;

/// Directive kinds an automatic turn may send: the ones that start or
/// continue work within the pool. Accepting an output, canceling or
/// withdrawing a node, which discard work or planned work, and answering a
/// node stay with the user.
pub(crate) const AUTOMATIC_DIRECTIVE_KINDS: &[GraphDirectiveKind] = &[
    GraphDirectiveKind::StartGraph,
    GraphDirectiveKind::ExpandGraph,
    GraphDirectiveKind::ResumeGraph,
    GraphDirectiveKind::ExtendBudget,
];

/// How long a look whose read failed waits before it looks again.
const LOOK_AGAIN_AFTER_FAILED_READ: std::time::Duration = std::time::Duration::from_secs(10);

/// The operation kinds of a session's chat turns, the user's and automatic
/// ones, including read-only orchestrator turns.
const TURN_OPERATION_KINDS: &[&str] = &["reply", "start_prompt", ORCHESTRATOR_TURN_OPERATION_KIND];

/// Settlements a start notice names before it counts the rest.
const NOTICE_EVENTS: usize = 3;

/// The labels an automatic turn shows while it waits and runs.
pub(crate) fn automatic_turn_labels() -> GeneratedTurnLabels {
    GeneratedTurnLabels {
        active: "Reviewing graph results...".to_string(),
        queued: "review graph results".to_string(),
    }
}

/// The host's whole message of an automatic turn: it names no node, graph,
/// or text a model or node wrote, which reach the turn only inside its
/// fenced status block.
#[derive(Template)]
#[template(path = "orchestrator_automatic_turn_prompt.md", escape = "none")]
struct AutomaticTurnPrompt {
    /// Automatic turns the session may run in a row.
    cap: u64,
    /// This turn's place in the row.
    ordinal: u64,
}

/// The prompt of the `ordinal`th automatic turn in a row.
pub(crate) fn automatic_turn_prompt(ordinal: u64) -> String {
    AutomaticTurnPrompt {
        cap: SessionOrchestration::AUTOMATIC_TURN_CAP,
        ordinal,
    }
    .render()
    .unwrap_or_default()
}

/// What a session's state says about starting an automatic turn there.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct QuiescenceFacts {
    /// The session's status.
    pub(crate) status: Status,
    /// Whether the session's worker runs or holds any work: a turn of any
    /// kind, a queued message, or a queued generated turn.
    pub(crate) has_worker_work: bool,
    /// Whether a settlement reconcile of the session is in flight.
    pub(crate) is_reconciling: bool,
    /// A decision that waits for the user, other than a node's: a graph
    /// proposal of theirs that generates or awaits their approval
    /// ([`Busy::Proposal`]), or a cancel the orchestrator asked them to
    /// confirm ([`Busy::Confirmation`]).
    pub(crate) user_decision: Option<Busy>,
    /// Every node of every graph of the session.
    pub(crate) nodes: Vec<NodeFacts>,
}

/// What one node's state says about starting an automatic turn.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NodeFacts {
    /// Its status as the inspector projects it.
    pub(crate) status: GraphNodeStatus,
    /// Why it cannot dispatch, when it is pending.
    pub(crate) blocked: Vec<GraphBlockedReason>,
    /// Whether its output awaits the user's acceptance.
    pub(crate) awaits_acceptance: bool,
    /// Whether its latest execution ended but its settlement is not stored
    /// yet.
    pub(crate) is_settling: bool,
}

/// Why a session is not quiescent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Busy {
    /// The session is not review-ready: it works, asks, merges, or ended.
    Status,
    /// Its worker runs or holds work.
    Worker,
    /// A settlement reconcile is in flight, so a wave's events may not all
    /// be recorded yet.
    Reconciling,
    /// A graph proposal is the user's to approve.
    Proposal,
    /// A cancel is the user's to confirm.
    Confirmation,
    /// A node is queued, running, or settling.
    NodeWorks,
    /// A node asks a question, which the user is shown.
    NodeAsks,
    /// A node's output awaits the user's acceptance.
    OutputAwaitsAcceptance,
    /// A node waits for a resource the host frees on its own, so the graph
    /// moves on without a turn.
    NodeWaits,
    /// A graph waits for the user to resume it.
    Paused,
}

/// Whether a session in `facts` is quiescent: nothing runs or will run on
/// its own, and nothing waits for the user, so a session in `Question` never
/// has an automatic turn queued. A failed node or graph is
/// quiescent, since that is what an automatic turn acts on, and so is a
/// node blocked by what the brief tells the orchestrator and only a
/// directive or the user lifts: a spent budget, the worktree limit, a
/// dependency that cannot be met, or a withdrawal. The pool is the claim's
/// to check, in the transaction that spends it.
///
/// # Errors
/// Returns the first reason the session is busy.
pub(crate) fn quiescence(facts: &QuiescenceFacts) -> Result<(), Busy> {
    if !matches!(facts.status, Status::Review | Status::Watching) {
        return Err(Busy::Status);
    }
    if facts.has_worker_work {
        return Err(Busy::Worker);
    }
    if facts.is_reconciling {
        return Err(Busy::Reconciling);
    }
    if let Some(decision) = facts.user_decision {
        return Err(decision);
    }

    facts.nodes.iter().try_for_each(node_quiescence)
}

/// Whether one node lets its session be quiescent.
fn node_quiescence(node: &NodeFacts) -> Result<(), Busy> {
    if node.is_settling
        || matches!(
            node.status,
            GraphNodeStatus::Queued | GraphNodeStatus::Running
        )
    {
        return Err(Busy::NodeWorks);
    }
    if node.status == GraphNodeStatus::AwaitingAnswers {
        return Err(Busy::NodeAsks);
    }
    if node.awaits_acceptance {
        return Err(Busy::OutputAwaitsAcceptance);
    }
    if node.status != GraphNodeStatus::Pending {
        return Ok(());
    }

    blocked_quiescence(&node.blocked)
}

/// Whether a pending node blocked by every reason in `blocked` lets its
/// session be quiescent, decided by the whole list: a resume only the user
/// gives keeps it busy, a reason only a directive or the user lifts makes
/// it quiescent whatever else it waits for, and a node that waits only for
/// what the host frees on its own keeps it busy.
fn blocked_quiescence(blocked: &[GraphBlockedReason]) -> Result<(), Busy> {
    let mut lifted_only_by_a_directive = false;
    for reason in blocked {
        match reason {
            GraphBlockedReason::ResumeRequired => return Err(Busy::Paused),
            GraphBlockedReason::Dependency { .. }
            | GraphBlockedReason::BudgetExhausted(_)
            | GraphBlockedReason::WorktreeLimit { .. }
            | GraphBlockedReason::Withdrawn(_) => lifted_only_by_a_directive = true,
            GraphBlockedReason::EnvironmentBusy
            | GraphBlockedReason::AwaitingDispatch
            | GraphBlockedReason::WriterCapacity { .. }
            | GraphBlockedReason::AwaitingParentWorktree
            | GraphBlockedReason::WorktreeConflict(_)
            | GraphBlockedReason::DiskSpace { .. } => {}
        }
    }

    if lifted_only_by_a_directive {
        Ok(())
    } else {
        Err(Busy::NodeWaits)
    }
}

impl AppServices {
    /// Reads what `session_id`'s graphs, proposals, directives, and turn
    /// operations say about starting an automatic turn, beside the
    /// `status` and `has_worker_work` the app holds.
    ///
    /// # Errors
    /// Returns why a graph, proposal, or directive could not be read.
    pub(crate) async fn quiescence_facts(
        &self,
        session_id: &SessionId,
        status: Status,
        has_worker_work: bool,
    ) -> Result<QuiescenceFacts, String> {
        // Sampled before the read, as a reconcile samples: an execution
        // whose settlement lands in between then reads as settling, never
        // as a stored result without its settlement.
        let settling = self.all_settling_executions();
        let snapshot = self
            .session_graph_snapshot(session_id)
            .await
            .map_err(|error| error.to_string())?;
        let mut nodes = Vec::new();
        for progress in snapshot
            .graphs
            .iter()
            .filter_map(|(_, progress)| progress.as_ref())
        {
            let mut awaiting = HashSet::new();
            for (producer, _) in outputs_awaiting_acceptance(progress) {
                awaiting.insert(producer.node_id.clone());
            }
            for node in &progress.nodes {
                let is_settling = match node.executions.last() {
                    Some(execution) => settling.contains(execution),
                    None => false,
                };
                nodes.push(NodeFacts {
                    awaits_acceptance: awaiting.contains(&node.node_id),
                    blocked: node.blocked.clone(),
                    is_settling,
                    status: node.status,
                });
            }
        }
        let latest = self
            .db()
            .graph_proposals()
            .latest(session_id)
            .await
            .map_err(|error| error.to_string())?;
        let confirmations = self
            .db()
            .session_orchestration()
            .orchestrator_directives(session_id, OrchestratorDirectiveState::AwaitingConfirmation)
            .await
            .map_err(|error| error.to_string())?;
        let user_decision = match latest {
            Some(proposal)
                if proposal.version.approval.is_none() && !proposal.version.is_cancelled =>
            {
                Some(Busy::Proposal)
            }
            _ if !confirmations.is_empty() => Some(Busy::Confirmation),
            _ => None,
        };

        // A turn the user sends is admitted with its operation before the
        // worker shows it in the session's status, so an unfinished turn
        // operation is worker work too.
        let has_worker_work = has_worker_work
            || self
                .db()
                .operations()
                .load_unfinished_session_operations()
                .await
                .map_err(|error| error.to_string())?
                .iter()
                .any(|operation| {
                    operation.session_id == session_id.as_str()
                        && TURN_OPERATION_KINDS.contains(&operation.kind.as_str())
                });

        Ok(QuiescenceFacts {
            has_worker_work,
            is_reconciling: self.orchestration_reconciles.is_reconciling(session_id),
            nodes,
            status,
            user_decision,
        })
    }
}

impl App {
    /// Starts an automatic turn in each of `session_ids` that orchestrates
    /// its graphs, has unclaimed events, and is quiescent; one that is not
    /// is looked at again whenever it changes.
    pub(crate) async fn start_automatic_turns(&mut self, session_ids: &HashSet<SessionId>) {
        for session_id in session_ids {
            self.start_automatic_turn(session_id).await;
        }
    }

    /// Starts an automatic turn in `session_id` when it may, or says once
    /// why automatic turns stopped. While a restart holds new work, nothing
    /// is claimed: cancelling the restart looks at every session again.
    async fn start_automatic_turn(&mut self, session_id: &SessionId) {
        if self.services.work_hold().is_held() {
            return;
        }
        let Some(session) = self.sessions.session_for_id(session_id) else {
            return;
        };
        let status = session.status;
        let has_worker_work = session.has_pending_worker_work();
        // What the app holds decides first, before any read.
        let held = QuiescenceFacts {
            has_worker_work,
            is_reconciling: false,
            nodes: Vec::new(),
            status,
            user_decision: None,
        };
        if quiescence(&held).is_err() {
            return;
        }
        let repository = self.services.db().session_orchestration();
        match repository.awaits_automatic_turn(session_id).await {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                tracing::warn!(%error, "automatic turns could not be read");
                self.look_again_later(session_id);

                return;
            }
        }
        match self
            .services
            .quiescence_facts(session_id, status, has_worker_work)
            .await
        {
            Ok(facts) if quiescence(&facts).is_ok() => {}
            Ok(_) => return,
            Err(error) => {
                tracing::warn!(%error, "the session's state could not be read");
                self.look_again_later(session_id);

                return;
            }
        }
        let batch_id = Uuid::new_v4().to_string();
        let claim = repository.claim_automatic_turn(session_id, &batch_id).await;
        match claim {
            Ok(AutomaticTurnClaim::Claimed { events, ordinal }) => {
                crate::diag!(
                    "automatic_turn CLAIMED session={session_id} ordinal={ordinal} events={}",
                    events.len()
                );
                self.run_automatic_turn(session_id, batch_id, &events, ordinal)
                    .await;
            }
            Ok(AutomaticTurnClaim::CapReached { announce: true }) => {
                self.append_output_for_session(
                    session_id,
                    &TranscriptNotice::AutomaticTurn.format(format!(
                        "The orchestrator has settled graph work it has not acted on, and ran {} \
                         automatic turns in a row. Send a message to continue.",
                        SessionOrchestration::AUTOMATIC_TURN_CAP
                    )),
                )
                .await;
            }
            Ok(AutomaticTurnClaim::PoolExhausted {
                announce: true,
                left,
            }) => {
                self.append_output_for_session(
                    session_id,
                    &TranscriptNotice::AutomaticTurn.format(format!(
                        "The orchestrator has settled graph work it has not acted on, but its \
                         pool has {left} calls left and an automatic turn needs {}. Press `b` in \
                         the graph view to raise the pool, or send a message.",
                        SessionOrchestration::AUTOMATIC_TURN_CALLS
                    )),
                )
                .await;
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(%error, "an automatic turn could not be claimed");
                self.look_again_later(session_id);
            }
        }
    }

    /// Has the reducer look at `session_id` again after
    /// [`LOOK_AGAIN_AFTER_FAILED_READ`], since a look whose read failed
    /// decided nothing.
    fn look_again_later(&self, session_id: &SessionId) {
        let event_sender = self.services.event_sender();
        let versions = self.services.session_update_versions();
        let session_id = session_id.to_string();
        crate::app::spawn::spawn_detached(async move {
            tokio::time::sleep(LOOK_AGAIN_AFTER_FAILED_READ).await;
            SessionTaskService::emit_session_updated(&event_sender, &versions, &session_id);
        });
    }

    /// Says which settlements start the claimed automatic turn `batch_id`
    /// of `session_id`, the `ordinal`th in a row, then queues it; one that
    /// cannot be queued is abandoned, giving its count back and its events
    /// to the user's next turn.
    async fn run_automatic_turn(
        &mut self,
        session_id: &SessionId,
        batch_id: String,
        events: &[OrchestrationEventRecord],
        ordinal: u64,
    ) {
        let mut reasons = Vec::new();
        for event in events.iter().take(NOTICE_EVENTS) {
            let graph = self.services.graph_name(session_id, &event.graph_id).await;
            reasons.push(settlement_label(event, &graph));
        }
        if events.len() > NOTICE_EVENTS {
            reasons.push(format!("{} more", events.len() - NOTICE_EVENTS));
        }
        let noun = if events.len() == 1 { "event" } else { "events" };
        self.append_output_for_session(
            session_id,
            &TranscriptNotice::AutomaticTurn.format(format!(
                "{ordinal} of {}, started by {} settled {noun}: {}",
                SessionOrchestration::AUTOMATIC_TURN_CAP,
                events.len(),
                reasons.join("; ")
            )),
        )
        .await;
        let prompt = TurnPrompt::from_text(automatic_turn_prompt(ordinal));
        let queued = self
            .sessions
            .reply_with_automatic_turn(&self.services, session_id, prompt, batch_id.clone())
            .await;
        if queued {
            return;
        }
        if let Ok(handles) = self.sessions.session_handles_or_err(session_id) {
            let transcript = Arc::clone(&handles.transcript);
            release_automatic_turn(
                self.services.db(),
                &transcript,
                &self.services.event_sender(),
                &self.services.session_update_versions(),
                (session_id, &batch_id),
                AutomaticTurnRelease::Abandoned,
            )
            .await;
        }
    }

    /// Has the reducer look at `session_id` again after a graph action of
    /// the user's that may leave it quiescent without anything settling:
    /// cancelling a proposal or a graph, or withdrawing a node.
    pub(crate) fn look_again(&self, session_id: &str) {
        SessionTaskService::emit_session_updated(
            &self.services.event_sender(),
            &self.services.session_update_versions(),
            session_id,
        );
    }

    /// Says, after the user raised the pool a stop notice pointed to, that
    /// the settled work it waited for is too old to start an automatic turn
    /// and waits for the user's next message instead.
    pub(crate) async fn say_when_settled_work_waits_for_the_user(&self, session_id: &SessionId) {
        let repository = self.services.db().session_orchestration();
        let announced = repository
            .load_session_orchestration(session_id)
            .await
            .ok()
            .flatten()
            .is_some_and(|orchestration| {
                orchestration.is_enabled
                    && orchestration.is_automatic_turn_enabled
                    && orchestration.is_automatic_turn_stop_announced
            });
        if !announced {
            return;
        }
        // Settled work is waiting, yet none of it is young enough to start
        // a turn.
        let (Ok(false), Ok((_, 1..))) = (
            repository.awaits_automatic_turn(session_id).await,
            repository
                .unclaimed_orchestration_events(session_id, 1)
                .await,
        ) else {
            return;
        };
        self.append_output_for_session(
            session_id,
            &TranscriptNotice::AutomaticTurn.format(
                "The pool is raised, but the settled graph work is more than an hour old, so no \
                 automatic turn starts. Your next message's status shows it.",
            ),
        )
        .await;
    }

    /// Has the reducer look at every session of every loaded page once the
    /// app runs, so events no turn claimed before a quit start a turn in a
    /// quiescent session; events older than
    /// [`SessionOrchestration::AUTOMATIC_TURN_EVENT_MAX_AGE_SECONDS`] wait
    /// for the user's next brief.
    pub(crate) fn look_at_every_session(&self) {
        for session in self.sessions.state().all_sessions() {
            SessionTaskService::emit_session_updated(
                &self.services.event_sender(),
                &self.services.session_update_versions(),
                &session.id,
            );
        }
    }

    /// Starts a new row of automatic turns in `session_id`, as a message
    /// the user wrote to its chat does.
    pub(crate) async fn reset_automatic_turns(&self, session_id: &SessionId) {
        if let Err(error) = self
            .services
            .db()
            .session_orchestration()
            .reset_automatic_turns(session_id)
            .await
        {
            tracing::warn!(%error, "automatic turns could not be reset");
        }
    }
}

/// Releases the automatic turn `batch_id` of `session_id`, which ended
/// before it persisted as `release` says, and says so in its chat: its
/// events show in the user's next turn and never start another automatic
/// turn.
pub(crate) async fn release_automatic_turn(
    db: &AppRepositories,
    transcript: &Arc<Mutex<SessionTranscript>>,
    app_event_tx: &mpsc::UnboundedSender<AppEvent>,
    session_update_versions: &SessionUpdateVersionMap,
    (session_id, batch_id): (&str, &str),
    release: AutomaticTurnRelease,
) {
    match db
        .session_orchestration()
        .release_automatic_turn(session_id, batch_id, release)
        .await
    {
        Ok(true) => {
            SessionTaskService::append_workflow_notice(
                transcript,
                db,
                app_event_tx,
                session_update_versions,
                session_id,
                &TranscriptNotice::AutomaticTurn.format(
                    "The automatic turn ended before it finished. The settlements it held show in \
                     your next message's status while the orchestrator is on.",
                ),
            )
            .await;
        }
        Ok(false) => {}
        Err(error) => tracing::warn!(%error, "an automatic turn could not be released"),
    }
}

impl App {
    /// Releases every automatic turn a previous run of the application
    /// left queued or running, so none runs late: its events go to the
    /// user's next turn.
    ///
    /// # Errors
    /// Returns an error when the release cannot be recorded, which fails
    /// startup like the other recoveries.
    pub(crate) async fn release_leftover_automatic_turns(
        repositories: &AppRepositories,
    ) -> Result<(), DbError> {
        repositories
            .session_orchestration()
            .release_unfinished_automatic_turns()
            .await
            .map(|_| ())
    }
}

#[cfg(test)]
#[path = "automatic_turn_test.rs"]
mod tests;
