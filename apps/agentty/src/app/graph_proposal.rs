//! Initial graph generation through the scoped utility worker, before approval.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ag_contracts::{AgentRequestKind, OneShotRequest, PermissionMode, ProviderCallBudget};
use ag_protocol::{GraphProposalOutcome, GraphProposalResponse, SessionTurnKind, TurnPrompt};
use ag_session::{
    AgentDefinition, AgentSelection, ExecutionGraph, ExecutionGraphProgress, ExecutionGraphStatus,
    GenerateGraphProposalRequest, GraphNodeStatus, GraphProposalAction, GraphProposalCandidate,
    GraphProposalChoice, GraphProposalLimits, GraphProposalState, GraphProposalVersion,
    GraphProposalVersionOutcome, SessionError, StartExecutionGraphRequest,
};
use askama::Template;
use tokio_util::sync::CancellationToken;

use crate::app::command_gateway::GraphProposalCommand;
use crate::app::graph_snapshot::SessionGraphSnapshot;
use crate::app::service::AppServices;
use crate::app::session::SessionTaskService;
use crate::app::{App, spawn};
use crate::domain::session::{SessionId, Status};
use crate::domain::session_message::SessionTranscript;
use crate::presentation::graph_names::GraphNames;

/// Notice that follows a proposal's request in its session's chat.
const GENERATION_STARTED_NOTICE: &str = "Generating execution graph…";

/// Most graphs generation is shown as possible expansion targets, so the
/// prompt stays bounded however many graphs a session gathers.
pub(crate) const MAX_PROPOSAL_CANDIDATES: usize = 8;

#[derive(Template)]
#[template(path = "graph_proposal_prompt.md", escape = "none")]
struct GraphProposalPrompt<'a> {
    answers: &'a str,
    catalog: &'a str,
    /// The session's graphs the proposal may extend, as a JSON array that is
    /// empty when only a new graph can be proposed.
    graphs: &'a str,
    limits: &'a str,
    /// How many graphs that could be extended were not shown, as text.
    omitted_graphs: &'a str,
    request: &'a str,
}

pub(super) struct ProposalGeneration {
    pub(super) cancellation: CancellationToken,
    pub(super) session_id: SessionId,
    pub(super) version: u32,
}

impl App {
    pub(super) async fn admit_graph_proposal_command(
        &mut self,
        command: GraphProposalCommand,
    ) -> Result<(), SessionError> {
        match command {
            GraphProposalCommand::Generate(request) => {
                self.generate_api_graph_proposal(*request).await
            }
            GraphProposalCommand::Act {
                id,
                version,
                action,
            } => self.act_on_api_graph_proposal(&id, version, action).await,
        }
    }

    /// Proposal snapshots may only launch after their own exact-version
    /// receipt, with the limits that approval fixed. Relaunching after a
    /// restart resumes from the spending recorded against those limits.
    pub(super) async fn validate_proposal_launch(
        &self,
        request: &StartExecutionGraphRequest,
    ) -> Result<(), SessionError> {
        let Some(identity) = request.graph.id.strip_prefix("proposal:") else {
            return Ok(());
        };
        let (id, version) = identity
            .rsplit_once(':')
            .ok_or_else(|| SessionError::Operation("Invalid proposal graph identity".into()))?;
        let version = version.parse::<u32>().map_err(proposal_error)?;
        let state = self
            .services
            .db()
            .graph_proposals()
            .get(id, Some(version))
            .await
            .map_err(proposal_error)?
            .ok_or_else(|| SessionError::Operation("Proposal approval is missing".into()))?;
        let GraphProposalVersionOutcome::Generated {
            launch: Some(launch),
            ..
        } = state.version.outcome
        else {
            return Err(SessionError::Operation(
                "Proposal has no resolved snapshot".into(),
            ));
        };
        if state.version.approval.is_none()
            || (launch.as_ref() != request && !self.is_approved_expansion(&launch, request).await?)
        {
            return Err(SessionError::Operation(
                "Launch does not match exact proposal approval and limits".into(),
            ));
        }

        Ok(())
    }

