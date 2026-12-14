//! `AppEvent` batching, reduction planning, and event application unit tests.

use std::collections::{HashMap, HashSet};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

use ag_forge::{
    ReviewComment, ReviewCommentAnchorSide, ReviewCommentSnapshot, ReviewCommentThread,
};
use ag_session::test_support as model_fixture;
use ag_telemetry::otlp::{ExportFailureNotice, FailureReason, OtlpExport, Service, Signal};
use app::review::{
    FocusedReviewPersistence, FocusedReviewPersistenceRetry, ReviewUpdate, apply_review_updates,
};

use super::super::state::App;
use super::{AppEvent, AppEventBatch, AppEventEffect, AppEventReductionPlan};
use crate::app;
use crate::app::branch_publish::BranchPublishTaskFailure;
use crate::app::session::TurnAppliedState;
use crate::app::session_state::SessionGitStatus;
use crate::app::sync::ProjectSyncContext;
use crate::domain::session::{PublishBranchAction, SessionId};
use crate::infra::db::DbError;
use crate::presentation::app_mode::{
    AppMode, DiffFocus, DiffLineComments, DiffPreview, DiffPreviewUnavailableReason,
    DiffReviewComments, DiffSidebarFocus, HelpContext, ReviewCommentSelection,
};
use crate::presentation::review_comment as review_comment_selection;

/// Captures the `log` fallback emitted before tracing is initialized.
struct WarningLogger(std::sync::Mutex<Vec<String>>);

impl tracing::log::Log for WarningLogger {
    fn enabled(&self, metadata: &tracing::log::Metadata<'_>) -> bool {
        metadata.level() == tracing::log::Level::Warn
    }

    fn log(&self, record: &tracing::log::Record<'_>) {
        self.0
            .lock()
            .expect("warning buffer lock")
            .push(record.args().to_string());
    }

    fn flush(&self) {}
}

#[tokio::test]
async fn exhausted_focused_review_persistence_logs_without_tracing() {
    // Arrange: isolate process-global logging from other tests' subscribers.
    const CHILD_ENV: &str = "AGENTTY_TEST_REVIEW_LOG_FALLBACK";
    static LOGGER: WarningLogger = WarningLogger(std::sync::Mutex::new(Vec::new()));

    if std::env::var_os(CHILD_ENV).is_none() {
        let mut child = tokio::process::Command::new(
            std::env::current_exe().expect("test binary should exist"),
        );
        child
            .args([
                "--exact",
                "app::core::event::tests::exhausted_focused_review_persistence_logs_without_tracing",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1");
        if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
            child.env(
                "LLVM_PROFILE_FILE",
                profile
                    .to_string_lossy()
                    .replace(".profraw", "-review-log-child.profraw"),
            );
        }

        // Act
        let status = child.status().await.expect("isolated logging test");

        // Assert
        assert!(status.success());

        return;
    }
    tracing::log::set_logger(&LOGGER).expect("isolated logger should install");
    tracing::log::set_max_level(tracing::log::LevelFilter::Warn);
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let retry = FocusedReviewPersistenceRetry {
        attempt: app::review::MAX_FOCUSED_REVIEW_PERSISTENCE_RETRIES,
        persistence_update: FocusedReviewPersistence {
            generation_request_id: None,
            request_id: uuid::Uuid::nil(),
            diff_hash: Some(42),
            session_id: "session-1".into(),
            status: crate::domain::review::FocusedReviewStatus::Ready,
            text: Some("review output".to_string()),
        },
    };

    // Act
    let retry_scheduled = App::handle_focused_review_persistence_result(
        sender,
        retry,
        Err(DbError::Query(sqlx::Error::PoolClosed)),
    );

    // Assert
    assert!(!retry_scheduled);
    assert_eq!(receiver.recv().await, None);
    let warnings = LOGGER.0.lock().expect("warning buffer lock");
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains(
        "focused-review persistence retries exhausted; durable review state will recover the \
         review on restart"
    ));
    assert!(warnings[0].contains("session_id=session-1"));
    assert!(warnings[0].contains("error=attempted to acquire a connection on a closed pool"));
}

/// Verifies a session finishing a rebase re-enters review for auto-review
/// unless a ready review result is already cached.
#[tokio::test]
async fn rebased_session_enters_review_only_without_ready_review_cache() {
    // Arrange
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;
    let id = SessionId::from("rebased-session");
    app.sessions.push_session(
        crate::test_support::SessionFixtureBuilder::new()
            .id(id.as_str())
            .status(crate::domain::session::Status::Review)
            .build(),
    );
    let session_ids = HashSet::from([id.clone()]);
    let previous_session_states =
        HashMap::from([(id.clone(), crate::domain::session::Status::Rebasing)]);

    // Act
    let without_cache = app.sessions_entering_review(&session_ids, &previous_session_states);
    app.review_cache.insert(
        id.clone(),
        app::review::ReviewCacheEntry::Ready {
            request_id: uuid::Uuid::nil(),
            diff_hash: 7,
            text: "cached review".into(),
        },
    );
    let with_ready_cache = app.sessions_entering_review(&session_ids, &previous_session_states);

    // Assert
    assert_eq!(without_cache, HashSet::from([id]));
    assert!(with_ready_cache.is_empty());
}

#[tokio::test]
async fn export_failures_reach_the_status_bar_once_per_signal_and_reason() {
    // Arrange
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;
    let logs = ExportFailureNotice {
        reason: FailureReason::HttpStatus(404),
        signal: Signal::Logs,
    };
    let traces = ExportFailureNotice {
        reason: FailureReason::Timeout,
        signal: Signal::Traces,
    };
    for notice in [logs, traces, logs] {
        app.services
            .event_sender()
            .send(AppEvent::ExportFailed { notice })
            .expect("event channel open");
    }

    // Act
    app.apply_app_events(AppEvent::ExportFailed { notice: logs })
        .await;

    // Assert
    assert_eq!(app.export_failure_notices, [logs, traces]);
    assert_eq!(app.view_snapshot().export_failure_notices, [logs, traces]);
}

#[tokio::test]
async fn shown_export_failures_arrive_as_app_events_until_the_export_shuts_down() {
    // Arrange
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;
    let collector = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .respond_with(wiremock::ResponseTemplate::new(404))
        .mount(&collector)
        .await;
    let export = OtlpExport::start_with_events(
        Some(&format!("{}/v1/traces", collector.uri())),
        Service {
            name: "agentty-test",
            user_id: None,
            version: "0.0.0",
        },
    )
    .await
    .expect("export starts")
    .expect("endpoint given");
    app.show_export_failures(export.failures().subscribe());
    export
        .event_log()
        .expect("event log")
        .emit("agentty_launch", &[]);

    let expected = ExportFailureNotice {
        reason: FailureReason::HttpStatus(404),
        signal: Signal::Logs,
    };

    // Act
    export.shutdown().await;
    let shown = tokio::time::timeout(Duration::from_secs(5), async {
        while !app.export_failure_notices.contains(&expected) {
            let event = app.next_runtime_event().await;
            app.apply_runtime_event(event).await;
        }
    })
    .await;

    // Assert
    assert!(shown.is_ok(), "{:?}", app.export_failure_notices);
}

#[tokio::test]
async fn only_unexported_signals_reach_the_status_bar_as_a_route_notice() {
    // Arrange
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;
    let service = Service {
        name: "agentty-test",
        user_id: None,
        version: "0.0.0",
    };
    let mut exports = Vec::new();
    for endpoint in ["http://127.0.0.1:9/v1/traces", "http://127.0.0.1:9/traces"] {
        exports.push(
            OtlpExport::start_with_events(Some(endpoint), service.clone())
                .await
                .expect("export starts")
                .expect("endpoint given"),
        );
    }

    // Act
    app.show_export_routes(exports[0].routes());
    let standard = app.view_snapshot().export_route_notice.cloned();
    app.show_export_routes(exports[1].routes());
    let custom = app.view_snapshot().export_route_notice.cloned();

    // Assert
    assert_eq!(standard, None);
    assert_eq!(
        custom.map(|notice| notice.unexported),
        Some(vec![Signal::Logs, Signal::Metrics])
    );
    for export in exports {
        export.shutdown().await;
    }
}

