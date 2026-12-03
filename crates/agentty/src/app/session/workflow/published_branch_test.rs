//! Published branch tests covering task pushes, review request metadata
//! sync, and review comment reply and resolution.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ag_contracts::OneShotSubmission;
use ag_forge as forge;
use ag_forge::{MockReviewRequestClient, ReviewCommentAnchorSide, ReviewCommentThread};
use ag_git::{BranchPushOutcome, GitError, MockGitClient};
use ag_protocol::{ReviewCommentOutcome, ReviewCommentResolution};
use ag_session::test_support as model_fixture;
use ag_telemetry::{KeyValue, Span, TraceContextExt as _};
use opentelemetry::trace::SpanId;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{
    PublishedBranchAutoPushInput, PublishedBranchAutoPushStartInput, ReviewCommentSyncInput,
    ReviewRequestMetadataEvaluationInput, ReviewRequestMetadataSyncInput, persistent_notice,
    resolve_review_comments_after_push, review_comment_reply_body,
    run_published_branch_auto_push_task, start_published_branch_auto_push,
    start_task_published_branch_auto_push, sync_linked_review_request_metadata_after_push,
};
use crate::app::AppEvent;
use crate::app::branch_publish::{
    BranchPublishTaskContext, BranchPublishTaskSession, run_branch_publish_action,
};
use crate::app::session::{SessionError, session_branch};
use crate::domain::session::{
    PublishBranchAction, PublishedBranchSyncStatus, ReviewRequest, ReviewRequestState, Status,
};
use crate::domain::session_message::SessionTranscript;
use crate::infra::clock::RealClock;
use crate::infra::db::AppRepositories;
use crate::test_support::enable_tracing_log_fallback;
use crate::test_support::telemetry::{assert_span_attributes, capture_spans, finished_span};

#[test]
fn task_publish_notices_do_not_enter_ordinary_session_replay() {
    // Arrange
    let ordinary = Mutex::new(SessionTranscript::default());
    let task = Mutex::new(SessionTranscript::ephemeral(Vec::new()));

    // Act / Assert
    assert_eq!(
        persistent_notice(&ordinary, "Published".to_string()),
        Some("Published".to_string())
    );
    assert_eq!(
        persistent_notice(&task, "Task publication".to_string()),
        None
    );
}

#[derive(Clone, Copy)]
enum TestCommitComparison {
    Error,
    Matching,
    Rewritten,
    Unbound,
}

#[tokio::test]
async fn task_push_returns_failures_while_retaining_push_notices() {
    // Arrange
    let db = linked_review_request_db().await;
    let mut git_client = push_git_client();
    crate::test_support::expect_session_common_dir(&mut git_client);
    git_client
        .expect_push_session_branch()
        .once()
        .returning(|_, _, _, _, _| {
            Box::pin(async { Err(GitError::OutputParse("push rejected".into())) })
        });
    let (mut input, _) = metadata_sync_test_input(db, git_client);
    let (events, mut receiver) = mpsc::unbounded_channel();
    input.app_event_tx = events;

    // Act
    let result = run_published_branch_auto_push_task(&input, false).await;

    // Assert
    assert!(
        result
            .expect_err("failed push")
            .to_string()
            .contains("push rejected")
    );
    assert!(
        matches!(receiver.try_recv().expect("push notice"), AppEvent::PublishedBranchSyncUpdated { sync_status:PublishedBranchSyncStatus::Failed, persistent_notice:Some(message), .. } if message.contains("push rejected"))
    );
}

#[tokio::test]
async fn task_push_keeps_inherited_ordinary_review_operations_pending() {
    // Arrange
    let db = linked_review_request_db().await;
    persist_resolution_test_operations(
        &db,
        vec![fixed_outcome("ordinary-thread")],
        Some("ordinary-commit"),
    )
    .await;
    let mut git_client = push_git_client();
    expect_successful_push(&mut git_client);
    git_client.expect_get_ref_ahead_behind().never();
    let (input, _) = metadata_sync_test_input(db.clone(), git_client);

    // Act
    let result = run_published_branch_auto_push_task(&input, false).await;

    // Assert
    result.expect("push succeeds without ordinary review effects");
    assert_eq!(
        db.reviews()
            .load_session_review_comment_resolutions("session-id")
            .await
            .expect("pending operations")
            .len(),
        1
    );
}

#[tokio::test]
async fn task_push_propagates_metadata_failure_after_successful_publication() {
    // Arrange
    let db = linked_review_request_db().await;
    let mut git_client = push_git_client();
    expect_successful_push(&mut git_client);
    git_client.expect_repo_url().once().returning(|_| {
        Box::pin(async { Err(GitError::OutputParse("missing metadata remote".into())) })
    });
    let (mut input, transcript) = metadata_sync_test_input(db, git_client);
    input.review_request_metadata_sync = Some(metadata_sync_input(
        Some("Generated title"),
        MockReviewRequestClient::new(),
    ));
    let (events, mut receiver) = mpsc::unbounded_channel();
    input.app_event_tx = events;

    // Act
    let result = run_published_branch_auto_push_task(&input, false).await;

    // Assert
    assert!(
        result
            .expect_err("metadata failure")
            .to_string()
            .contains("missing metadata remote")
    );
    assert!(
        last_transcript_message(&transcript)
            .contains("Failed to update linked review-request metadata")
    );
    let publication = std::iter::from_fn(|| receiver.try_recv().ok())
        .find(|event| matches!(event, AppEvent::PublishedBranchSyncUpdated { .. }))
        .expect("publication result");
    assert!(matches!(
        publication,
        AppEvent::PublishedBranchSyncUpdated {
            sync_status: PublishedBranchSyncStatus::Succeeded,
            ..
        }
    ));
}

#[tokio::test]
async fn spawned_push_preserves_cancellation_inner_failures_and_join_errors() {
    // Arrange
    let db = linked_review_request_db().await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    let canceled_input = push_start_input(db.clone(), MockGitClient::new()).await;

    // Act
    let canceled = start_task_published_branch_auto_push(canceled_input, cancel)
        .await
        .expect("canceled task joins");

    // Assert
    assert!(matches!(canceled, Err(SessionError::StoppedByUser(_))));

    // Arrange
    let mut git_client = push_git_client();
    crate::test_support::expect_session_common_dir(&mut git_client);
    git_client
        .expect_push_session_branch()
        .once()
        .returning(|_, _, _, _, _| {
            Box::pin(async { Err(GitError::OutputParse("push failed".into())) })
        });
    let failed_input = push_start_input(db.clone(), git_client).await;

    // Act and Assert
    let failed = start_published_branch_auto_push(failed_input, CancellationToken::new())
        .await
        .expect("ordinary task joins");
    assert!(
        failed
            .expect_err("inner failure")
            .to_string()
            .contains("push failed")
    );

    // Arrange
    let mut git_client = push_git_client();
    let (started, entered) = tokio::sync::oneshot::channel();
    crate::test_support::expect_session_common_dir(&mut git_client);
    git_client
        .expect_push_session_branch()
        .once()
        .return_once(move |_, _, _, _, _| {
            Box::pin(async move {
                let _ = started.send(());

                std::future::pending().await
            })
        });
    let interrupted_input = push_start_input(db, git_client).await;

    // Act and Assert
    let handle = start_task_published_branch_auto_push(interrupted_input, CancellationToken::new());
    entered.await.expect("push entered");
    handle.abort();
    let join = handle.await.expect_err("join error remains observable");
    assert!(join.is_cancelled());
}

