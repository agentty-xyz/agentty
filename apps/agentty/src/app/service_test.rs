//! App service unit tests covering event labels, telemetry and creation task
//! tracking, shutdown deadlines, and production worker factories.

use std::collections::HashMap;
use std::future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ag_contracts::{AgentRequestKind, OneShotRequest, PermissionMode, ReasoningLevel, SpeedMode};
use ag_worker::test_support::{AppServerTurnResponse, MockAppServerClient, RealOneShotClient};
use ag_worker::{HeartbeatClock, RunWorker, RuntimeConfig};
use tokio::task::JoinHandle;
use tokio::time;
use tokio_util::sync::CancellationToken;

use crate::analytics::{TurnOutcome, TurnSelection};
use crate::app::branch_publish::BranchPublishTaskFailure;
use crate::app::chatgpt_sign_in::ChatGptSignInUpdate;
use crate::app::platform::PlatformUpdate;
use crate::app::prompt_intent::PromptImagePasteUpdate;
use crate::app::review_request_merge::ReviewRequestMergeCompletion;
use crate::app::service::{AppServices, RealSessionRunFactory, SessionRunFactory};
use crate::app::session::{SyncSessionStartError, TurnAppliedState};
use crate::app::sync::{ProjectSyncContext, SyncMainCompletion};
use crate::app::{AppEvent, UpdateStatus};
use crate::domain::agent::{AgentCliInfo, AgentKind, AgentModel, AgentSelection};
use crate::domain::session::{PublishedBranchSyncStatus, SessionId};
use crate::domain::transient_message::GeneratedTurnUpdate;
use crate::infra::clock::Clock;
use crate::infra::db::Database;
use crate::test_support::{FixedClock, enable_tracing_log_fallback, poison_lock};

#[path = "service_shutdown_test.rs"]
mod shutdown;

/// Exercises failure while cancellation drops a task-owned resource.
struct CleanupResource {
    should_succeed: bool,
}

#[tokio::test]
async fn production_graph_factory_validates_identity_and_owns_isolated_cleanup() {
    // Arrange
    let mut provider = MockAppServerClient::new();
    provider.expect_shutdown_session().once().returning(|id| {
        assert_eq!(id, "task-aaaaaaaa-0000-0000-0000-000000000001");
        Box::pin(async {})
    });
    let factory = RealSessionRunFactory::new(RuntimeConfig::with_app_server(Arc::new(provider)));
    let owner = SessionId::from("owner");

    // Act
    let invalid = factory.create_graph_task("invalid-context", &owner, AgentKind::Codex);
    let client = factory
        .create_graph_task(
            "aaaaaaaa-0000-0000-0000-000000000001",
            &owner,
            AgentKind::Codex,
        )
        .expect("isolated graph runtime");

    // Assert
    assert!(invalid.is_err());
    client.shutdown().await.expect("isolated cleanup");
}

#[test]
fn production_factory_delegates_workspace_setup_to_the_runtime() {
    // Arrange
    let factory = RealSessionRunFactory::new(RuntimeConfig::default());
    let workspace = tempfile::tempdir().expect("workspace");

    // Act
    let result = factory.setup_backend(AgentKind::Codex, workspace.path());

    // Assert
    assert!(result.is_ok());
}

#[tokio::test]
async fn production_factory_reads_session_transcripts_through_the_runtime() {
    // Arrange
    let factory = RealSessionRunFactory::new(RuntimeConfig::default());

    // Act
    let transcript = factory
        .session_transcripts()
        .load("session-1".to_string())
        .await;

    // Assert
    assert_eq!(transcript.expect("no harness history"), Vec::new());
}

impl Drop for CleanupResource {
    fn drop(&mut self) {
        assert!(self.should_succeed, "injected cleanup failure");
    }
}

#[test]
fn app_event_label_names_recorded_orchestrator_directives() {
    // Arrange
    let event = AppEvent::OrchestratorDirectivesRecorded(crate::app::DirectiveBatch {
        batch_id: "batch".into(),
        session_id: "sess".into(),
    });

    // Act
    let label = AppServices::app_event_label(&event);

    // Assert
    assert_eq!(label, "OrchestratorDirectivesRecorded");
}

#[test]
fn app_event_label_names_export_failures() {
    // Arrange
    let event = AppEvent::ExportFailed {
        notice: ag_telemetry::otlp::ExportFailureNotice {
            reason: ag_telemetry::otlp::FailureReason::HttpStatus(404),
            signal: ag_telemetry::otlp::Signal::Logs,
        },
    };

    // Act
    let label = AppServices::app_event_label(&event);

    // Assert
    assert_eq!(label, "ExportFailed");
}