#[tokio::test]
async fn review_progress_updates_only_the_loading_generation_and_never_replaces_results() {
    // Arrange
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;
    let id = SessionId::from("progress-generation");
    app.sessions.push_session(
        crate::test_support::SessionFixtureBuilder::new()
            .id(id.as_str())
            .build(),
    );
    app.review_cache.insert(
        id.clone(),
        app::review::ReviewCacheEntry::Loading {
            request_id: uuid::Uuid::nil(),
            diff_hash: 42,
            review_agent: app.review_agent(),
            progress: None,
        },
    );
    let progress = app::review::ReviewProgress::Batches {
        completed: 2,
        total: 6,
    };

    // Act
    app.apply_app_events(AppEvent::ReviewProgressUpdated {
        diff_hash: 42,
        progress,
        session_id: id.clone(),
        request_id: uuid::Uuid::nil(),
    })
    .await;

    // Assert
    assert!(
        app.review_view_state(id.as_str())
            .0
            .expect("loading")
            .contains("2/6 batches complete")
    );
    app.apply_app_events(AppEvent::ReviewProgressUpdated {
        diff_hash: 41,
        progress: app::review::ReviewProgress::CrossFile,
        session_id: id.clone(),
        request_id: uuid::Uuid::nil(),
    })
    .await;
    assert!(
        app.review_view_state(id.as_str())
            .0
            .expect("loading")
            .contains("2/6 batches complete")
    );
    app.review_cache.insert(
        id.clone(),
        app::review::ReviewCacheEntry::Ready {
            request_id: uuid::Uuid::nil(),
            diff_hash: 42,
            text: "completed".into(),
        },
    );
    app.apply_app_events(AppEvent::ReviewProgressUpdated {
        diff_hash: 42,
        progress,
        session_id: id.clone(),
        request_id: uuid::Uuid::nil(),
    })
    .await;
    assert_eq!(
        app.review_view_state(id.as_str()),
        (None, Some("completed"))
    );
}

#[tokio::test]
async fn test_session_review_comment_result_updates_matching_open_page() {
    // Arrange
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;
    app.mode = review_comment_diff_mode("session-id", DiffReviewComments::loading(1));

    // Act
    app.apply_app_events(AppEvent::SessionReviewCommentSnapshotLoaded {
        request_id: 1,
        result: Ok(ag_forge::ReviewCommentSnapshot::default()),
        session_id: "session-id".into(),
    })
    .await;

    // Assert
    assert!(matches!(
        app.mode,
        AppMode::Diff {
            review_comments: Some(DiffReviewComments {
                comment_error: None,
                comment_snapshot: Some(_),
                is_loading_comments: false,
                ..
            }),
            ..
        }
    ));
}

#[tokio::test]
async fn test_session_review_comment_refresh_retargets_selected_thread() {
    // Arrange
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;
    let previous_snapshot = review_comment_snapshot([
        review_comment_thread("selected", false),
        review_comment_thread("other", false),
    ]);
    let updated_snapshot = review_comment_snapshot([
        review_comment_thread("selected", true),
        review_comment_thread("other", false),
    ]);
    app.mode = review_comment_diff_mode(
        "session-id",
        DiffReviewComments {
            selected_comments: vec![
                ReviewCommentSelection {
                    thread_id: "selected".to_string(),
                },
                ReviewCommentSelection {
                    thread_id: "other".to_string(),
                },
            ],
            comment_error: None,
            comment_snapshot: Some(previous_snapshot),
            is_loading_comments: true,
            request_id: 1,
            selected_comment_index: 0,
            sidebar_focus: DiffSidebarFocus::Comments,
        },
    );

    // Act
    app.apply_app_events(AppEvent::SessionReviewCommentSnapshotLoaded {
        request_id: 1,
        result: Ok(updated_snapshot),
        session_id: "session-id".into(),
    })
    .await;

    // Assert
    assert!(matches!(
        app.mode,
        AppMode::Diff {
            review_comments: Some(DiffReviewComments {
                ref selected_comments,
                comment_snapshot: Some(ref snapshot),
                selected_comment_index: 1,
                ..
            }),
            ..
        } if review_comment_selection::selected_thread_id(snapshot, 1) == Some("selected")
            && selected_comments == &[ReviewCommentSelection {
                thread_id: "other".to_string(),
            }]
    ));
}

#[tokio::test]
async fn test_session_review_comment_result_ignores_stale_request() {
    // Arrange
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;
    app.mode = review_comment_diff_mode("session-id", DiffReviewComments::loading(2));

    // Act
    app.apply_app_events(AppEvent::SessionReviewCommentSnapshotLoaded {
        request_id: 1,
        result: Err("stale failure".to_string()),
        session_id: "session-id".into(),
    })
    .await;

    // Assert
    assert!(matches!(
        app.mode,
        AppMode::Diff {
            review_comments: Some(DiffReviewComments {
                comment_error: None,
                comment_snapshot: None,
                is_loading_comments: true,
                request_id: 2,
                ..
            }),
            ..
        }
    ));
}

#[tokio::test]
async fn test_session_review_comment_result_ignores_stale_pages_and_surfaces_errors() {
    // Arrange
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;

    // Act
    app.apply_app_events(AppEvent::SessionReviewCommentSnapshotLoaded {
        request_id: 1,
        result: Ok(ag_forge::ReviewCommentSnapshot::default()),
        session_id: "closed-session".into(),
    })
    .await;
    app.mode = review_comment_diff_mode("open-session", DiffReviewComments::loading(1));
    app.apply_app_events(AppEvent::SessionReviewCommentSnapshotLoaded {
        request_id: 1,
        result: Ok(ag_forge::ReviewCommentSnapshot::default()),
        session_id: "stale-session".into(),
    })
    .await;
    app.apply_app_events(AppEvent::SessionReviewCommentSnapshotLoaded {
        request_id: 1,
        result: Err("authentication failed".to_string()),
        session_id: "open-session".into(),
    })
    .await;

    // Assert
    assert!(app.is_viewing_session("open-session"));
    assert!(!app.is_viewing_session("stale-session"));
    assert!(matches!(
        app.mode,
        AppMode::Diff {
            review_comments: Some(DiffReviewComments {
                comment_error: Some(ref error),
                comment_snapshot: None,
                is_loading_comments: false,
                ..
            }),
            ..
        } if error == "Failed to load review comments: authentication failed"
    ));
}

#[tokio::test]
async fn the_publish_question_is_viewing_its_session() {
    // Arrange
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;
    app.mode = crate::test_support::node_publish_consent_mode("consent-session");

    // Act
    let is_its_session_visible = app.is_viewing_session("consent-session");
    let is_other_session_visible = app.is_viewing_session("other-session");

    // Assert
    assert!(is_its_session_visible);
    assert!(!is_other_session_visible);
}

#[tokio::test]
async fn chatgpt_sign_in_popup_is_viewing_its_composer_session() {
    // Arrange
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;
    app.mode = crate::test_support::chatgpt_sign_in_mode("sign-in-session");

    // Act
    let is_composer_session_visible = app.is_viewing_session("sign-in-session");
    let is_other_session_visible = app.is_viewing_session("other-session");

    // Assert
    assert!(is_composer_session_visible);
    assert!(!is_other_session_visible);
}

#[tokio::test]
async fn an_agent_question_waits_behind_the_question_about_publishing() {
    // Arrange
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;
    app.mode = crate::test_support::node_publish_consent_mode("consent-session");
    let turn_applied_state = TurnAppliedState {
        follow_up_tasks: Vec::new(),
        keeps_review: false,
        questions: vec![crate::domain::question::QuestionItem::new("Which project?")],
    };

    // Act
    app.apply_app_events(AppEvent::AgentResponseReceived {
        session_id: SessionId::from("consent-session"),
        turn_applied_state,
    })
    .await;

    // Assert
    assert!(matches!(app.mode, AppMode::NodePublishConsent { .. }));
}

#[tokio::test]
async fn trajectory_page_keeps_session_questions_from_replacing_it() {
    // Arrange
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;
    app.mode = AppMode::Trajectory(Box::new(
        crate::presentation::trajectory::TrajectoryPanel::new(
            Ok(crate::domain::trajectory::Trajectory::new(Vec::new())),
            crate::presentation::app_mode::ConfirmationViewMode {
                scroll_offset: None,
                session_id: "trajectory-session".into(),
            },
        ),
    ));

    // Act
    let is_session_visible = app.is_viewing_session("trajectory-session");

    // Assert
    assert!(!is_session_visible);
}

#[tokio::test]
async fn api_key_popup_is_viewing_its_composer_session() {
    // Arrange
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;
    app.mode = crate::test_support::api_key_input_mode("key-session");

    // Act
    let is_composer_session_visible = app.is_viewing_session("key-session");
    let is_other_session_visible = app.is_viewing_session("other-session");

    // Assert
    assert!(is_composer_session_visible);
    assert!(!is_other_session_visible);
}