    /// Whether `request` relaunches the stored current revision of the
    /// graph `launch` published, under the same limits. Revisions after the
    /// approved one come only from approved expansions, which keep every
    /// earlier node.
    async fn is_approved_expansion(
        &self,
        launch: &StartExecutionGraphRequest,
        request: &StartExecutionGraphRequest,
    ) -> Result<bool, SessionError> {
        if request.provider_call_limits != launch.provider_call_limits
            || request.graph.revision <= launch.graph.revision
        {
            return Ok(false);
        }
        let graphs = self.services.db().graphs();
        let current = graphs
            .load_graph(&request.graph.id, None)
            .await
            .map_err(proposal_error)?;
        let approved = graphs
            .load_graph(&launch.graph.id, Some(launch.graph.revision))
            .await
            .map_err(proposal_error)?;

        Ok(current.as_ref() == Some(&request.graph) && approved.as_ref() == Some(&launch.graph))
    }

    pub(super) async fn generate_api_graph_proposal(
        &mut self,
        input: GenerateGraphProposalRequest,
    ) -> Result<(), SessionError> {
        if let Some(existing) = self
            .services
            .db()
            .graph_proposals()
            .get(&input.id, None)
            .await
            .map_err(proposal_error)?
        {
            if existing.input != input {
                return Err(SessionError::Operation(
                    "Proposal identity has different original input".into(),
                ));
            }
            return Ok(());
        }
        Self::require_supported_graph_request(&input)?;
        // Whichever frontend asks, the request names no target: generation
        // sees every graph that can take more work and chooses a new graph
        // or one of them.
        let (candidates, omitted_candidates) =
            self.services.proposal_candidates(&input.session_id).await?;
        let (agent, folder, transcript) =
            self.generation_session(&input.session_id, !candidates.is_empty())?;
        let state = GraphProposalState {
            agent,
            candidates,
            definitions: self.enabled_agent_definitions(&folder).await?,
            limits: GraphProposalLimits::default(),
            omitted_candidates,
            permission: PermissionMode::AutoEdit,
            version: GraphProposalVersion {
                answers: Vec::new(),
                approval: None,
                attachments: Vec::new(),
                is_cancelled: false,
                number: 1,
                outcome: GraphProposalVersionOutcome::Generating,
                parent_id: format!("graph-proposal:{}:1", input.id),
                utility_run_id: None,
            },
            input,
        };
        if self
            .services
            .db()
            .graph_proposals()
            .create(&state)
            .await
            .map_err(proposal_error)?
        {
            // Record the request so the transcript shows what the proposal
            // answers, live and after reload, and that generation started,
            // whichever frontend asked.
            SessionTaskService::append_user_prompt(
                &transcript,
                self.services.db(),
                &self.services.event_sender(),
                &self.services.session_update_versions(),
                &state.input.session_id,
                &state.input.request.transcript_text(),
            )
            .await;
            SessionTaskService::append_workflow_notice(
                &transcript,
                self.services.db(),
                &self.services.event_sender(),
                &self.services.session_update_versions(),
                &state.input.session_id,
                GENERATION_STARTED_NOTICE,
            )
            .await;
            self.graph_chat.invalidate();
            self.sessions
                .initialize_graph_request_title(
                    &self.services,
                    &state.input.session_id,
                    &state.input.request.text,
                )
                .await;
            self.spawn_graph_proposal_generation(state, folder);
        }

        Ok(())
    }