#[test]
fn app_event_label_names_session_transcript_loads() {
    // Arrange
    let event = AppEvent::SessionTranscriptLoaded(crate::app::trajectory::TranscriptLoad {
        load_id: 1,
        result: Ok(Vec::new()),
    });

    // Act
    let label = AppServices::app_event_label(&event);

    // Assert
    assert_eq!(label, "SessionTranscriptLoaded");
}

#[test]
fn app_event_label_names_unconfirmed_project_remotes() {
    // Arrange
    let event = AppEvent::ProjectRemoteUnconfirmed { project_id: 1 };

    // Act
    let label = AppServices::app_event_label(&event);

    // Assert
    assert_eq!(label, "ProjectRemoteUnconfirmed");
}

#[test]
fn app_event_label_names_reclaim_offer_loads() {
    // Arrange
    let event = AppEvent::ReclaimOfferLoaded(
        "sess".into(),
        crate::domain::graph_resource::ReclaimOffer::default(),
    );

    // Act
    let label = AppServices::app_event_label(&event);

    // Assert
    assert_eq!(label, "ReclaimOfferLoaded");
}

#[test]
fn app_event_label_names_session_review_comment_snapshot_loads() {
    // Arrange
    let event = AppEvent::SessionReviewCommentSnapshotLoaded {
        request_id: 1,
        result: Err("forge unavailable".to_string()),
        session_id: "session-id".into(),
    };

    // Act
    let label = AppServices::app_event_label(&event);

    // Assert
    assert_eq!(label, "SessionReviewCommentSnapshotLoaded");
}

#[test]
fn app_event_label_names_chatgpt_sign_in_progress() {
    // Arrange
    let event = AppEvent::ChatGptSignInUpdated {
        update: ChatGptSignInUpdate::Url {
            request_id: 1,
            url: "https://auth.example.test".to_string(),
        },
    };

    // Act
    let label = AppServices::app_event_label(&event);

    // Assert
    assert_eq!(label, "ChatGptSignInUpdated");
}

#[test]
fn app_event_label_names_remote_control_status() {
    // Arrange
    let event = AppEvent::RemoteControlStatusUpdated {
        generation: 1,
        status: ag_remote::RemoteServerStatus::default(),
    };

    // Act
    let label = AppServices::app_event_label(&event);

    // Assert
    assert_eq!(label, "RemoteControlStatusUpdated");
}

#[test]
fn app_event_label_names_remote_link_copies() {
    // Arrange
    let event = AppEvent::RemoteLinkCopied {
        is_copied: true,
        request_id: 1,
    };

    // Act
    let label = AppServices::app_event_label(&event);

    // Assert
    assert_eq!(label, "RemoteLinkCopied");
}

#[test]
fn app_event_label_names_platform_events() {
    // Arrange
    let copied = AppEvent::PlatformLinkCopied {
        is_copied: true,
        request_id: 1,
    };
    let updated = AppEvent::PlatformUpdated {
        update: PlatformUpdate::SignedOut {
            request_id: 1,
            result: Ok(()),
        },
    };

    // Act
    let labels = [
        AppServices::app_event_label(&copied),
        AppServices::app_event_label(&updated),
    ];

    // Assert
    assert_eq!(labels, ["PlatformLinkCopied", "PlatformUpdated"]);
}

#[test]
fn app_event_label_names_declined_screen_copies() {
    // Arrange
    let event = AppEvent::ScreenCopyDeclined {
        text: "selected".to_string(),
    };

    // Act
    let label = AppServices::app_event_label(&event);

    // Assert
    assert_eq!(label, "ScreenCopyDeclined");
}

#[test]
fn app_event_label_names_diff_preview_loads() {
    // Arrange
    let event = AppEvent::DiffPreviewLoaded {
        path: "README.md".to_string(),
        request_id: 1,
        result: Ok(ag_git::WorktreeFileContent::Missing),
        session_id: "session-id".into(),
    };

    // Act
    let label = AppServices::app_event_label(&event);

    // Assert
    assert_eq!(label, "DiffPreviewLoaded");
}

#[test]
fn app_event_label_names_prompt_image_pastes() {
    // Arrange
    let event = AppEvent::PromptImagePasted {
        update: PromptImagePasteUpdate {
            request_id: 1,
            result: Ok(std::path::PathBuf::from("/tmp/pasted.png")),
            session_id: "session-id".into(),
        },
    };

    // Act
    let label = AppServices::app_event_label(&event);

    // Assert
    assert_eq!(label, "PromptImagePasted");
}

#[test]
fn app_event_label_names_session_diff_loads() {
    // Arrange
    let event = AppEvent::SessionDiffLoaded {
        request_id: 1,
        result: Ok("diff".to_string()),
        session_id: "session-id".into(),
    };

    // Act
    let label = AppServices::app_event_label(&event);

    // Assert
    assert_eq!(label, "SessionDiffLoaded");
}

