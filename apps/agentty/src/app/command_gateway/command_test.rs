//! The orchestrator's classification of every session mutation, and refused
//! deliveries.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use ag_protocol::ProtocolRequestProfile;
use ag_session::{
    AcceptTaskPlanRequest, AgentKind, AgentModel, AgentSelection, AnswerQuestionsRequest,
    CancelGraphNodeRequest, ContinueGraphNodeRequest, CreateSessionMode, CreateSessionRequest,
    CreateTaskRequest, DurableMessageRequest, DurableMessageVisibility, ExtendGraphBudgetRequest,
    GenerateGraphProposalRequest, GraphControlRequest, GraphNodeContinuation, GraphProposalAction,
    GraphResultRef, ProjectScope, ResumeExecutionGraphRequest, SessionError, SessionGraphAction,
    SessionGraphActionRequest, SessionId, SessionSettingsChange, StartExecutionGraphRequest,
    SubmitAgentTaskRequest, SubmitTaskRequest, TaskAgentAssignment, TaskAgentInput, TaskAgentRole,
    WithdrawGraphNodeRequest,
};
use tokio::sync::oneshot;

use super::{
    CommandDelivery, CommandInitiator, GraphProposalCommand, SessionCommand, SessionMutation,
};
use crate::app::command_gateway::ReviewRequestCommand;
use crate::app::execution_graph::tests::{graph, run_request};
use crate::app::message_admission::MessageIntent;
use crate::domain::turn_prompt::TurnPrompt;

#[test]
fn the_orchestrator_may_admit_exactly_the_mutations_its_directives_apply() {
    // Arrange
    let mutations = every_mutation();

    // Act
    let allowed = mutations
        .iter()
        .filter(|mutation| mutation.is_orchestrator_mutation())
        .map(|mutation| mutation.target().0)
        .collect::<BTreeSet<_>>();

    // Assert
    assert_eq!(
        mutations
            .iter()
            .map(variant_number)
            .collect::<BTreeSet<_>>(),
        (0..MUTATION_VARIANTS).collect::<BTreeSet<_>>()
    );
    assert_eq!(
        allowed,
        BTreeSet::from([
            "accept_execution_graph_result",
            "continue_execution_graph_node",
            "resume_execution_graph",
            "withdraw_execution_graph_node",
        ])
    );
}

#[tokio::test]
async fn the_gateway_refuses_the_orchestrator_every_other_mutation_and_delivery() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app().await;
    let refused = every_mutation()
        .into_iter()
        .filter(|mutation| !mutation.is_orchestrator_mutation())
        .map(|request| CommandDelivery::Admission {
            request,
            response_tx: None,
        })
        .chain([
            create_delivery(),
            CommandDelivery::Review {
                request: ReviewRequestCommand::new("sess".into(), None),
                response_tx: None,
            },
        ])
        .collect::<Vec<_>>();
    let count = refused.len();

    // Act
    let mut results = Vec::new();
    for delivery in refused {
        results.push(
            app.admit_session_command(SessionCommand::new(
                CommandInitiator::Orchestrator,
                delivery,
            ))
            .await,
        );
    }

    // Assert
    assert_eq!(count, MUTATION_VARIANTS - 4 + 2);
    assert!(results.iter().all(|result| {
        matches!(result, Err(SessionError::Operation(message)) if message.contains("orchestrator"))
    }));
}

/// One mutation of every shape [`variant_number`] tells apart.
fn every_mutation() -> Vec<SessionMutation> {
    vec![
        generate_graph_proposal(),
        act_on_session_graph(),
        send_message(),
        answer_questions(),
        cancel(),
        stop_turn(),
        rebase(),
        update_settings(),
        merge(),
        SessionMutation::SyncProject {
            scope: ProjectScope::Active,
        },
        act_on_graph_proposal(),
        cancel_execution_graph(),
        withdraw_execution_graph_node(),
        cancel_execution_graph_node(),
        discard_task_worktree(),
        resume_execution_graph(),
        extend_execution_graph_budget(),
        extend_session_call_pool(),
        set_orchestration(),
        continue_execution_graph_node(),
        start_execution_graph(),
        accept_execution_graph_result(),
        submit_agent_task(),
        accept_agent_plan(),
        prompt(),
        start_staged(),
        submit_durable_message(),
        create_task(),
        submit_task(),
        complete_task(),
    ]
}