    pub(super) async fn act_on_api_graph_proposal(
        &mut self,
        id: &str,
        version: u32,
        action: GraphProposalAction,
    ) -> Result<(), SessionError> {
        let state = self
            .services
            .db()
            .graph_proposals()
            .get(id, None)
            .await
            .map_err(proposal_error)?
            .ok_or_else(|| SessionError::Operation("Proposal is missing".into()))?;
        match action {
            GraphProposalAction::Cancel => {
                self.services
                    .db()
                    .graph_proposals()
                    .cancel(id, version)
                    .await
                    .map_err(proposal_error)?;
                self.cancel_proposal_generation(id);
                self.look_again(&state.input.session_id);
            }
            GraphProposalAction::Approve => {
                // A duplicate receipt is never a request to restart a stopped
                // driver.
                if state.version.number == version && state.version.approval.is_some() {
                    return Ok(());
                }
                self.sessions
                    .sync_session_from_handle(&state.input.session_id);
                let session = self
                    .sessions
                    .session_for_id(&state.input.session_id)
                    .ok_or(SessionError::NotFound)?;
                if !matches!(
                    session.status,
                    Status::Draft
                        | Status::Review
                        | Status::AgentReview
                        | Status::Watching
                        | Status::InProgress
                ) {
                    return Err(SessionError::Operation(
                        "Session readiness changed; proposal cannot be approved".into(),
                    ));
                }
                let is_expansion = state.expanded_candidate().is_some();
                let GraphProposalVersionOutcome::Generated {
                    launch: Some(launch),
                    ..
                } = state.version.outcome
                else {
                    return Err(SessionError::Operation(
                        "Inspect a resolved preview before approval".into(),
                    ));
                };
                if self
                    .services
                    .db()
                    .graph_proposals()
                    .approve(id, version)
                    .await
                    .map_err(proposal_error)?
                {
                    // Publication and its receipt are durable even if launch
                    // fails. Approving added nodes asks for them to run, so
                    // it resumes a paused or completed graph too.
                    if is_expansion {
                        self.continue_expanded_graph(&launch.graph).await?;
                    } else {
                        self.start_api_execution_graph(*launch).await?;
                    }
                }
            }
            GraphProposalAction::Answer(_)
            | GraphProposalAction::Regenerate
            | GraphProposalAction::Revise(_) => {
                let folder = self
                    .sessions
                    .session_for_id(&state.input.session_id)
                    .ok_or(SessionError::NotFound)?
                    .folder
                    .clone();
                let next = self
                    .services
                    .db()
                    .graph_proposals()
                    .reserve(id, version, &action)
                    .await
                    .map_err(proposal_error)?;
                self.cancel_proposal_generation(id);
                self.spawn_graph_proposal_generation(next, folder);
            }
        }

        Ok(())
    }

    /// Returns the agent, worktree, and transcript of `session_id` once it
    /// can generate a proposal: a prepared idle session, or one whose graphs
    /// still run nodes when it `has_graphs` that can take more work.
    fn generation_session(
        &mut self,
        session_id: &SessionId,
        has_graphs: bool,
    ) -> Result<(AgentSelection, PathBuf, Arc<Mutex<SessionTranscript>>), SessionError> {
        self.sessions.sync_session_from_handle(session_id);
        let (session, handles) = self
            .sessions
            .session_and_handles_or_err(session_id)
            .map_err(|_| SessionError::NotFound)?;
        let is_ready = matches!(
            session.status,
            Status::Draft | Status::Review | Status::AgentReview | Status::Watching
        ) || (has_graphs && session.status == Status::InProgress);
        if !is_ready || session.is_draft_session() {
            return Err(SessionError::Operation(
                "Graph generation requires a prepared idle session".into(),
            ));
        }

        Ok((
            session.agent,
            session.folder.clone(),
            Arc::clone(&handles.transcript),
        ))
    }
}

impl AppServices {
    /// Returns the graphs of `session_id` a new graph request may extend,
    /// with how many more could have been shown.
    ///
    /// Every graph an approved proposal launched can be extended unless it
    /// was canceled or cannot be resumed because it ran before
    /// provider-call spending was recorded; focused reviews and graphs
    /// started without a proposal never can. At most
    /// [`MAX_PROPOSAL_CANDIDATES`] are shown, each at its current revision
    /// with its label, ordinal, and live status: the newest graphs that can
    /// still run first, then the newest completed ones, by creation order
    /// since completion time is not recorded. They are listed in creation
    /// order. The session's orchestrator brief shows the same graphs.
    pub(super) async fn proposal_candidates(
        &self,
        session_id: &str,
    ) -> Result<(Vec<GraphProposalCandidate>, usize), SessionError> {
        let snapshot = self.session_graph_snapshot(session_id).await?;
        let (shown, omitted) = self.proposal_candidates_in(session_id, &snapshot).await?;

        Ok((
            shown.into_iter().map(|(candidate, _)| candidate).collect(),
            omitted,
        ))
    }