#[test]
fn app_event_label_names_focused_review_persistence_retries() {
    // Arrange
    let event = AppEvent::FocusedReviewPersistenceRetry {
        retry: crate::app::review::FocusedReviewPersistenceRetry {
            attempt: 1,
            persistence_update: crate::app::review::FocusedReviewPersistence {
                generation_request_id: None,
                request_id: uuid::Uuid::nil(),
                diff_hash: Some(42),
                session_id: "session-id".into(),
                status: crate::domain::review::FocusedReviewStatus::Ready,
                text: Some("review".to_string()),
            },
        },
    };

    // Act
    let label = AppServices::app_event_label(&event);

    // Assert
    assert_eq!(label, "FocusedReviewPersistenceRetry");
}

#[test]
fn app_event_label_names_deferred_auto_review_persistence_retries() {
    // Arrange
    let event = AppEvent::DeferredAutoReviewPersistenceRetry {
        retry: crate::app::session_diff::DeferredAutoReviewPersistenceRetry {
            attempt: 1,
            session_id: "session-id".into(),
        },
    };

    // Act
    let label = AppServices::app_event_label(&event);

    // Assert
    assert_eq!(label, "DeferredAutoReviewPersistenceRetry");
}

#[test]
fn app_event_label_names_session_diff_stats_updates() {
    // Arrange
    let event = AppEvent::SessionDiffStatsUpdated {
        diff_stats: crate::domain::session::SessionDiffStats::Unknown,
        session_id: "session-id".into(),
    };

    // Act
    let label = AppServices::app_event_label(&event);

    // Assert
    assert_eq!(label, "SessionDiffStatsUpdated");
}

#[test]
fn app_event_label_names_branch_publish_starts() {
    // Arrange
    let event = AppEvent::BranchPublishActionStarted {
        session_id: "session-id".into(),
    };

    // Act
    let label = AppServices::app_event_label(&event);

    // Assert
    assert_eq!(label, "BranchPublishActionStarted");
}

#[test]
fn app_event_label_names_branch_publish_resolutions() {
    // Arrange
    let event = AppEvent::BranchPublishActionResolved {
        operation_id: "operation-id".to_string(),
        session_id: "session-id".into(),
    };

    // Act
    let label = AppServices::app_event_label(&event);

    // Assert
    assert_eq!(label, "BranchPublishActionResolved");
}

#[test]
fn app_event_label_names_queued_sync_resolutions() {
    // Arrange
    let event = AppEvent::SessionQueuedSyncResolved {
        session_id: "session-id".into(),
    };

    // Act
    let label = AppServices::app_event_label(&event);

    // Assert
    assert_eq!(label, "SessionQueuedSyncResolved");
}

#[test]
fn app_event_label_names_rebase_review_invalidation() {
    // Arrange
    let event = AppEvent::SessionRebaseReviewInvalidated {
        session_id: "session-id".into(),
    };

    // Act
    let label = AppServices::app_event_label(&event);

    // Assert
    assert_eq!(label, "SessionRebaseReviewInvalidated");
}

#[test]
fn app_event_label_names_turn_starts() {
    // Arrange
    let event = AppEvent::SessionTurnStarted {
        session_id: "session-id".into(),
        turn: TurnSelection {
            agent: AgentSelection::new(AgentKind::Antigravity, AgentModel::Gemini38Flash),
        },
    };

    // Act
    let label = AppServices::app_event_label(&event);

    // Assert
    assert_eq!(label, "SessionTurnStarted");
}

#[tokio::test]
async fn telemetry_tracking_reaps_completed_tasks_and_preserves_pending_work() {
    // Arrange
    let (app, _directory) = crate::test_support::new_test_app().await;
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    app.services.track_telemetry_task(tokio::spawn(async move {
        release_rx.await.expect("release pending telemetry");
    }));

    for _ in 0..64 {
        let completed = tokio::spawn(async {});
        while !completed.is_finished() {
            tokio::task::yield_now().await;
        }

        // Act
        app.services.track_telemetry_task(completed);

        // Assert
        let tasks = app.services.telemetry_task_handles.lock().expect("tracker");
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks.iter().filter(|task| !task.is_finished()).count(), 1);
    }

    // Act
    release_tx.send(()).expect("release telemetry");
    app.services.wait_for_cleanup_tasks(None).await;

    // Assert
    assert!(
        app.services
            .telemetry_task_handles
            .lock()
            .expect("tracker")
            .is_empty()
    );
}