/// Number of [`SessionMutation`] shapes [`variant_number`] tells apart.
const MUTATION_VARIANTS: usize = 30;

/// Numbers each mutation shape. A new variant fails to compile here until
/// it is numbered; keep [`MUTATION_VARIANTS`] one past the highest number,
/// and the coverage check above then fails until [`every_mutation`] holds one
/// of it.
fn variant_number(mutation: &SessionMutation) -> usize {
    match mutation {
        SessionMutation::GraphProposal {
            command: GraphProposalCommand::Generate(_),
        } => 0,
        SessionMutation::GraphProposal {
            command: GraphProposalCommand::Act { .. },
        } => 1,
        SessionMutation::CancelExecutionGraph { .. } => 2,
        SessionMutation::ResumeExecutionGraph { .. } => 3,
        SessionMutation::ExtendExecutionGraphBudget { .. } => 4,
        SessionMutation::ContinueExecutionGraphNode { .. } => 5,
        SessionMutation::StartExecutionGraph { .. } => 6,
        SessionMutation::AcceptExecutionGraphResult { .. } => 7,
        SessionMutation::ActOnSessionGraph { .. } => 8,
        SessionMutation::SubmitAgentTask { .. } => 9,
        SessionMutation::AcceptAgentPlan { .. } => 10,
        SessionMutation::Prompt { .. } => 11,
        SessionMutation::StartStaged { .. } => 12,
        SessionMutation::SendMessage { .. } => 13,
        SessionMutation::SubmitDurableMessage { .. } => 14,
        SessionMutation::CreateTask { .. } => 15,
        SessionMutation::SubmitTask { .. } => 16,
        SessionMutation::CompleteTask { .. } => 17,
        SessionMutation::AnswerQuestions { .. } => 18,
        SessionMutation::Cancel { .. } => 19,
        SessionMutation::StopTurn { .. } => 20,
        SessionMutation::Rebase { .. } => 21,
        SessionMutation::UpdateSettings { .. } => 22,
        SessionMutation::Merge { .. } => 23,
        SessionMutation::SyncProject { .. } => 24,
        SessionMutation::WithdrawExecutionGraphNode { .. } => 25,
        SessionMutation::CancelExecutionGraphNode { .. } => 26,
        SessionMutation::DiscardTaskWorktree { .. } => 27,
        SessionMutation::ExtendSessionCallPool(_) => 28,
        SessionMutation::SetOrchestration(_) => 29,
    }
}

#[tokio::test]
async fn refused_deliveries_answer_their_reply_or_return_the_refusal() {
    // Arrange
    let (create_tx, create_rx) = oneshot::channel();
    let (admission_tx, admission_rx) = oneshot::channel();
    let (review_tx, review_rx) = oneshot::channel();
    let deliveries = [
        CommandDelivery::Create {
            request: create_request(),
            response_tx: Some(create_tx),
        },
        CommandDelivery::Admission {
            request: cancel(),
            response_tx: Some(admission_tx),
        },
        CommandDelivery::Review {
            request: ReviewRequestCommand::new("sess".into(), None),
            response_tx: Some(review_tx),
        },
    ];
    let unanswered = CommandDelivery::Admission {
        request: cancel(),
        response_tx: None,
    };

    // Act
    let answered = deliveries.map(|delivery| delivery.refuse(SessionError::NotFound));
    let returned = unanswered.refuse(SessionError::NotFound);

    // Assert
    assert_eq!(answered, [Ok(()), Ok(()), Ok(())]);
    assert_eq!(
        create_rx.await.expect("creation reply"),
        Err(SessionError::NotFound)
    );
    assert_eq!(
        admission_rx.await.expect("admission reply"),
        Err(SessionError::NotFound)
    );
    assert_eq!(
        review_rx.await.expect("review reply"),
        Err(SessionError::NotFound)
    );
    assert_eq!(returned, Err(SessionError::NotFound));
}

#[tokio::test]
async fn pull_request_merges_reach_their_session_and_answer_a_refusal_on_their_reply() {
    // Arrange
    let session_id = SessionId::from("sess");
    let (merge_tx, merge_rx) = oneshot::channel();
    let answered = CommandDelivery::ReviewRequestMerge {
        bypass: true,
        response_tx: Some(merge_tx),
        session_id: session_id.clone(),
    };
    let unanswered = CommandDelivery::ReviewRequestMerge {
        bypass: false,
        response_tx: None,
        session_id: session_id.clone(),
    };

    // Act
    let target = answered.target();
    let routing = (target.0, target.1.cloned());
    let answered = answered.refuse(SessionError::NotFound);
    let returned = unanswered.refuse(SessionError::NotFound);

    // Assert
    assert_eq!(routing, ("merge_review_request", Some(session_id.clone())));
    assert_eq!(answered, Ok(()));
    assert_eq!(
        merge_rx.await.expect("merge reply"),
        Err(SessionError::NotFound)
    );
    assert_eq!(returned, Err(SessionError::NotFound));
}