#[tokio::test]
async fn diff_loading_mode_is_viewing_its_session() {
    // Arrange
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;
    app.mode = AppMode::DiffLoading {
        fallback_view_scroll_offset: None,
        request_id: 1,
        restore: None,
        session_id: "loading-session".into(),
        sidebar_focus: DiffSidebarFocus::Files,
    };

    // Act
    let is_loading_session_visible = app.is_viewing_session("loading-session");
    let is_other_session_visible = app.is_viewing_session("other-session");

    // Assert
    assert!(is_loading_session_visible);
    assert!(!is_other_session_visible);
}

#[tokio::test]
async fn test_session_review_comment_result_updates_open_diff_help_overlay() {
    // Arrange
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;
    app.mode = AppMode::Help {
        context: HelpContext::Diff {
            can_comment: true,
            can_reply_review_comments: false,
            diff: String::new(),
            file_explorer_selected_index: 0,
            focus: DiffFocus::Files,
            line_comments: DiffLineComments::default(),
            selected_diff_line_index: 0,
            preview: DiffPreview::default(),
            review_comments: Some(Box::new(DiffReviewComments::loading(1))),
            restore: None,
            scroll_offset: 0,
            session_id: "session-id".into(),
        },
        scroll_offset: 0,
    };

    // Act
    app.apply_app_events(AppEvent::SessionReviewCommentSnapshotLoaded {
        request_id: 1,
        result: Ok(ReviewCommentSnapshot::default()),
        session_id: "session-id".into(),
    })
    .await;

    // Assert
    assert!(matches!(
        app.mode,
        AppMode::Help {
            context: HelpContext::Diff {
                review_comments: Some(ref review_comments),
                ..
            },
            ..
        } if matches!(
            **review_comments,
            DiffReviewComments {
                comment_snapshot: Some(_),
                is_loading_comments: false,
                ..
            }
        )
    ));
}

/// Builds a comment snapshot from inline thread fixtures.
fn review_comment_snapshot<const THREAD_COUNT: usize>(
    threads: [ReviewCommentThread; THREAD_COUNT],
) -> ReviewCommentSnapshot {
    ReviewCommentSnapshot {
        pr_level_comments: Vec::new(),
        threads: Vec::from(threads),
    }
}

/// Builds a diff workspace focused on one linked review-comment state.
fn review_comment_diff_mode(session_id: &str, mut review_comments: DiffReviewComments) -> AppMode {
    review_comments.sidebar_focus = DiffSidebarFocus::Comments;

    AppMode::Diff {
        diff: String::new(),
        file_explorer_selected_index: 0,
        focus: DiffFocus::Files,
        line_comments: DiffLineComments::default(),
        selected_diff_line_index: 0,
        preview: DiffPreview::default(),
        review_comments: Some(review_comments),
        restore: None,
        scroll_cache: None,
        scroll_offset: 0,
        session_id: session_id.into(),
    }
}

/// Builds one current or resolved review-comment thread.
fn review_comment_thread(id: &str, is_resolved: bool) -> ReviewCommentThread {
    ReviewCommentThread {
        anchor_side: ReviewCommentAnchorSide::New,
        comments: vec![ReviewComment {
            author: "reviewer".to_string(),
            authored_by_current_user: false,
            body: "Review comment".to_string(),
        }],
        id: id.to_string(),
        is_outdated: Some(false),
        is_resolved,
        line: Some(1),
        path: "src/main.rs".to_string(),
        start_line: None,
    }
}

#[test]
fn test_refresh_sessions_batch_sets_only_session_reload_scope() {
    // Arrange
    let mut event_batch = AppEventBatch::default();

    // Act
    event_batch.collect_event(AppEvent::RefreshSessions);

    // Assert
    assert!(event_batch.should_reload_sessions);
    assert!(!event_batch.should_reload_projects);
}

#[test]
fn test_refresh_projects_batch_sets_only_project_reload_scope() {
    // Arrange
    let mut event_batch = AppEventBatch::default();

    // Act
    event_batch.collect_event(AppEvent::RefreshProjects);

    // Assert
    assert!(event_batch.should_reload_projects);
    assert!(!event_batch.should_reload_sessions);
}

#[test]
fn test_git_status_batch_keeps_each_projects_newest_generation_in_any_order() {
    // Arrange
    let mut event_batch = AppEventBatch::default();
    let newer_session_statuses = HashMap::from([(
        SessionId::from("session-1"),
        SessionGitStatus {
            base_status: Some((1, 0)),
            has_merge_conflict: Some(false),
            remote_status: None,
        },
    )]);
    let update = |project_id, generation, status| AppEvent::GitStatusUpdated {
        generation,
        project_id,
        session_statuses: if status == Some((3, 4)) {
            newer_session_statuses.clone()
        } else {
            HashMap::new()
        },
        status,
    };

    // Act
    // Project 1 hears its newer status first, project 2 last.
    event_batch.collect_event(update(1, 2, Some((3, 4))));
    event_batch.collect_event(update(2, 1, Some((5, 5))));
    event_batch.collect_event(update(1, 1, Some((9, 9))));
    event_batch.collect_event(update(2, 3, Some((6, 0))));

    // Assert
    let batched = |project_id: i64| {
        event_batch
            .git_status_updates
            .get(&project_id)
            .map(|update| (update.generation, update.status))
    };
    assert_eq!(batched(1), Some((2, Some((3, 4)))));
    assert_eq!(batched(2), Some((3, Some((6, 0)))));
    assert_eq!(
        event_batch
            .git_status_updates
            .get(&1)
            .map(|update| &update.session_statuses),
        Some(&newer_session_statuses)
    );
}

#[test]
fn remote_link_copy_batch_keeps_newest_request_when_older_arrives_later() {
    // Arrange
    let mut event_batch = AppEventBatch::default();

    // Act
    event_batch.collect_event(AppEvent::RemoteLinkCopied {
        is_copied: false,
        request_id: 2,
    });
    event_batch.collect_event(AppEvent::RemoteLinkCopied {
        is_copied: true,
        request_id: 1,
    });

    // Assert
    assert_eq!(event_batch.remote_link_copy, Some((2, false)));
}

#[test]
fn test_failed_branch_publish_batch_does_not_request_git_status_refresh() {
    // Arrange
    let mut event_batch = AppEventBatch::default();
    let failure = BranchPublishTaskFailure::failed(
        PublishBranchAction::Push,
        "Failed to publish session branch: rejected".to_string(),
    );

    // Act
    event_batch.collect_event(AppEvent::BranchPublishActionCompleted {
        operation_id: None,
        result: Box::new(Err(failure)),
        session_id: SessionId::from("session-1"),
    });

    // Assert
    assert!(!event_batch.should_refresh_git_status);
    assert_eq!(event_batch.branch_publish_action_updates.len(), 1);
    assert!(event_batch.branch_publish_action_updates[0].result.is_err());
}

#[test]
fn collect_runtime_event_rejects_top_level_event() {
    // Arrange
    let mut event_batch = AppEventBatch::default();

    // Act
    let panic_result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        event_batch.collect_runtime_event(AppEvent::RefreshSessions);
    }));

    // Assert
    assert!(panic_result.is_err());
}

#[test]
fn collect_activity_event_rejects_non_activity_event() {
    // Arrange
    let mut event_batch = AppEventBatch::default();

    // Act
    let panic_result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        event_batch.collect_activity_event(AppEvent::RefreshSessions);
    }));

    // Assert
    assert!(panic_result.is_err());
}

#[test]
fn collect_workflow_event_rejects_runtime_event() {
    // Arrange
    let mut event_batch = AppEventBatch::default();

    // Act
    let panic_result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        event_batch.collect_workflow_event(AppEvent::SyncMainConflictResolutionStarted {
            conflicted_files: Vec::new(),
            operation: ProjectSyncContext {
                default_branch: "main".to_string(),
                operation_id: 1,
                project_id: 1,
                project_name: "agentty".to_string(),
            },
        });
    }));

    // Assert
    assert!(panic_result.is_err());
}

