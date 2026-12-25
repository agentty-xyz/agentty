//! Session API project tests covering retired-model migration, rejection
//! of cross-project inheritance, and the sessions a caller creates and
//! changes in a listed project the terminal does not show.

use ag_session::{
    AgentKind, AgentModel, CreateSessionMode, CreateSessionRequest, ReasoningLevel,
    SessionError as ApiSessionError, SessionId, SessionSettingsChange,
    test_support as model_fixture,
};
use tempfile::TempDir;

use super::support::{
    request_session, request_session_creation, request_settings, terminal_list, viewed_session_ids,
};
use crate::app::session::session_branch;
use crate::app::test_support::{ProjectSyncContext, add_listed_project, insert_loadable_session};
use crate::app::{App, ProjectSyncPhase, ProjectSyncStatus};
use crate::domain::session::Status;
use crate::domain::setting::SettingName;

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

/// Stores Claude Opus as the default agent and model of `project_id`.
async fn prefer_claude_opus(app: &App, project_id: i64) {
    app.services
        .db()
        .settings()
        .upsert_project_settings(
            project_id,
            vec![
                (SettingName::DefaultSmartAgent, "claude".to_string()),
                (
                    SettingName::DefaultSmartModel,
                    AgentModel::ClaudeOpus55.as_str().to_string(),
                ),
            ],
        )
        .await
        .expect("project settings should persist");
}

/// Checks out the new branch `branch` in the checkout of the project
/// `name`, which [`add_listed_project`] made under `directory`.
fn check_out_new_branch(directory: &TempDir, name: &str, branch: &str) {
    let status = std::process::Command::new("git")
        .args(["checkout", "--quiet", "-b", branch])
        .current_dir(directory.path().join(name))
        .status()
        .expect("git should run");

    assert!(status.success(), "git checkout should succeed");
}

#[tokio::test]
async fn runtime_backend_creates_sessions_in_a_viewed_project_from_its_own_checkout() {
    // Arrange
    // The active project has no branch, so nothing created elsewhere can
    // start from it.
    let (mut app, directory) = crate::test_support::new_test_app().await;
    let active_project_id = app.active_project_id();
    insert_loadable_session(&app, "active1", Status::Review, active_project_id).await;
    app.refresh_sessions_now().await;
    app.sessions.select_session_index(Some(0));
    let other_project_id = add_listed_project(&mut app, &directory, "other").await;
    prefer_claude_opus(&app, other_project_id).await;
    app.ensure_project_page(other_project_id)
        .await
        .expect("listed page should load");
    // The checkout moves to another branch after its page loaded.
    check_out_new_branch(&directory, "other", "release");
    app.project_sync_statuses.insert(
        other_project_id,
        ProjectSyncStatus {
            context: ProjectSyncContext {
                default_branch: "release".to_string(),
                operation_id: 1,
                project_id: other_project_id,
                project_name: "other".to_string(),
            },
            phase: ProjectSyncPhase::Running,
        },
    );
    let terminal_before = terminal_list(&app);
    let default_model = app.sessions.default_session_model();
    let request = |mode| CreateSessionRequest {
        inherit_from_session_id: None,
        mode,
        project_id: other_project_id,
    };

    // Act
    let while_syncing = request_session_creation(&mut app, request(CreateSessionMode::Draft)).await;
    app.project_sync_statuses.remove(&other_project_id);
    let mut created = Vec::new();
    for mode in [CreateSessionMode::Draft, CreateSessionMode::Regular] {
        created.push(
            request_session_creation(&mut app, request(mode))
                .await
                .expect("a viewed project should take new sessions"),
        );
    }

    // Assert
    assert_eq!(
        while_syncing,
        Err(ApiSessionError::Operation(
            "Project `other` is synchronizing `release`; try this base-branch operation again \
             after sync"
                .to_string()
        ))
    );
    let mut created_rows = Vec::new();
    for session_id in &created {
        let row = app
            .services
            .db()
            .sessions()
            .load_session(session_id)
            .await
            .expect("session read")
            .expect("created session");
        created_rows.push((row.project_id, row.base_branch, row.agent, row.model));
    }
    let expected_row = (
        Some(other_project_id),
        "release".to_string(),
        "claude".to_string(),
        AgentModel::ClaudeOpus55.as_str().to_string(),
    );
    assert_eq!(created_rows, vec![expected_row.clone(), expected_row]);
    assert_eq!(
        viewed_session_ids(&app, other_project_id),
        created.iter().map(ToString::to_string).collect::<Vec<_>>()
    );
    // The regular session's worktree branch lives in the viewed checkout.
    let branches = std::process::Command::new("git")
        .args(["branch", "--list", &session_branch(&created[1])])
        .current_dir(directory.path().join("other"))
        .output()
        .expect("git should run");
    assert!(
        !branches.stdout.is_empty(),
        "the session branch should exist"
    );
    assert_eq!(terminal_list(&app), terminal_before);
    assert_eq!(terminal_before.0, vec!["active1".to_string()]);
    assert_eq!(app.sessions.default_session_model(), default_model);
}

#[tokio::test]
async fn runtime_backend_changes_a_viewed_session_and_leaves_the_terminals_list_alone() {
    // Arrange
    let (mut app, directory) = crate::test_support::new_test_app().await;
    let active_project_id = app.active_project_id();
    insert_loadable_session(&app, "active1", Status::Review, active_project_id).await;
    app.refresh_sessions_now().await;
    let other_project_id = add_listed_project(&mut app, &directory, "other").await;
    insert_loadable_session(&app, "viewed1", Status::Review, other_project_id).await;
    app.ensure_project_page(other_project_id)
        .await
        .expect("listed page should load");
    let terminal_sessions = |app: &App| {
        app.sessions
            .sessions()
            .iter()
            .map(|session| (session.id.to_string(), session.reasoning_level_override))
            .collect::<Vec<_>>()
    };
    let terminal_sessions_before = terminal_sessions(&app);

    // Act
    let changed = request_settings(
        &mut app,
        SessionId::from("viewed1"),
        SessionSettingsChange {
            reasoning_level: Some(ReasoningLevel::Low),
            ..SessionSettingsChange::default()
        },
    )
    .await;

    // Assert
    assert_eq!(changed, Ok(()));
    assert_eq!(
        app.sessions
            .session_for_id("viewed1")
            .and_then(|session| session.reasoning_level_override),
        Some(ReasoningLevel::Low)
    );
    assert_eq!(
        app.services
            .db()
            .sessions()
            .load_session("viewed1")
            .await
            .expect("session read")
            .and_then(|row| row.reasoning_level_override),
        Some("low".to_string())
    );
    assert_eq!(terminal_sessions(&app), terminal_sessions_before);
    assert_eq!(terminal_sessions_before.len(), 1);
}