#[tokio::test]
async fn spawned_push_runs_under_a_linked_auto_push_root_with_its_push_interval() {
    // Arrange
    let (_provider_guard, exporter) = capture_spans().await;
    let db = linked_review_request_db().await;
    let mut git_client = push_git_client();
    expect_successful_push(&mut git_client);
    let pushed_input = push_start_input(db.clone(), git_client).await;
    let initiator = Span::root("session.turn", Vec::new());
    let initiator_trace = initiator.context().span().span_context().trace_id();

    // Act
    // The push starts while the initiator is current, as a turn starts it.
    let pushed = initiator
        .scope(async {
            start_task_published_branch_auto_push(pushed_input, CancellationToken::new()).await
        })
        .await
        .expect("push task joins");

    // Assert
    pushed.expect("push succeeds");
    let root = finished_span(&exporter, "session.auto_push", SpanId::INVALID);
    assert_span_attributes(
        &root,
        "completed",
        &[KeyValue::new("agentty.session.id", "session-id")],
    );
    assert!(
        root.links
            .links
            .iter()
            .any(|link| link.span_context.trace_id() == initiator_trace)
    );
    assert_span_attributes(
        &finished_span(&exporter, "branch.push", root.span_context.span_id()),
        "completed",
        &[],
    );

    // Arrange
    exporter.reset();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let canceled_input = push_start_input(db, MockGitClient::new()).await;

    // Act
    let canceled = start_task_published_branch_auto_push(canceled_input, cancel)
        .await
        .expect("canceled task joins");

    // Assert
    assert!(matches!(canceled, Err(SessionError::StoppedByUser(_))));
    assert_span_attributes(
        &finished_span(&exporter, "session.auto_push", SpanId::INVALID),
        "canceled",
        &[KeyValue::new("agentty.session.id", "session-id")],
    );
}

#[tokio::test]
async fn metadata_sync_returns_head_lookup_and_forge_errors_with_existing_warnings() {
    // Arrange
    for failure in ["head", "detect", "metadata", "summary"] {
        let db = linked_review_request_db().await;
        let mut git_client = MockGitClient::new();
        let mut forge_client = MockReviewRequestClient::new();
        let commit_message = if failure == "head" {
            git_client
                .expect_head_commit_message()
                .once()
                .returning(|_| {
                    Box::pin(async { Err(GitError::OutputParse("head lookup failed".into())) })
                });
            None
        } else {
            git_client.expect_repo_url().once().returning(|_| {
                Box::pin(async { Ok("https://github.com/agentty-xyz/agentty.git".into()) })
            });
            if failure == "detect" {
                forge_client
                    .expect_detect_remote()
                    .once()
                    .returning(|repo_url| {
                        Err(forge::ReviewRequestError::UnsupportedRemote { repo_url })
                    });
            } else {
                forge_client
                    .expect_detect_remote()
                    .once()
                    .returning(|_| Ok(github_remote()));
                forge_client
                    .expect_review_request_metadata()
                    .once()
                    .returning(move |_, _| {
                        Box::pin(async move {
                            if failure == "summary" {
                                return Ok(forge::ReviewRequestMetadata {
                                    body: "Details".into(),
                                    title: "Title".into(),
                                });
                            }
                            Err(forge::ReviewRequestError::OperationFailed {
                                forge_kind: forge::ForgeKind::GitHub,
                                message: "forge read failed".into(),
                            })
                        })
                    });
                if failure == "summary" {
                    forge_client
                        .expect_refresh_review_request()
                        .once()
                        .returning(|_, _| {
                            Box::pin(async {
                                Err(forge::ReviewRequestError::OperationFailed {
                                    forge_kind: forge::ForgeKind::GitHub,
                                    message: "target lookup failed".into(),
                                })
                            })
                        });
                }
            }
            Some("Generated title")
        };
        let (input, transcript) = metadata_sync_test_input(db, git_client);
        let metadata = metadata_sync_input(commit_message, forge_client);

        // Act
        let result = sync_linked_review_request_metadata_after_push(&input, &metadata).await;

        // Assert
        assert!(result.is_err(), "{failure}");
        assert!(
            last_transcript_message(&transcript)
                .contains("Failed to update linked review-request metadata")
        );
    }
}

#[tokio::test]
async fn metadata_sync_reconciles_live_remote_metadata_without_persisted_baselines() {
    // Arrange
    for is_sync_rejected in [false, true] {
        let db = linked_review_request_db().await;
        let mut git_client = MockGitClient::new();
        git_client.expect_repo_url().once().returning(|_| {
            Box::pin(async { Ok("https://github.com/agentty-xyz/agentty.git".to_string()) })
        });
        crate::test_support::expect_session_common_dir(&mut git_client);
        git_client
            .expect_fetch_remote_branch_commits()
            .once()
            .withf(|_, url, base, source| {
                url == crate::test_support::TEST_ORIGIN
                    && base == "release"
                    && source == "wt/session-id"
            })
            .returning(|_, _, _, _| Box::pin(async { Ok(("1".repeat(40), "2".repeat(40))) }));
        git_client
            .expect_committed_diff()
            .once()
            .withf(|_, target, source| target == &"1".repeat(40) && source == &"2".repeat(40))
            .returning(|_, _, _| Box::pin(async { Ok("cumulative change".into()) }));
        let review_request_client = reconciling_review_request_client(is_sync_rejected);
        let mut run_client = ag_worker::MockRunClient::new();
        run_client.expect_submit().once().returning(|request| {
            assert!(request.prompt.contains("https://example.com/issues/42"));

            Ok(OneShotSubmission {
                response: ag_protocol::AgentResponse::plain(
                    r#"{"title":"Manual stable title","description":"Tracks #42: https://example.com/issues/42\n\nNew body.","is_title_change_significant":false}"#,
                ),
                usage: ag_contracts::TurnUsage::default(),
            })
        });
        let (input, transcript) = metadata_sync_test_input(db.clone(), git_client);
        let metadata_sync_input = ReviewRequestMetadataSyncInput {
            clock: Arc::new(crate::infra::clock::RealClock),
            commit_message: Some("Generated title\n\nNew body.".to_string()),
            evaluation: ReviewRequestMetadataEvaluationInput {
                run_client: Arc::new(run_client),
                session_agent: model_fixture::codex_selection(),
            },
            review_request_client: Arc::new(review_request_client),
        };

        // Act
        let result =
            sync_linked_review_request_metadata_after_push(&input, &metadata_sync_input).await;
        let review_request = db
            .reviews()
            .load_session_review_request("session-id")
            .await
            .expect("failed to load linked review request")
            .expect("review request should remain linked");

        // Assert
        if is_sync_rejected {
            assert_eq!(
                result.expect_err("rejected metadata sync").to_string(),
                "GitHub review-request operation failed: metadata write rejected"
            );
            assert_eq!(review_request.title, "Review title");
            assert!(
                last_transcript_message(&transcript)
                    .contains("Failed to update linked review-request metadata")
            );
        } else {
            result.expect("metadata sync");
            assert_eq!(review_request.title, "Manual stable title");
            assert!(transcript.lock().expect("transcript lock").is_empty());
        }
    }
}