#[test]
fn reduction_plan_orders_external_effects_without_running_them() {
    // Arrange
    let mut event_batch = AppEventBatch {
        should_refresh_git_status: true,
        should_reload_projects: true,
        should_reload_sessions: true,
        ..AppEventBatch::default()
    };

    // Act
    let reduction_plan = event_batch.drain_reduction_plan();

    // Assert
    assert_eq!(
        reduction_plan,
        AppEventReductionPlan {
            after_snapshot_effects: Vec::new(),
            before_snapshot_effects: vec![
                AppEventEffect::ReloadSessions,
                AppEventEffect::ReloadProjects,
                AppEventEffect::RefreshGitStatus,
            ],
            changes_observable_state: true,
        }
    );
}

#[test]
fn reduction_plan_keeps_an_empty_batch_pure_and_invisible() {
    // Arrange
    let mut event_batch = AppEventBatch::default();

    // Act
    let reduction_plan = event_batch.drain_reduction_plan();

    // Assert
    assert_eq!(
        reduction_plan,
        AppEventReductionPlan {
            after_snapshot_effects: Vec::new(),
            before_snapshot_effects: Vec::new(),
            changes_observable_state: false,
        }
    );
}

#[test]
fn reduction_plan_orders_review_persistence_after_snapshot_updates() {
    // Arrange
    let mut event_batch = AppEventBatch::default();
    event_batch.collect_event(AppEvent::ReviewPrepared {
        diff_hash: 42,
        review_text: "review output".to_string(),
        session_id: "session-1".into(),
        request_id: uuid::Uuid::nil(),
    });

    // Act
    let reduction_plan = event_batch.drain_reduction_plan();

    // Assert
    assert_eq!(
        reduction_plan.after_snapshot_effects,
        vec![AppEventEffect::ApplyReviewUpdates(vec![(
            "session-1".into(),
            ReviewUpdate {
                request_id: uuid::Uuid::nil(),
                diff_hash: 42,
                result: Ok("review output".to_string()),
            },
        )])]
    );
    assert_eq!(
        reduction_plan.before_snapshot_effects,
        [] as [crate::app::core::event::AppEventEffect; 0]
    );
    assert!(reduction_plan.changes_observable_state);
}

/// Applies queued events until the expected session-diff request settles.
async fn apply_session_diff_request(app: &mut App, expected_request_id: u64) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while app
            .pending_session_diff_requests
            .contains_key(&expected_request_id)
        {
            let event = app
                .next_app_event()
                .await
                .expect("session diff should emit an event");
            app.apply_app_events(event).await;
        }
    })
    .await
    .expect("timed out waiting for session diff");
}

/// Queues an event that may share a reducer batch with a session-diff
/// result.
fn queue_unrelated_session_progress(app: &App) {
    app.services
        .event_sender()
        .send(AppEvent::SessionProgressUpdated {
            progress_message: Some("Unrelated progress".to_string()),
            session_id: "unrelated-session".into(),
        })
        .expect("unrelated event should queue before the diff result");
}

#[tokio::test]
async fn completed_turn_starts_auto_review_when_project_is_inactive() {
    // A session of another project reviews with its own project's agent,
    // whether no page holds it or a session-API caller or a paired device
    // views its page.
    for viewer in [
        None,
        Some(ProjectViewer::SessionApi),
        Some(ProjectViewer::Device),
    ] {
        // Arrange, Act & Assert
        Box::pin(completed_inactive_turn_starts_auto_review_with_its_projects_agent(viewer)).await;
    }
}

/// The caller whose request loads the page of a project the terminal does
/// not show.
#[derive(Clone, Copy)]
enum ProjectViewer {
    /// A paired device, asking whether the host lists the session.
    Device,
    /// A session-API caller.
    SessionApi,
}

/// Stores review defaults for `project_id` that differ from the active
/// project's: Claude Sonnet at low reasoning in fast mode.
async fn persist_inactive_review_settings(app: &App, project_id: i64) {
    app.services
        .db()
        .settings()
        .upsert_project_settings(
            project_id,
            vec![
                (
                    crate::domain::setting::SettingName::DefaultReviewAgent,
                    "claude".to_string(),
                ),
                (
                    crate::domain::setting::SettingName::DefaultReviewModel,
                    "claude-sonnet-5-5".to_string(),
                ),
                (
                    crate::domain::setting::SettingName::DefaultReviewReasoningLevel,
                    "low".to_string(),
                ),
                (
                    crate::domain::setting::SettingName::DefaultReviewSpeedMode,
                    "fast".to_string(),
                ),
            ],
        )
        .await
        .expect("failed to persist inactive-project review settings");
}

/// Loads the page of the inactive project `project_id`, holding
/// `session_id`, as `viewer` views it.
async fn view_inactive_project_page(
    app: &mut App,
    project_id: i64,
    session_id: &SessionId,
    viewer: ProjectViewer,
) {
    std::fs::create_dir_all(crate::app::session::session_folder(
        app.services.base_path(),
        session_id.as_str(),
    ))
    .expect("session folder");
    app.reload_projects().await;
    match viewer {
        ProjectViewer::Device => {
            let remote = app.remote_session_service();
            let is_listed = app
                .drive_session_request(remote.is_session_listed(session_id))
                .await;
            assert_eq!(is_listed, Ok(true));
        }
        ProjectViewer::SessionApi => app
            .ensure_project_page(project_id)
            .await
            .expect("listed page should load"),
    }
    assert!(app.sessions.session_for_id(session_id).is_some());
    assert!(!app.sessions.is_in_active_page(session_id));
}

/// Runs [`completed_turn_starts_auto_review_when_project_is_inactive`] for a
/// session whose page `viewer`, when given, loads as a viewed page.
async fn completed_inactive_turn_starts_auto_review_with_its_projects_agent(
    viewer: Option<ProjectViewer>,
) {
    // Arrange
    let diff_text = "diff --git a/file.rs b/file.rs\n+inactive change";
    let expected_hash = crate::app::test_support::diff_content_hash(diff_text);
    let mut git_client = ag_git::MockGitClient::new();
    git_client
        .expect_diff()
        .once()
        .returning(move |_, _| Box::pin(async move { Ok(diff_text.to_string()) }));
    git_client
        .expect_detect_git_info()
        .returning(|_| Box::pin(async { None }));
    let clients = crate::test_support::test_app_clients().with_git_client(Arc::new(git_client));
    let (mut app, base_dir) = crate::test_support::new_test_app_with_clients(clients).await;
    let session_id = SessionId::from("inactive-completed-session");
    let inactive_project_path = base_dir.path().join("inactive-project");
    let inactive_project_id = app
        .services
        .db()
        .projects()
        .upsert_project(&inactive_project_path.to_string_lossy(), None)
        .await
        .expect("failed to insert inactive project");
    app.services
        .db()
        .sessions()
        .insert_session(
            session_id.as_str(),
            model_fixture::CODEX_MODEL_ID,
            "main",
            "Review",
            inactive_project_id,
        )
        .await
        .expect("failed to insert inactive session");
    if let Some(viewer) = viewer {
        view_inactive_project_page(&mut app, inactive_project_id, &session_id, viewer).await;
    }
    persist_inactive_review_settings(&app, inactive_project_id).await;
    let turn_applied_state = TurnAppliedState {
        follow_up_tasks: Vec::new(),
        keeps_review: false,
        questions: Vec::new(),
    };

    // Act
    app.apply_app_events(AppEvent::AgentResponseReceived {
        session_id: session_id.clone(),
        turn_applied_state,
    })
    .await;
    let expected_request_id = *app
        .pending_session_diff_requests
        .keys()
        .next()
        .expect("inactive-project diff should be pending");
    queue_unrelated_session_progress(&app);
    apply_session_diff_request(&mut app, expected_request_id).await;

    // Assert
    assert!(app.deferred_auto_review_session_ids.is_empty());
    assert!(app.pending_session_diff_requests.is_empty());
    assert!(matches!(
            app.review_cache.get(&session_id),
            Some(app::review::ReviewCacheEntry::Loading {
    progress: None,
                diff_hash,
                review_agent,
             .. }) if *diff_hash == expected_hash
                && *review_agent == (
                    crate::domain::agent::AgentSelection::new(
                        crate::domain::agent::AgentKind::Claude,
                        crate::domain::agent::AgentModel::ClaudeSonnet55,
                    ),
                    crate::domain::agent::ReasoningLevel::Low,
                    crate::domain::agent::SpeedMode::Normal,
                )
        ));
    assert_eq!(
        app.services
            .db()
            .sessions()
            .load_pending_focused_review_session_ids(inactive_project_id)
            .await
            .expect("failed to load deferred review"),
        [session_id.as_str()]
    );
}

