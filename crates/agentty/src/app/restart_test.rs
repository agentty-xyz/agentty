//! Restart availability, running-work gate, and pending restart tests.

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{
    NEW_WORK_HELD_MESSAGE, PendingRestart, PendingRestartStep, PendingWait, RestartReadiness,
    RunningWork,
};
use crate::app::message_admission::MessagePlan;
use crate::app::prompt_intent::{PromptSessionMode, PromptSubmission, PromptWorkflowOutcome};
use crate::app::task::MockVersionTaskRunner;
use crate::app::test_support::ProjectSyncContext;
use crate::app::{App, ProjectSyncPhase, ProjectSyncStatus, UpdateStatus};
use crate::domain::session::{SessionId, Status};
use crate::domain::turn_prompt::TurnPrompt;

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

/// Makes the installed binary report `version`, or nothing, when probed.
fn probe_reports(app: &mut App, version: Option<&str>) {
    let version = version.map(str::to_string);
    let mut runner = MockVersionTaskRunner::new();
    runner
        .expect_installed_version_tag()
        .returning(move || version.clone());
    app.version_task_runner = Arc::new(runner);
}

/// Returns the identifier of the app's first session.
fn first_session_id(app: &App) -> String {
    app.sessions.sessions()[0].id.to_string()
}