/// Builds a forge mock whose live metadata keeps a manual title and whose
/// final metadata write succeeds or is rejected.
fn reconciling_review_request_client(is_sync_rejected: bool) -> MockReviewRequestClient {
    let mut review_request_client = MockReviewRequestClient::new();
    review_request_client
        .expect_detect_remote()
        .once()
        .returning(|_| Ok(github_remote()));
    review_request_client
        .expect_review_request_metadata()
        .once()
        .withf(|_, display_id| display_id == "#42")
        .returning(|_, _| {
            Box::pin(async {
                Ok(forge::ReviewRequestMetadata {
                    body: "Tracks #42: https://example.com/issues/42".to_string(),
                    title: "Manual stable title".to_string(),
                })
            })
        });
    review_request_client
        .expect_refresh_review_request()
        .once()
        .returning(|_, _| {
            Box::pin(async {
                let mut summary = open_review_request("#42").summary;
                summary.target_branch = "release".into();
                Ok(summary)
            })
        });
    review_request_client
        .expect_sync_review_request_metadata()
        .once()
        .withf(|_, display_id, input| {
            display_id == "#42"
                && input.title.as_ref().is_some_and(|title| {
                    title.current == "Manual stable title" && title.desired == "Manual stable title"
                })
                && input.body.as_ref().is_some_and(|body| {
                    body.current == "Tracks #42: https://example.com/issues/42"
                        && body.desired == format!("{}\n\nNew body.", body.current)
                })
        })
        .returning(move |_, _, _| {
            Box::pin(async move {
                if is_sync_rejected {
                    return Err(forge::ReviewRequestError::OperationFailed {
                        forge_kind: forge::ForgeKind::GitHub,
                        message: "metadata write rejected".into(),
                    });
                }
                let mut summary = open_review_request("#42").summary;
                summary.target_branch = "release".into();
                summary.title = "Manual stable title".into();

                Ok(summary)
            })
        });

    review_request_client
}

#[tokio::test]
async fn metadata_sync_reports_link_load_failure() {
    // Arrange
    let (db, pool) = AppRepositories::in_memory_with_pool()
        .await
        .expect("db should open");
    insert_session(&db).await;
    link_open_review_request(&db, "#42").await;
    let (input, transcript) = metadata_sync_test_input(db, MockGitClient::new());
    let metadata_sync_input = metadata_sync_input(
        Some("Generated title\n\nNew body."),
        MockReviewRequestClient::new(),
    );
    pool.close().await;

    // Act
    let result = sync_linked_review_request_metadata_after_push(&input, &metadata_sync_input).await;

    // Assert
    assert!(result.is_err());
    assert!(last_transcript_message(&transcript).contains(
        "Failed to update linked review-request metadata: attempted to acquire a connection on a \
         closed pool"
    ));
}

#[tokio::test]
async fn metadata_sync_skips_missing_commit_message() {
    // Arrange
    let db = linked_review_request_db().await;
    let mut git_client = MockGitClient::new();
    git_client
        .expect_head_commit_message()
        .once()
        .returning(|_| Box::pin(async { Ok(None) }));
    let (input, transcript) = metadata_sync_test_input(db, git_client);
    let metadata_sync_input = metadata_sync_input(None, MockReviewRequestClient::new());

    // Act
    let result = sync_linked_review_request_metadata_after_push(&input, &metadata_sync_input).await;

    // Assert
    result.expect("skipped metadata sync");
    assert!(transcript.lock().expect("transcript lock").is_empty());
}

#[tokio::test]
async fn metadata_sync_skips_unstructured_commit_message() {
    // Arrange
    let db = linked_review_request_db().await;
    let mut git_client = MockGitClient::new();
    git_client.expect_head_commit_message().never();
    let (input, transcript) = metadata_sync_test_input(db, git_client);
    let metadata_sync_input = metadata_sync_input(Some("\n \n"), MockReviewRequestClient::new());

    // Act
    let result = sync_linked_review_request_metadata_after_push(&input, &metadata_sync_input).await;

    // Assert
    result.expect("skipped metadata sync");
    assert!(transcript.lock().expect("transcript lock").is_empty());
}

#[tokio::test]
async fn metadata_sync_reports_repository_remote_failure() {
    // Arrange
    let db = linked_review_request_db().await;
    let mut git_client = MockGitClient::new();
    git_client.expect_repo_url().once().returning(|_| {
        Box::pin(async { Err(GitError::OutputParse("missing remote".to_string())) })
    });
    let (input, transcript) = metadata_sync_test_input(db, git_client);
    let mut review_request_client = MockReviewRequestClient::new();
    review_request_client.expect_detect_remote().never();
    let metadata_sync_input =
        metadata_sync_input(Some("Generated title\n\nNew body."), review_request_client);

    // Act
    let result = sync_linked_review_request_metadata_after_push(&input, &metadata_sync_input).await;

    // Assert
    assert!(result.is_err());
    let message = last_transcript_message(&transcript);
    assert!(
        message.contains("Failed to resolve repository remote for review-request metadata sync")
    );
    assert!(message.contains("missing remote"));
}

#[tokio::test]
async fn review_comment_resolution_reports_reply_and_resolution_failures() {
    // Arrange
    let db = linked_review_request_db().await;
    let mut git_client = MockGitClient::new();
    git_client.expect_repo_url().once().returning(|_| {
        Box::pin(async { Ok("https://github.com/agentty-xyz/agentty.git".to_string()) })
    });
    let mut review_request_client = MockReviewRequestClient::new();
    review_request_client
        .expect_detect_remote()
        .once()
        .returning(|_| Ok(github_remote()));
    review_request_client
        .expect_fetch_review_comment_snapshot()
        .once()
        .returning(|_, _| {
            Box::pin(async { Ok(review_comment_snapshot(&["reply-fails", "resolve-fails"])) })
        });
    review_request_client
        .expect_reply_to_thread()
        .withf(|_, _, thread_id, _| thread_id == "reply-fails")
        .once()
        .returning(|_, _, _, _| {
            Box::pin(async {
                Err(forge::ReviewRequestError::OperationFailed {
                    forge_kind: forge::ForgeKind::GitHub,
                    message: "reply rejected".to_string(),
                })
            })
        });
    review_request_client
        .expect_reply_to_thread()
        .withf(|_, _, thread_id, _| thread_id == "resolve-fails")
        .once()
        .returning(|_, _, _, _| Box::pin(async { Ok(()) }));
    review_request_client
        .expect_resolve_thread()
        .withf(|_, _, thread_id| thread_id == "resolve-fails")
        .once()
        .returning(|_, _, _| {
            Box::pin(async {
                Err(forge::ReviewRequestError::OperationFailed {
                    forge_kind: forge::ForgeKind::GitHub,
                    message: "resolve rejected".to_string(),
                })
            })
        });
    let (input, transcript) = resolution_test_input(
        db,
        git_client,
        review_request_client,
        vec![fixed_outcome("reply-fails"), fixed_outcome("resolve-fails")],
    )
    .await;

    // Act
    resolve_review_comments_after_push(&ReviewCommentSyncInput::from(&input)).await;

    // Assert
    assert_eq!(
        last_transcript_message(&transcript),
        "[Review Comments Warning] Replied to 1 of 2 review thread(s) and resolved 0 of 2 fixed \
         thread(s). The saved operation will retry after the next successful branch push."
    );
}