    /// Returns the graphs [`Self::proposal_candidates`] selects from
    /// `snapshot`, each with the progress its live status was read from.
    pub(super) async fn proposal_candidates_in(
        &self,
        session_id: &str,
        snapshot: &SessionGraphSnapshot,
    ) -> Result<(Vec<(GraphProposalCandidate, ExecutionGraphProgress)>, usize), SessionError> {
        let launched = self
            .launched_graph_ids(session_id)
            .await
            .map_err(SessionError::Operation)?;
        let labels = self
            .db()
            .graphs()
            .graph_labels(session_id)
            .await
            .map_err(proposal_error)?;
        let names = GraphNames::new(&snapshot.definitions(), &launched, &labels);
        let mut eligible = Vec::new();
        for (graph, progress) in &snapshot.graphs {
            if !launched.contains(&graph.id) || self.predates_spending_ledger(graph).await? {
                continue;
            }
            let Some(progress) = progress
                .as_ref()
                .filter(|progress| progress.status != ExecutionGraphStatus::Cancelled)
            else {
                continue;
            };
            eligible.push((
                GraphProposalCandidate {
                    label: labels.get(&graph.id).cloned(),
                    ordinal: names.ordinal(&graph.id),
                    shares_label: names.shares_label(&graph.id),
                    status: progress.status,
                    graph: graph.clone(),
                },
                progress.clone(),
            ));
        }
        let (runnable, completed): (Vec<_>, Vec<_>) = eligible
            .into_iter()
            .partition(|(candidate, _)| candidate.status != ExecutionGraphStatus::Completed);
        let mut shown = runnable
            .into_iter()
            .rev()
            .chain(completed.into_iter().rev())
            .collect::<Vec<_>>();
        let omitted = shown.len().saturating_sub(MAX_PROPOSAL_CANDIDATES);
        shown.truncate(MAX_PROPOSAL_CANDIDATES);
        shown.sort_by_key(|(candidate, _)| candidate.ordinal);

        Ok((shown, omitted))
    }
}

impl App {
    /// Graph requests must carry non-empty text within host limits; pasted
    /// images travel with the request.
    fn require_supported_graph_request(
        input: &GenerateGraphProposalRequest,
    ) -> Result<(), SessionError> {
        if input.request.text.trim().is_empty()
            || input.request.text.len() > GraphProposalLimits::default().bytes
        {
            return Err(SessionError::Operation(
                "Graph requests require text within host limits".into(),
            ));
        }

        Ok(())
    }

    /// Resolves every enabled agent definition available to `folder`.
    ///
    /// # Errors
    /// Returns an error when no enabled definition resolves.
    pub(super) async fn enabled_agent_definitions(
        &self,
        folder: &Path,
    ) -> Result<Vec<AgentDefinition>, SessionError> {
        let catalog = self.services.agent_profile_catalog_client();
        let mut definitions = Vec::new();
        for summary in catalog.list_summaries(folder.to_path_buf()).await {
            if let Some(definition) = catalog.resolve(folder.to_path_buf(), summary.id).await {
                definitions.push(definition);
            }
        }
        if definitions.is_empty() {
            return Err(SessionError::Operation(
                "No enabled agent definitions are available".into(),
            ));
        }

        Ok(definitions)
    }

    fn cancel_proposal_generation(&self, id: &str) {
        if let Some(cancellation) = self
            .services
            .proposal_generations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id)
        {
            cancellation.cancellation.cancel();
        }
    }

    fn spawn_graph_proposal_generation(&self, state: GraphProposalState, folder: PathBuf) {
        let cancellation = CancellationToken::new();
        self.services
            .proposal_generations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                state.input.id.clone(),
                ProposalGeneration {
                    cancellation: cancellation.clone(),
                    session_id: state.input.session_id.clone(),
                    version: state.version.number,
                },
            );
        let client = ag_worker::scoped_client(
            self.services.run_client(),
            ag_worker::RunScope {
                cancellation: Some(cancellation.clone()),
                parent_id: Some(state.version.parent_id.clone()),
                purpose: Some("graph-proposal".into()),
                session_id: Some(state.input.session_id.to_string()),
                usage_purpose: Some(ag_contracts::UsagePurpose::GraphChat),
                ..ag_worker::RunScope::default()
            },
        );
        let services = self.services.clone();
        let handles = self
            .sessions
            .session_handles_or_err(&state.input.session_id)
            .ok();
        let status = handles.map(|handles| Arc::clone(&handles.status));
        let transcript = handles.map(|handles| Arc::clone(&handles.transcript));
        let activity = services.begin_graph_activity(&state.input.session_id, status);
        self.services
            .track_cleanup_task(spawn::spawn_detached(async move {
                activity.record(&services).await;
                run_graph_proposal_generation(
                    &services,
                    &state,
                    folder,
                    client.as_ref(),
                    &cancellation,
                    transcript,
                )
                .await;
                activity.finish(&services).await;
            }));
    }
}