/// Returns the transcript text of `session_id`.
fn transcript(app: &App, session_id: &str) -> String {
    let handles = app
        .sessions
        .session_handles_or_err(session_id)
        .expect("handles");
    let transcript = handles.transcript.lock().expect("transcript");

    transcript.replay_text().unwrap_or_default()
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
async fn an_update_install_is_running_work() {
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
        RestartReadiness::Busy {
            running: RunningWork {
                install: Some("v9.1.0".to_string()),
                ..RunningWork::default()
            },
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
async fn running_turns_are_named_by_session_title() {
    // Arrange
    let (mut app, _base_dir) = app_with_one_session(Some(installed("v9.0.0"))).await;
    app.create_session()
        .await
        .expect("failed to create second session");
    let sessions = app.sessions.sessions_mut();
    sessions[0].status = Status::InProgress;
    sessions[0].title = Some("Fix login".to_string());
    sessions[1].status = Status::Rebasing;

    // Act
    let readiness = app.restart_readiness().await;

    // Assert
    assert_eq!(
        readiness,
        RestartReadiness::Busy {
            running: RunningWork {
                operations: 1,
                turns: vec!["Fix login".to_string()],
                ..RunningWork::default()
            },
            version: "v9.0.0".to_string(),
        }
    );
}

#[tokio::test]
async fn unfinished_operations_count_once_per_session() {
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
    assert_eq!(
        readiness,
        RestartReadiness::Busy {
            running: RunningWork {
                operations: 2,
                ..RunningWork::default()
            },
            version: "v9.0.0".to_string(),
        }
    );
}

#[tokio::test]
async fn a_running_project_sync_is_running_work() {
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
    assert_eq!(
        readiness,
        RestartReadiness::Busy {
            running: RunningWork {
                syncs: 1,
                ..RunningWork::default()
            },
            version: "v9.0.0".to_string(),
        }
    );
}

#[tokio::test]
async fn a_running_agent_run_is_running_work() {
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
    assert_eq!(
        readiness,
        RestartReadiness::Busy {
            running: RunningWork {
                agent_runs: 1,
                ..RunningWork::default()
            },
            version: "v9.0.0".to_string(),
        }
    );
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
    app.services.release_new_work();
    assert!(
        app.services.work_hold().is_held(),
        "a confirmed restart holds new work for good"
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

#[test]
fn running_work_is_described_by_turn_titles_and_counts() {
    // Arrange
    let single = RunningWork {
        operations: 1,
        turns: vec!["Fix login".to_string()],
        ..RunningWork::default()
    };
    let several = RunningWork {
        agent_runs: 2,
        install: Some("v9.1.0".to_string()),
        operations: 3,
        syncs: 1,
        turns: vec!["Fix login".to_string(), "Add tests".to_string()],
    };

    // Act
    let single_text = single.describe();
    let several_text = several.describe();

    // Assert
    assert!(!single.is_idle());
    assert!(RunningWork::default().is_idle());
    assert_eq!(
        single_text,
        "the turn in \"Fix login\", 1 session operation"
    );
    assert_eq!(
        several_text,
        "turns in \"Fix login\", \"Add tests\", 3 session operations, 2 background runs, 1 \
         project sync, the install of v9.1.0"
    );
}

#[test]
fn pending_notice_says_what_the_restart_waits_for() {
    // Arrange
    let running = PendingRestart::new(
        "v9.0.0".to_string(),
        RunningWork {
            agent_runs: 1,
            ..RunningWork::default()
        },
    );
    let ended = PendingRestart::new("v9.0.0".to_string(), RunningWork::default());
    let mut unchecked = ended.clone();
    unchecked.wait = PendingWait::Unchecked("database is closed".to_string());

    // Act
    let notices = [running.notice(), ended.notice(), unchecked.notice()];

    // Assert
    assert_eq!(
        notices,
        [
            "Restart into v9.0.0 waits for 1 background run — new turns wait; R cancels",
            "Restart into v9.0.0 waits for running work to end — new turns wait; R cancels",
            "Restart into v9.0.0 waits for a check of running work, which failed: database is \
             closed — new turns wait; R cancels",
        ]
    );
}

#[test]
fn pending_restart_checks_at_most_once_a_second() {
    // Arrange
    let now = Instant::now();
    let mut pending = PendingRestart::new("v9.0.0".to_string(), RunningWork::default());
    let first_check_due = pending.is_check_due(now);
    pending.checked_at = Some(now);

    // Act
    let soon = pending.is_check_due(now + Duration::from_millis(500));
    let later = pending.is_check_due(now + Duration::from_secs(1));

    // Assert
    assert!(first_check_due);
    assert!(!soon);
    assert!(later);
}

#[tokio::test]
async fn starting_a_pending_restart_holds_new_work_and_cancelling_reopens_it() {
    // Arrange
    let (mut app, _base_dir) = app_with_one_session(Some(installed("v9.0.0"))).await;
    app.restart_cancel_notice = Some("an earlier cancellation".to_string());

    // Act
    app.start_pending_restart("v9.0.0".to_string(), RunningWork::default());
    let held = app.services.work_hold().is_held();
    let notice = app.restart_notice();
    let cancelled = app.cancel_pending_restart();
    let cancelled_again = app.cancel_pending_restart();

    // Assert
    assert!(held);
    assert_eq!(
        notice.as_deref(),
        Some("Restart into v9.0.0 waits for running work to end — new turns wait; R cancels")
    );
    assert!(cancelled);
    assert!(!cancelled_again);
    assert!(!app.services.work_hold().is_held());
    assert_eq!(app.restart_notice(), None);
}

#[tokio::test]
async fn advancing_without_a_pending_restart_changes_nothing() {
    // Arrange
    let (mut app, _base_dir) = app_with_one_session(Some(installed("v9.0.0"))).await;

    // Act
    let step = app.advance_pending_restart(Instant::now()).await;

    // Assert
    assert_eq!(step, PendingRestartStep::Unchanged);
}

#[tokio::test]
async fn pending_restart_follows_running_work_until_it_is_due_again() {
    // Arrange
    let (mut app, _base_dir) = app_with_one_session(Some(installed("v9.0.0"))).await;
    app.sessions.sessions_mut()[0].status = Status::InProgress;
    app.start_pending_restart("v9.0.0".to_string(), RunningWork::default());
    app.clear_redraw();
    let now = Instant::now();

    // Act
    let first = app.advance_pending_restart(now).await;
    let redrawn = app.needs_redraw();
    app.clear_redraw();
    let too_soon = app.advance_pending_restart(now).await;
    let unchanged = app
        .advance_pending_restart(now + Duration::from_secs(1))
        .await;

    // Assert
    assert_eq!(first, PendingRestartStep::Waiting);
    assert!(redrawn);
    assert_eq!(too_soon, PendingRestartStep::Unchanged);
    assert_eq!(unchanged, PendingRestartStep::Waiting);
    assert!(!app.needs_redraw(), "nothing changed, so nothing redraws");
    assert_eq!(
        app.restart_pending.as_ref().map(|pending| &pending.wait),
        Some(&PendingWait::Running(RunningWork {
            turns: vec!["No title".to_string()],
            ..RunningWork::default()
        }))
    );
    assert!(app.services.work_hold().is_held());
}

#[tokio::test]
async fn pending_restart_fires_once_work_ends_and_the_update_is_still_installed() {
    // Arrange
    let (mut app, _base_dir) = app_with_one_session(Some(installed("v9.0.0"))).await;
    probe_reports(&mut app, Some("v9.0.1"));
    app.start_pending_restart(
        "v9.0.0".to_string(),
        RunningWork {
            turns: vec!["Fix login".to_string()],
            ..RunningWork::default()
        },
    );

    // Act
    let step = app.advance_pending_restart(Instant::now()).await;

    // Assert
    assert_eq!(step, PendingRestartStep::Restart);
    assert!(app.is_restart_requested());
}

#[tokio::test]
async fn pending_restart_waits_while_the_update_task_holds_its_gate() {
    // Arrange
    // A binary the update task is replacing may report no version.
    let (mut app, _base_dir) = app_with_one_session(Some(installed("v9.0.0"))).await;
    probe_reports(&mut app, None);
    app.start_pending_restart("v9.0.0".to_string(), RunningWork::default());
    let checking = app.update_gate.hold().expect("open gate");

    // Act
    let step = app.advance_pending_restart(Instant::now()).await;

    // Assert: the restart neither probes nor gives up meanwhile.
    assert_eq!(step, PendingRestartStep::Waiting);
    assert!(!app.is_restart_requested());
    assert!(app.restart_pending.is_some());
    assert!(app.restart_cancel_notice.is_none());
    drop(checking);
}

#[tokio::test]
async fn the_update_task_cannot_take_the_gate_while_a_pending_restart_probes() {
    // Arrange
    let (mut app, _base_dir) = app_with_one_session(Some(installed("v9.0.0"))).await;
    let gate = app.update_gate.clone();
    let update_task_got_gate = Arc::new(std::sync::Mutex::new(None));
    let seen = Arc::clone(&update_task_got_gate);
    let mut runner = MockVersionTaskRunner::new();
    runner.expect_installed_version_tag().returning(move || {
        *seen.lock().expect("probe record") = Some(gate.hold().is_some());

        Some("v9.0.0".to_string())
    });
    app.version_task_runner = Arc::new(runner);
    app.start_pending_restart("v9.0.0".to_string(), RunningWork::default());

    // Act
    let step = app.advance_pending_restart(Instant::now()).await;

    // Assert: the gate was held for the probe, then closed for the restart.
    assert_eq!(
        *update_task_got_gate.lock().expect("probe record"),
        Some(false)
    );
    assert_eq!(step, PendingRestartStep::Restart);
    assert!(app.is_restart_requested());
    assert!(app.update_gate.hold().is_none());
}

#[tokio::test]
async fn pending_restart_is_cancelled_when_the_installed_binary_changed() {
    // Arrange
    let probes = [(None, "no version"), (Some("v8.0.0"), "v8.0.0")];

    for (reported, found) in probes {
        let (mut app, _base_dir) = app_with_one_session(Some(installed("v9.0.0"))).await;
        probe_reports(&mut app, reported);
        app.start_pending_restart("v9.0.0".to_string(), RunningWork::default());

        // Act
        let step = app.advance_pending_restart(Instant::now()).await;

        // Assert
        let reason = format!(
            "The installed Agentty reports {found} instead of v9.0.0, so it did not restart. \
             Press R to try again once an update is installed."
        );
        assert_eq!(step, PendingRestartStep::Cancelled(reason.clone()));
        assert!(!app.is_restart_requested());
        assert!(app.restart_pending.is_none());
        assert!(!app.services.work_hold().is_held());
        assert_eq!(app.restart_notice(), Some(reason));
    }
}

#[tokio::test]
async fn pending_restart_is_cancelled_when_the_update_is_gone() {
    // Arrange
    let (mut app, _base_dir) = app_with_one_session(Some(UpdateStatus::Failed {
        version: "v9.1.0".to_string(),
    }))
    .await;
    app.start_pending_restart("v9.0.0".to_string(), RunningWork::default());

    // Act
    let step = app.advance_pending_restart(Instant::now()).await;

    // Assert
    assert_eq!(
        step,
        PendingRestartStep::Cancelled(
            "The installed update is no longer available, so Agentty did not restart.".to_string()
        )
    );
    assert!(app.restart_pending.is_none());
}

#[tokio::test]
async fn pending_restart_keeps_waiting_when_running_work_cannot_be_checked() {
    // Arrange
    let (mut app, _base_dir, pool) = crate::test_support::new_git_test_app_with_pool().await;
    app.update_status = Some(installed("v9.0.0"));
    app.start_pending_restart("v9.0.0".to_string(), RunningWork::default());
    pool.close().await;

    // Act
    let step = app.advance_pending_restart(Instant::now()).await;

    // Assert
    assert_eq!(step, PendingRestartStep::Waiting);
    let pending = app.restart_pending.as_ref().expect("still pending");
    assert_eq!(pending.version, "v9.0.0");
    assert!(matches!(&pending.wait, PendingWait::Unchecked(error) if !error.is_empty()));
}

#[tokio::test]
async fn a_message_sent_while_a_restart_waits_stays_queued_until_it_is_cancelled() {
    // Arrange
    let (mut app, _base_dir) = app_with_one_session(Some(installed("v9.0.0"))).await;
    let session_id = first_session_id(&app);
    crate::test_support::set_session_status_for_test(&mut app, &session_id, Status::Review);
    app.start_pending_restart("v9.0.0".to_string(), RunningWork::default());

    // Act
    let accepted = app
        .execute_message_plan(
            &SessionId::from(session_id.as_str()),
            TurnPrompt::from_text("Follow up".to_string()),
            MessagePlan::Resume,
        )
        .await
        .expect("queued");
    tokio::task::yield_now().await;

    // Assert
    assert!(accepted);
    assert!(transcript(&app, &session_id).contains("[Restart] This prompt waits in the queue"));
    let handles = app
        .sessions
        .session_handles_or_err(&session_id)
        .expect("handles");
    assert_eq!(
        handles.queued_messages.lock().expect("queue").len(),
        1,
        "the held prompt stays queued"
    );
    assert!(!app.steer_queued_messages(&session_id));
    let session = SessionId::from(session_id.as_str());
    let refused = app
        .execute_message_plan(
            &session,
            TurnPrompt::from_text("Start".to_string()),
            MessagePlan::Start,
        )
        .await;
    assert_eq!(
        refused.map_err(|error| error.to_string()),
        Err(NEW_WORK_HELD_MESSAGE.to_string())
    );
    assert!(!app.reply(&session_id, "A host reply").await);
    assert!(app.cancel_pending_restart());
}

#[tokio::test]
async fn a_prompt_queued_while_a_restart_waits_is_stored_before_the_restart() {
    // A reply to a review-ready session, and a follow-up to a running turn.
    for (status, plan) in [
        (Status::Review, MessagePlan::Resume),
        (Status::InProgress, MessagePlan::Queue),
    ] {
        // Arrange
        let (mut app, _base_dir) = app_with_one_session(Some(installed("v9.0.0"))).await;
        let session_id = first_session_id(&app);
        crate::test_support::set_session_status_for_test(&mut app, &session_id, status);
        app.start_pending_restart("v9.0.0".to_string(), RunningWork::default());

        // Act: the runtime waits for background work after a confirmed
        // restart, before it starts the new version.
        let accepted = app
            .execute_message_plan(
                &SessionId::from(session_id.as_str()),
                TurnPrompt::from_text("Carry me over".to_string()),
                plan,
            )
            .await
            .expect("queued");
        assert!(app.request_restart());
        app.wait_for_background_cleanup_tasks().await;

        // Assert
        assert!(accepted);
        let stored = app
            .services
            .db()
            .pending_inputs()
            .load_queued_messages(&session_id)
            .await
            .expect("stored queue");
        assert_eq!(stored.len(), 1, "{status:?}");
        assert!(stored[0].contains("Carry me over"), "{status:?}");
    }
}

#[tokio::test]
async fn a_reply_outside_review_is_refused_while_a_restart_waits_instead_of_queued() {
    // Arrange: no worker drains a queue of a session waiting on a question.
    let (mut app, _base_dir) = app_with_one_session(Some(installed("v9.0.0"))).await;
    let session_id = first_session_id(&app);
    crate::test_support::set_session_status_for_test(&mut app, &session_id, Status::Question);
    app.start_pending_restart("v9.0.0".to_string(), RunningWork::default());

    // Act
    let refused = app
        .execute_message_plan(
            &SessionId::from(session_id.as_str()),
            TurnPrompt::from_text("An answer".to_string()),
            MessagePlan::Resume,
        )
        .await;

    // Assert
    assert_eq!(
        refused.map_err(|error| error.to_string()),
        Err(NEW_WORK_HELD_MESSAGE.to_string())
    );
    let handles = app
        .sessions
        .session_handles_or_err(&session_id)
        .expect("handles");
    assert!(handles.queued_messages.lock().expect("queue").is_empty());
    assert!(!transcript(&app, &session_id).contains("[Restart]"));
}

#[tokio::test]
async fn a_first_prompt_refused_while_a_restart_waits_stays_in_the_composer() {
    // Arrange
    let (mut app, _base_dir) = app_with_one_session(Some(installed("v9.0.0"))).await;
    let session_id = first_session_id(&app);
    app.start_pending_restart("v9.0.0".to_string(), RunningWork::default());

    // Act
    let outcome = app
        .submit_prompt(PromptSubmission {
            prompt: TurnPrompt::from_text("Start".to_string()),
            session_id: SessionId::from(session_id.as_str()),
            session_mode: PromptSessionMode::NewRegular,
        })
        .await;

    // Assert
    assert_eq!(outcome, PromptWorkflowOutcome::KeepPrompt);
    assert!(transcript(&app, &session_id).contains(NEW_WORK_HELD_MESSAGE));
    assert_eq!(app.sessions.sessions()[0].status, Status::Draft);
}
