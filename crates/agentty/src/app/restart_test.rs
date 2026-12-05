//! Restart availability and running-work gate tests.

use std::sync::Arc;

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
        Some(UpdateStatus::Failed {
            version: "v9.0.0".to_string(),
        }),
        Some(UpdateStatus::RestartManually {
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
async fn restart_is_refused_while_an_update_installs() {
    // Arrange
    let (app, _base_dir) = app_with_one_session(Some(UpdateStatus::InProgress {
        version: "v9.1.0".to_string(),
    }))
    .await;

    // Act
    let readiness = app.restart_readiness().await;

    // Assert
    assert_eq!(
        readiness,
        RestartReadiness::Installing {
            version: "v9.1.0".to_string(),
        }
    );
    assert_eq!(app.restart_offer_version(), None);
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
async fn restart_is_refused_while_an_agent_run_works() {
    // Arrange
    let (app, base_dir) = app_with_one_session(Some(installed("v9.0.0"))).await;
    let run = ag_worker::RunInfo {
        folder: base_dir.path().to_path_buf(),
        id: "title-run".to_string(),
        parent_id: None,
        project_id: Some(app.active_project_id()),
        purpose: "title".to_string(),
        session_id: None,
    };
    app.services
        .db()
        .runs()
        .create(&run)
        .await
        .expect("run record");
    let worker = app.services.graph_run_worker();
    let (finish_tx, finish_rx) = tokio::sync::oneshot::channel::<()>();
    let coordination = tokio::spawn({
        let worker = Arc::clone(&worker);

        async move {
            worker
                .coordinate_recorded(run, async move {
                    let _ = finish_rx.await;

                    Ok(())
                })
                .await
        }
    });
    while worker.active_runs() == 0 {
        tokio::task::yield_now().await;
    }

    // Act
    let readiness = app.restart_readiness().await;

    // Assert
    assert_eq!(readiness, RestartReadiness::Busy { running: 1 });
    finish_tx.send(()).expect("finish the run");
    coordination
        .await
        .expect("coordination task")
        .expect("coordinated run");
}

#[tokio::test]
async fn restart_is_refused_when_running_work_cannot_be_checked() {
    // Arrange
    let (mut app, _base_dir, pool) = crate::test_support::new_git_test_app_with_pool().await;
    app.update_status = Some(installed("v9.0.0"));
    pool.close().await;

    // Act
    let readiness = app.restart_readiness().await;

    // Assert
    assert!(matches!(readiness, RestartReadiness::Unchecked { error } if !error.is_empty()));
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
    let requested = app.request_restart();

    // Assert
    assert!(!before);
    assert!(requested);
    assert!(app.is_restart_requested());
    assert!(
        app.update_gate.hold().is_none(),
        "the update task stays stopped"
    );
}

#[tokio::test]
async fn request_restart_is_refused_while_the_update_task_holds_the_gate() {
    // Arrange
    let (mut app, _base_dir) = app_with_one_session(Some(installed("v9.0.0"))).await;
    let installing = app.update_gate.hold().expect("open gate");

    // Act
    let requested = app.request_restart();

    // Assert
    assert!(!requested);
    assert!(!app.is_restart_requested());
    drop(installing);
}

#[tokio::test]
async fn turn_requested_after_the_restart_is_confirmed_is_refused() {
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
    for session_id in &session_ids {
        crate::test_support::set_session_status_for_test(&mut app, session_id, Status::Review);
    }
    // A turn before the restart is accepted and leaves a running worker.
    let accepted_before = app.reply(&session_ids[0], "Start a turn").await;
    assert!(app.request_restart());

    // Act
    let accepted_after = app.reply(&session_ids[1], "Start one more turn").await;

    // Assert
    assert!(accepted_before);
    assert!(!accepted_after);
}