/// Generates one proposal version and reports it in chat. Cancellation
/// before the workspace read lease leaves the version to its canceller.
async fn run_graph_proposal_generation(
    services: &AppServices,
    state: &GraphProposalState,
    folder: PathBuf,
    client: &dyn ag_worker::RunClient,
    cancellation: &CancellationToken,
    transcript: Option<Arc<Mutex<SessionTranscript>>>,
) {
    let environment = services
        .graph_resources
        .environment(&ag_session::EnvId::SessionWorktree(
            state.input.session_id.clone(),
        ));
    let withdrawn = candidate_withdrawals(services, state).await;
    let outcome = tokio::select! {
        biased;
        () = cancellation.cancelled() => return,
        lease = environment.read_owned() => {
            ag_worker::with_execution_resource(lease, generate(state, &withdrawn, folder, client))
                .await
        }
    };
    if services
        .db()
        .graph_proposals()
        .finish(&state.input.id, state.version.number, &outcome)
        .await
        .is_ok()
        && let Some(transcript) = transcript
    {
        let mut completed = state.clone();
        completed.version.outcome = outcome;
        SessionTaskService::append_workflow_notice(
            &transcript,
            services.db(),
            &services.event_sender(),
            &services.session_update_versions(),
            &state.input.session_id,
            &crate::presentation::graph_chat::proposal_chat_notice(&completed),
        )
        .await;
    }
    services.wake_graphs();
    finish_proposal_generation(
        &services.proposal_generations,
        &state.input.id,
        state.version.number,
    );
}

/// Remove only this generation's token while holding the same map lock used
/// by regeneration. An older completion must preserve the newer worker.
fn finish_proposal_generation(
    generations: &Mutex<HashMap<String, ProposalGeneration>>,
    id: &str,
    version: u32,
) {
    let mut generations = generations
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if generations
        .get(id)
        .is_some_and(|entry| entry.version == version)
    {
        generations.remove(id);
    }
}

/// Withdrawn nodes of each graph `state` may extend, by graph identity.
type CandidateWithdrawals = BTreeMap<String, BTreeSet<String>>;

/// The withdrawn nodes of every graph `state` may extend, read now so a
/// regeneration sees withdrawals made since the request. An unreadable
/// graph reads as having none; approval checks the stored withdrawals
/// again.
async fn candidate_withdrawals(
    services: &AppServices,
    state: &GraphProposalState,
) -> CandidateWithdrawals {
    let mut withdrawals = CandidateWithdrawals::new();
    for candidate in &state.candidates {
        let progress = services.db().graphs().progress(&candidate.graph.id).await;
        let withdrawn: BTreeSet<String> = progress.ok().flatten().map_or_default(|progress| {
            progress
                .nodes
                .into_iter()
                .filter(|node| node.status == GraphNodeStatus::Withdrawn)
                .map(|node| node.node_id)
                .collect()
        });
        if !withdrawn.is_empty() {
            withdrawals.insert(candidate.graph.id.clone(), withdrawn);
        }
    }

    withdrawals
}

/// The withdrawn nodes of `candidate` in `withdrawals`.
fn withdrawn_of<'a>(
    withdrawals: &'a CandidateWithdrawals,
    candidate: &GraphProposalCandidate,
) -> &'a BTreeSet<String> {
    static NONE: BTreeSet<String> = BTreeSet::new();

    withdrawals.get(&candidate.graph.id).unwrap_or(&NONE)
}

async fn generate(
    state: &GraphProposalState,
    withdrawn: &CandidateWithdrawals,
    folder: PathBuf,
    client: &dyn ag_worker::RunClient,
) -> GraphProposalVersionOutcome {
    match generate_inner(state, withdrawn, folder, client).await {
        Ok(outcome) => outcome,
        Err(error) => GraphProposalVersionOutcome::Failed(error),
    }
}