#[tokio::test]
async fn manual_push_retries_all_saved_replies_and_resolves_only_fixed() {
    // Arrange
    let db = linked_review_request_db().await;
    let mut git_client = push_git_client();
    git_client.expect_repo_url().times(2).returning(|_| {
        Box::pin(async { Ok("https://github.com/agentty-xyz/agentty.git".to_string()) })
    });
    expect_successful_push(&mut git_client);
    db.reviews()
        .prepare_session_review_comment_turn(
            "session-id",
            &["no-change".to_string(), "fixed".to_string()],
        )
        .await
        .expect("targets");
    let mut review_request_client = MockReviewRequestClient::new();
    review_request_client
        .expect_detect_remote()
        .once()
        .returning(|_| Ok(github_remote()));
    review_request_client
        .expect_fetch_review_comment_snapshot()
        .once()
        .returning(|_, _| Box::pin(async { Ok(review_comment_snapshot(&["no-change", "fixed"])) }));
    review_request_client
        .expect_reply_to_thread()
        .withf(|_, _, thread_id, body| {
            (thread_id == "no-change"
                && body
                    == "The current implementation is already safe.\n\n<!-- agentty review \
                        resolution:token-no-change -->")
                || (thread_id == "fixed"
                    && body == "Addressed fixed.\n\n<!-- agentty review resolution:token-fixed -->")
        })
        .times(2)
        .returning(|_, _, _, _| Box::pin(async { Ok(()) }));
    review_request_client
        .expect_resolve_thread()
        .withf(|_, _, thread_id| thread_id == "fixed")
        .once()
        .returning(|_, _, _| Box::pin(async { Ok(()) }));
    let (input, transcript) = resolution_test_input(
        db,
        git_client,
        review_request_client,
        vec![no_change_outcome("no-change"), fixed_outcome("fixed")],
    )
    .await;

    // Act
    let result = run_branch_publish_action(
        PublishBranchAction::Push,
        BranchPublishTaskContext {
            app_event_tx: input.app_event_tx,
            run_client: Arc::new(ag_worker::MockRunClient::new()),
            session_agent: model_fixture::codex_selection(),
            branch_operation_lock: Arc::new(tokio::sync::Mutex::new(())),
            session: BranchPublishTaskSession {
                base_branch: "main".to_string(),
                folder: input.folder,
                id: input.session_id,
                published_upstream_ref: Some(input.published_upstream_ref),
                review_request: Some(open_review_request("#42")),
                status: Status::Review,
            },
            session_update_versions: input.session_update_versions,
            transcript: input.transcript,
        },
        input.db.clone(),
        Arc::new(RealClock),
        input.git_client,
        input.review_request_client,
        Some("wt/session-id".to_string()),
    )
    .await;

    // Assert
    assert!(result.is_ok());
    let targets = input
        .db
        .reviews()
        .load_session_review_comment_targets("session-id")
        .await
        .expect("targets");
    assert_eq!(targets, Vec::<String>::new());
    assert_eq!(
        last_transcript_message(&transcript),
        "[Review Comments] Replied to 2 review thread(s) and resolved 1 fixed thread(s)."
    );
}

#[tokio::test]
async fn review_comment_resolution_reuses_matching_reply_before_retrying_resolution() {
    // Arrange
    let db = linked_review_request_db().await;
    let mut git_client = MockGitClient::new();
    git_client.expect_repo_url().once().returning(|_| {
        Box::pin(async { Ok("https://github.com/agentty-xyz/agentty.git".to_string()) })
    });
    let mut live_snapshot = review_comment_snapshot(&["fixed"]);
    live_snapshot.threads[0]
        .comments
        .push(forge::ReviewComment {
            author: "agentty".to_string(),
            authored_by_current_user: true,
            body: review_comment_reply_body("Addressed fixed.", "token-fixed"),
        });
    let mut review_request_client = MockReviewRequestClient::new();
    review_request_client
        .expect_detect_remote()
        .once()
        .returning(|_| Ok(github_remote()));
    review_request_client
        .expect_fetch_review_comment_snapshot()
        .once()
        .return_once(|_, _| Box::pin(async move { Ok(live_snapshot) }));
    review_request_client.expect_reply_to_thread().never();
    review_request_client
        .expect_resolve_thread()
        .withf(|_, _, thread_id| thread_id == "fixed")
        .once()
        .returning(|_, _, _| Box::pin(async { Ok(()) }));
    let (input, transcript) = resolution_test_input(
        db,
        git_client,
        review_request_client,
        vec![fixed_outcome("fixed")],
    )
    .await;
    input
        .db
        .reviews()
        .mark_session_review_comment_resolution_posting("session-id", "token-fixed")
        .await
        .expect("failed to persist posting state");

    // Act
    resolve_review_comments_after_push(&ReviewCommentSyncInput::from(&input)).await;

    // Assert
    assert_eq!(
        last_transcript_message(&transcript),
        "[Review Comments] Replied to 1 review thread(s) and resolved 1 fixed thread(s)."
    );
}

#[tokio::test]
async fn review_comment_resolution_does_not_trust_matching_reply_while_pending() {
    // Arrange
    let db = linked_review_request_db().await;
    let mut git_client = MockGitClient::new();
    git_client.expect_repo_url().once().returning(|_| {
        Box::pin(async { Ok("https://github.com/agentty-xyz/agentty.git".to_string()) })
    });
    let mut live_snapshot = review_comment_snapshot(&["fixed"]);
    live_snapshot.threads[0]
        .comments
        .push(forge::ReviewComment {
            author: "collaborator".to_string(),
            authored_by_current_user: false,
            body: review_comment_reply_body("Addressed fixed.", "token-fixed"),
        });
    let mut review_request_client = MockReviewRequestClient::new();
    review_request_client
        .expect_detect_remote()
        .once()
        .returning(|_| Ok(github_remote()));
    review_request_client
        .expect_fetch_review_comment_snapshot()
        .once()
        .return_once(|_, _| Box::pin(async move { Ok(live_snapshot) }));
    review_request_client
        .expect_reply_to_thread()
        .once()
        .returning(|_, _, _, _| Box::pin(async { Ok(()) }));
    review_request_client
        .expect_resolve_thread()
        .once()
        .returning(|_, _, _| Box::pin(async { Ok(()) }));
    let (input, transcript) = resolution_test_input(
        db,
        git_client,
        review_request_client,
        vec![fixed_outcome("fixed")],
    )
    .await;

    // Act
    resolve_review_comments_after_push(&ReviewCommentSyncInput::from(&input)).await;

    // Assert
    assert_eq!(
        last_transcript_message(&transcript),
        "[Review Comments] Replied to 1 review thread(s) and resolved 1 fixed thread(s)."
    );
}