#[tokio::test]
async fn telemetry_completes_when_its_task_tracker_is_poisoned() {
    // Arrange
    let (app, _directory) = crate::test_support::new_test_app().await;
    let tracker = Arc::clone(&app.services.telemetry_task_handles);
    let poisoner = std::thread::spawn(move || {
        let _guard = tracker.lock().expect("tracker");
        drop(CleanupResource {
            should_succeed: false,
        });
    });
    assert!(poisoner.join().is_err());
    assert!(app.services.telemetry_task_handles.is_poisoned());
    let (completed_tx, completed_rx) = tokio::sync::oneshot::channel();

    // Act
    app.services.track_telemetry_task(tokio::spawn(async move {
        completed_tx.send(()).expect("report telemetry completion");
    }));
    let completion = time::timeout(Duration::from_secs(1), completed_rx).await;

    // Assert
    assert_eq!(completion.expect("telemetry must finish"), Ok(()));
}

#[tokio::test]
async fn telemetry_shutdown_cancels_pending_tasks_after_shared_deadline() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    let released = CancellationToken::new();
    app.services
        .track_telemetry_task(pending_cleanup_task(&released));
    app.services.clock = Arc::new(FixedClock::new(
        time::Instant::now()
            .into_std()
            .checked_sub(Duration::from_secs(6))
            .expect("expired deadline"),
        std::time::SystemTime::UNIX_EPOCH,
    ));

    // Act
    time::timeout(
        Duration::from_secs(1),
        app.wait_for_background_cleanup_tasks(),
    )
    .await
    .expect("telemetry must honor the shared deadline");

    // Assert
    assert!(released.is_cancelled());
    assert!(
        app.services
            .telemetry_task_handles
            .lock()
            .expect("tracker")
            .is_empty()
    );
}

#[tokio::test]
async fn creation_completion_releases_handles_and_preserves_pending_work() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    app.services.track_session_creation_task(
        "pending".to_string(),
        tokio::spawn(async move {
            release_rx.await.expect("release pending creation");
        }),
    );

    for index in 0..64 {
        let request_id = format!("completed-{index}");
        let services = app.services.clone();
        let (settled_tx, mut settled_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            // Joining must not retain the tracker lock.
            let unlocked = services.creation_task_handles.try_lock().is_ok();
            let _ = settled_tx.send(unlocked);
        });
        app.services
            .track_session_creation_task(request_id.clone(), task);

        // Act
        app.complete_session_creations(vec![(request_id, Err("setup failed".to_string()))])
            .await;

        // Assert
        assert!(
            settled_rx
                .try_recv()
                .expect("task joined before completion")
        );
        let tasks = app.services.creation_task_handles.lock().expect("tracker");
        assert_eq!(tasks.len(), 1);
        assert!(
            !tasks
                .get("pending")
                .expect("pending creation")
                .is_finished()
        );
    }

    release_tx.send(()).expect("release creation");
    app.services.wait_for_cleanup_tasks(None).await;
    assert!(
        app.services
            .creation_task_handles
            .lock()
            .expect("tracker")
            .is_empty()
    );
}

#[tokio::test]
async fn creation_completion_releases_canceled_tasks_and_tolerates_duplicates() {
    // Arrange
    let (app, _directory) = crate::test_support::new_test_app().await;
    let task = tokio::spawn(future::pending::<()>());
    task.abort();
    app.services
        .track_session_creation_task("canceled".to_string(), task);
    enable_tracing_log_fallback();

    // Act
    app.services.finish_session_creation_task("canceled").await;
    app.services.finish_session_creation_task("canceled").await;

    // Assert
    assert!(
        app.services
            .creation_task_handles
            .lock()
            .expect("tracker")
            .is_empty()
    );
}