#[tokio::test]
async fn late_completed_turn_for_deleted_session_is_not_deferred() {
    // Arrange
    let (mut app, base_dir) = crate::test_support::new_test_app().await;
    let session_id = SessionId::from("deleted-completed-session");
    let inactive_project_path = base_dir.path().join("inactive-project");
    let inactive_project_id = app
        .services
        .db()
        .projects()
        .upsert_project(&inactive_project_path.to_string_lossy(), None)
        .await
        .expect("failed to insert inactive project");
    app.services
        .db()
        .sessions()
        .insert_session(
            session_id.as_str(),
            model_fixture::CODEX_MODEL_ID,
            "main",
            "Review",
            inactive_project_id,
        )
        .await
        .expect("failed to insert inactive session");
    app.services
        .db()
        .sessions()
        .delete_session(session_id.as_str())
        .await
        .expect("failed to delete inactive session");
    let turn_applied_state = TurnAppliedState {
        follow_up_tasks: Vec::new(),
        keeps_review: false,
        questions: Vec::new(),
    };

    // Act
    app.apply_app_events(AppEvent::AgentResponseReceived {
        session_id,
        turn_applied_state,
    })
    .await;

    // Assert
    assert!(app.deferred_auto_review_session_ids.is_empty());
    assert_eq!(
        app.services
            .db()
            .sessions()
            .load_pending_focused_review_session_ids(inactive_project_id)
            .await
            .expect("failed to load deferred reviews"),
        [] as [String; 0]
    );
}

#[tokio::test]
async fn completed_turn_with_questions_is_not_deferred() {
    // Arrange
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;
    let session_id = SessionId::from("inactive-question-session");
    let turn_applied_state = TurnAppliedState {
        follow_up_tasks: Vec::new(),
        keeps_review: false,
        questions: vec![crate::domain::question::QuestionItem::new("Which project?")],
    };

    // Act
    app.apply_app_events(AppEvent::AgentResponseReceived {
        session_id,
        turn_applied_state,
    })
    .await;

    // Assert
    assert!(app.deferred_auto_review_session_ids.is_empty());
}

#[tokio::test]
async fn live_graph_holds_automatic_review_until_it_finishes() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app().await;
    app::execution_graph::tests::seed_session(&mut app.sessions, app.services.db()).await;
    let finish_graph = app::execution_graph::tests::driver::spawn_working_graph(&app).await;

    // Act
    let was_held = settle_graph_holding_a_review(&mut app, finish_graph).await;

    // Assert
    assert!(was_held);
    assert!(app.deferred_auto_review_session_ids.is_empty());
    assert_eq!(app.pending_session_diff_requests.len(), 1);
    app.services.wait_for_cleanup_tasks(None).await;
}

#[tokio::test]
async fn a_waiting_restart_defers_automatic_review_until_it_is_cancelled() {
    // Arrange: a loaded session, and one of a project that is not loaded;
    // each review starts by loading its diff.
    let diff_loads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = Arc::clone(&diff_loads);
    let mut git_client = ag_git::MockGitClient::new();
    git_client.expect_diff().returning(move |_, _| {
        counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async { Ok(String::new()) })
    });
    git_client
        .expect_detect_git_info()
        .returning(|_| Box::pin(async { None }));
    let clients = crate::test_support::test_app_clients().with_git_client(Arc::new(git_client));
    let (mut app, base_dir) = crate::test_support::new_test_app_with_clients(clients).await;
    app::execution_graph::tests::seed_session(&mut app.sessions, app.services.db()).await;
    let session_id = SessionId::from("sess");
    let inactive_session_id = SessionId::from("inactive-held-session");
    let inactive_project_id = app
        .services
        .db()
        .projects()
        .upsert_project(&base_dir.path().join("inactive").to_string_lossy(), None)
        .await
        .expect("failed to insert inactive project");
    app.services
        .db()
        .sessions()
        .insert_session(
            inactive_session_id.as_str(),
            model_fixture::CODEX_MODEL_ID,
            "main",
            "Review",
            inactive_project_id,
        )
        .await
        .expect("failed to insert inactive session");
    persist_inactive_review_settings(&app, inactive_project_id).await;
    app.start_pending_restart("v9.0.0".to_string(), app::restart::RunningWork::default());

    // Act
    for id in [&session_id, &inactive_session_id] {
        app.apply_app_events(AppEvent::AgentResponseReceived {
            session_id: id.clone(),
            turn_applied_state: TurnAppliedState {
                follow_up_tasks: Vec::new(),
                keeps_review: false,
                questions: Vec::new(),
            },
        })
        .await;
    }
    let were_deferred = [&session_id, &inactive_session_id]
        .iter()
        .all(|id| app.deferred_auto_review_session_ids.contains(*id))
        && app.pending_session_diff_requests.is_empty()
        && diff_loads.load(std::sync::atomic::Ordering::SeqCst) == 0;
    app.cancel_pending_restart();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while diff_loads.load(std::sync::atomic::Ordering::SeqCst) < 2 {
            let event = app
                .next_app_event()
                .await
                .expect("cancelling the restart should emit session updates");
            app.apply_app_events(event).await;
        }
    })
    .await
    .expect("timed out waiting for the deferred reviews");

    // Assert: both reviews started loading their diffs.
    assert!(were_deferred);
    assert!(!app.deferred_auto_review_session_ids.contains(&session_id));
    app.services.wait_for_cleanup_tasks(None).await;
}

#[tokio::test]
async fn graph_settling_its_node_holds_automatic_review_until_it_finishes() {
    // Arrange: the node's run is terminal before settlement stores its
    // response, as when a session turn ends inside a graph.
    let (mut app, _base_dir) = crate::test_support::new_test_app().await;
    app::execution_graph::tests::seed_session(&mut app.sessions, app.services.db()).await;
    let settle_graph = app::execution_graph::tests::driver::spawn_settling_graph(&app).await;

    // Act
    let was_held = settle_graph_holding_a_review(&mut app, settle_graph).await;

    // Assert
    assert!(was_held);
    assert!(app.deferred_auto_review_session_ids.is_empty());
    assert_eq!(app.pending_session_diff_requests.len(), 1);
    app.services.wait_for_cleanup_tasks(None).await;
}

#[tokio::test]
async fn failed_graph_releases_the_automatic_review_while_its_driver_stays_live() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app().await;
    app::execution_graph::tests::seed_session(&mut app.sessions, app.services.db()).await;
    let fail_graph = app::execution_graph::tests::driver::spawn_failing_graph(&app).await;

    // Act
    let was_held = settle_graph_holding_a_review(&mut app, fail_graph).await;

    // Assert: the failed graph keeps its driver for a retry, yet no longer
    // holds the review.
    assert!(was_held);
    assert_eq!(
        app.services.live_session_work_graphs("sess"),
        ["working".to_string()]
    );
    assert!(app.deferred_auto_review_session_ids.is_empty());
    assert_eq!(app.pending_session_diff_requests.len(), 1);
    app.services.wait_for_cleanup_tasks(None).await;
}

/// Sends a review trigger and a project switch to session `sess` while its
/// graph works, then settles the graph through `settle` and applies events
/// until the review's diff load starts.
///
/// Returns whether the working graph held the review: the trigger stayed
/// deferred and no diff load started.
async fn settle_graph_holding_a_review(app: &mut App, settle: impl FnOnce()) -> bool {
    let session_id = SessionId::from("sess");
    app.apply_app_events(AppEvent::AgentResponseReceived {
        session_id: session_id.clone(),
        turn_applied_state: TurnAppliedState {
            follow_up_tasks: Vec::new(),
            keeps_review: false,
            questions: Vec::new(),
        },
    })
    .await;
    app.resume_deferred_auto_reviews(Vec::new()).await;
    let was_held = app.deferred_auto_review_session_ids.contains(&session_id)
        && app.pending_session_diff_requests.is_empty();
    settle();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while app.pending_session_diff_requests.is_empty() {
            let event = app
                .next_app_event()
                .await
                .expect("settled graph should emit a session update");
            app.apply_app_events(event).await;
        }
    })
    .await
    .expect("timed out waiting for the held review");

    was_held
}