#[tokio::test]
async fn review_comment_resolution_reports_disappeared_live_thread() {
    // Arrange
    let db = linked_review_request_db().await;
    let mut git_client = MockGitClient::new();
    git_client.expect_repo_url().once().returning(|_| {
        Box::pin(async { Ok("https://github.com/agentty-xyz/agentty.git".to_string()) })
    });
    let mut review_request_client = MockReviewRequestClient::new();
    review_request_client
        .expect_detect_remote()
        .once()
        .returning(|_| Ok(github_remote()));
    review_request_client
        .expect_fetch_review_comment_snapshot()
        .once()
        .returning(|_, _| Box::pin(async { Ok(forge::ReviewCommentSnapshot::default()) }));
    review_request_client.expect_reply_to_thread().never();
    review_request_client.expect_resolve_thread().never();
    let (input, transcript) = resolution_test_input(
        db,
        git_client,
        review_request_client,
        vec![fixed_outcome("missing")],
    )
    .await;

    // Act
    resolve_review_comments_after_push(&ReviewCommentSyncInput::from(&input)).await;

    // Assert
    assert_eq!(
        last_transcript_message(&transcript),
        "[Review Comments Warning] Replied to 0 of 1 review thread(s) and resolved 0 of 1 fixed \
         thread(s). The saved operation will retry after the next successful branch push."
    );
}

#[tokio::test]
async fn review_comment_resolution_reports_live_snapshot_failure() {
    // Arrange
    let db = linked_review_request_db().await;
    let mut git_client = MockGitClient::new();
    git_client.expect_repo_url().once().returning(|_| {
        Box::pin(async { Ok("https://github.com/agentty-xyz/agentty.git".to_string()) })
    });
    let mut review_request_client = MockReviewRequestClient::new();
    review_request_client
        .expect_detect_remote()
        .once()
        .returning(|_| Ok(github_remote()));
    review_request_client
        .expect_fetch_review_comment_snapshot()
        .once()
        .returning(|_, _| {
            Box::pin(async {
                Err(forge::ReviewRequestError::OperationFailed {
                    forge_kind: forge::ForgeKind::GitHub,
                    message: "snapshot unavailable".to_string(),
                })
            })
        });
    review_request_client.expect_reply_to_thread().never();
    review_request_client.expect_resolve_thread().never();
    let (input, transcript) = resolution_test_input(
        db,
        git_client,
        review_request_client,
        vec![fixed_outcome("fixed")],
    )
    .await;

    // Act
    resolve_review_comments_after_push(&ReviewCommentSyncInput::from(&input)).await;

    // Assert
    assert_eq!(
        last_transcript_message(&transcript),
        "[Review Comments Warning] Replied to 0 of 1 review thread(s) and resolved 0 of 1 fixed \
         thread(s). The saved operation will retry after the next successful branch push."
    );
}

#[tokio::test]
async fn review_comment_resolution_does_not_reply_to_concurrently_resolved_thread() {
    // Arrange
    let db = linked_review_request_db().await;
    let mut git_client = MockGitClient::new();
    git_client.expect_repo_url().once().returning(|_| {
        Box::pin(async { Ok("https://github.com/agentty-xyz/agentty.git".to_string()) })
    });
    let mut live_snapshot = review_comment_snapshot(&["fixed"]);
    live_snapshot.threads[0].is_resolved = true;
    let mut review_request_client = MockReviewRequestClient::new();
    review_request_client
        .expect_detect_remote()
        .once()
        .returning(|_| Ok(github_remote()));
    review_request_client
        .expect_fetch_review_comment_snapshot()
        .once()
        .return_once(|_, _| Box::pin(async move { Ok(live_snapshot) }));
    review_request_client.expect_reply_to_thread().never();
    review_request_client.expect_resolve_thread().never();
    let (input, transcript) = resolution_test_input(
        db,
        git_client,
        review_request_client,
        vec![fixed_outcome("fixed")],
    )
    .await;

    // Act
    resolve_review_comments_after_push(&ReviewCommentSyncInput::from(&input)).await;

    // Assert
    assert_eq!(
        last_transcript_message(&transcript),
        "[Review Comments Warning] Replied to 0 of 1 review thread(s) and resolved 1 of 1 fixed \
         thread(s). The saved operation will retry after the next successful branch push."
    );
}

#[tokio::test]
async fn review_comment_resolution_reports_repository_remote_failure() {
    // Arrange
    let db = linked_review_request_db().await;
    let mut git_client = MockGitClient::new();
    git_client.expect_repo_url().once().returning(|_| {
        Box::pin(async {
            Err(GitError::CommandFailed {
                command: "git remote get-url origin".to_string(),
                stderr: "missing remote".to_string(),
            })
        })
    });
    let (input, transcript) = resolution_test_input(
        db,
        git_client,
        MockReviewRequestClient::new(),
        vec![fixed_outcome("thread-1")],
    )
    .await;

    // Act
    resolve_review_comments_after_push(&ReviewCommentSyncInput::from(&input)).await;

    // Assert
    assert_eq!(
        last_transcript_message(&transcript),
        "[Review Comments Warning] Replied to 0 of 1 review thread(s) and resolved 0 of 1 fixed \
         thread(s). The saved operation will retry after the next successful branch push."
    );
}

#[tokio::test]
async fn review_comment_resolution_reports_remote_detection_failure() {
    // Arrange
    let db = linked_review_request_db().await;
    let mut git_client = MockGitClient::new();
    git_client
        .expect_repo_url()
        .once()
        .returning(|_| Box::pin(async { Ok("ssh://example.com/owner/repo.git".to_string()) }));
    let mut review_request_client = MockReviewRequestClient::new();
    review_request_client
        .expect_detect_remote()
        .once()
        .returning(|repo_url| Err(forge::ReviewRequestError::UnsupportedRemote { repo_url }));
    let (input, transcript) = resolution_test_input(
        db,
        git_client,
        review_request_client,
        vec![fixed_outcome("thread-1")],
    )
    .await;

    // Act
    resolve_review_comments_after_push(&ReviewCommentSyncInput::from(&input)).await;

    // Assert
    assert_eq!(
        last_transcript_message(&transcript),
        "[Review Comments Warning] Replied to 0 of 1 review thread(s) and resolved 0 of 1 fixed \
         thread(s). The saved operation will retry after the next successful branch push."
    );
}

#[tokio::test]
async fn review_comment_resolution_skips_sessions_without_open_linked_review() {
    // Arrange
    let db = AppRepositories::in_memory().await.expect("db should open");
    insert_session(&db).await;
    let mut git_client = MockGitClient::new();
    git_client.expect_repo_url().never();
    let (input, transcript) = resolution_test_input(
        db,
        git_client,
        MockReviewRequestClient::new(),
        vec![fixed_outcome("thread-1")],
    )
    .await;

    // Act
    resolve_review_comments_after_push(&ReviewCommentSyncInput::from(&input)).await;

    // Assert
    assert_eq!(
        last_transcript_message(&transcript),
        "[Review Comments Warning] Skipped 1 review thread update(s) because the session no \
         longer has an open linked review request. The saved operation will retry after the link \
         is restored and the branch is pushed again."
    );
}

