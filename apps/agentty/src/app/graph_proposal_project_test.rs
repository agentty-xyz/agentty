//! A graph runs on after the user opens another project.

use std::sync::Arc;

use ag_contracts::AgentRequestKind;
use ag_session::test_support::graph_proposal_state;
use ag_session::{ExecutionGraphStatus, GraphNodeStatus};
use ag_worker::test_support::{AppServerTurnResponse, MockAppServerClient};
use tokio::sync::Notify;

use super::{progress, proposal, proposal_answer, wait_for_node, wait_for_status};
use crate::app::execution_graph::tests::seed_session;
use crate::app::test_support::add_listed_project;
use crate::test_support::{new_test_app_with_clients, test_app_clients};

#[tokio::test]
async fn a_graph_finishes_after_the_user_opens_another_project() {
    // Arrange
    let node_release = Arc::new(Notify::new());
    let clients = test_app_clients()
        .with_app_server_client_override(Arc::new(held_node_provider(&node_release)));
    let (mut app, directory) = new_test_app_with_clients(clients).await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let other_project_id = add_listed_project(&mut app, &directory, "other").await;
    let service = app.session_service();
    app.drive_session_request(
        service.generate_graph_proposal(graph_proposal_state("base", "sess").input),
    )
    .await
    .expect("generate");
    proposal(&app, "base").await;
    app.drive_session_request(service.approve_graph_proposal("base", 1))
        .await
        .expect("approve");
    wait_for_node(&app, "proposal:base:1", "inspect", GraphNodeStatus::Running).await;

    // Act
    app.switch_project(other_project_id)
        .await
        .expect("listed project should open");
    let is_loaded_while_away = app.sessions.session_for_id("sess").is_some();
    let status_while_away = progress(&app, "proposal:base:1").await.status;
    node_release.notify_one();
    wait_for_status(&app, "proposal:base:1", ExecutionGraphStatus::Completed).await;

    // Assert
    assert!(!is_loaded_while_away);
    assert_eq!(status_while_away, ExecutionGraphStatus::Running);
    app.services.stop_graph_drivers(None);
    app.services.wait_for_cleanup_tasks(None).await;
}

/// Builds a provider that answers proposals and session titles at once and a
/// graph node only once `node_release` is notified.
fn held_node_provider(node_release: &Arc<Notify>) -> MockAppServerClient {
    let node_release = Arc::clone(node_release);
    let mut provider = MockAppServerClient::new();
    provider
        .expect_run_isolated_turn()
        .returning(move |request, _| {
            let proposal = (request.request_kind == AgentRequestKind::GraphProposal)
                .then(|| proposal_answer(&request.prompt));
            let is_title = request.prompt.contains("Original request (JSON string)");
            let node_release = Arc::clone(&node_release);

            Box::pin(async move {
                let assistant_message = if let Some(proposal) = proposal {
                    proposal
                } else {
                    if !is_title {
                        node_release.notified().await;
                    }

                    r#"{"answer":"Graph node finished"}"#.to_string()
                };

                Ok(AppServerTurnResponse {
                    assistant_message,
                    context_reset: false,
                    pid: None,
                    provider_conversation_id: None,
                    usage: ag_contracts::TurnUsage::default(),
                })
            })
        });
    provider
        .expect_shutdown_session()
        .returning(|_| Box::pin(async {}));

    provider
}