fn create_delivery() -> CommandDelivery {
    CommandDelivery::Create {
        request: create_request(),
        response_tx: None,
    }
}

fn create_request() -> CreateSessionRequest {
    CreateSessionRequest {
        inherit_from_session_id: None,
        mode: CreateSessionMode::Regular,
        project_id: 1,
    }
}

fn generate_graph_proposal() -> SessionMutation {
    SessionMutation::GraphProposal {
        command: GraphProposalCommand::Generate(Box::new(GenerateGraphProposalRequest::from_text(
            "proposal".into(),
            "sess".into(),
            "Plan it".into(),
        ))),
    }
}

fn act_on_session_graph() -> SessionMutation {
    SessionMutation::ActOnSessionGraph {
        request: Box::new(SessionGraphActionRequest {
            action: SessionGraphAction::Cancel,
            graph_id: "graph".into(),
            session_id: "sess".into(),
            snapshot: "snapshot".into(),
        }),
    }
}

fn send_message() -> SessionMutation {
    SessionMutation::SendMessage {
        images: Vec::new(),
        message: "Hello".into(),
        session_id: "sess".into(),
    }
}

fn answer_questions() -> SessionMutation {
    SessionMutation::AnswerQuestions {
        request: AnswerQuestionsRequest {
            answers: Vec::new(),
            attachments: Vec::new(),
            graph_question_target: None,
        },
        session_id: "sess".into(),
    }
}

fn cancel() -> SessionMutation {
    SessionMutation::Cancel {
        session_id: "sess".into(),
    }
}

fn stop_turn() -> SessionMutation {
    SessionMutation::StopTurn {
        session_id: "sess".into(),
    }
}

fn rebase() -> SessionMutation {
    SessionMutation::Rebase {
        session_id: "sess".into(),
    }
}

fn update_settings() -> SessionMutation {
    SessionMutation::UpdateSettings {
        change: SessionSettingsChange::default(),
        session_id: "sess".into(),
    }
}

fn merge() -> SessionMutation {
    SessionMutation::Merge {
        session_id: "sess".into(),
    }
}

fn act_on_graph_proposal() -> SessionMutation {
    SessionMutation::GraphProposal {
        command: GraphProposalCommand::Act {
            action: GraphProposalAction::Approve,
            id: "proposal".into(),
            version: 1,
        },
    }
}

fn graph_control() -> GraphControlRequest {
    GraphControlRequest {
        graph_id: "graph".into(),
        revision: NonZeroU64::MIN,
    }
}

fn cancel_execution_graph() -> SessionMutation {
    SessionMutation::CancelExecutionGraph {
        request: graph_control(),
    }
}

fn withdraw_execution_graph_node() -> SessionMutation {
    SessionMutation::WithdrawExecutionGraphNode {
        request: WithdrawGraphNodeRequest {
            action_id: "withdrawal".into(),
            actor: "user".into(),
            graph: graph_control(),
            node_id: "first".into(),
        },
    }
}

fn cancel_execution_graph_node() -> SessionMutation {
    SessionMutation::CancelExecutionGraphNode {
        request: Box::new(CancelGraphNodeRequest {
            execution: run_request().dispatch.record.execution,
            graph: graph_control(),
            node_id: "first".into(),
        }),
    }
}

fn discard_task_worktree() -> SessionMutation {
    SessionMutation::DiscardTaskWorktree {
        request: Box::new(super::DiscardTaskWorktreeRequest {
            confirmed: false,
            graph: graph_control(),
            node_id: "first".into(),
            worktree: ag_session::TaskWorktreeId::for_node(&"sess".into(), "graph", "first"),
        }),
    }
}

fn resume_execution_graph() -> SessionMutation {
    SessionMutation::ResumeExecutionGraph {
        request: ResumeExecutionGraphRequest {
            graph: graph_control(),
        },
    }
}