#[tokio::test]
async fn review_comment_resolution_reports_operation_load_failure() {
    // Arrange
    let (db, pool) = AppRepositories::in_memory_with_pool()
        .await
        .expect("db should open");
    insert_session(&db).await;
    let mut git_client = MockGitClient::new();
    git_client.expect_repo_url().never();
    let (input, transcript) = resolution_test_input(
        db,
        git_client,
        MockReviewRequestClient::new(),
        vec![fixed_outcome("thread-1")],
    )
    .await;
    pool.close().await;

    // Act
    resolve_review_comments_after_push(&ReviewCommentSyncInput::from(&input)).await;

    // Assert
    assert_eq!(
        last_transcript_message(&transcript),
        "[Review Comments Warning] Could not load saved review-comment operations after the \
         branch push: attempted to acquire a connection on a closed pool"
    );
}

#[tokio::test]
async fn review_comment_resolution_reports_posting_progress_failure() {
    // Arrange
    let (db, pool) = AppRepositories::in_memory_with_pool()
        .await
        .expect("db should open");
    insert_session(&db).await;
    link_open_review_request(&db, "#42").await;
    let mut git_client = MockGitClient::new();
    git_client.expect_repo_url().once().returning(|_| {
        Box::pin(async { Ok("https://github.com/agentty-xyz/agentty.git".to_string()) })
    });
    let mut review_request_client = MockReviewRequestClient::new();
    review_request_client
        .expect_detect_remote()
        .once()
        .returning(|_| Ok(github_remote()));
    review_request_client
        .expect_fetch_review_comment_snapshot()
        .once()
        .return_once(move |_, _| {
            Box::pin(async move {
                pool.close().await;

                Ok(review_comment_snapshot(&["fixed"]))
            })
        });
    review_request_client.expect_reply_to_thread().never();
    review_request_client.expect_resolve_thread().never();
    let (input, transcript) = resolution_test_input(
        db,
        git_client,
        review_request_client,
        vec![fixed_outcome("fixed")],
    )
    .await;

    // Act
    resolve_review_comments_after_push(&ReviewCommentSyncInput::from(&input)).await;

    // Assert
    assert_eq!(
        last_transcript_message(&transcript),
        "[Review Comments Warning] Replied to 0 of 1 review thread(s) and resolved 0 of 1 fixed \
         thread(s). The saved operation will retry after the next successful branch push."
    );
}

#[tokio::test]
async fn review_comment_resolution_counts_replied_thread_resolved_during_retry() {
    // Arrange
    let (db, pool) = AppRepositories::in_memory_with_pool()
        .await
        .expect("db should open");
    insert_session(&db).await;
    link_open_review_request(&db, "#42").await;
    let mut git_client = MockGitClient::new();
    git_client.expect_repo_url().once().returning(|_| {
        Box::pin(async { Ok("https://github.com/agentty-xyz/agentty.git".to_string()) })
    });
    let mut live_snapshot = review_comment_snapshot(&["fixed"]);
    live_snapshot.threads[0].is_resolved = true;
    live_snapshot.threads[0]
        .comments
        .push(forge::ReviewComment {
            author: "agentty".to_string(),
            authored_by_current_user: true,
            body: review_comment_reply_body("Addressed fixed.", "token-fixed"),
        });
    let mut review_request_client = MockReviewRequestClient::new();
    review_request_client
        .expect_detect_remote()
        .once()
        .returning(|_| Ok(github_remote()));
    review_request_client
        .expect_fetch_review_comment_snapshot()
        .once()
        .return_once(move |_, _| {
            Box::pin(async move {
                pool.close().await;

                Ok(live_snapshot)
            })
        });
    review_request_client.expect_reply_to_thread().never();
    review_request_client.expect_resolve_thread().never();
    let (input, transcript) = resolution_test_input(
        db,
        git_client,
        review_request_client,
        vec![fixed_outcome("fixed")],
    )
    .await;
    input
        .db
        .reviews()
        .mark_session_review_comment_resolution_posting("session-id", "token-fixed")
        .await
        .expect("failed to persist posting state");

    // Act
    resolve_review_comments_after_push(&ReviewCommentSyncInput::from(&input)).await;

    // Assert
    assert_eq!(
        last_transcript_message(&transcript),
        "[Review Comments] Replied to 1 review thread(s) and resolved 1 fixed thread(s)."
    );
}

#[tokio::test]
async fn review_comment_resolution_reports_link_load_failure() {
    // Arrange
    let (db, pool) = AppRepositories::in_memory_with_pool()
        .await
        .expect("db should open");
    insert_session(&db).await;
    db.reviews()
        .update_session_review_request("session-id", Some(open_review_request("#42")))
        .await
        .expect("failed to link review request");
    persist_resolution_test_operations(&db, vec![fixed_outcome("thread-1")], Some("commit-1"))
        .await;
    let mut git_client = MockGitClient::new();
    git_client
        .expect_get_ref_ahead_behind()
        .once()
        .return_once(move |_, _, _| {
            Box::pin(async move {
                pool.close().await;

                Ok((0, 0))
            })
        });
    git_client.expect_repo_url().never();
    let (input, transcript) =
        persisted_resolution_test_input(db, git_client, MockReviewRequestClient::new());

    // Act
    resolve_review_comments_after_push(&ReviewCommentSyncInput::from(&input)).await;

    // Assert
    assert_eq!(
        last_transcript_message(&transcript),
        "[Review Comments Warning] Replied to 0 of 1 review thread(s) and resolved 0 of 1 fixed \
         thread(s). The saved operation will retry after the next successful branch push."
    );
}

#[tokio::test]
async fn review_comment_resolution_rejects_operations_for_an_old_review_request() {
    // Arrange
    let db = linked_review_request_db().await;
    let mut git_client = MockGitClient::new();
    git_client.expect_repo_url().never();
    let (input, transcript) = resolution_test_input(
        db.clone(),
        git_client,
        MockReviewRequestClient::new(),
        vec![fixed_outcome("thread-1")],
    )
    .await;
    db.reviews()
        .update_session_review_request("session-id", Some(open_review_request("#43")))
        .await
        .expect("failed to replace linked review request");

    // Act
    resolve_review_comments_after_push(&ReviewCommentSyncInput::from(&input)).await;
    let operations = db
        .reviews()
        .load_session_review_comment_resolutions("session-id")
        .await
        .expect("failed to load retained review operation");

    // Assert
    assert_eq!(operations.len(), 1);
    assert_eq!(
        last_transcript_message(&transcript),
        "[Review Comments Warning] Skipped 1 review thread update(s) because the session no \
         longer has an open linked review request. The saved operation will retry after the link \
         is restored and the branch is pushed again."
    );
}

#[tokio::test]
async fn review_comment_resolution_retains_fix_commit_removed_by_rebase() {
    // Arrange
    let db = linked_review_request_db().await;
    let mut git_client = MockGitClient::new();
    git_client.expect_repo_url().never();
    let (input, transcript) = resolution_test_input_with_commit_reachability(
        db.clone(),
        git_client,
        MockReviewRequestClient::new(),
        vec![fixed_outcome("thread-1")],
        TestCommitComparison::Rewritten,
    )
    .await;

    // Act
    resolve_review_comments_after_push(&ReviewCommentSyncInput::from(&input)).await;
    let operations = db
        .reviews()
        .load_session_review_comment_resolutions("session-id")
        .await
        .expect("failed to load discarded review operation");

    // Assert
    assert_eq!(operations.len(), 1);
    assert_eq!(
        last_transcript_message(&transcript),
        "[Review Comments Warning] Retained 1 saved review thread update(s) because the pushed \
         branch tip no longer exactly matches the reported fix commit. Continue the session to \
         re-evaluate them."
    );
}

