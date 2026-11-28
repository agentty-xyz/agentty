//! Session service tests for hosts that reject unsupported graph, task, and
//! plan-acceptance capabilities.

use std::collections::BTreeMap;
use std::sync::Arc;

use super::support::FakeBackend;
use crate::{
    AcceptTaskPlanRequest, AgentKind, AgentModel, AgentSelection, CreateTaskRequest,
    DurableMessageVisibility, SessionError, SessionId, SessionService, SubmitAgentTaskRequest,
    SubmitTaskRequest, TaskAgentAssignment, TaskAgentInput, TaskAgentRole,
};

#[tokio::test]
async fn existing_hosts_reject_graph_capabilities_without_admitting_work() {
    // Arrange
    let service = SessionService::new(Arc::new(FakeBackend::default()));
    let graph = crate::ExecutionGraph {
        id: "graph".into(),
        nodes: Vec::new(),
        revision: std::num::NonZeroU64::MIN,
        session_id: "session".into(),
    };
    let reference = crate::GraphResultRef {
        execution: crate::GraphExecutionRef::UtilityRun {
            run_id: "run".into(),
        },
        graph_id: "graph".into(),
        graph_revision: std::num::NonZeroU64::MIN,
        id: "result".into(),
        node_id: "node".into(),
        output_name: "output".into(),
        schema: ag_protocol::ProtocolRequestProfile::UtilityPrompt,
        version: std::num::NonZeroU64::MIN,
    };

    // Act
    let started = service
        .start_execution_graph(crate::StartExecutionGraphRequest {
            graph,
            provider_call_limits: BTreeMap::default(),
        })
        .await;
    let action = crate::ContinueGraphNodeRequest {
        action_id: "new-execution".into(),
        execution: reference.execution.clone(),
        graph_id: reference.graph_id.clone(),
        kind: crate::GraphNodeContinuation::Retry,
        node_id: reference.node_id.clone(),
        revision: reference.graph_revision,
    };
    let control = crate::GraphControlRequest {
        graph_id: "graph".into(),
        revision: std::num::NonZeroU64::MIN,
    };
    let progress = service.get_execution_graph("graph").await;
    let cancelled = service.cancel_execution_graph(control.clone()).await;
    let resumed = service
        .resume_execution_graph(crate::ResumeExecutionGraphRequest {
            graph: control.clone(),
        })
        .await;
    let extended = service
        .extend_execution_graph_budget(crate::ExtendGraphBudgetRequest {
            action_id: "extension".into(),
            additional_calls: 4,
            budget_id: "calls".into(),
            graph: control.clone(),
        })
        .await;
    let withdrawn = service
        .withdraw_execution_graph_node(crate::WithdrawGraphNodeRequest {
            action_id: "withdrawal".into(),
            actor: "user".into(),
            graph: control.clone(),
            node_id: "node".into(),
        })
        .await;
    let node_cancelled = service
        .cancel_execution_graph_node(crate::CancelGraphNodeRequest {
            execution: reference.execution.clone(),
            graph: control,
            node_id: "node".into(),
        })
        .await;
    let continued = service.continue_execution_graph_node(action).await;
    let accepted = service.accept_execution_graph_result(reference).await;

    // Assert
    let expected = SessionError::Operation("Host does not support execution graphs".into());
    assert_eq!(started, Err(expected.clone()));
    assert_eq!(progress, Err(expected.clone()));
    assert_eq!(cancelled, Err(expected.clone()));
    assert_eq!(resumed, Err(expected.clone()));
    assert_eq!(extended, Err(expected.clone()));
    assert_eq!(withdrawn, Err(expected.clone()));
    assert_eq!(node_cancelled, Err(expected.clone()));
    assert_eq!(continued, Err(expected.clone()));
    assert_eq!(accepted, Err(expected));
}

#[tokio::test]
async fn existing_hosts_reject_graph_proposals_without_admitting_work() {
    // Arrange
    let service = SessionService::new(Arc::new(FakeBackend::default()));
    let input = crate::test_support::graph_proposal_state("preview", "session").input;

    // Act
    let results = [
        service.generate_graph_proposal(input).await,
        service
            .answer_graph_proposal("preview", 1, vec!["local".into()])
            .await,
        service.approve_graph_proposal("preview", 1).await,
        service.cancel_graph_proposal("preview", 1).await,
        service.regenerate_graph_proposal("preview", 1).await,
        service
            .revise_graph_proposal("preview", 1, "add tests".into())
            .await,
    ];

    // Assert
    let expected = SessionError::Operation("Host does not support graph proposals".into());
    for result in results {
        assert_eq!(result, Err(expected.clone()));
    }
    assert_eq!(service.get_graph_proposal("preview").await, Err(expected));
}

#[tokio::test]
async fn existing_hosts_report_unsupported_task_capability() {
    // Arrange
    let service = SessionService::new(Arc::new(FakeBackend::default()));
    let request = SubmitTaskRequest {
        attempt_id: "attempt".to_string(),
        message: "Continue".to_string(),
        objective: "Desired outcome".to_string(),
        task_id: "task".to_string(),
        visibility: DurableMessageVisibility::Hidden,
    };

    // Act
    let created = service
        .create_task(
            &SessionId::from("session"),
            CreateTaskRequest {
                objective: request.objective.clone(),
                task_id: request.task_id.clone(),
            },
        )
        .await;
    let listed = service.list_tasks(&SessionId::from("session")).await;
    let submitted = service
        .submit_task(&SessionId::from("session"), request)
        .await;
    let loaded = service.get_task("task").await;
    let completed = service.complete_task("task").await;
    let role_submitted = service
        .submit_agent_task(
            &SessionId::from("session"),
            SubmitAgentTaskRequest {
                assignment: TaskAgentAssignment {
                    agent: AgentSelection::new(AgentKind::Codex, AgentModel::Gpt61Sol),
                    role: TaskAgentRole::Planner,
                    definition: crate::AgentDefinition::bundled("planner").expect("bundled agent"),
                },
                attempt_id: "role-attempt".to_string(),
                input: TaskAgentInput {
                    attachments: Vec::new(),
                    accepted_plan: None,
                    clarification: None,
                    user_request: "Plan".to_string(),
                },
                objective: "Plan".to_string(),
                task_id: "planner".to_string(),
                visibility: DurableMessageVisibility::Hidden,
            },
        )
        .await;
    let role_history = service.get_agent_task_history("planner").await;

    // Assert
    let expected = SessionError::Operation("Host does not support tasks".to_string());
    assert_eq!(created, Err(expected.clone()));
    assert_eq!(listed, Err(expected.clone()));
    assert_eq!(submitted, Err(expected.clone()));
    assert_eq!(loaded, Err(expected.clone()));
    assert_eq!(completed, Err(expected));
    let unsupported = SessionError::Operation("Host does not support role-aware tasks".to_string());
    assert_eq!(role_submitted, Err(unsupported.clone()));
    assert_eq!(role_history, Err(unsupported));
}

#[tokio::test]
async fn existing_hosts_report_unsupported_plan_acceptance() {
    // Arrange
    let service = SessionService::new(Arc::new(FakeBackend::default()));
    let session_id = SessionId::from("session");

    // Act
    let standalone = service
        .accept_agent_plan(
            &session_id,
            AcceptTaskPlanRequest {
                attempt_id: "plan".into(),
                task_id: "planner".into(),
            },
        )
        .await;

    // Assert
    assert_eq!(
        standalone,
        Err(SessionError::Operation(
            "Host does not support plan acceptance".into()
        ))
    );
}