#[tokio::test]
async fn completed_focused_review_persists_for_inactive_project() {
    // Arrange
    let (mut app, base_dir) = crate::test_support::new_test_app().await;
    let inactive_project_path = base_dir.path().join("inactive-project");
    let inactive_project_id = app
        .services
        .db()
        .projects()
        .upsert_project(&inactive_project_path.to_string_lossy(), None)
        .await
        .expect("failed to insert inactive project");
    let session_id = SessionId::from("inactive-review");
    let review_text = "## Review\nInactive project finding.";
    app.services
        .db()
        .sessions()
        .insert_session(
            session_id.as_str(),
            model_fixture::CODEX_MODEL_ID,
            "main",
            "Review",
            inactive_project_id,
        )
        .await
        .expect("failed to insert inactive review session");
    app.services
        .db()
        .sessions()
        .begin_review_generation(
            session_id.as_str(),
            "inactive-inputs",
            &uuid::Uuid::nil().to_string(),
        )
        .await
        .expect("failed to begin inactive review generation");
    let review_agent = app.review_agent();
    app.review_cache.insert(
        session_id.clone(),
        app::review::ReviewCacheEntry::Loading {
            request_id: uuid::Uuid::nil(),
            progress: None,
            diff_hash: 42,
            review_agent,
        },
    );

    // Act
    app.apply_app_events(AppEvent::ReviewPrepared {
        diff_hash: 42,
        review_text: review_text.to_string(),
        session_id: session_id.clone(),
        request_id: uuid::Uuid::nil(),
    })
    .await;
    let persisted_reviews = app
        .services
        .db()
        .sessions()
        .load_session_focused_reviews_for_project(inactive_project_id)
        .await
        .expect("failed to load inactive project review");

    // Assert
    assert_eq!(persisted_reviews.len(), 1);
    assert_eq!(persisted_reviews[0].session_id, session_id.as_str());
    assert_eq!(persisted_reviews[0].diff_hash, "42");
    assert_eq!(persisted_reviews[0].text, review_text);
    assert!(!app.review_cache.contains_key(&session_id));
    assert!(app.pending_focused_review_persistence.is_empty());
}

#[tokio::test]
async fn failed_focused_review_persistence_retries_without_replaying_stale_state() {
    // Arrange
    crate::test_support::enable_tracing_log_fallback();
    let (mut app, _base_dir) = crate::test_support::new_test_app().await;
    let project_id = app.projects.active_project_id();
    app.services
        .db()
        .sessions()
        .insert_session(
            "session-1",
            model_fixture::CODEX_MODEL_ID,
            "main",
            "Review",
            project_id,
        )
        .await
        .expect("failed to insert review session");
    app.review_cache.insert(
        "session-1".into(),
        app::review::ReviewCacheEntry::Ready {
            request_id: uuid::Uuid::nil(),
            diff_hash: 42,
            text: "review output".to_string(),
        },
    );
    let persistence_update = FocusedReviewPersistence {
        generation_request_id: None,
        request_id: uuid::Uuid::nil(),
        diff_hash: Some(42),
        session_id: "session-1".into(),
        status: crate::domain::review::FocusedReviewStatus::Ready,
        text: Some("review output".to_string()),
    };
    app.pending_focused_review_persistence.insert(
        persistence_update.session_id.clone(),
        persistence_update.clone(),
    );
    let (retry_tx, mut retry_rx) = tokio::sync::mpsc::unbounded_channel();
    let retry_scheduled = App::handle_focused_review_persistence_result(
        retry_tx,
        FocusedReviewPersistenceRetry::initial(persistence_update.clone()),
        Err(DbError::Query(sqlx::Error::PoolClosed)),
    );

    // Act
    let retry_event = tokio::time::timeout(std::time::Duration::from_secs(1), retry_rx.recv())
        .await
        .expect("timed out waiting for focused-review persistence retry")
        .expect("focused-review persistence failure should requeue an event");
    app.apply_app_events(retry_event).await;
    let stale_pending = FocusedReviewPersistence {
        status: crate::domain::review::FocusedReviewStatus::Pending,
        text: None,
        ..persistence_update.clone()
    };
    app.apply_app_events(AppEvent::FocusedReviewPersistenceRetry {
        retry: FocusedReviewPersistenceRetry {
            attempt: 1,
            persistence_update: stale_pending,
        },
    })
    .await;
    let persisted = app
        .services
        .db()
        .sessions()
        .load_session_focused_reviews_for_project(project_id)
        .await
        .expect("failed to load retried focused review");
    let (exhausted_tx, mut exhausted_rx) = tokio::sync::mpsc::unbounded_channel();
    let exhausted_retry_scheduled = App::handle_focused_review_persistence_result(
        exhausted_tx,
        FocusedReviewPersistenceRetry {
            attempt: app::review::MAX_FOCUSED_REVIEW_PERSISTENCE_RETRIES,
            persistence_update,
        },
        Err(DbError::Query(sqlx::Error::PoolClosed)),
    );
    let exhausted_event = exhausted_rx.recv().await;

    // Assert
    assert_eq!(persisted.len(), 1);
    assert_eq!(persisted[0].session_id, "session-1");
    assert_eq!(persisted[0].diff_hash, "42");
    assert_eq!(persisted[0].text, "review output");
    assert!(retry_scheduled);
    assert!(!exhausted_retry_scheduled);
    assert_eq!(exhausted_event, None);
}

#[tokio::test]
async fn test_diff_preview_events_map_all_worktree_results() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app().await;
    let outcomes = [
        Ok(ag_git::WorktreeFileContent::Text("# Preview".to_string())),
        Ok(ag_git::WorktreeFileContent::Missing),
        Ok(ag_git::WorktreeFileContent::Binary),
        Ok(ag_git::WorktreeFileContent::TooLarge),
        Err("read failed".to_string()),
    ];
    let resolve_diff_state = |mode: &AppMode| match mode {
        AppMode::Diff {
            preview,
            scroll_cache,
            ..
        } => Some((preview.clone(), scroll_cache.is_none())),
        _ => None,
    };

    // Act
    let mut resolved_previews = Vec::new();
    for (request_id, result) in (1_u64..).zip(outcomes) {
        app.mode = AppMode::Diff {
            diff: "diff --git a/README.md b/README.md\n+preview".to_string(),
            file_explorer_selected_index: 0,
            focus: DiffFocus::Files,
            line_comments: DiffLineComments::default(),
            selected_diff_line_index: 0,
            preview: DiffPreview::Loading {
                path: "README.md".to_string(),
                request_id,
            },
            review_comments: None,
            restore: None,
            scroll_cache: Some(crate::presentation::app_mode::DiffScrollCache {
                content_area: crate::presentation::app_mode::ViewportRect {
                    height: 24,
                    width: 80,
                    x: 0,
                    y: 0,
                },
                file_explorer_selected_index: 0,
                max_scroll_offset: 4,
            }),
            scroll_offset: 2,
            session_id: "session-id".into(),
        };
        app.apply_app_events(AppEvent::DiffPreviewLoaded {
            path: "README.md".to_string(),
            request_id,
            result,
            session_id: "session-id".into(),
        })
        .await;
        let (preview, scroll_cache_cleared) =
            resolve_diff_state(&app.mode).expect("diff preview result should preserve diff mode");
        assert!(scroll_cache_cleared);
        resolved_previews.push(preview);
    }

    // Assert
    assert!(resolve_diff_state(&AppMode::List).is_none());
    assert_eq!(resolved_previews.len(), 5);
    assert!(matches!(
        &resolved_previews[0],
        DiffPreview::Ready { content, .. } if content == "# Preview"
    ));
    assert!(matches!(
        &resolved_previews[1],
        DiffPreview::Unavailable {
            reason: DiffPreviewUnavailableReason::Deleted,
            ..
        }
    ));
    assert!(matches!(
        &resolved_previews[2],
        DiffPreview::Unavailable {
            reason: DiffPreviewUnavailableReason::Binary,
            ..
        }
    ));
    assert!(matches!(
        &resolved_previews[3],
        DiffPreview::Unavailable {
            reason: DiffPreviewUnavailableReason::TooLarge,
            ..
        }
    ));
    assert!(matches!(
        &resolved_previews[4],
        DiffPreview::Unavailable {
            reason: DiffPreviewUnavailableReason::LoadFailed(error),
            ..
        } if error == "read failed"
    ));
}