#[tokio::test]
async fn shutdown_settles_creation_before_cleanup() {
    // Arrange
    let (app, _directory) = crate::test_support::new_test_app().await;
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let creation_finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
    app.services.track_session_creation_task(
        "pending".to_string(),
        tokio::spawn({
            let creation_finished = Arc::clone(&creation_finished);
            async move {
                release_rx.await.expect("creation release");
                creation_finished.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }),
    );

    // Act
    let shutdown = app.services.wait_for_cleanup_tasks(None);
    tokio::pin!(shutdown);
    let completed_before_release = tokio::select! {
        () = &mut shutdown => true,
        () = time::sleep(Duration::from_millis(25)) => false,
    };
    assert!(!completed_before_release, "shutdown abandoned creation");
    release_tx.send(()).expect("release creation");
    shutdown.await;

    // Assert
    assert!(creation_finished.load(std::sync::atomic::Ordering::SeqCst));
    assert!(
        app.services
            .creation_task_handles
            .lock()
            .expect("creation tasks")
            .is_empty()
    );
}

#[tokio::test]
async fn shutdown_observes_canceled_creation_task() {
    // Arrange
    let (app, _directory) = crate::test_support::new_test_app().await;
    let task = tokio::spawn(future::pending::<()>());
    task.abort();
    app.services
        .track_session_creation_task("canceled".to_string(), task);

    // Act
    app.services.wait_for_cleanup_tasks(None).await;

    // Assert
    assert!(
        app.services
            .creation_task_handles
            .lock()
            .expect("creation tasks")
            .is_empty()
    );
}

#[tokio::test]
async fn shutdown_deadline_forces_stuck_harnesses_and_all_background_tasks() {
    for stuck_shutdown in [false, true] {
        // Arrange
        let (mut app, directory) = crate::test_support::new_test_app().await;
        let started = CancellationToken::new();
        let stopping = CancellationToken::new();
        let released = CancellationToken::new();
        let cleanup_released = CancellationToken::new();
        let creation_released = CancellationToken::new();
        let mut provider = MockAppServerClient::new();
        provider.expect_run_turn().once().returning({
            let started = started.clone();
            let released = released.clone();
            move |_, _| {
                let started = started.clone();
                let guard = released.clone().drop_guard();
                Box::pin(async move {
                    let _guard = guard;
                    started.cancel();
                    future::pending().await
                })
            }
        });
        provider.expect_shutdown_session().once().returning({
            let stopping = stopping.clone();
            move |_| {
                let stopping = stopping.clone();
                Box::pin(async move {
                    stopping.cancel();
                    if stuck_shutdown {
                        future::pending::<()>().await;
                    }
                })
            }
        });
        let db = Database::in_memory().await.expect("database");
        app.services.run_worker = Arc::new(RunWorker::with_client(
            Arc::new(RealOneShotClient::new(Some(Arc::new(provider)))),
            db.runs(),
            Arc::new(HeartbeatClock),
            std::num::NonZeroUsize::MIN,
        ));
        app.services.run_client = app.services.run_worker.clone();
        let client = app.services.run_client();
        let request = OneShotRequest {
            activity_tx: None,
            attachments: Vec::new(),
            execution_policy: ag_contracts::ExecutionPolicy::default(),
            child_pid: None,
            folder: directory.path().into(),
            harness: "codex".into(),
            model: "model".into(),
            permission_mode: PermissionMode::AutoEdit,
            prompt: "utility".into(),
            provider_call_budget: None,
            reasoning_level: ReasoningLevel::default(),
            request_kind: AgentRequestKind::UtilityPrompt,
            speed_mode: SpeedMode::default(),
        };
        let late = request.clone();
        let caller = tokio::spawn(async move { client.submit(request).await });
        started.cancelled().await;
        // Begin normal cancellation and observe the harness's shutdown path
        // before simulating expiry of the shared host deadline.
        caller.abort();
        stopping.cancelled().await;
        app.services
            .track_cleanup_task(pending_cleanup_task(&cleanup_released));
        app.services.track_session_creation_task(
            "pending".into(),
            pending_cleanup_task(&creation_released),
        );
        app.services.clock = Arc::new(FixedClock::new(
            time::Instant::now()
                .into_std()
                .checked_sub(Duration::from_secs(6))
                .expect("expired deadline"),
            std::time::SystemTime::UNIX_EPOCH,
        ));
        // Act
        time::timeout(
            Duration::from_secs(2),
            app.services.wait_for_cleanup_tasks(None),
        )
        .await
        .expect("worker, creation, and cleanup must share the deadline");
        // Assert
        time::timeout(Duration::from_secs(1), released.cancelled())
            .await
            .expect("detached provider task must be dropped");
        assert!(cleanup_released.is_cancelled());
        assert!(creation_released.is_cancelled());
        caller.await.expect_err("aborted caller");
        assert!(app.services.run_client().submit(late).await.is_err());
        let status: String = sqlx::query_scalar("SELECT status FROM agent_run")
            .fetch_one(db.pool())
            .await
            .expect("unfinished run");
        assert_eq!(status, "running");
        db.runs().recover().await.expect("restart recovery");
        let status: String = sqlx::query_scalar("SELECT status FROM agent_run")
            .fetch_one(db.pool())
            .await
            .expect("recovered run");
        assert_eq!(status, "failed");
    }
}

fn pending_cleanup_task(released: &CancellationToken) -> JoinHandle<()> {
    let guard = released.clone().drop_guard();
    tokio::spawn(async move {
        let _guard = guard;
        future::pending::<()>().await;
    })
}

#[tokio::test]
async fn cleanup_task_wait_cancels_work_after_shared_deadline() {
    // Arrange
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let task_handle = tokio::spawn(async move {
        let _ = started_tx.send(());
        future::pending::<()>().await;
    });
    let cleanup_task_handles = Mutex::new(vec![task_handle]);
    started_rx.await.expect("cleanup task should start");
    let clock = FixedClock::new(
        time::Instant::now()
            .into_std()
            .checked_sub(Duration::from_secs(2))
            .expect("past deadline"),
        std::time::SystemTime::UNIX_EPOCH,
    );
    enable_tracing_log_fallback();

    // Act
    time::timeout(
        Duration::from_secs(1),
        AppServices::wait_for_cleanup_task_handles(
            &cleanup_task_handles,
            time::Instant::from_std(clock.now_instant()) + Duration::from_secs(1),
        ),
    )
    .await
    .expect("cleanup wait should honor its shared deadline");

    // Assert
    assert!(
        cleanup_task_handles
            .lock()
            .expect("cleanup task mutex should remain available")
            .is_empty()
    );
}

#[tokio::test]
async fn cleanup_wait_settles_successful_and_failed_tasks() {
    // Arrange
    let success = tokio::spawn(async {});
    let failure = tokio::spawn(async {
        drop(CleanupResource {
            should_succeed: false,
        });
    });
    let handles = Mutex::new(vec![success, failure]);
    let clock = FixedClock::unix_epoch();
    enable_tracing_log_fallback();

    // Act
    AppServices::wait_for_cleanup_task_handles(
        &handles,
        time::Instant::from_std(clock.now_instant()) + Duration::from_secs(1),
    )
    .await;

    // Assert
    assert!(handles.lock().expect("cleanup handles").is_empty());
}

#[tokio::test]
async fn cleanup_wait_observes_resource_failure_during_cancellation() {
    // Arrange
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let _resource = CleanupResource {
            should_succeed: false,
        };
        started_tx.send(()).expect("task readiness");
        future::pending::<()>().await;
    });
    started_rx.await.expect("cleanup task started");
    let handles = Mutex::new(vec![task]);
    let clock = FixedClock::new(
        time::Instant::now()
            .into_std()
            .checked_sub(Duration::from_secs(1))
            .expect("past deadline"),
        std::time::SystemTime::UNIX_EPOCH,
    );
    enable_tracing_log_fallback();

    // Act
    AppServices::wait_for_cleanup_task_handles(
        &handles,
        time::Instant::from_std(clock.now_instant()),
    )
    .await;

    // Assert
    assert!(handles.lock().expect("cleanup handles").is_empty());
}