fn extend_execution_graph_budget() -> SessionMutation {
    SessionMutation::ExtendExecutionGraphBudget {
        request: ExtendGraphBudgetRequest {
            action_id: "extension".into(),
            additional_calls: 1,
            budget_id: "calls".into(),
            graph: graph_control(),
        },
    }
}

fn extend_session_call_pool() -> SessionMutation {
    SessionMutation::ExtendSessionCallPool(super::SessionCallPoolExtension {
        action_id: "pool".into(),
        additional_calls: 1,
        session_id: "sess".into(),
    })
}

fn set_orchestration() -> SessionMutation {
    SessionMutation::SetOrchestration(super::OrchestrationSwitch {
        is_enabled: false,
        session_id: "sess".into(),
    })
}

fn continue_execution_graph_node() -> SessionMutation {
    SessionMutation::ContinueExecutionGraphNode {
        request: Box::new(ContinueGraphNodeRequest {
            action_id: "continuation".into(),
            execution: run_request().dispatch.record.execution,
            graph_id: "graph".into(),
            kind: GraphNodeContinuation::Retry,
            node_id: "first".into(),
            revision: NonZeroU64::MIN,
        }),
    }
}

fn start_execution_graph() -> SessionMutation {
    SessionMutation::StartExecutionGraph {
        request: Box::new(StartExecutionGraphRequest {
            graph: graph(),
            provider_call_limits: BTreeMap::from([("calls".into(), 1)]),
        }),
    }
}

fn accept_execution_graph_result() -> SessionMutation {
    SessionMutation::AcceptExecutionGraphResult {
        reference: Box::new(GraphResultRef {
            execution: run_request().dispatch.record.execution,
            graph_id: "graph".into(),
            graph_revision: NonZeroU64::MIN,
            id: "result".into(),
            node_id: "first".into(),
            output_name: "response".into(),
            schema: ProtocolRequestProfile::SessionTurn,
            version: NonZeroU64::MIN,
        }),
    }
}

fn submit_agent_task() -> SessionMutation {
    SessionMutation::SubmitAgentTask {
        request: Box::new(SubmitAgentTaskRequest {
            assignment: TaskAgentAssignment {
                agent: AgentSelection::new(AgentKind::Codex, AgentModel::Gpt61Sol),
                definition: ag_session::AgentDefinition::bundled("planner").expect("bundled agent"),
                role: TaskAgentRole::Planner,
            },
            attempt_id: "attempt".into(),
            input: TaskAgentInput {
                accepted_plan: None,
                attachments: Vec::new(),
                clarification: None,
                user_request: "Plan it".into(),
            },
            objective: "Produce a plan".into(),
            task_id: "task".into(),
            visibility: DurableMessageVisibility::Hidden,
        }),
        session_id: "sess".into(),
    }
}

fn accept_agent_plan() -> SessionMutation {
    SessionMutation::AcceptAgentPlan {
        request: AcceptTaskPlanRequest {
            attempt_id: "attempt".into(),
            task_id: "task".into(),
        },
        session_id: "sess".into(),
    }
}

fn prompt() -> SessionMutation {
    SessionMutation::Prompt {
        intent: MessageIntent::FollowUp,
        prompt: TurnPrompt::from_text("Hello".into()),
        session_id: "sess".into(),
    }
}

fn start_staged() -> SessionMutation {
    SessionMutation::StartStaged {
        session_id: "sess".into(),
    }
}

fn submit_durable_message() -> SessionMutation {
    SessionMutation::SubmitDurableMessage {
        request: DurableMessageRequest {
            message: "Hello".into(),
            operation_id: "operation".into(),
            visibility: DurableMessageVisibility::Hidden,
        },
        session_id: "sess".into(),
    }
}

fn create_task() -> SessionMutation {
    SessionMutation::CreateTask {
        request: CreateTaskRequest {
            objective: "Produce a plan".into(),
            task_id: "task".into(),
        },
        session_id: "sess".into(),
    }
}

fn submit_task() -> SessionMutation {
    SessionMutation::SubmitTask {
        request: SubmitTaskRequest {
            attempt_id: "attempt".into(),
            message: "Hello".into(),
            objective: "Produce a plan".into(),
            task_id: "task".into(),
            visibility: DurableMessageVisibility::Hidden,
        },
        session_id: "sess".into(),
    }
}

fn complete_task() -> SessionMutation {
    SessionMutation::CompleteTask {
        task_id: "task".into(),
    }
}