#[tokio::test]
async fn review_comment_resolution_retains_unbound_operation_for_fresh_retry() {
    // Arrange
    let db = linked_review_request_db().await;
    let mut git_client = MockGitClient::new();
    git_client.expect_get_ref_ahead_behind().never();
    git_client.expect_repo_url().never();
    let (input, transcript) = resolution_test_input_with_commit_reachability(
        db.clone(),
        git_client,
        MockReviewRequestClient::new(),
        vec![fixed_outcome("thread-1")],
        TestCommitComparison::Unbound,
    )
    .await;

    // Act
    resolve_review_comments_after_push(&ReviewCommentSyncInput::from(&input)).await;
    let operations = db
        .reviews()
        .load_session_review_comment_resolutions("session-id")
        .await
        .expect("failed to load retained review operation");

    // Assert
    assert_eq!(operations.len(), 1);
    assert!(operations[0].commit_hash.is_none());
    assert_eq!(
        last_transcript_message(&transcript),
        "[Review Comments Warning] Kept 1 saved review thread update(s) pending because Agentty \
         could not finish binding them to the committed revision. Reopen those comments and run a \
         fresh agent turn to retry."
    );
}

#[tokio::test]
async fn review_comment_resolution_retries_when_commit_check_fails() {
    // Arrange
    let db = linked_review_request_db().await;
    let mut git_client = MockGitClient::new();
    git_client.expect_repo_url().never();
    let (input, transcript) = resolution_test_input_with_commit_reachability(
        db.clone(),
        git_client,
        MockReviewRequestClient::new(),
        vec![fixed_outcome("thread-1")],
        TestCommitComparison::Error,
    )
    .await;

    // Act
    resolve_review_comments_after_push(&ReviewCommentSyncInput::from(&input)).await;
    let operations = db
        .reviews()
        .load_session_review_comment_resolutions("session-id")
        .await
        .expect("failed to load retained review operation");

    // Assert
    assert_eq!(operations.len(), 1);
    assert_eq!(
        last_transcript_message(&transcript),
        "[Review Comments Warning] Could not verify saved review-comment commits after the branch \
         push: commit lookup failed. The saved operations will retry after the next successful \
         push."
    );
}

/// Builds one detached-push input for direct review-resolution tests.
fn push_git_client() -> MockGitClient {
    let mut git_client = MockGitClient::new();
    git_client
        .expect_in_progress_operation()
        .once()
        .returning(|_| Box::pin(async { Ok(None) }));
    git_client
        .expect_detect_git_info()
        .once()
        .returning(|_| Box::pin(async { Some(session_branch("session-id")) }));

    git_client
}

fn expect_successful_push(git_client: &mut MockGitClient) {
    crate::test_support::expect_session_common_dir(git_client);
    git_client
        .expect_push_session_branch()
        .once()
        .returning(|_, _, _, _, _| {
            Box::pin(async {
                Ok(ag_git::SessionBranchPush::Pushed {
                    outcome: BranchPushOutcome {
                        updated: true,
                        upstream_reference: "origin/wt/session-id".into(),
                    },
                    commit: "1234567890abcdef1234567890abcdef12345678".to_string(),
                })
            })
        });
}

async fn push_start_input(
    db: AppRepositories,
    git_client: MockGitClient,
) -> PublishedBranchAutoPushStartInput {
    PublishedBranchAutoPushStartInput {
        app_event_tx: mpsc::unbounded_channel().0,
        branch_operation_guard: Arc::new(tokio::sync::Mutex::new(())).lock_owned().await,
        clock: Arc::new(RealClock),
        db,
        folder: PathBuf::from("/tmp/project"),
        git_client: Arc::new(git_client),
        run_client: Arc::new(ag_worker::MockRunClient::new()),
        published_upstream_ref: "origin/wt/session-id".into(),
        review_request_client: Arc::new(MockReviewRequestClient::new()),
        review_request_commit_message: None,
        session_agent: model_fixture::codex_selection(),
        session_id: "session-id".into(),
        session_update_versions: Arc::default(),
        transcript: Arc::new(Mutex::new(SessionTranscript::default())),
    }
}

/// Builds one detached-push input for direct review-resolution tests.
async fn resolution_test_input(
    db: AppRepositories,
    git_client: MockGitClient,
    review_request_client: MockReviewRequestClient,
    outcomes: Vec<ReviewCommentOutcome>,
) -> (PublishedBranchAutoPushInput, Arc<Mutex<SessionTranscript>>) {
    resolution_test_input_with_commit_reachability(
        db,
        git_client,
        review_request_client,
        outcomes,
        TestCommitComparison::Matching,
    )
    .await
}

/// Builds one resolution input with a deterministic commit comparison.
async fn resolution_test_input_with_commit_reachability(
    db: AppRepositories,
    mut git_client: MockGitClient,
    review_request_client: MockReviewRequestClient,
    outcomes: Vec<ReviewCommentOutcome>,
    commit_comparison: TestCommitComparison,
) -> (PublishedBranchAutoPushInput, Arc<Mutex<SessionTranscript>>) {
    if !matches!(commit_comparison, TestCommitComparison::Unbound) {
        git_client
            .expect_get_ref_ahead_behind()
            .returning(move |_, left_ref, right_ref| {
                assert_eq!(left_ref, "HEAD");
                assert_eq!(right_ref, "commit-1");

                Box::pin(async move {
                    match commit_comparison {
                        TestCommitComparison::Error => {
                            Err(GitError::OutputParse("commit lookup failed".to_string()))
                        }
                        TestCommitComparison::Matching => Ok((0, 0)),
                        TestCommitComparison::Rewritten => Ok((1, 1)),
                        TestCommitComparison::Unbound => unreachable!(),
                    }
                })
            });
    }
    let commit_hash =
        (!matches!(commit_comparison, TestCommitComparison::Unbound)).then_some("commit-1");
    persist_resolution_test_operations(&db, outcomes, commit_hash).await;

    persisted_resolution_test_input(db, git_client, review_request_client)
}

/// Persists deterministic review operations for direct resolution tests.
async fn persist_resolution_test_operations(
    db: &AppRepositories,
    outcomes: Vec<ReviewCommentOutcome>,
    commit_hash: Option<&str>,
) {
    let resolutions = outcomes
        .into_iter()
        .map(
            |outcome| crate::infra::db::NewSessionReviewCommentResolution {
                commit_hash: commit_hash.map(str::to_string),
                reply: outcome.reply,
                reply_token: format!("token-{}", outcome.thread_id),
                resolution: match outcome.resolution {
                    ReviewCommentResolution::Fixed => "fixed",
                    ReviewCommentResolution::NoChangeNeeded => "no_change_needed",
                }
                .to_string(),
                review_request_display_id: "#42".to_string(),
                thread_id: outcome.thread_id,
            },
        )
        .collect::<Vec<_>>();
    db.reviews()
        .insert_session_review_comment_resolutions("session-id", &resolutions)
        .await
        .expect("failed to persist review-comment resolutions");
}