#[tokio::test]
async fn test_diff_preview_event_ignores_stale_mode_session_path_and_request() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app().await;
    let loading = || DiffPreview::Loading {
        path: "README.md".to_string(),
        request_id: 4,
    };
    let event = |path: &str, request_id: u64, session_id: &str| AppEvent::DiffPreviewLoaded {
        path: path.to_string(),
        request_id,
        result: Ok(ag_git::WorktreeFileContent::Text("stale".to_string())),
        session_id: session_id.into(),
    };
    let diff_mode = |preview| AppMode::Diff {
        diff: "diff".to_string(),
        file_explorer_selected_index: 0,
        focus: DiffFocus::Files,
        line_comments: DiffLineComments::default(),
        preview,
        review_comments: None,
        restore: None,
        scroll_cache: None,
        scroll_offset: 0,
        selected_diff_line_index: 0,
        session_id: "session-id".into(),
    };

    // Act
    app.mode = diff_mode(loading());
    app.apply_app_events(event("OTHER.md", 4, "session-id"))
        .await;
    let stale_path_ignored = matches!(
        app.mode,
        AppMode::Diff {
            preview: DiffPreview::Loading { .. },
            ..
        }
    );
    app.mode = diff_mode(loading());
    app.apply_app_events(event("README.md", 5, "session-id"))
        .await;
    let stale_request_ignored = matches!(
        app.mode,
        AppMode::Diff {
            preview: DiffPreview::Loading { .. },
            ..
        }
    );
    app.mode = diff_mode(loading());
    app.apply_app_events(event("README.md", 4, "other-session"))
        .await;
    let stale_session_ignored = matches!(
        app.mode,
        AppMode::Diff {
            preview: DiffPreview::Loading { .. },
            ..
        }
    );
    app.mode = AppMode::List;
    app.apply_app_events(event("README.md", 4, "session-id"))
        .await;

    // Assert
    assert!(stale_path_ignored);
    assert!(stale_request_ignored);
    assert!(stale_session_ignored);
    assert!(matches!(app.mode, AppMode::List));
}

#[tokio::test]
async fn test_diff_preview_event_resolves_while_help_is_open() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app().await;
    app.mode = AppMode::Help {
        context: HelpContext::Diff {
            can_comment: true,
            can_reply_review_comments: false,
            diff: "diff --git a/README.md b/README.md\n+preview".to_string(),
            file_explorer_selected_index: 0,
            focus: DiffFocus::Files,
            line_comments: DiffLineComments::default(),
            selected_diff_line_index: 0,
            preview: DiffPreview::Loading {
                path: "README.md".to_string(),
                request_id: 8,
            },
            review_comments: None,
            restore: None,
            scroll_offset: 0,
            session_id: "session-id".into(),
        },
        scroll_offset: 0,
    };

    // Act
    app.apply_app_events(AppEvent::DiffPreviewLoaded {
        path: "README.md".to_string(),
        request_id: 8,
        result: Ok(ag_git::WorktreeFileContent::Text("# Ready".to_string())),
        session_id: "session-id".into(),
    })
    .await;

    // Assert
    assert!(matches!(
        app.mode,
        AppMode::Help {
            context: HelpContext::Diff {
                preview: DiffPreview::Ready { ref content, .. },
                ..
            },
            ..
        } if content == "# Ready"
    ));
}

impl App {
    /// Waits for the next internal app event.
    pub(crate) async fn next_app_event(&mut self) -> Option<AppEvent> {
        self.event_rx.recv().await
    }

    /// Applies only the supplied event so event-waiting tests can inspect
    /// every queued completion before reducing it.
    pub(crate) async fn apply_single_app_event(&mut self, event: AppEvent) {
        // Match production's indirection around the asynchronous reducer.
        let mut event_batch = AppEventBatch::default();
        event_batch.collect_event(event);
        Box::pin(self.apply_app_event_batch(event_batch)).await;
        self.reconcile_terminal_session_input_mode().await;
    }

    /// Applies one review assist update to cache and focused render state.
    pub(in crate::app::core) fn apply_review_update(
        &mut self,
        session_id: &str,
        review_update: app::review::ReviewUpdate,
    ) {
        let review_updates = vec![(SessionId::from(session_id), review_update)];
        apply_review_updates(
            &mut self.review_cache,
            self.sessions.state_mut(),
            review_updates,
        );
    }
}

#[path = "event_boundary_test.rs"]
mod boundary;

#[tokio::test]
async fn superseded_review_events_cannot_replace_same_diff_results_or_checkpoints() {
    for old_result in [
        Ok("stale output".to_string()),
        Err("stale failure".to_string()),
    ] {
        // Arrange: history/profile changes can keep the same diff hash.
        let (mut app, _directory) = crate::test_support::new_test_app().await;
        let id = SessionId::from("same-diff");
        let current = uuid::Uuid::new_v4();
        let stale = uuid::Uuid::new_v4();
        let repositories = app.services.db().clone();
        let project = app.projects.active_project_id();
        seed_current_review_checkpoint(&mut app, &id, current).await;
        let stale_event = match old_result {
            Ok(review_text) => AppEvent::ReviewPrepared {
                diff_hash: 42,
                request_id: stale,
                review_text,
                session_id: id.clone(),
            },
            Err(error) => AppEvent::ReviewPreparationFailed {
                diff_hash: 42,
                request_id: stale,
                error,
                session_id: id.clone(),
            },
        };

        // Act: a stale completion and later stale progress must be ignored.
        app.apply_app_events(stale_event.clone()).await;
        app.services
            .event_sender()
            .send(AppEvent::ReviewProgressUpdated {
                diff_hash: 42,
                request_id: stale,
                progress: app::review::ReviewProgress::Reducing,
                session_id: id.clone(),
            })
            .expect("stale progress queued");
        app.apply_app_events(AppEvent::ReviewProgressUpdated {
            diff_hash: 42,
            request_id: current,
            progress: app::review::ReviewProgress::CrossFile,
            session_id: id.clone(),
        })
        .await;

        // Assert: the new review and its resumable evidence remain pending.
        assert!(
            matches!(app.review_cache.get(&id), Some(app::review::ReviewCacheEntry::Loading {
            request_id, progress: Some(app::review::ReviewProgress::CrossFile), ..
        }) if *request_id == current)
        );
        assert_eq!(
            repositories
                .sessions()
                .load_review_fragment(&id, "generation", "batch")
                .await
                .expect("checkpoint"),
            Some("evidence".into())
        );
        assert_eq!(
            repositories
                .sessions()
                .load_session_focused_reviews_for_project(project)
                .await
                .expect("reviews"),
            [] as [ag_store::SessionFocusedReviewRow; 0]
        );

        // Act: both completions share one batch; the stale one arrives last.
        app.services
            .event_sender()
            .send(stale_event)
            .expect("stale completion queued");
        app.apply_app_events(AppEvent::ReviewPrepared {
            diff_hash: 42,
            request_id: current,
            review_text: "current output".into(),
            session_id: id.clone(),
        })
        .await;

        // Assert: only the current result is persisted and clears checkpoints.
        let saved = repositories
            .sessions()
            .load_session_focused_reviews_for_project(project)
            .await
            .expect("saved review");
        assert_eq!(saved[0].text, "current output");
        assert_eq!(
            app.review_cache.get(&id).expect("ready cache").request_id(),
            Some(current)
        );
        assert!(
            repositories
                .sessions()
                .load_review_fragment(&id, "generation", "batch")
                .await
                .expect("cleared checkpoint")
                .is_none()
        );
    }
}

#[tokio::test]
async fn rebase_invalidation_precedes_same_batch_review_completion_and_retry() {
    for retry_first in [false, true] {
        // Arrange: the worker has cleared durable evidence, but its event is
        // queued behind an older review result in the foreground mailbox.
        let (mut app, _directory) = crate::test_support::new_test_app().await;
        let id = SessionId::from("conflicted-review");
        let request_id = uuid::Uuid::new_v4();
        let repositories = app.services.db().clone();
        let project = app.projects.active_project_id();
        seed_current_review_checkpoint(&mut app, &id, request_id).await;
        let first_event = if retry_first {
            app.review_cache.insert(
                id.clone(),
                app::review::ReviewCacheEntry::Ready {
                    diff_hash: 42,
                    request_id,
                    text: "stale review".into(),
                },
            );
            let update = FocusedReviewPersistence {
                diff_hash: Some(42),
                generation_request_id: Some(request_id),
                request_id,
                session_id: id.clone(),
                status: crate::domain::review::FocusedReviewStatus::Ready,
                text: Some("stale review".into()),
            };
            app.pending_focused_review_persistence
                .insert(id.clone(), update.clone());

            AppEvent::FocusedReviewPersistenceRetry {
                retry: FocusedReviewPersistenceRetry::initial(update),
            }
        } else {
            AppEvent::ReviewPrepared {
                diff_hash: 42,
                request_id,
                review_text: "stale review".into(),
                session_id: id.clone(),
            }
        };
        repositories
            .sessions()
            .update_session_focused_review(&id, None, None, None)
            .await
            .expect("worker invalidation");
        app.services
            .event_sender()
            .send(AppEvent::SessionRebaseReviewInvalidated {
                session_id: id.clone(),
            })
            .expect("invalidation event");

        // Act
        app.apply_app_events(first_event).await;

        // Assert
        assert!(!app.review_cache.contains_key(&id));
        assert!(!app.pending_focused_review_persistence.contains_key(&id));
        assert_eq!(
            repositories
                .sessions()
                .load_session_focused_reviews_for_project(project)
                .await
                .expect("saved reviews"),
            [] as [ag_store::SessionFocusedReviewRow; 0]
        );
        assert_eq!(
            repositories
                .sessions()
                .load_review_fragment(&id, "generation", "batch")
                .await
                .expect("checkpoint"),
            None
        );
    }
}

