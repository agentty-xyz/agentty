//! Restart availability and running-work gate tests.

use super::RestartReadiness;
use crate::app::test_support::ProjectSyncContext;
use crate::app::{App, ProjectSyncPhase, ProjectSyncStatus, UpdateStatus};
use crate::domain::session::Status;

/// Builds an app with one session and `update_status`.
async fn app_with_one_session(update_status: Option<UpdateStatus>) -> (App, tempfile::TempDir) {
    let (mut app, base_dir) = crate::test_support::new_git_test_app().await;
    app.create_session()
        .await
        .expect("failed to create session");
    app.update_status = update_status;

    (app, base_dir)
}

/// Returns the installed-update status for `version`.
fn installed(version: &str) -> UpdateStatus {
    UpdateStatus::Complete {
        version: version.to_string(),
    }
}

#[tokio::test]
async fn restart_is_unavailable_without_an_installed_update() {
    // Arrange
    let statuses = [
        None,
        Some(UpdateStatus::InProgress {
            version: "v9.0.0".to_string(),
        }),
        Some(UpdateStatus::Failed {
            version: "v9.0.0".to_string(),
        }),
    ];

    for update_status in statuses {
        let (app, _base_dir) = app_with_one_session(update_status).await;

        // Act
        let readiness = app.restart_readiness().await;

        // Assert
        assert_eq!(readiness, RestartReadiness::Unavailable);
        assert_eq!(app.restart_offer_version(), None);
    }
}

#[tokio::test]
async fn restart_is_ready_with_only_question_and_draft_sessions() {
    // Arrange
    let (mut app, _base_dir) = app_with_one_session(Some(installed("v9.0.0"))).await;
    app.create_session()
        .await
        .expect("failed to create second session");
    app.sessions.sessions_mut()[0].status = Status::Question;

    // Act
    let readiness = app.restart_readiness().await;

    // Assert
    assert_eq!(
        readiness,
        RestartReadiness::Ready {
            version: "v9.0.0".to_string(),
        }
    );
    assert_eq!(app.restart_offer_version(), Some("v9.0.0"));
}

#[tokio::test]
async fn restart_is_refused_while_a_turn_runs() {
    // Arrange
    let (mut app, _base_dir) = app_with_one_session(Some(installed("v9.0.0"))).await;
    app.sessions.sessions_mut()[0].status = Status::InProgress;

    // Act
    let readiness = app.restart_readiness().await;

    // Assert
    assert_eq!(readiness, RestartReadiness::Busy { running: 1 });
}

#[tokio::test]
async fn restart_is_refused_for_unfinished_operations() {
    // Arrange
    let (mut app, _base_dir) = app_with_one_session(Some(installed("v9.0.0"))).await;
    app.create_session()
        .await
        .expect("failed to create second session");
    let session_ids = app
        .sessions
        .sessions()
        .iter()
        .map(|session| session.id.to_string())
        .collect::<Vec<_>>();
    let operations = app.services.db().operations();
    for (operation_id, session_id) in ["turn-1", "turn-2", "turn-3"].into_iter().zip([
        &session_ids[0],
        &session_ids[1],
        &session_ids[1],
    ]) {
        operations
            .insert_session_operation(operation_id, session_id, "turn")
            .await
            .expect("turn operation");
    }

    // Act
    let readiness = app.restart_readiness().await;

    // Assert
    assert_eq!(readiness, RestartReadiness::Busy { running: 2 });
}

#[tokio::test]
async fn restart_is_refused_while_a_project_syncs() {
    // Arrange
    let (mut app, _base_dir) = app_with_one_session(Some(installed("v9.0.0"))).await;
    let project_id = app.active_project_id();
    for (project_id, phase) in [
        (project_id, ProjectSyncPhase::Running),
        (
            project_id + 1,
            ProjectSyncPhase::Failed {
                message: "offline".to_string(),
            },
        ),
    ] {
        app.project_sync_statuses.insert(
            project_id,
            ProjectSyncStatus {
                context: ProjectSyncContext {
                    default_branch: "main".to_string(),
                    operation_id: 1,
                    project_id,
                    project_name: "project".to_string(),
                },
                phase,
            },
        );
    }

    // Act
    let readiness = app.restart_readiness().await;

    // Assert
    assert_eq!(readiness, RestartReadiness::Busy { running: 1 });
}

#[tokio::test]
async fn npx_runs_offer_a_message_instead_of_a_restart() {
    // Arrange
    let (app, _base_dir) = app_with_one_session(Some(UpdateStatus::NpxRun {
        version: "v9.0.0".to_string(),
    }))
    .await;

    // Act
    let readiness = app.restart_readiness().await;

    // Assert
    assert_eq!(
        readiness,
        RestartReadiness::NpxRun {
            version: "v9.0.0".to_string(),
        }
    );
    assert_eq!(app.restart_offer_version(), Some("v9.0.0"));
}

#[tokio::test]
async fn request_restart_is_recorded_for_the_runtime() {
    // Arrange
    let (mut app, _base_dir) = app_with_one_session(Some(installed("v9.0.0"))).await;
    let before = app.is_restart_requested();

    // Act
    app.request_restart();

    // Assert
    assert!(!before);
    assert!(app.is_restart_requested());
}