#[tokio::test]
async fn app_event_emission_tolerates_a_closed_receiver() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    let (event_tx, event_rx) = tokio::sync::mpsc::unbounded_channel();
    drop(event_rx);
    app.services.event_tx = event_tx;
    enable_tracing_log_fallback();

    // Act
    app.services.emit_app_event(AppEvent::RefreshSessions);

    // Assert
    assert!(app.services.event_tx.is_closed());
}

#[tokio::test]
async fn poisoned_service_registries_skip_updates() {
    // Arrange
    let (app, _directory) = crate::test_support::new_test_app().await;
    let original_agent_clis = app.services.available_agent_clis();
    poison_lock(Arc::clone(&app.services.available_agent_clis));
    poison_lock(Arc::clone(&app.services.cleanup_task_handles));

    // Act
    app.services
        .replace_available_agent_clis(vec![AgentCliInfo::new(AgentKind::Codex, None)]);
    app.services.track_cleanup_task(tokio::spawn(async {}));

    // Assert
    assert_eq!(
        *app.services
            .available_agent_clis
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        original_agent_clis
    );
    assert_eq!(
        app.services
            .cleanup_task_handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len(),
        0
    );
}

#[test]
fn background_event_labels_preserve_variant_identity() {
    // Arrange
    let session_id = SessionId::from("background-session");
    let operation = ProjectSyncContext {
        default_branch: "main".to_string(),
        operation_id: 1,
        project_id: 1,
        project_name: "example".to_string(),
    };
    let events = [
        AppEvent::AtMentionEntriesLoaded {
            entries: Vec::new(),
            session_id: session_id.clone(),
        },
        AppEvent::AtMentionDescriptionsLoaded {
            descriptions: Vec::new(),
            session_id: session_id.clone(),
        },
        AppEvent::GitStatusUpdated {
            generation: 1,
            project_id: 1,
            session_statuses: HashMap::default(),
            status: None,
        },
        AppEvent::VersionAvailabilityUpdated {
            latest_available_version: None,
        },
        AppEvent::AgentCliVersionsUpdated {
            agent_clis: Vec::new(),
        },
        AppEvent::HarnessModelsUpdated {
            options: Vec::new(),
        },
        AppEvent::UpdateStatusChanged {
            update_status: UpdateStatus::InProgress {
                version: "1.0".to_string(),
            },
        },
        AppEvent::RefreshGitStatus,
        AppEvent::SessionTurnReady {
            key: crate::domain::session_usage::LiveUsageKey {
                run: crate::domain::session_usage::LiveUsageRun::SessionTurn,
                session_id: session_id.clone(),
            },
            turn: crate::app::session::LiveTurn::default(),
        },
        AppEvent::SessionTurnCleared {
            key: crate::domain::session_usage::LiveUsageKey {
                run: crate::domain::session_usage::LiveUsageRun::SessionTurn,
                session_id: session_id.clone(),
            },
        },
        AppEvent::SessionProgressUpdated {
            progress_message: None,
            session_id: session_id.clone(),
        },
        AppEvent::SessionUsageUpdated {
            key: crate::domain::session_usage::LiveUsageKey {
                run: crate::domain::session_usage::LiveUsageRun::SessionTurn,
                session_id: session_id.clone(),
            },
            usage: ag_contracts::TurnUsage::default(),
        },
        AppEvent::SessionUsageRecorded {
            run: None,
            session_id,
        },
        AppEvent::SyncMainCompleted {
            completion: SyncMainCompletion {
                operation: operation.clone(),
                result: Err(SyncSessionStartError::Other("offline".to_string())),
                review_request_updates: Vec::new(),
            },
        },
        AppEvent::SyncMainConflictResolutionStarted {
            conflicted_files: Vec::new(),
            operation,
        },
    ];

    // Act / Assert
    assert_event_labels(events);
}