#[tokio::test]
async fn late_review_completion_cannot_restore_durable_output_before_invalidation_event() {
    // Arrange: SQLite invalidation commits before the foreground receives its
    // event, while the completed review is still cached as Loading.
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    let id = SessionId::from("late-conflicted-review");
    let request_id = uuid::Uuid::new_v4();
    let repositories = app.services.db().clone();
    let project = app.projects.active_project_id();
    seed_current_review_checkpoint(&mut app, &id, request_id).await;
    repositories
        .sessions()
        .update_session_focused_review(&id, None, None, None)
        .await
        .expect("worker invalidation");

    // Act
    app.apply_app_events(AppEvent::ReviewPrepared {
        diff_hash: 42,
        request_id,
        review_text: "stale review".into(),
        session_id: id.clone(),
    })
    .await;

    // Assert
    assert!(!app.review_cache.contains_key(&id));
    assert!(!app.pending_focused_review_persistence.contains_key(&id));
    assert_eq!(
        repositories
            .sessions()
            .load_session_focused_reviews_for_project(project)
            .await
            .expect("saved reviews"),
        [] as [ag_store::SessionFocusedReviewRow; 0]
    );
}

#[tokio::test]
async fn same_diff_persistence_retry_requires_the_current_invocation() {
    // Arrange: an older Ready write failed, then a newer review completed.
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    let id = SessionId::from("retry-fence");
    let current = uuid::Uuid::new_v4();
    let stale = uuid::Uuid::new_v4();
    let repositories = app.services.db().clone();
    let project = app.projects.active_project_id();
    seed_current_review_checkpoint(&mut app, &id, current).await;
    app.review_cache.insert(
        id.clone(),
        app::review::ReviewCacheEntry::Ready {
            diff_hash: 42,
            request_id: current,
            text: "same text".into(),
        },
    );
    let old_write = FocusedReviewPersistence {
        generation_request_id: Some(stale),
        diff_hash: Some(42),
        request_id: stale,
        session_id: id.clone(),
        status: crate::domain::review::FocusedReviewStatus::Ready,
        text: Some("same text".into()),
    };
    app.pending_focused_review_persistence
        .insert(id.clone(), old_write.clone());

    // Act
    app.apply_app_events(AppEvent::FocusedReviewPersistenceRetry {
        retry: FocusedReviewPersistenceRetry::initial(old_write),
    })
    .await;

    // Assert: matching status, diff and text cannot authorize an old write.
    assert_eq!(
        repositories
            .sessions()
            .load_session_focused_reviews_for_project(project)
            .await
            .expect("reviews"),
        [] as [ag_store::SessionFocusedReviewRow; 0]
    );
    assert_eq!(
        repositories
            .sessions()
            .load_review_fragment(&id, "generation", "batch")
            .await
            .expect("checkpoint"),
        Some("evidence".into())
    );
}

/// Seeds a current invocation and its resumable evidence for reducer fences.
async fn seed_current_review_checkpoint(app: &mut App, id: &SessionId, request_id: uuid::Uuid) {
    let repositories = app.services.db().clone();
    repositories
        .sessions()
        .insert_session(
            id,
            "model",
            "main",
            "Review",
            app.projects.active_project_id(),
        )
        .await
        .expect("session");
    repositories
        .sessions()
        .update_session_focused_review(
            id,
            Some(crate::domain::review::FocusedReviewStatus::Pending),
            Some("42".into()),
            None,
        )
        .await
        .expect("pending review");
    repositories
        .sessions()
        .begin_review_generation(id, "generation", &request_id.to_string())
        .await
        .expect("current generation");
    repositories
        .sessions()
        .save_review_fragment(
            id,
            "generation",
            &request_id.to_string(),
            "batch",
            "evidence",
        )
        .await
        .expect("checkpoint");
    app.sessions.push_session(
        crate::test_support::SessionFixtureBuilder::new()
            .id(id.as_str())
            .build(),
    );
    app.review_cache.insert(
        id.clone(),
        app::review::ReviewCacheEntry::Loading {
            diff_hash: 42,
            request_id,
            review_agent: app.review_agent(),
            progress: None,
        },
    );
}

#[test]
fn live_turn_events_change_observable_state() {
    // Arrange
    let mut batch = AppEventBatch::default();
    batch.collect_event(AppEvent::SessionTurnCleared {
        key: crate::domain::session_usage::LiveUsageKey {
            run: crate::domain::session_usage::LiveUsageRun::SessionTurn,
            session_id: "live".into(),
        },
    });

    // Act
    let plan = batch.drain_reduction_plan();

    // Assert
    assert!(plan.changes_observable_state);
}

#[tokio::test]
async fn live_usage_events_keep_a_running_turn_until_its_usage_is_recorded() {
    // Arrange
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;
    let attempt = crate::domain::session_usage::LiveUsageKey {
        run: crate::domain::session_usage::LiveUsageRun::Attempt("attempt".to_string()),
        session_id: "live".into(),
    };
    let usage = ag_contracts::test_support::token_usage("model", 40, 2);
    let event = AppEvent::SessionUsageUpdated {
        key: attempt.clone(),
        usage: usage.clone(),
    };
    let mut batch = AppEventBatch::default();
    batch.collect_event(event.clone());

    // Act
    let plan = batch.drain_reduction_plan();
    app.apply_app_events(event).await;

    // Assert
    assert!(plan.changes_observable_state);
    assert_eq!(app.session_live_usage.get(&attempt), Some(&usage));

    // Act: a task or graph turn reports its usage stored, with no response
    // event and while its session keeps running.
    app.apply_app_events(AppEvent::SessionUsageRecorded {
        run: Some(attempt.run.clone()),
        session_id: "live".into(),
    })
    .await;

    // Assert
    assert_eq!(app.session_live_usage.get(&attempt), None);
}

#[test]
fn agent_response_ends_the_session_turns_live_usage_in_arrival_order() {
    // Arrange
    let mut batch = AppEventBatch::default();
    let session_turn = crate::domain::session_usage::LiveUsageKey {
        run: crate::domain::session_usage::LiveUsageRun::SessionTurn,
        session_id: "live".into(),
    };
    let usage = ag_contracts::test_support::token_usage("model", 40, 2);

    // Act
    batch.collect_event(AppEvent::SessionUsageUpdated {
        key: session_turn.clone(),
        usage: usage.clone(),
    });
    batch.collect_event(AppEvent::AgentResponseReceived {
        session_id: "live".into(),
        turn_applied_state: TurnAppliedState {
            follow_up_tasks: Vec::new(),
            keeps_review: false,
            questions: Vec::new(),
        },
    });

    // Assert
    assert_eq!(
        batch.session_live_usage_ops,
        [
            crate::app::session_usage::LiveUsageOp::Update {
                key: session_turn.clone(),
                usage,
            },
            crate::app::session_usage::LiveUsageOp::Recorded {
                run: Some(session_turn.run),
                session_id: "live".into(),
            },
        ]
    );
}

#[test]
fn a_turn_end_marks_its_session_touched_so_its_automatic_turns_are_looked_at() {
    // Arrange: a failed turn reports no outcome, and still ends.
    let mut event_batch = AppEventBatch::default();
    let turn = crate::analytics::TurnSelection {
        agent: crate::domain::agent::AgentSelection::new(
            crate::domain::agent::AgentKind::Codex,
            crate::domain::agent::AgentKind::Codex.default_model(),
        ),
    };

    // Act
    event_batch.collect_event(AppEvent::SessionTurnEnded {
        outcome: None,
        session_id: SessionId::from("ended"),
        turn,
    });

    // Assert
    assert!(event_batch.session_ids.contains(&SessionId::from("ended")));
}