async fn generate_inner(
    state: &GraphProposalState,
    withdrawn: &CandidateWithdrawals,
    folder: PathBuf,
    client: &dyn ag_worker::RunClient,
) -> Result<GraphProposalVersionOutcome, String> {
    let request = serde_json::json!(state.input.request).to_string();
    let catalog = serde_json::json!(state.definitions).to_string();
    let limits =
        serde_json::json!({"limits": state.limits, "permission": state.permission.label()})
            .to_string();
    let answers = serde_json::json!(state.version.answers).to_string();
    let graphs = candidate_data(state, withdrawn);
    let mut prompt = TurnPrompt::from_agent_data(
        GraphProposalPrompt {
            answers: &answers,
            catalog: &catalog,
            graphs: &graphs,
            limits: &limits,
            omitted_graphs: &state.omitted_candidates.to_string(),
            request: &request,
        }
        .to_string(),
    );
    prompt.append_trailing_attachments(
        state
            .input
            .request
            .attachments
            .iter()
            .chain(&state.version.attachments),
    );
    let submission = client
        .submit(OneShotRequest {
            activity_tx: None,
            attachments: prompt.attachments,
            child_pid: None,
            execution_policy: ag_contracts::ExecutionPolicy::default(),
            folder,
            harness: state.agent.kind().to_string(),
            model: state.agent.model().as_str().into(),
            permission_mode: PermissionMode::ReadOnly,
            prompt: prompt.text,
            provider_call_budget: Some(ProviderCallBudget::new(
                state.limits.generation_provider_calls,
            )),
            reasoning_level: ag_contracts::ReasoningLevel::default(),
            request_kind: AgentRequestKind::GraphProposal,
            session_turn_kind: SessionTurnKind::Chat,
            speed_mode: ag_contracts::SpeedMode::Normal,
        })
        .await
        .map_err(|error| error.to_string())?;
    let answer = submission.response.to_answer_display_text();
    if answer.len() > state.limits.bytes {
        return Err("Graph proposal response exceeds captured size limit".into());
    }
    let response: GraphProposalResponse =
        serde_json::from_str(&answer).map_err(|error| error.to_string())?;
    let launch = match &response.outcome {
        GraphProposalOutcome::Clarification { questions } => {
            if questions.is_empty()
                || questions.len() > 5
                || questions
                    .iter()
                    .any(|question| question.text.trim().is_empty())
            {
                return Err("Invalid graph clarification question set".into());
            }
            None
        }
        GraphProposalOutcome::Proposal { proposal } => match state.choice(proposal) {
            Ok(choice) => Some(Box::new(resolve_launch(
                state, &choice, proposal, withdrawn,
            )?)),
            // An invalid target is never replaced by a guess: the user
            // chooses, and the answer reaches the next generation.
            Err(reason) => {
                tracing::warn!(%reason, "graph proposal named an invalid target; asking the user");

                return Ok(GraphProposalVersionOutcome::Generated {
                    launch: None,
                    response: GraphProposalResponse {
                        outcome: GraphProposalOutcome::Clarification {
                            questions: vec![state.target_question()],
                        },
                    },
                });
            }
        },
    };

    Ok(GraphProposalVersionOutcome::Generated { launch, response })
}

/// The graphs generation may extend, each with its handle, revision, label,
/// status, and compact node list with its `withdrawn` nodes marked, as a
/// JSON array.
fn candidate_data(state: &GraphProposalState, withdrawn: &CandidateWithdrawals) -> String {
    serde_json::Value::Array(
        state
            .candidates
            .iter()
            .map(|candidate| candidate.proposal_input(withdrawn_of(withdrawn, candidate)))
            .collect(),
    )
    .to_string()
}

/// Resolves `proposal` into the launch an approval of `state` starts for
/// `choice`. An expansion whose appended nodes use a node `withdrawn` from
/// the chosen graph fails here, as its approval would.
fn resolve_launch(
    state: &GraphProposalState,
    choice: &GraphProposalChoice<'_>,
    proposal: &ag_protocol::GraphProposal,
    withdrawn: &CandidateWithdrawals,
) -> Result<StartExecutionGraphRequest, String> {
    let launch = state.launch(choice, proposal)?;
    if let GraphProposalChoice::Expansion(candidate) = choice {
        ExecutionGraph::refuse_withdrawn_references(
            &launch.graph.nodes[candidate.graph.nodes.len()..],
            withdrawn_of(withdrawn, candidate),
        )
        .map_err(|error| error.to_string())?;
    }

    Ok(launch)
}

fn proposal_error(error: impl std::fmt::Display) -> SessionError {
    SessionError::Operation(error.to_string())
}

#[cfg(test)]
#[path = "graph_proposal_test.rs"]
mod tests;