#[test]
fn session_event_labels_preserve_variant_identity() {
    // Arrange
    let session_id = SessionId::from("session");
    let events = [
        AppEvent::SessionTitleGenerationFinished {
            generation: 1,
            session_id: session_id.clone(),
        },
        AppEvent::BranchPublishActionCompleted {
            operation_id: None,
            result: Box::new(Err(BranchPublishTaskFailure {
                is_blocked: false,
                message: "offline".to_string(),
                title: "Publish".to_string(),
            })),
            session_id: session_id.clone(),
        },
        AppEvent::ReviewProgressUpdated {
            request_id: uuid::Uuid::nil(),
            diff_hash: 1,
            progress: crate::app::review::ReviewProgress::CrossFile,
            session_id: session_id.clone(),
        },
        AppEvent::ReviewPrepared {
            request_id: uuid::Uuid::nil(),
            diff_hash: 1,
            review_text: "Review".to_string(),
            session_id: session_id.clone(),
        },
        AppEvent::ReviewPreparationFailed {
            request_id: uuid::Uuid::nil(),
            diff_hash: 1,
            error: "offline".to_string(),
            session_id: session_id.clone(),
        },
        AppEvent::AgentResponseReceived {
            session_id: session_id.clone(),
            turn_applied_state: TurnAppliedState {
                follow_up_tasks: Vec::new(),
                keeps_review: false,
                questions: Vec::new(),
            },
        },
        AppEvent::ImplementerAttemptSucceeded {
            attempt_id: "implementer".to_string(),
            session_id: session_id.clone(),
        },
        AppEvent::SessionWorkflowNoticeUpdated {
            notice: "Working".to_string(),
            session_id: session_id.clone(),
        },
        AppEvent::SessionWorkflowNoticeWritten {
            notice: "Opened".to_string(),
            session_id: session_id.clone(),
        },
        AppEvent::PublishedBranchSyncUpdated {
            persistent_notice: None,
            session_id: session_id.clone(),
            sync_operation_id: "push".to_string(),
            sync_status: PublishedBranchSyncStatus::Succeeded,
        },
        AppEvent::ReviewRequestStatusUpdated {
            generation: 1,
            result: Err("offline".to_string()),
            session_id: session_id.clone(),
        },
        AppEvent::NodePullRequestPolled {
            generation: 1,
            poll: merged_node_poll(&session_id),
        },
        AppEvent::NodeRestackFixerAdded(crate::app::NodeRestackFixer {
            fixer: "fix".to_string(),
            graph_id: "graph".to_string(),
            node_id: "api".to_string(),
            session_id: session_id.clone(),
        }),
        AppEvent::ReviewWatchRerunFinished {
            session_id: session_id.clone(),
        },
        AppEvent::ReviewRequestMergeCompleted {
            completion: Box::new(ReviewRequestMergeCompletion {
                display_id: "#42".to_string(),
                outcome: Err("offline".to_string()),
                refreshed: None,
                short_name: "PR",
                target_branch: "main".to_string(),
            }),
            session_id,
        },
    ];
    // Act / Assert
    assert_event_labels(events);
}

