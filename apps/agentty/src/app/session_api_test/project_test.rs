//! Session API project tests covering retired-model migration, rejection
//! of cross-project inheritance, and a turn that outlives a project switch.

use std::sync::Arc;
use std::time::Duration;

use ag_contracts::AgentRequestKind;
use ag_session::{
    AgentKind, AgentModel, CreateSessionMode, CreateSessionRequest,
    SessionError as ApiSessionError, SessionId, test_support as model_fixture,
};
use ag_worker::test_support::MockAppServerClient;
use tokio::sync::Notify;

use super::support::{
    app_server_response, request_message, request_session, request_session_creation,
};
use crate::app::test_support::add_listed_project;

/// Failure guard for awaited turn steps; passing runs never wait this long.
const TURN_GUARD: Duration = Duration::from_secs(10);

#[tokio::test]
async fn runtime_backend_migrates_retired_model_for_inactive_project_lookup() {
    // Arrange
    let (mut app, _temp_dir) = crate::test_support::new_git_test_app().await;
    let inactive_project_id = app
        .services
        .db()
        .projects()
        .upsert_project("/inactive-project", Some("main".to_string()))
        .await
        .expect("inactive project should persist");
    let session_id = SessionId::from("inactive-retired-session");
    app.services
        .db()
        .sessions()
        .insert_session(
            &session_id,
            "gemini-3.5-flash",
            "main",
            "Review",
            inactive_project_id,
        )
        .await
        .expect("retired-model session should persist");

    // Act
    let loaded_session = request_session(&mut app, session_id.clone())
        .await
        .expect("session lookup should succeed")
        .expect("session should exist");
    let persisted_row = app
        .services
        .db()
        .sessions()
        .load_session(&session_id)
        .await
        .expect("migrated session should load")
        .expect("migrated session should exist");

    // Assert
    assert_eq!(loaded_session.settings.project_id, inactive_project_id);
    assert_eq!(
        loaded_session.settings.agent,
        ag_session::AgentSelection::new(AgentKind::Antigravity, AgentModel::Gemini38Flash)
    );
    assert_eq!(persisted_row.agent, "antigravity");
    assert_eq!(persisted_row.model, "gemini-3.8-flash");
}

#[tokio::test]
async fn runtime_backend_rejects_cross_project_inheritance() {
    // Arrange
    let (mut app, _temp_dir) = crate::test_support::new_git_test_app().await;
    let project_id = app.active_project_id();
    let inactive_project_id = app
        .services
        .db()
        .projects()
        .upsert_project("/inactive-project", Some("develop".to_string()))
        .await
        .expect("inactive project should persist");
    let source_session_id = SessionId::from("inactive-source");
    app.services
        .db()
        .sessions()
        .insert_session(
            &source_session_id,
            model_fixture::CODEX_MODEL_ID,
            "develop",
            "Draft",
            inactive_project_id,
        )
        .await
        .expect("inactive source session should persist");

    // Act
    let project_mismatch_error = request_session_creation(
        &mut app,
        CreateSessionRequest {
            inherit_from_session_id: Some(source_session_id),
            mode: CreateSessionMode::Draft,
            project_id,
        },
    )
    .await
    .expect_err("cross-project inheritance should fail");

    // Assert
    assert_eq!(
        project_mismatch_error,
        ApiSessionError::Operation(format!(
            "Session `inactive-source` belongs to project `{inactive_project_id}`, not \
             `{project_id}`"
        ))
    );
}

#[tokio::test]
async fn a_turn_finishes_after_the_user_opens_another_project() {
    // Arrange
    let turn_started = Arc::new(Notify::new());
    let turn_release = Arc::new(Notify::new());
    let clients = crate::test_support::test_app_clients()
        .with_app_server_client_override(Arc::new(held_app_server(&turn_started, &turn_release)));
    let (mut app, directory) = crate::test_support::new_git_test_app_with_clients(clients).await;
    let project_id = app.active_project_id();
    let session_id = request_session_creation(
        &mut app,
        CreateSessionRequest {
            inherit_from_session_id: None,
            mode: CreateSessionMode::Regular,
            project_id,
        },
    )
    .await
    .expect("session should be created");
    app.set_session_model(&session_id, model_fixture::codex_selection())
        .await
        .expect("session model should update");
    request_message(&mut app, session_id.clone(), "initial prompt")
        .await
        .expect("turn should start");
    crate::test_support::finish_session_creation_tasks(&mut app).await;
    tokio::time::timeout(TURN_GUARD, turn_started.notified())
        .await
        .expect("turn should reach the agent");
    let other_project_id = add_listed_project(&mut app, &directory, "other").await;

    // Act
    app.switch_project(other_project_id)
        .await
        .expect("listed project should open");
    let is_loaded_while_away = app.sessions.session_for_id(&session_id).is_some();
    let status_while_away = stored_status(&app, &session_id).await;
    turn_release.notify_one();
    tokio::time::timeout(TURN_GUARD, async {
        while stored_status(&app, &session_id).await == "InProgress" {
            app.process_pending_app_events().await;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the turn should finish while another project is shown");
    let replies = app
        .services
        .db()
        .sessions()
        .load_session_messages(&session_id)
        .await
        .expect("messages");
    app.switch_project(project_id)
        .await
        .expect("the turn's project should open again");

    // Assert
    assert!(!is_loaded_while_away);
    assert_eq!(status_while_away, "InProgress");
    assert!(
        replies
            .iter()
            .any(|message| message.content.contains("Finished while away"))
    );
    assert!(app.sessions.session_for_id(&session_id).is_some());
}

/// Builds an app server that reports each session turn on `turn_started`
/// and answers it once `turn_release` is notified.
fn held_app_server(turn_started: &Arc<Notify>, turn_release: &Arc<Notify>) -> MockAppServerClient {
    let turn_started = Arc::clone(turn_started);
    let turn_release = Arc::clone(turn_release);
    let mut app_server = MockAppServerClient::new();
    app_server.expect_run_isolated_turn().returning(|_, _| {
        Box::pin(async { Ok(app_server_response(r#"{"answer":"Title"}"#, None)) })
    });
    app_server.expect_run_turn().returning(move |request, _| {
        let is_utility = request.request_kind == AgentRequestKind::UtilityPrompt;
        let turn_started = Arc::clone(&turn_started);
        let turn_release = Arc::clone(&turn_release);

        Box::pin(async move {
            if !is_utility {
                turn_started.notify_one();
                turn_release.notified().await;
            }

            Ok(app_server_response(
                r#"{"answer":"Finished while away","questions":[]}"#,
                Some("conversation-1"),
            ))
        })
    });
    app_server
        .expect_shutdown_session()
        .returning(|_| Box::pin(async {}));

    app_server
}

/// Returns the stored status of `session_id`.
async fn stored_status(app: &crate::app::App, session_id: &str) -> String {
    app.services
        .db()
        .sessions()
        .load_session(session_id)
        .await
        .expect("session read")
        .expect("stored session")
        .status
}