/// Builds one resolution input after its durable operations are present.
///
/// Enables the `log` fallback so warning fields on failure paths render.
fn persisted_resolution_test_input(
    db: AppRepositories,
    git_client: MockGitClient,
    review_request_client: MockReviewRequestClient,
) -> (PublishedBranchAutoPushInput, Arc<Mutex<SessionTranscript>>) {
    enable_tracing_log_fallback();
    let transcript = Arc::new(Mutex::new(SessionTranscript::default()));
    let input = PublishedBranchAutoPushInput {
        app_event_tx: mpsc::unbounded_channel().0,
        db,
        folder: PathBuf::from("/tmp/project"),
        git_client: Arc::new(git_client),
        published_upstream_ref: "origin/wt/session-id".to_string(),
        review_request_client: Arc::new(review_request_client),
        review_request_metadata_sync: None,
        session_id: "session-id".into(),
        session_update_versions: Arc::default(),
        sync_operation_id: "sync-id".to_string(),
        transcript: Arc::clone(&transcript),
    };

    (input, transcript)
}

/// Builds one detached-push input for direct metadata-sync tests.
///
/// Enables the `log` fallback so warning fields on failure paths render.
fn metadata_sync_test_input(
    db: AppRepositories,
    mut git_client: MockGitClient,
) -> (PublishedBranchAutoPushInput, Arc<Mutex<SessionTranscript>>) {
    enable_tracing_log_fallback();
    crate::test_support::expect_session_common_dir(&mut git_client);
    git_client
        .expect_fetch_remote_branch_commits()
        .returning(|_, _, _, _| Box::pin(async { Ok(("1".repeat(40), "2".repeat(40))) }));
    git_client
        .expect_committed_diff()
        .returning(|_, _, _| Box::pin(async { Ok("cumulative change".to_string()) }));
    let transcript = Arc::new(Mutex::new(SessionTranscript::default()));
    let input = PublishedBranchAutoPushInput {
        app_event_tx: mpsc::unbounded_channel().0,
        db,
        folder: PathBuf::from("/tmp/project"),
        git_client: Arc::new(git_client),
        published_upstream_ref: "origin/wt/session-id".to_string(),
        review_request_client: Arc::new(MockReviewRequestClient::new()),
        review_request_metadata_sync: None,
        session_id: "session-id".into(),
        session_update_versions: Arc::default(),
        sync_operation_id: "sync-id".to_string(),
        transcript: Arc::clone(&transcript),
    };

    (input, transcript)
}

/// Builds metadata-sync dependencies with deterministic provider mocks.
fn metadata_sync_input(
    commit_message: Option<&str>,
    review_request_client: MockReviewRequestClient,
) -> ReviewRequestMetadataSyncInput {
    ReviewRequestMetadataSyncInput {
        clock: Arc::new(crate::infra::clock::RealClock),
        commit_message: commit_message.map(str::to_string),
        evaluation: ReviewRequestMetadataEvaluationInput {
            run_client: Arc::new(ag_worker::MockRunClient::new()),
            session_agent: model_fixture::codex_selection(),
        },
        review_request_client: Arc::new(review_request_client),
    }
}

/// Builds one fixed outcome accepted by the post-turn allowlist.
fn fixed_outcome(thread_id: &str) -> ReviewCommentOutcome {
    ReviewCommentOutcome {
        reply: format!("Addressed {thread_id}."),
        resolution: ag_protocol::ReviewCommentResolution::Fixed,
        thread_id: thread_id.to_string(),
    }
}

/// Builds one no-change outcome that receives a reply but remains open.
fn no_change_outcome(thread_id: &str) -> ReviewCommentOutcome {
    ReviewCommentOutcome {
        reply: "The current implementation is already safe.".to_string(),
        resolution: ag_protocol::ReviewCommentResolution::NoChangeNeeded,
        thread_id: thread_id.to_string(),
    }
}

/// Builds one live unresolved forge snapshot for outcome-application
/// tests.
fn review_comment_snapshot(thread_ids: &[&str]) -> forge::ReviewCommentSnapshot {
    forge::ReviewCommentSnapshot {
        pr_level_comments: Vec::new(),
        threads: thread_ids
            .iter()
            .map(|thread_id| ReviewCommentThread {
                anchor_side: ReviewCommentAnchorSide::New,
                comments: Vec::new(),
                id: (*thread_id).to_string(),
                is_outdated: Some(false),
                is_resolved: false,
                line: Some(1),
                path: "src/lib.rs".to_string(),
                start_line: None,
            })
            .collect(),
    }
}

/// Inserts one session linked to an open GitHub pull request.
async fn linked_review_request_db() -> AppRepositories {
    let db = AppRepositories::in_memory().await.expect("db should open");
    insert_session(&db).await;
    db.sessions()
        .record_session_published_push(
            "session-id",
            "origin/wt/session-id",
            "1111111111111111111111111111111111111111",
        )
        .await
        .expect("published branch");
    link_open_review_request(&db, "#42").await;

    db
}

/// Links one open review request to the resolution-test session.
async fn link_open_review_request(db: &AppRepositories, display_id: &str) {
    db.reviews()
        .update_session_review_request("session-id", Some(open_review_request(display_id)))
        .await
        .expect("failed to link review request");
}

/// Builds one open linked review request fixture.
fn open_review_request(display_id: &str) -> ReviewRequest {
    ReviewRequest {
        last_refreshed_at: 100,
        summary: forge::ReviewRequestSummary {
            display_id: display_id.to_string(),
            forge_kind: forge::ForgeKind::GitHub,
            source_branch: "wt/session-id".to_string(),
            state: ReviewRequestState::Open,
            status_summary: None,
            target_branch: "main".to_string(),
            title: "Review title".to_string(),
            web_url: format!(
                "https://github.com/agentty-xyz/agentty/pull/{}",
                display_id.trim_start_matches('#')
            ),
        },
    }
}

/// Inserts the session row required by review and transcript stores.
async fn insert_session(db: &AppRepositories) {
    let project_id = db
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("failed to insert project");
    db.sessions()
        .insert_session(
            "session-id",
            "gemini-3.8-flash",
            "main",
            "Review",
            project_id,
        )
        .await
        .expect("failed to insert session");
}

/// Returns one GitHub remote used by the forge mock.
fn github_remote() -> forge::ForgeRemote {
    forge::ForgeRemote {
        command_working_directory: None,
        forge_kind: forge::ForgeKind::GitHub,
        host: "github.com".to_string(),
        namespace: "agentty-xyz".to_string(),
        project: "agentty".to_string(),
        repo_url: "https://github.com/agentty-xyz/agentty.git".to_string(),
        web_url: "https://github.com/agentty-xyz/agentty".to_string(),
    }
}

/// Reads the latest live transcript message.
fn last_transcript_message(transcript: &Arc<Mutex<SessionTranscript>>) -> String {
    transcript
        .lock()
        .expect("transcript lock")
        .messages()
        .last()
        .expect("workflow notice")
        .content
        .trim()
        .to_string()
}