/// A poll that read node `api`'s draft `#1` of `session_id` as merged.
fn merged_node_poll(
    session_id: &SessionId,
) -> Box<crate::app::node_pull_request_sync::NodePullRequestPoll> {
    Box::new(crate::app::node_pull_request_sync::NodePullRequestPoll {
        display_id: "#1".to_string(),
        forge_kind: ag_forge::ForgeKind::GitHub,
        generation: 1,
        is_draft: true,
        node_id: "api".to_string(),
        pushed_commit: None,
        reading: crate::app::node_pull_request_sync::NodePullRequestReading {
            checks: None,
            has_pending_checks: false,
            is_draft: true,
            state: ag_session::NodePullRequestState::Merged,
            status_summary: None,
        },
        refreshed_at: 0,
        worktree: ag_session::TaskWorktreeId {
            session_id: session_id.clone(),
            worktree_id: "api".to_string(),
        },
    })
}

fn assert_event_labels(events: impl IntoIterator<Item = AppEvent>) {
    for event in events {
        let debug = format!("{event:?}");
        let expected = debug
            .split(|character: char| !character.is_alphanumeric())
            .next()
            .expect("variant identity");

        // Act
        let label = AppServices::app_event_label(&event);

        // Assert
        assert_eq!(label, expected);
    }
}

#[tokio::test]
async fn production_worker_reuses_isolated_review_runtime_and_closes_it() {
    // Arrange
    let ids = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&ids);
    let mut provider = MockAppServerClient::new();
    provider
        .expect_run_isolated_turn()
        .times(2)
        .returning(move |request, _| {
            observed.lock().expect("ids").push(request.session_id);
            Box::pin(async {
                Ok(AppServerTurnResponse {
                    assistant_message: r#"{"project_impact":[],"suggestions":[]}"#.into(),
                    context_reset: false,
                    pid: None,
                    provider_conversation_id: None,
                    usage: ag_contracts::TurnUsage::default(),
                })
            })
        });
    provider
        .expect_shutdown_session()
        .once()
        .returning(|_| Box::pin(async {}));
    let clients =
        crate::test_support::test_app_clients().with_app_server_client_override(Arc::new(provider));
    let (app, directory) = crate::test_support::new_test_app_with_clients(clients).await;
    let request = OneShotRequest {
        activity_tx: None,
        attachments: Vec::new(),
        execution_policy: ag_contracts::ExecutionPolicy::default(),
        child_pid: None,
        folder: directory.path().into(),
        harness: "codex".into(),
        model: "model".into(),
        permission_mode: PermissionMode::ReadOnly,
        prompt: "review".into(),
        provider_call_budget: None,
        reasoning_level: ReasoningLevel::default(),
        request_kind: AgentRequestKind::FocusedReview,
        speed_mode: SpeedMode::default(),
    };
    // Act
    app.services
        .run_client()
        .submit(request.clone())
        .await
        .expect("first batch");
    app.services
        .run_client()
        .submit(request)
        .await
        .expect("second batch");
    app.services.run_worker.shutdown().await;
    // Assert
    let ids = ids.lock().expect("ids");
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[0], ids[1]);
}

#[test]
fn app_event_label_names_turn_ends() {
    // Arrange
    let event = AppEvent::SessionTurnEnded {
        outcome: Some(TurnOutcome::Finished),
        session_id: "session".into(),
        turn: TurnSelection {
            agent: AgentSelection::new(AgentKind::Codex, AgentModel::Gpt61Sol),
        },
    };

    // Act
    let label = AppServices::app_event_label(&event);

    // Assert
    assert_eq!(label, "SessionTurnEnded");
}

#[test]
fn app_event_label_names_platform_task_updates() {
    // Arrange
    let event = AppEvent::PlatformTaskUpdated {
        update: crate::app::platform_sync::PlatformTaskUpdate::Disabled {
            ticket: crate::app::platform_sync::SyncTicket::default(),
        },
    };

    // Act
    let label = AppServices::app_event_label(&event);

    // Assert
    assert_eq!(label, "PlatformTaskUpdated");
}

#[test]
fn app_event_label_names_generated_turn_updates() {
    // Arrange
    let event = AppEvent::SessionGeneratedTurnUpdated {
        session_id: "session-id".into(),
        update: GeneratedTurnUpdate::Finished,
    };

    // Act
    let label = AppServices::app_event_label(&event);

    // Assert
    assert_eq!(label, "SessionGeneratedTurnUpdated");
}

#[test]
fn app_event_label_names_project_discovery_completion() {
    // Arrange
    let event = AppEvent::ProjectDiscoveryCompleted {
        completion: crate::app::project_catalog::ProjectDiscoveryCompletion {
            request_id: 1,
            result: Ok(Vec::new()),
        },
    };
    // Act
    let label = AppServices::app_event_label(&event);
    // Assert
    assert_eq!(label, "ProjectDiscoveryCompleted");
}
