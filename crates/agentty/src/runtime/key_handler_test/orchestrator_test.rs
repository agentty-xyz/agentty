//! Orchestrator cancel confirmation key-handler tests.

use std::num::NonZeroU64;

use ag_store::MockGraphRepository;

use super::super::handle_confirmation_decision;
use crate::app::orchestrator::DirectiveAction;
use crate::app::orchestrator::tests::{
    details, execution, orchestrated_app, record_pending, running_progress,
};
use crate::domain::session::SessionId;
use crate::infra::db::OrchestratorDirectiveState;
use crate::presentation::app_mode::{AppMode, ConfirmationIntent};
use crate::runtime::EventResult;
use crate::runtime::mode::confirmation::ConfirmationDecision;

/// A repository whose graph `graph` has no listed graphs and cancels any
/// node.
fn cancelling_repository() -> MockGraphRepository {
    let view = crate::presentation::execution_graph::tests::graph_view();
    let graph = view.graphs[0].clone();
    let progress = running_progress();
    let mut repository = MockGraphRepository::new();
    repository
        .expect_list_graphs()
        .returning(|_| Ok(Vec::new()));
    repository
        .expect_load_graph()
        .returning(move |_, _| Ok(Some(graph.clone())));
    repository
        .expect_progress()
        .returning(move |_| Ok(Some(progress.clone())));
    repository.expect_cancel_node().returning(|_| Ok(None));

    repository
}

/// Whether the terminal shows the orchestrator cancel confirmation.
fn asks_to_cancel(mode: &AppMode) -> bool {
    matches!(
        mode,
        AppMode::Confirmation {
            confirmation_intent: ConfirmationIntent::OrchestratorCancel,
            ..
        }
    )
}

#[tokio::test]
async fn the_session_view_asks_about_each_orchestrator_cancel_and_applies_the_answer() {
    // Arrange
    let (mut app, _directory) = orchestrated_app(Some(cancelling_repository())).await;
    let session = SessionId::from("sess");
    let cancel = DirectiveAction::CancelNode {
        execution: execution("running"),
        graph_id: "graph".into(),
        in_own_worktree: false,
        node_id: "first".into(),
        revision: NonZeroU64::MIN,
    };
    record_pending(&app, "one", "first", vec![Some(cancel.clone())]).await;
    app.apply_orchestrator_directives(&session, "one").await;
    let view = || AppMode::View {
        session_id: session.clone(),
        scroll_offset: None,
    };
    let is_view =
        |mode: &AppMode| matches!(mode, AppMode::View { session_id, .. } if session_id == "sess");

    // Act
    app.mode = AppMode::Confirmation {
        confirmation_intent: ConfirmationIntent::MergeSession,
        confirmation_message: "Add this session to merge queue?".into(),
        confirmation_title: "Confirm Merge".into(),
        restore_view: Some(crate::presentation::app_mode::ConfirmationViewMode {
            scroll_offset: None,
            session_id: session.clone(),
        }),
        session_id: Some(session.clone()),
        selected_confirmation_index: 0,
    };
    app.refresh_graph_chat_if_needed().await;
    let asked_elsewhere = asks_to_cancel(&app.mode);
    app.mode = view();
    app.refresh_graph_chat_if_needed().await;
    let asked_first = asks_to_cancel(&app.mode);
    let declined = handle_confirmation_decision(&mut app, ConfirmationDecision::Reject)
        .await
        .expect("decline");
    let restored = is_view(&app.mode);
    // The chat asks again in a later turn, once the first was answered.
    record_pending(&app, "two", "first", vec![Some(cancel)]).await;
    app.apply_orchestrator_directives(&session, "two").await;
    app.refresh_graph_chat_if_needed().await;
    let asked_second = asks_to_cancel(&app.mode);
    let confirmed = handle_confirmation_decision(&mut app, ConfirmationDecision::Confirm)
        .await
        .expect("confirm");
    let unasked = handle_confirmation_decision(&mut app, ConfirmationDecision::Confirm)
        .await
        .expect("nothing asked");
    app.mode = view();
    app.graph_chat.invalidate();
    app.refresh_graph_chat_if_needed().await;
    let asked_after_answers = asks_to_cancel(&app.mode);

    // Assert
    assert!(!asked_elsewhere);
    assert!(asked_first);
    assert!(matches!(declined, EventResult::Continue));
    assert!(restored);
    assert!(asked_second);
    assert!(matches!(confirmed, EventResult::Continue));
    assert!(matches!(unasked, EventResult::Continue));
    assert!(!asked_after_answers);
    assert!(is_view(&app.mode));
    assert_eq!(
        details(&app, OrchestratorDirectiveState::Declined)
            .await
            .len(),
        1
    );
    assert_eq!(
        details(&app, OrchestratorDirectiveState::Confirmed)
            .await
            .len(),
        1
    );
}
