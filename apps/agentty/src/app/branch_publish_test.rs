//! Session branch push, push guards, auth guidance, and review request
//! publication unit tests.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ag_forge as forge;
use ag_git::{self as git, BranchPushOutcome, SessionBranchPush, SessionPushExpectation};
use ag_session::test_support as model_fixture;
use ag_telemetry::{Span, TraceContextExt as _};

use super::super::session;
use super::{
    BranchPublishTaskFailure, BranchPublishTaskSession, BranchPublishTaskSuccess,
    ReviewRequestCreationInfo, branch_push_success_message, branch_review_request_creation_info,
    create_or_refresh_review_request, detected_forge_kind_from_git_push_error,
    existing_review_request_display_id, git_push_authentication_message,
    is_git_push_authentication_error, load_review_request_create_input, publish_pull_request,
    push_session_branch, push_session_branch_to_remote, review_request_created_notice,
    review_request_publish_outcome, review_request_queued_label, review_request_remote,
};
use crate::app::review_request::ReviewRequestGenerator;
use crate::domain::session::{PublishBranchAction, ReviewRequest, Status};
use crate::domain::session_message::SessionTranscript;
use crate::infra::db::AppRepositories;
use crate::test_support::telemetry::{assert_span_attributes, capture_spans, finished_span};
use crate::test_support::{FixedClock, record_test_origin};

#[test]
fn a_plain_branch_push_completes_no_review_request() {
    // Arrange
    let pushed = Ok(BranchPublishTaskSuccess::Pushed {
        branch_name: "wt/session-1".to_string(),
        review_request_creation: None,
        upstream_reference: "origin/wt/session-1".to_string(),
    });

    // Act
    let outcome = review_request_publish_outcome(&pushed);

    // Assert
    assert_eq!(
        outcome,
        Err("Review-request publishing completed without a review request".to_string())
    );
}

#[test]
fn a_published_review_request_completes_its_publish_action() {
    // Arrange
    let published = Ok(BranchPublishTaskSuccess::PullRequestPublished {
        branch_name: "wt/session-1".to_string(),
        review_request: published_review_request(),
        upstream_reference: "origin/wt/session-1".to_string(),
    });

    // Act
    let outcome = review_request_publish_outcome(&published);

    // Assert
    assert_eq!(outcome, Ok(()));
}

#[tokio::test]
async fn manual_review_request_refresh_reconciles_both_forges_and_propagates_failures() {
    // Arrange
    for (forge_kind, outcome) in [
        (forge::ForgeKind::GitHub, "linked"),
        (forge::ForgeKind::GitLab, "discovered"),
        (forge::ForgeKind::GitHub, "concurrent"),
        (forge::ForgeKind::GitLab, "generation"),
        (forge::ForgeKind::GitHub, "missing_commit"),
        (forge::ForgeKind::GitLab, "head_error"),
        (forge::ForgeKind::GitHub, "metadata_error"),
    ] {
        let db = review_session_database().await;
        db.sessions()
            .record_session_published_push(
                "session-id",
                "origin/review/topic",
                "1111111111111111111111111111111111111111",
            )
            .await
            .expect("published branch");
        let summary = forge::ReviewRequestSummary {
            display_id: "42".into(),
            forge_kind,
            source_branch: "review/topic".into(),
            state: forge::ReviewRequestState::Open,
            status_summary: None,
            target_branch: "main".into(),
            title: "Stable title".into(),
            web_url: "https://example.com/review/42".into(),
        };
        let session = BranchPublishTaskSession {
            base_branch: "review/custom-parent".into(),
            folder: PathBuf::from("project"),
            id: "session-id".into(),
            published_upstream_ref: Some("origin/review/topic".into()),
            review_request: (outcome != "discovered").then(|| ReviewRequest {
                last_refreshed_at: 0,
                summary: summary.clone(),
            }),
            status: Status::Review,
        };
        let git_client: Arc<dyn git::GitClient> = Arc::new(refresh_git_client(outcome));
        let client = refresh_forge_client(forge_kind, outcome, summary);
        let run_client = refresh_run_client(outcome);
        let remote = forge::detect_remote(match forge_kind {
            forge::ForgeKind::GitHub => "https://github.com/org/repo.git",
            forge::ForgeKind::GitLab => "https://gitlab.com/org/repo.git",
        })
        .expect("remote");
        let transcript = Mutex::new(SessionTranscript::default());
        let generator = ReviewRequestGenerator {
            db: &db,
            folder: &session.folder,
            git_client: &git_client,
            run_client: &run_client,
            session_agent: model_fixture::codex_selection(),
            session_id: "session-id",
            transcript: &transcript,
        };
        let clock: Arc<dyn crate::infra::clock::Clock> = Arc::new(FixedClock::unix_epoch());

        // Act
        let result = create_or_refresh_review_request(
            &session,
            &clock,
            Arc::new(client),
            &generator,
            remote,
            "review/topic".into(),
            Some("42".into()),
        )
        .await;

        // Assert
        if matches!(outcome, "linked" | "discovered") {
            assert_eq!(result.expect("refresh").summary.title, "Stable title");
        } else {
            assert!(result.is_err(), "{outcome}");
            assert!(
                db.reviews()
                    .load_session_review_request("session-id")
                    .await
                    .expect("review row")
                    .is_none()
            );
        }
    }
}

fn refresh_git_client(outcome: &'static str) -> git::MockGitClient {
    let mut git_client = git_client_with_common_dir();
    git_client
        .expect_head_commit_message()
        .once()
        .returning(move |_| {
            Box::pin(async move {
                match outcome {
                    "missing_commit" => Ok(None),
                    "head_error" => Err(git::GitError::CommandFailed {
                        command: "git log".into(),
                        stderr: "head unavailable".into(),
                    }),
                    _ => Ok(Some("Commit title\n\nCommit details".into())),
                }
            })
        });
    if !matches!(outcome, "missing_commit" | "head_error" | "metadata_error") {
        expect_published_commit_diff(&mut git_client, "release", "review/topic");
    }

    git_client
}

fn expect_published_commit_diff(
    client: &mut git::MockGitClient,
    base_branch: &'static str,
    source_branch: &'static str,
) {
    client
        .expect_fetch_remote_branch_commits()
        .once()
        .withf(move |common_dir, url, base, source| {
            common_dir == &PathBuf::from("/tmp/project/.git")
                && url == crate::test_support::TEST_ORIGIN
                && base == base_branch
                && source == source_branch
        })
        .returning(|_, _, _, _| Box::pin(async { Ok(("1".repeat(40), "2".repeat(40))) }));
    client
        .expect_committed_diff()
        .once()
        .withf(|_, base, source| base == &"1".repeat(40) && source == &"2".repeat(40))
        .returning(|_, _, _| Box::pin(async { Ok("cumulative change".into()) }));
}

fn refresh_forge_client(
    forge_kind: forge::ForgeKind,
    outcome: &'static str,
    summary: forge::ReviewRequestSummary,
) -> forge::MockReviewRequestClient {
    let mut client = forge::MockReviewRequestClient::new();
    let mut refreshed = summary.clone();
    refreshed.target_branch = "release".into();
    client
        .expect_refresh_review_request()
        .once()
        .return_once(move |_, _| Box::pin(async move { Ok(refreshed) }));
    if !matches!(outcome, "missing_commit" | "head_error") {
        client
            .expect_review_request_metadata()
            .once()
            .returning(move |_, _| {
                Box::pin(async move {
                    if outcome == "metadata_error" {
                        return Err(forge::ReviewRequestError::OperationFailed {
                            forge_kind,
                            message: "read failed".into(),
                        });
                    }
                    Ok(forge::ReviewRequestMetadata {
                        title: "Stable title".into(),
                        body: "- [ ] Keep user note #42\n\nCo-Authored-By: Agentty\nText below \
                               legacy footer"
                            .into(),
                    })
                })
            });
    }
    if matches!(outcome, "linked" | "discovered" | "concurrent") {
        client
            .expect_sync_review_request_metadata()
            .once()
            .withf(|_, _, input| {
                let body = input.body.as_ref().expect("body update");
                let title = input.title.as_ref().expect("title update");
                body.current.contains("Co-Authored-By: Agentty")
                    && !body.desired.contains("Co-Authored-By: Agentty")
                    && body.desired.ends_with("Text below legacy footer")
                    && title.current == "Stable title"
                    && title.desired == "Stable title"
            })
            .return_once(move |_, _, _| {
                Box::pin(async move {
                    if outcome == "concurrent" {
                        return Err(forge::ReviewRequestError::OperationFailed {
                            forge_kind,
                            message: "remote body changed concurrently".into(),
                        });
                    }
                    Ok(summary)
                })
            });
    }
    client
}

fn refresh_run_client(outcome: &'static str) -> ag_worker::MockRunClient {
    let mut run_client = ag_worker::MockRunClient::new();
    if !matches!(outcome, "missing_commit" | "head_error" | "metadata_error") {
        run_client.expect_submit().once().returning(move |_| {
            if outcome == "generation" {
                return Err(ag_contracts::OneShotError::new("provider unavailable"));
            }
            Ok(ag_contracts::OneShotSubmission { response: ag_protocol::AgentResponse::plain(serde_json::json!({
                "title": "Cosmetic change", "is_title_change_significant": false,
                "description": "## Why?\nClearer reviews.\n\n## What?\nUpdate descriptions.\n\n## Impact?\nPreserved context.\n\n- [ ] Keep user note #42\nText below legacy footer",
            }).to_string()), usage: ag_contracts::TurnUsage::default() })
        });
    }

    run_client
}

#[tokio::test]
async fn review_request_creation_propagates_generation_and_commit_failures() {
    // Arrange
    for failure in ["head", "missing", "empty", "generation", "diff", "fetch"] {
        let db = review_session_database().await;
        db.sessions()
            .record_session_published_push(
                "session-id",
                "origin/review/topic",
                "1111111111111111111111111111111111111111",
            )
            .await
            .expect("published branch");
        let session = BranchPublishTaskSession {
            base_branch: "main".into(),
            folder: PathBuf::from("project"),
            id: "session-id".into(),
            published_upstream_ref: None,
            review_request: None,
            status: Status::Review,
        };
        let mut git_client = git_client_with_common_dir();
        git_client
            .expect_head_commit_message()
            .once()
            .returning(move |_| {
                Box::pin(async move {
                    match failure {
                        "head" => Err(git::GitError::CommandFailed {
                            command: "git log".into(),
                            stderr: "unavailable".into(),
                        }),
                        "missing" => Ok(None),
                        "empty" => Ok(Some("\n".into())),
                        _ => Ok(Some("Commit title\n\nRaw commit body".into())),
                    }
                })
            });
        if matches!(failure, "generation" | "diff" | "fetch") {
            git_client
                .expect_fetch_remote_branch_commits()
                .once()
                .returning(move |_, _, _, _| {
                    Box::pin(async move {
                        if failure == "fetch" {
                            return Err(git::GitError::OutputParse(
                                "published commits unavailable".into(),
                            ));
                        }
                        Ok(("1".repeat(40), "2".repeat(40)))
                    })
                });
        }
        if matches!(failure, "generation" | "diff") {
            git_client
                .expect_committed_diff()
                .once()
                .returning(move |_, _, _| {
                    Box::pin(async move {
                        if failure == "diff" {
                            return Err(git::GitError::CommandFailed {
                                command: "git diff".into(),
                                stderr: "unavailable".into(),
                            });
                        }
                        Ok("cumulative change".into())
                    })
                });
        }
        let git_client: Arc<dyn git::GitClient> = Arc::new(git_client);
        let mut run_client = ag_worker::MockRunClient::new();
        if failure == "generation" {
            run_client
                .expect_submit()
                .once()
                .returning(|_| Err(ag_contracts::OneShotError::new("provider failed")));
        }
        let transcript = Mutex::new(SessionTranscript::default());
        let generator = ReviewRequestGenerator {
            db: &db,
            folder: &session.folder,
            git_client: &git_client,
            run_client: &run_client,
            session_agent: model_fixture::codex_selection(),
            session_id: "session-id",
            transcript: &transcript,
        };

        // Act
        let result =
            load_review_request_create_input(&session, &generator, "review/topic".into()).await;

        // Assert
        assert!(
            result.is_err(),
            "{failure} must not publish a raw commit body"
        );
    }
}

#[test]
fn review_request_queued_label_describes_waiting_without_loading_punctuation() {
    // Arrange, Act
    let label = review_request_queued_label();

    // Assert
    assert_eq!(label, "review request — publish after this turn");
}

/// Expects the pre-push lookup of a new review request's target branch.
fn expect_review_target_lookup(
    mock_git_client: &mut git::MockGitClient,
    base_branch: &'static str,
    is_published: bool,
) {
    mock_git_client
        .expect_remote_branch_exists()
        .once()
        .withf(move |_, _, branch| branch == base_branch)
        .returning(move |_, _, _| Box::pin(async move { Ok(is_published) }));
}

fn expect_safe_session_branch_push(mock_git_client: &mut git::MockGitClient, session_id: &str) {
    let expected_branch = session::session_branch(session_id);
    mock_git_client
        .expect_in_progress_operation()
        .once()
        .returning(|_| Box::pin(async { Ok(None) }));
    mock_git_client
        .expect_detect_git_info()
        .once()
        .returning(move |_| {
            let expected_branch = expected_branch.clone();

            Box::pin(async move { Some(expected_branch) })
        });
}

/// Creates the persisted review session used by branch publication tests.
async fn review_session_database() -> AppRepositories {
    review_session_database_with_pool().await.0
}

/// Creates the persisted review session and returns the pool used to inject
/// persistence failures.
async fn review_session_database_with_pool() -> (AppRepositories, sqlx::SqlitePool) {
    let (database, pool) = AppRepositories::in_memory_with_pool()
        .await
        .expect("db should open");
    let project_id = database
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("failed to insert project");
    database
        .sessions()
        .insert_session(
            "session-id",
            model_fixture::CODEX_MODEL_ID,
            "main",
            "Review",
            project_id,
        )
        .await
        .expect("failed to insert session");
    record_test_origin(&database, "session-id").await;

    (database, pool)
}

async fn push_session_branch_to_remote_with_mock(
    mock_git_client: git::MockGitClient,
) -> Result<BranchPushOutcome, BranchPublishTaskFailure> {
    let database = review_session_database().await;

    push_session_branch_to_remote(
        &database,
        PathBuf::from("/tmp/session-worktree"),
        Arc::new(mock_git_client),
        PublishBranchAction::Push,
        "session-id",
        None,
        Some("origin/wt/session-id"),
    )
    .await
}

#[tokio::test]
async fn review_request_remote_resolves_the_recorded_remote() {
    // Arrange
    let session_folder = PathBuf::from("/tmp/session-worktree");
    let branch_publish_session = BranchPublishTaskSession {
        base_branch: "main".to_string(),
        folder: session_folder.clone(),
        id: "session-id".into(),
        published_upstream_ref: None,
        review_request: None,
        status: Status::Review,
    };
    let database = crate::test_support::database_with_session(
        "session-id",
        Some(git::RemoteAddresses {
            fetch_url: "https://gitlab.com/agentty-xyz/agentty.git".to_string(),
            push_urls: vec!["https://gitlab.com/agentty-xyz/agentty.git".to_string()],
        }),
    )
    .await;
    let mut mock_review_request_client = forge::MockReviewRequestClient::new();
    mock_review_request_client
        .expect_detect_remote()
        .once()
        .withf(|repo_url| repo_url == "https://gitlab.com/agentty-xyz/agentty")
        .returning(|_| {
            Ok(forge::ForgeRemote {
                forge_kind: forge::ForgeKind::GitLab,
                host: "gitlab.com".to_string(),
                namespace: "agentty-xyz".to_string(),
                project: "agentty".to_string(),
                repo_url: "https://gitlab.com/agentty-xyz/agentty.git".to_string(),
                web_url: "https://gitlab.com/agentty-xyz/agentty".to_string(),
            })
        });

    // Act
    let remote = review_request_remote(
        &branch_publish_session,
        &database,
        &mock_review_request_client,
    )
    .await
    .expect("remote should resolve");

    // Assert
    assert_eq!(remote.forge_kind, forge::ForgeKind::GitLab);
}

#[tokio::test]
async fn review_request_remote_reports_repository_and_forge_detection_failures() {
    // Arrange
    for (failure, expected_message) in [
        (
            "repo_url",
            "Failed to resolve repository remote for review request: Publishing is unavailable \
             for this session: it started before",
        ),
        ("detect", "forge rejected remote"),
    ] {
        let branch_publish_session = BranchPublishTaskSession {
            base_branch: "main".to_string(),
            folder: PathBuf::from("/tmp/session-worktree"),
            id: "session-id".into(),
            published_upstream_ref: None,
            review_request: None,
            status: Status::Review,
        };
        let database = crate::test_support::database_with_session(
            "session-id",
            (failure == "detect").then(crate::test_support::test_origin),
        )
        .await;
        let mut mock_review_request_client = forge::MockReviewRequestClient::new();
        mock_review_request_client
            .expect_detect_remote()
            .times(usize::from(failure == "detect"))
            .returning(|_| {
                Err(forge::ReviewRequestError::OperationFailed {
                    forge_kind: forge::ForgeKind::GitHub,
                    message: "forge rejected remote".into(),
                })
            });

        // Act
        let result = review_request_remote(
            &branch_publish_session,
            &database,
            &mock_review_request_client,
        )
        .await;

        // Assert
        let failure_popup = result.expect_err("remote resolution should fail");
        assert_eq!(failure_popup.title, "Review request publish failed");
        assert!(
            failure_popup.message.contains(expected_message),
            "{failure}: {}",
            failure_popup.message
        );
    }
}

#[tokio::test]
async fn review_request_creation_info_is_absent_when_the_session_recorded_no_remote() {
    // Arrange
    let branch_publish_session = BranchPublishTaskSession {
        base_branch: "main".to_string(),
        folder: PathBuf::from("/tmp/session-worktree"),
        id: "session-id".into(),
        published_upstream_ref: None,
        review_request: None,
        status: Status::Review,
    };
    let database = crate::test_support::database_with_session("session-id", None).await;

    // Act
    let creation_info =
        branch_review_request_creation_info(&branch_publish_session, &database, "wt/session-id")
            .await;

    // Assert
    assert_eq!(creation_info, None);
}

#[tokio::test]
async fn review_request_forge_and_persistence_failures_abort_publication() {
    // Arrange
    for failure in ["refresh", "create", "persist"] {
        let (database, pool) = review_session_database_with_pool().await;
        database
            .sessions()
            .record_session_published_push(
                "session-id",
                "origin/review/topic",
                "1111111111111111111111111111111111111111",
            )
            .await
            .expect("published branch");
        if failure == "persist" {
            sqlx::query("DROP TABLE session_review_request")
                .execute(&pool)
                .await
                .expect("drop review-request table");
        }
        let branch_publish_session = BranchPublishTaskSession {
            base_branch: "main".into(),
            folder: PathBuf::from("/tmp/session-worktree"),
            id: "session-id".into(),
            published_upstream_ref: Some("origin/review/topic".into()),
            review_request: (failure == "refresh").then(published_review_request),
            status: Status::Review,
        };
        let existing_display_id = (failure == "refresh").then(|| "#42".to_string());
        let mock_review_request_client = failing_publication_forge_client(failure);
        let mut mock_git_client = git_client_with_common_dir();
        let mut run_client = ag_worker::MockRunClient::new();
        if matches!(failure, "create" | "persist") {
            mock_git_client
                .expect_head_commit_message()
                .once()
                .returning(|_| Box::pin(async { Ok(Some("Publish changes".to_string())) }));
            expect_published_commit_diff(&mut mock_git_client, "main", "review/topic");
            run_client = publication_run_client();
        }
        let git_client: Arc<dyn git::GitClient> = Arc::new(mock_git_client);
        let transcript = Mutex::new(SessionTranscript::default());
        let generator = ReviewRequestGenerator {
            db: &database,
            folder: &branch_publish_session.folder,
            git_client: &git_client,
            run_client: &run_client,
            session_agent: model_fixture::codex_selection(),
            session_id: "session-id",
            transcript: &transcript,
        };
        let clock: Arc<dyn crate::infra::clock::Clock> = Arc::new(FixedClock::unix_epoch());
        let remote =
            forge::detect_remote("https://github.com/agentty-xyz/agentty.git").expect("remote");

        // Act
        let result = create_or_refresh_review_request(
            &branch_publish_session,
            &clock,
            Arc::new(mock_review_request_client),
            &generator,
            remote,
            "review/topic".into(),
            existing_display_id,
        )
        .await;

        // Assert
        let failure_popup = result.expect_err("publication should fail");
        assert_eq!(failure_popup.title, "Review request publish failed");
        if failure == "persist" {
            assert!(
                failure_popup
                    .message
                    .contains("could not persist the linked review request"),
                "{}",
                failure_popup.message
            );
        } else {
            assert!(
                failure_popup.message.contains("forge unavailable"),
                "{failure}: {}",
                failure_popup.message
            );
        }
    }
}

#[tokio::test]
async fn push_session_branch_to_remote_persists_upstream_reference() {
    // Arrange
    let database = review_session_database().await;
    let session_folder = PathBuf::from("/tmp/session-worktree");
    let expected_session_folder = session_folder.clone();
    let mut mock_git_client = git_client_with_common_dir();
    mock_git_client
        .expect_remote_branch_exists()
        .once()
        .withf(|common_dir, url, _| {
            common_dir == &PathBuf::from("/tmp/project/.git")
                && url == crate::test_support::TEST_ORIGIN
        })
        .returning(|_, _, _| Box::pin(async { Ok(false) }));
    expect_safe_session_branch_push(&mut mock_git_client, "session-id");
    mock_git_client
        .expect_push_session_branch()
        .once()
        .withf(
            move |folder, common_dir, _, remote_branch_name, expectation| {
                folder == &expected_session_folder
                    && common_dir == &PathBuf::from("/tmp/project/.git")
                    && remote_branch_name == "wt/session-id"
                    && *expectation == ag_git::SessionPushExpectation::Absent
            },
        )
        .returning(|_, _, _, _, _| {
            Box::pin(async {
                Ok(ag_git::SessionBranchPush::Pushed {
                    outcome: ag_git::BranchPushOutcome {
                        updated: true,
                        upstream_reference: "origin/wt/session-id".to_string(),
                    },
                    commit: "1234567890abcdef1234567890abcdef12345678".to_string(),
                })
            })
        });

    // Act
    let upstream_reference = push_session_branch_to_remote(
        &database,
        session_folder,
        Arc::new(mock_git_client),
        PublishBranchAction::Push,
        "session-id",
        Some("wt/session-id"),
        None,
    )
    .await
    .expect("branch push should succeed");
    let persisted_session = database
        .sessions()
        .load_sessions()
        .await
        .expect("failed to load sessions")
        .into_iter()
        .find(|session| session.id == "session-id")
        .expect("missing session row");

    // Assert
    assert!(upstream_reference.updated);
    assert_eq!(
        upstream_reference.upstream_reference,
        "origin/wt/session-id"
    );
    assert_eq!(
        persisted_session.published_upstream_ref.as_deref(),
        Some("origin/wt/session-id")
    );
}

#[tokio::test]
async fn a_branch_published_to_another_remote_is_not_pushed_to_origin() {
    // Arrange
    let database = review_session_database().await;
    let mut mock_git_client = git::MockGitClient::new();
    expect_safe_session_branch_push(&mut mock_git_client, "session-id");
    mock_git_client.expect_push_session_branch().times(0);

    // Act
    let result = push_session_branch_to_remote(
        &database,
        PathBuf::from("/tmp/session-worktree"),
        Arc::new(mock_git_client),
        PublishBranchAction::Push,
        "session-id",
        None,
        Some("fork/wt/session-id"),
    )
    .await;

    // Assert
    let failure = result.expect_err("another remote is not pushed to");
    assert!(failure.is_blocked);
    assert!(failure.message.contains("published to `fork`"));
}

#[tokio::test]
async fn a_push_stops_before_sending_when_the_sessions_repository_cannot_be_found() {
    // Arrange
    let database = review_session_database().await;
    let mut mock_git_client = git::MockGitClient::new();
    expect_safe_session_branch_push(&mut mock_git_client, "session-id");
    mock_git_client
        .expect_repository_common_dir()
        .once()
        .returning(|_| {
            Box::pin(async { Err(git::GitError::OutputParse("not a repository".to_string())) })
        });
    mock_git_client.expect_remote_branch_exists().times(0);
    mock_git_client.expect_push_session_branch().times(0);

    // Act
    let result = push_session_branch_to_remote(
        &database,
        PathBuf::from("/tmp/session-worktree"),
        Arc::new(mock_git_client),
        PublishBranchAction::Push,
        "session-id",
        None,
        None,
    )
    .await;

    // Assert
    let failure = result.expect_err("a missing repository should stop the push");
    assert!(
        failure
            .message
            .contains("could not find the session's repository"),
        "{}",
        failure.message
    );
}

#[tokio::test]
async fn publish_pull_request_returns_pushed_upstream_and_persists_review_request() {
    // Arrange
    let (_provider_guard, exporter) = capture_spans().await;
    let workflow = Span::root("session.publish", Vec::new());
    let workflow_id = workflow.context().span().span_context().span_id();
    let database = review_session_database().await;
    let branch_publish_session = BranchPublishTaskSession {
        base_branch: "review/parent".to_string(),
        folder: PathBuf::from("/tmp/session-worktree"),
        id: "session-id".into(),
        published_upstream_ref: Some("origin/review/topic".to_string()),
        review_request: None,
        status: Status::Review,
    };
    let mut expected_review_request = published_review_request();
    expected_review_request.summary.target_branch = "review/parent".into();
    let mut mock_git_client = git_client_with_common_dir();
    expect_review_target_lookup(&mut mock_git_client, "review/parent", true);
    expect_review_topic_push(&mut mock_git_client);
    mock_git_client
        .expect_head_commit_message()
        .once()
        .returning(|_| Box::pin(async { Ok(Some("Publish changes".to_string())) }));
    expect_published_commit_diff(&mut mock_git_client, "review/parent", "review/topic");
    let run_client = publication_run_client();
    let mock_review_request_client =
        creating_publication_forge_client(expected_review_request.summary.clone());

    // Act
    let git_client: Arc<dyn git::GitClient> = Arc::new(mock_git_client);
    let transcript = Mutex::new(SessionTranscript::default());
    let result = workflow
        .scope(publish_pull_request(
            &branch_publish_session,
            Arc::new(FixedClock::unix_epoch()),
            Arc::new(mock_review_request_client),
            &ReviewRequestGenerator {
                db: &database,
                folder: &branch_publish_session.folder,
                git_client: &git_client,
                run_client: &run_client,
                session_agent: model_fixture::codex_selection(),
                session_id: "session-id",
                transcript: &transcript,
            },
            Some("review/topic"),
        ))
        .await
        .expect("review request should publish");

    // Assert
    assert_span_attributes(
        &finished_span(&exporter, "branch.push", workflow_id),
        "completed",
        &[],
    );
    assert_span_attributes(
        &finished_span(&exporter, "review_request.publish", workflow_id),
        "completed",
        &[],
    );
    assert_eq!(
        result,
        BranchPublishTaskSuccess::PullRequestPublished {
            branch_name: "review/topic".to_string(),
            review_request: expected_review_request.clone(),
            upstream_reference: "origin/review/topic".to_string(),
        }
    );
    let persisted_review_request = database
        .reviews()
        .load_session_review_request("session-id")
        .await
        .expect("review request should load")
        .expect("review request should be persisted");
    assert_eq!(persisted_review_request.display_id, "#42");
    assert_eq!(persisted_review_request.last_refreshed_at, 0);
    assert_eq!(
        persisted_review_request.web_url,
        expected_review_request.summary.web_url
    );
}

/// Verifies review-request publication to the default session branch stops
/// before pushing when the session branch is mid-rebase.
#[tokio::test]
async fn publish_pull_request_to_default_branch_blocks_while_rebase_is_in_progress() {
    // Arrange
    let database = review_session_database().await;
    let branch_publish_session = BranchPublishTaskSession {
        base_branch: "main".to_string(),
        folder: PathBuf::from("/tmp/session-worktree"),
        id: "session-id".into(),
        published_upstream_ref: None,
        review_request: None,
        status: Status::Review,
    };
    let mut mock_git_client = git_client_with_common_dir();
    expect_review_target_lookup(&mut mock_git_client, "main", true);
    mock_git_client
        .expect_in_progress_operation()
        .once()
        .returning(|_| Box::pin(async { Ok(Some(git::InProgressGitOperation::Rebase)) }));
    mock_git_client.expect_push_session_branch().times(0);
    let git_client: Arc<dyn git::GitClient> = Arc::new(mock_git_client);
    let run_client = ag_worker::MockRunClient::new();
    let transcript = Mutex::new(SessionTranscript::default());

    // Act
    let result = publish_pull_request(
        &branch_publish_session,
        Arc::new(FixedClock::unix_epoch()),
        Arc::new(review_request_lookup_forge_client(
            &session::session_branch("session-id"),
            None,
        )),
        &ReviewRequestGenerator {
            db: &database,
            folder: &branch_publish_session.folder,
            git_client: &git_client,
            run_client: &run_client,
            session_agent: model_fixture::codex_selection(),
            session_id: "session-id",
            transcript: &transcript,
        },
        None,
    )
    .await;

    // Assert
    let failure = result.expect_err("publication should be blocked");
    assert!(failure.is_blocked);
    assert_eq!(failure.title, "Review request publish blocked");
    assert!(failure.message.contains("rebase is in progress"));
}

/// Verifies a new review request stops before pushing when its target, the
/// session base branch, no longer exists on the remote.
#[tokio::test]
async fn publish_pull_request_blocks_before_push_when_base_branch_is_not_on_remote() {
    // Arrange
    let database = review_session_database().await;
    let branch_publish_session = BranchPublishTaskSession {
        base_branch: "fix/merged-parent".to_string(),
        folder: PathBuf::from("/tmp/session-worktree"),
        id: "session-id".into(),
        published_upstream_ref: Some("origin/review/topic".to_string()),
        review_request: None,
        status: Status::Review,
    };
    let mut mock_git_client = git_client_with_common_dir();
    expect_review_target_lookup(&mut mock_git_client, "fix/merged-parent", false);
    mock_git_client.expect_in_progress_operation().times(0);
    mock_git_client.expect_push_session_branch().times(0);
    let git_client: Arc<dyn git::GitClient> = Arc::new(mock_git_client);
    let run_client = ag_worker::MockRunClient::new();
    let transcript = Mutex::new(SessionTranscript::default());

    // Act
    let result = publish_pull_request(
        &branch_publish_session,
        Arc::new(FixedClock::unix_epoch()),
        Arc::new(review_request_lookup_forge_client("review/topic", None)),
        &ReviewRequestGenerator {
            db: &database,
            folder: &branch_publish_session.folder,
            git_client: &git_client,
            run_client: &run_client,
            session_agent: model_fixture::codex_selection(),
            session_id: "session-id",
            transcript: &transcript,
        },
        Some("review/topic"),
    )
    .await;

    // Assert
    let failure = result.expect_err("publication should be blocked");
    assert!(failure.is_blocked);
    assert_eq!(failure.title, "Review request publish blocked");
    assert_eq!(
        failure.message,
        "Base branch `fix/merged-parent` does not exist on the remote, so a review request cannot \
         target it. It may be local-only, or deleted after it merged. Push `fix/merged-parent`, \
         then publish the review request again."
    );
}

/// Verifies an unlinked open review request for the session branch is linked
/// and refreshed against its own target, even after the session base branch
/// was deleted from the remote.
#[tokio::test]
async fn publish_pull_request_links_existing_review_request_without_base_branch_lookup() {
    // Arrange
    let database = review_session_database().await;
    let branch_publish_session = BranchPublishTaskSession {
        base_branch: "fix/merged-parent".to_string(),
        folder: PathBuf::from("/tmp/session-worktree"),
        id: "session-id".into(),
        published_upstream_ref: Some("origin/review/topic".to_string()),
        review_request: None,
        status: Status::Review,
    };
    let summary = forge::ReviewRequestSummary {
        display_id: "42".into(),
        forge_kind: forge::ForgeKind::GitHub,
        source_branch: "review/topic".into(),
        state: forge::ReviewRequestState::Open,
        status_summary: None,
        target_branch: "main".into(),
        title: "Stable title".into(),
        web_url: "https://example.com/review/42".into(),
    };
    let mut mock_git_client = refresh_git_client("linked");
    mock_git_client.expect_remote_branch_exists().times(0);
    expect_review_topic_push(&mut mock_git_client);
    let git_client: Arc<dyn git::GitClient> = Arc::new(mock_git_client);
    let mut mock_review_request_client =
        refresh_forge_client(forge::ForgeKind::GitHub, "linked", summary.clone());
    expect_review_request_lookup(
        &mut mock_review_request_client,
        "review/topic",
        Some(summary),
    );
    let run_client = refresh_run_client("linked");
    let transcript = Mutex::new(SessionTranscript::default());

    // Act
    let result = publish_pull_request(
        &branch_publish_session,
        Arc::new(FixedClock::unix_epoch()),
        Arc::new(mock_review_request_client),
        &ReviewRequestGenerator {
            db: &database,
            folder: &branch_publish_session.folder,
            git_client: &git_client,
            run_client: &run_client,
            session_agent: model_fixture::codex_selection(),
            session_id: "session-id",
            transcript: &transcript,
        },
        Some("review/topic"),
    )
    .await;

    // Assert
    assert!(matches!(
        result.expect("existing review request should be linked"),
        BranchPublishTaskSuccess::PullRequestPublished { review_request, .. }
            if review_request.summary.display_id == "42"
    ));
    let persisted_review_request = database
        .reviews()
        .load_session_review_request("session-id")
        .await
        .expect("review request should load")
        .expect("review request should be persisted");
    assert_eq!(persisted_review_request.display_id, "42");
}

/// Verifies the pre-push lookup reuses a linked review request without a
/// forge query and reports forge lookup failures.
#[tokio::test]
async fn existing_review_request_lookup_prefers_linked_request_and_reports_failures() {
    // Arrange
    let mut linked_session = BranchPublishTaskSession {
        base_branch: "main".into(),
        folder: PathBuf::from("/tmp/session-worktree"),
        id: "session-id".into(),
        published_upstream_ref: None,
        review_request: Some(published_review_request()),
        status: Status::Review,
    };
    let mut linked_client = forge::MockReviewRequestClient::new();
    linked_client.expect_find_by_source_branch().times(0);
    let mut failing_client = forge::MockReviewRequestClient::new();
    failing_client
        .expect_find_by_source_branch()
        .once()
        .returning(|_, _| Box::pin(async { Err(forge_unavailable()) }));
    let remote =
        forge::detect_remote("https://github.com/agentty-xyz/agentty.git").expect("remote");

    // Act
    let linked = existing_review_request_display_id(
        &linked_session,
        &linked_client,
        remote.clone(),
        "review/topic",
    )
    .await;
    linked_session.review_request = None;
    let failed = existing_review_request_display_id(
        &linked_session,
        &failing_client,
        remote,
        "review/topic",
    )
    .await;

    // Assert
    assert_eq!(linked.expect("linked lookup"), Some("#42".to_string()));
    let failure = failed.expect_err("forge lookup should fail");
    assert_eq!(failure.title, "Review request publish failed");
    assert!(
        failure.message.contains("forge unavailable"),
        "{}",
        failure.message
    );
}

/// Expects the session push to the `review/topic` remote branch.
fn expect_review_topic_push(mock_git_client: &mut git::MockGitClient) {
    expect_safe_session_branch_push(mock_git_client, "session-id");
    mock_git_client
        .expect_push_session_branch()
        .once()
        .withf(|_, _, _, branch, _| branch == "review/topic")
        .returning(|_, _, _, _, _| {
            Box::pin(async {
                Ok(ag_git::SessionBranchPush::Pushed {
                    outcome: BranchPushOutcome {
                        updated: true,
                        upstream_reference: "origin/review/topic".to_string(),
                    },
                    commit: "1234567890abcdef1234567890abcdef12345678".to_string(),
                })
            })
        });
}

/// Expects forge remote detection and the pre-push review-request lookup for
/// `source_branch`, answering it with `found`.
fn expect_review_request_lookup(
    mock_review_request_client: &mut forge::MockReviewRequestClient,
    source_branch: &str,
    found: Option<forge::ReviewRequestSummary>,
) {
    let source_branch = source_branch.to_string();
    mock_review_request_client
        .expect_detect_remote()
        .once()
        .returning(|repo_url| forge::detect_remote(&repo_url));
    mock_review_request_client
        .expect_find_by_source_branch()
        .once()
        .withf(move |_, branch| *branch == source_branch)
        .return_once(move |_, _| Box::pin(async move { Ok(found) }));
}

/// Builds a forge client that only answers the pre-push review-request lookup.
fn review_request_lookup_forge_client(
    source_branch: &str,
    found: Option<forge::ReviewRequestSummary>,
) -> forge::MockReviewRequestClient {
    let mut mock_review_request_client = forge::MockReviewRequestClient::new();
    expect_review_request_lookup(&mut mock_review_request_client, source_branch, found);

    mock_review_request_client
}

/// Builds the forge failure returned by failing review-request operations.
fn forge_unavailable() -> forge::ReviewRequestError {
    forge::ReviewRequestError::OperationFailed {
        forge_kind: forge::ForgeKind::GitHub,
        message: "forge unavailable".into(),
    }
}

/// Builds a forge client that finds no existing review request and creates
/// `summary` from the generated `review/topic` publication.
fn creating_publication_forge_client(
    summary: forge::ReviewRequestSummary,
) -> forge::MockReviewRequestClient {
    let mut mock_review_request_client = review_request_lookup_forge_client("review/topic", None);
    mock_review_request_client
        .expect_create_review_request()
        .once()
        .withf(|_, input| {
            input.source_branch == "review/topic"
                && input.target_branch == "review/parent"
                && input.title == "Publish changes"
                && input
                    .body
                    .as_ref()
                    .is_some_and(|body| body.starts_with("## Why?"))
        })
        .return_once(move |_, _| Box::pin(async move { Ok(summary) }));

    mock_review_request_client
}

/// Builds a forge client whose refresh or creation step fails for one
/// `failure` case; `persist` creates successfully.
fn failing_publication_forge_client(failure: &'static str) -> forge::MockReviewRequestClient {
    let summary = published_review_request().summary;
    let mut client = forge::MockReviewRequestClient::new();
    client
        .expect_refresh_review_request()
        .times(usize::from(failure == "refresh"))
        .returning(move |_, _| Box::pin(async move { Err(forge_unavailable()) }));
    client
        .expect_create_review_request()
        .times(usize::from(matches!(failure, "create" | "persist")))
        .returning(move |_, _| {
            let summary = summary.clone();

            Box::pin(async move {
                if failure == "create" {
                    return Err(forge_unavailable());
                }

                Ok(summary)
            })
        });

    client
}

fn published_review_request() -> ReviewRequest {
    ReviewRequest {
        last_refreshed_at: 0,
        summary: forge::ReviewRequestSummary {
            display_id: "#42".to_string(),
            forge_kind: forge::ForgeKind::GitHub,
            source_branch: "review/topic".to_string(),
            state: forge::ReviewRequestState::Open,
            status_summary: None,
            target_branch: "main".to_string(),
            title: "Publish changes".to_string(),
            web_url: "https://github.com/agentty-xyz/agentty/pull/42".to_string(),
        },
    }
}

fn publication_run_client() -> ag_worker::MockRunClient {
    let mut run_client = ag_worker::MockRunClient::new();
    run_client.expect_submit().once().returning(|request| {
        assert!(request.prompt.contains("cumulative change"));
        Ok(ag_contracts::OneShotSubmission {
            response: ag_protocol::AgentResponse::plain(r###"{"title":"Publish changes","description":"## Why?\nFix publication.\n\n## What?\nGenerate review descriptions.\n\n## Impact?\nReviewers receive structured context.","is_title_change_significant":false}"###),
            usage: ag_contracts::TurnUsage::default(),
        })
    });

    run_client
}

/// Describes one auth-guidance parsing scenario for `branch_push_failure`.
struct AuthGuidanceCase {
    error: &'static str,
    expected_cli_guidance: Option<&'static str>,
    name: &'static str,
}

/// Verifies branch-push auth guidance uses detected forge hints when the
/// error text includes a recognizable host.
#[test]
fn branch_push_failure_uses_detected_forge_guidance() {
    // Arrange
    let error = "git push failed: could not read username for \
                 'https://github.com/openai/agentty': terminal prompts disabled";

    // Act
    let failure = branch_push_failure(PublishBranchAction::Push, error);

    // Assert
    assert_eq!(failure.title, "Branch push blocked");
    assert!(failure.message.contains("gh auth login"));
    assert!(failure.message.contains("push the branch again"));
}

/// Verifies auth guidance handles additional git push error formats
/// without regressing forge detection or fallback messaging.
#[test]
fn branch_push_failure_handles_multiple_auth_error_formats() {
    // Arrange
    let cases = vec![
            AuthGuidanceCase {
                name: "mixed-case https url",
                error: "Git push failed: fatal: could not read Username for 'HTTPS://GitHub.com/OpenAI/agentty': terminal prompts disabled",
                expected_cli_guidance: Some("gh auth login"),
            },
            AuthGuidanceCase {
                name: "password prompt without scheme",
                error: "Git push failed: fatal: could not read Password for 'github.com/OpenAI/agentty': terminal prompts disabled",
                expected_cli_guidance: Some("gh auth login"),
            },
            AuthGuidanceCase {
                name: "github url with port and subpath",
                error: "Git push failed: fatal: could not read Username for 'https://user@github.com:443/openai/agentty/path': terminal prompts disabled",
                expected_cli_guidance: Some("gh auth login"),
            },
            AuthGuidanceCase {
                name: "gitlab host uses glab guidance",
                error: "Git push failed: fatal: could not read Username for 'https://gitlab.com/openai/agentty': terminal prompts disabled",
                expected_cli_guidance: Some("glab auth login"),
            },
            AuthGuidanceCase {
                name: "self-hosted gitlab token uses glab guidance",
                error: "Git push failed: authentication failed while contacting gitlab.company.org for review branch",
                expected_cli_guidance: Some("glab auth login"),
            },
            AuthGuidanceCase {
                name: "remote push rejection with gh hint uses gh guidance",
                error: "error: failed to push some refs to origin: permission denied; run gh auth login",
                expected_cli_guidance: Some("gh auth login"),
            },
            AuthGuidanceCase {
                name: "remote push rejection with glab hint uses glab guidance",
                error: "remote rejected push: access denied, run glab auth login",
                expected_cli_guidance: Some("glab auth login"),
            },
            AuthGuidanceCase {
                name: "empty prompt host falls back to generic guidance",
                error: "Git push failed: fatal: could not read Username for '': terminal prompts disabled",
                expected_cli_guidance: None,
            },
            AuthGuidanceCase {
                name: "github subdomain is not the github host",
                error: "Git push failed: fatal: could not read Username for 'https://ssh.github.com:443/openai/agentty': terminal prompts disabled",
                expected_cli_guidance: None,
            },
            AuthGuidanceCase {
                name: "non-forge host falls back to generic guidance",
                error: "Git push failed: fatal: could not read Username for 'https://example.com/openai/agentty': terminal prompts disabled",
                expected_cli_guidance: None,
            },
        ];

    // Act
    for case in cases {
        let failure = branch_push_failure(PublishBranchAction::Push, case.error);

        // Assert
        assert_eq!(failure.title, "Branch push blocked", "case: {}", case.name);
        assert!(
            failure.message.contains("push the branch again"),
            "case: {}",
            case.name
        );
        if let Some(expected_cli_guidance) = case.expected_cli_guidance {
            assert!(
                failure.message.contains(expected_cli_guidance),
                "case: {}",
                case.name
            );
        } else {
            assert!(
                !failure.message.contains("gh auth login"),
                "case: {}",
                case.name
            );
            assert!(
                !failure.message.contains("glab auth login"),
                "case: {}",
                case.name
            );
            assert!(
                failure.message.contains("PAT/SSH key or credential helper"),
                "case: {}",
                case.name
            );
        }
    }
}

#[test]
fn branch_push_success_message_uses_gitlab_merge_request_copy() {
    // Arrange
    let review_request_creation = ReviewRequestCreationInfo {
        forge_kind: forge::ForgeKind::GitLab,
        web_url: Some("https://gitlab.com/agentty-xyz/agentty/-/merge_requests/new".to_string()),
    };

    let manual_review_request_creation = ReviewRequestCreationInfo {
        forge_kind: forge::ForgeKind::GitLab,
        web_url: None,
    };

    // Act
    let message = branch_push_success_message("wt/session-1", Some(&review_request_creation));
    let manual_message =
        branch_push_success_message("wt/session-1", Some(&manual_review_request_creation));

    // Assert
    assert!(message.contains("create the merge request"));
    assert!(message.contains("gitlab.com/agentty-xyz/agentty/-/merge_requests/new"));
    assert_eq!(
        manual_message,
        "Pushed session branch `wt/session-1`.\n\nCreate the merge request manually from your \
         forge UI."
    );
}

#[test]
fn review_request_created_notice_uses_gitlab_short_name() {
    // Arrange
    let review_request = ReviewRequest {
        last_refreshed_at: 42,
        summary: forge::ReviewRequestSummary {
            display_id: "!24".to_string(),
            forge_kind: forge::ForgeKind::GitLab,
            source_branch: "wt/session-1".to_string(),
            state: forge::ReviewRequestState::Open,
            status_summary: Some("Draft".to_string()),
            target_branch: "main".to_string(),
            title: "Add GitLab support".to_string(),
            web_url: "https://gitlab.com/agentty-xyz/agentty/-/merge_requests/24".to_string(),
        },
    };

    // Act
    let notice = review_request_created_notice(&review_request);

    // Assert
    assert_eq!(
            notice,
            "\n[Review Request] Created MR \
             https://gitlab.com/agentty-xyz/agentty/-/merge_requests/24\n"
        );
}

#[tokio::test]
async fn push_blocks_when_custom_remote_branch_already_exists() {
    // Arrange
    let database = AppRepositories::in_memory().await.expect("db should open");
    let project_id = database
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("failed to insert project");
    database
        .sessions()
        .insert_session(
            "session-id",
            model_fixture::CODEX_MODEL_ID,
            "main",
            "Review",
            project_id,
        )
        .await
        .expect("failed to insert session");
    record_test_origin(&database, "session-id").await;
    let session_folder = PathBuf::from("/tmp/session-worktree");
    let mut mock_git_client = git_client_with_common_dir();
    expect_safe_session_branch_push(&mut mock_git_client, "session-id");
    mock_git_client
        .expect_remote_branch_exists()
        .once()
        .returning(|_, _, _| Box::pin(async { Ok(true) }));

    // Act
    let result = push_session_branch_to_remote(
        &database,
        session_folder,
        Arc::new(mock_git_client),
        PublishBranchAction::Push,
        "session-id",
        Some("feature/existing"),
        None,
    )
    .await;

    // Assert
    let failure = result.expect_err("push should be blocked");
    assert_eq!(failure.title, "Branch push blocked");
    assert!(failure.message.contains("already exists"));
}

#[tokio::test]
async fn push_to_a_branch_without_a_recorded_commit_expects_nothing_recorded() {
    // Arrange
    let database = AppRepositories::in_memory().await.expect("db should open");
    let project_id = database
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("failed to insert project");
    database
        .sessions()
        .insert_session(
            "session-id",
            model_fixture::CODEX_MODEL_ID,
            "main",
            "Review",
            project_id,
        )
        .await
        .expect("failed to insert session");
    record_test_origin(&database, "session-id").await;
    let session_folder = PathBuf::from("/tmp/session-worktree");
    let expected_folder = session_folder.clone();
    let mut mock_git_client = git_client_with_common_dir();
    expect_safe_session_branch_push(&mut mock_git_client, "session-id");
    mock_git_client
        .expect_push_session_branch()
        .once()
        .withf(move |folder, _, _, branch, expectation| {
            folder == &expected_folder
                && branch == "feature/existing"
                && *expectation == SessionPushExpectation::Unknown
        })
        .returning(|_, _, _, _, _| {
            Box::pin(async {
                Ok(ag_git::SessionBranchPush::Pushed {
                    outcome: BranchPushOutcome {
                        updated: true,
                        upstream_reference: "origin/feature/existing".to_string(),
                    },
                    commit: "1234567890abcdef1234567890abcdef12345678".to_string(),
                })
            })
        });

    // Act
    let result = push_session_branch_to_remote(
        &database,
        session_folder,
        Arc::new(mock_git_client),
        PublishBranchAction::Push,
        "session-id",
        Some("feature/existing"),
        Some("origin/feature/existing"),
    )
    .await;

    // Assert
    let upstream = result.expect("push should succeed");
    assert_eq!(upstream.upstream_reference, "origin/feature/existing");
}

#[tokio::test]
async fn first_push_of_the_default_session_branch_expects_nothing_recorded() {
    // Arrange
    let database = AppRepositories::in_memory().await.expect("db should open");
    let project_id = database
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("failed to insert project");
    database
        .sessions()
        .insert_session(
            "session-id",
            model_fixture::CODEX_MODEL_ID,
            "main",
            "Review",
            project_id,
        )
        .await
        .expect("failed to insert session");
    record_test_origin(&database, "session-id").await;
    let session_folder = PathBuf::from("/tmp/session-worktree");
    let expected_folder = session_folder.clone();
    let expected_branch = session::session_branch("session-id");
    let expected_upstream = format!("origin/{expected_branch}");
    let expected_upstream_assertion = expected_upstream.clone();
    let mut mock_git_client = git_client_with_common_dir();
    expect_safe_session_branch_push(&mut mock_git_client, "session-id");
    mock_git_client
        .expect_push_session_branch()
        .once()
        .withf(move |folder, _, _, branch, expectation| {
            folder == &expected_folder
                && branch == &expected_branch
                && *expectation == SessionPushExpectation::Unknown
        })
        .returning(move |_, _, _, _, _| {
            let expected_upstream = expected_upstream.clone();

            Box::pin(async move {
                Ok(ag_git::SessionBranchPush::Pushed {
                    outcome: BranchPushOutcome {
                        updated: true,

                        upstream_reference: expected_upstream,
                    },
                    commit: "1234567890abcdef1234567890abcdef12345678".to_string(),
                })
            })
        });

    // Act
    let result = push_session_branch_to_remote(
        &database,
        session_folder,
        Arc::new(mock_git_client),
        PublishBranchAction::Push,
        "session-id",
        None,
        None,
    )
    .await;

    // Assert
    let upstream = result.expect("push should succeed");
    assert_eq!(upstream.upstream_reference, expected_upstream_assertion);
}

#[tokio::test]
async fn push_blocks_while_session_branch_rebase_is_in_progress() {
    // Arrange
    let database = AppRepositories::in_memory().await.expect("db should open");
    let project_id = database
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("failed to insert project");
    database
        .sessions()
        .insert_session(
            "session-id",
            model_fixture::CODEX_MODEL_ID,
            "main",
            "Review",
            project_id,
        )
        .await
        .expect("failed to insert session");
    record_test_origin(&database, "session-id").await;
    let session_folder = PathBuf::from("/tmp/session-worktree");
    let mut mock_git_client = git_client_with_common_dir();
    mock_git_client
        .expect_in_progress_operation()
        .once()
        .returning(|_| Box::pin(async { Ok(Some(git::InProgressGitOperation::Rebase)) }));
    mock_git_client.expect_detect_git_info().times(0);
    mock_git_client.expect_remote_branch_exists().times(0);
    mock_git_client.expect_push_session_branch().times(0);

    // Act
    let result = push_session_branch_to_remote(
        &database,
        session_folder,
        Arc::new(mock_git_client),
        PublishBranchAction::Push,
        "session-id",
        Some("feature/new-branch"),
        None,
    )
    .await;

    // Assert
    let failure = result.expect_err("push should be blocked");
    assert_eq!(failure.title, "Branch push blocked");
    assert!(failure.message.contains("rebase is in progress"));
}

#[tokio::test]
async fn push_blocks_while_session_branch_merge_is_in_progress() {
    // Arrange
    let mut mock_git_client = git_client_with_common_dir();
    mock_git_client
        .expect_in_progress_operation()
        .once()
        .returning(|_| Box::pin(async { Ok(Some(git::InProgressGitOperation::Merge)) }));
    mock_git_client.expect_detect_git_info().times(0);
    mock_git_client.expect_push_session_branch().times(0);

    // Act
    let result = push_session_branch_to_remote_with_mock(mock_git_client).await;

    // Assert
    let failure = result.expect_err("push should be blocked");
    assert_eq!(failure.title, "Branch push blocked");
    assert!(failure.message.contains("merge is in progress"));
}

#[tokio::test]
async fn push_blocks_while_session_branch_cherry_pick_is_in_progress() {
    // Arrange
    let mut mock_git_client = git_client_with_common_dir();
    mock_git_client
        .expect_in_progress_operation()
        .once()
        .returning(|_| Box::pin(async { Ok(Some(git::InProgressGitOperation::CherryPick)) }));
    mock_git_client.expect_detect_git_info().times(0);
    mock_git_client.expect_push_session_branch().times(0);

    // Act
    let result = push_session_branch_to_remote_with_mock(mock_git_client).await;

    // Assert
    let failure = result.expect_err("push should be blocked");
    assert_eq!(failure.title, "Branch push blocked");
    assert!(failure.message.contains("cherry-pick is in progress"));
}

#[tokio::test]
async fn push_blocks_while_session_branch_revert_is_in_progress() {
    // Arrange
    let mut mock_git_client = git_client_with_common_dir();
    mock_git_client
        .expect_in_progress_operation()
        .once()
        .returning(|_| Box::pin(async { Ok(Some(git::InProgressGitOperation::Revert)) }));
    mock_git_client.expect_detect_git_info().times(0);
    mock_git_client.expect_push_session_branch().times(0);

    // Act
    let result = push_session_branch_to_remote_with_mock(mock_git_client).await;

    // Assert
    let failure = result.expect_err("push should be blocked");
    assert_eq!(failure.title, "Branch push blocked");
    assert!(failure.message.contains("revert is in progress"));
}

#[tokio::test]
async fn push_blocks_when_worktree_is_not_on_session_branch() {
    // Arrange
    let database = AppRepositories::in_memory().await.expect("db should open");
    let project_id = database
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("failed to insert project");
    database
        .sessions()
        .insert_session(
            "session-id",
            model_fixture::CODEX_MODEL_ID,
            "main",
            "Review",
            project_id,
        )
        .await
        .expect("failed to insert session");
    record_test_origin(&database, "session-id").await;
    let session_folder = PathBuf::from("/tmp/session-worktree");
    let mut mock_git_client = git_client_with_common_dir();
    mock_git_client
        .expect_in_progress_operation()
        .once()
        .returning(|_| Box::pin(async { Ok(None) }));
    mock_git_client
        .expect_detect_git_info()
        .once()
        .returning(|_| Box::pin(async { Some("main".to_string()) }));
    mock_git_client.expect_push_session_branch().times(0);

    // Act
    let result = push_session_branch_to_remote(
        &database,
        session_folder,
        Arc::new(mock_git_client),
        PublishBranchAction::Push,
        "session-id",
        None,
        Some("origin/wt/session-id"),
    )
    .await;

    // Assert
    let failure = result.expect_err("push should be blocked");
    assert_eq!(failure.title, "Branch push blocked");
    assert!(failure.message.contains("worktree is on `main`"));
    assert!(failure.message.contains("instead of `wt/session-`"));
}

#[tokio::test]
async fn push_reports_folder_when_session_branch_cannot_be_detected() {
    // Arrange
    let mut mock_git_client = git_client_with_common_dir();
    mock_git_client
        .expect_in_progress_operation()
        .once()
        .returning(|_| Box::pin(async { Ok(None) }));
    mock_git_client
        .expect_detect_git_info()
        .once()
        .returning(|_| Box::pin(async { None }));
    mock_git_client.expect_push_session_branch().times(0);

    // Act
    let result = push_session_branch_to_remote_with_mock(mock_git_client).await;

    // Assert
    let failure = result.expect_err("push should fail");
    assert_eq!(failure.title, "Branch push failed");
    assert!(
        failure
            .message
            .contains("`/tmp/session-worktree` before pushing")
    );
}

#[tokio::test]
async fn push_shows_auth_guidance_when_ls_remote_returns_auth_error() {
    // Arrange
    let database = AppRepositories::in_memory().await.expect("db should open");
    let project_id = database
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("failed to insert project");
    database
        .sessions()
        .insert_session(
            "session-id",
            model_fixture::CODEX_MODEL_ID,
            "main",
            "Review",
            project_id,
        )
        .await
        .expect("failed to insert session");
    record_test_origin(&database, "session-id").await;
    let session_folder = PathBuf::from("/tmp/session-worktree");
    let mut mock_git_client = git_client_with_common_dir();
    expect_safe_session_branch_push(&mut mock_git_client, "session-id");
    mock_git_client
        .expect_remote_branch_exists()
        .once()
        .returning(|_, _, _| {
            Box::pin(async move {
                Err(git::GitError::CommandFailed {
                    command: "git ls-remote".to_string(),
                    stderr: "fatal: could not read Username for 'https://github.com/org/repo': \
                             terminal prompts disabled"
                        .to_string(),
                })
            })
        });

    // Act
    let result = push_session_branch_to_remote(
        &database,
        session_folder,
        Arc::new(mock_git_client),
        PublishBranchAction::Push,
        "session-id",
        Some("feature/new-branch"),
        None,
    )
    .await;

    // Assert
    let failure = result.expect_err("push should be blocked");
    assert_eq!(failure.title, "Branch push blocked");
    assert!(failure.message.contains("Git push requires authentication"));
    assert!(failure.message.contains("push the branch again"));
    assert!(failure.message.contains("gh auth login"));
}

#[tokio::test]
async fn push_reports_remote_lookup_and_upstream_persistence_failures() {
    // Arrange
    for (failure, expected_message) in [
        (
            "lookup",
            "Failed to check remote branch existence: git ls-remote: network unreachable",
        ),
        (
            "persist",
            "Branch push succeeded, but Agentty could not persist the upstream reference",
        ),
    ] {
        let (database, pool) = review_session_database_with_pool().await;
        sqlx::query(
            "CREATE TRIGGER reject_upstream BEFORE UPDATE OF published_upstream_ref ON session \
             BEGIN SELECT RAISE(ABORT, 'upstream rejected'); END",
        )
        .execute(&pool)
        .await
        .expect("trigger");
        let mut mock_git_client = git_client_with_common_dir();
        expect_safe_session_branch_push(&mut mock_git_client, "session-id");
        mock_git_client
            .expect_remote_branch_exists()
            .once()
            .returning(move |_, _, _| {
                Box::pin(async move {
                    if failure == "lookup" {
                        return Err(git::GitError::CommandFailed {
                            command: "git ls-remote".to_string(),
                            stderr: "network unreachable".to_string(),
                        });
                    }

                    Ok(false)
                })
            });
        mock_git_client
            .expect_push_session_branch()
            .times(usize::from(failure == "persist"))
            .returning(|_, _, _, _, _| {
                Box::pin(async {
                    Ok(ag_git::SessionBranchPush::Pushed {
                        outcome: ag_git::BranchPushOutcome {
                            updated: true,
                            upstream_reference: "origin/feature/new-branch".to_string(),
                        },
                        commit: "1234567890abcdef1234567890abcdef12345678".to_string(),
                    })
                })
            });

        // Act
        let result = push_session_branch_to_remote(
            &database,
            PathBuf::from("/tmp/session-worktree"),
            Arc::new(mock_git_client),
            PublishBranchAction::Push,
            "session-id",
            Some("feature/new-branch"),
            None,
        )
        .await;

        // Assert
        let failure_popup = result.expect_err("push should fail");
        assert_eq!(failure_popup.title, "Branch push failed");
        assert!(
            failure_popup.message.contains(expected_message),
            "{failure}: {}",
            failure_popup.message
        );
    }
}

#[tokio::test]
async fn push_to_a_remote_on_no_known_forge_omits_review_request_creation_link() {
    // Arrange
    let database = crate::test_support::database_with_session(
        "session-id",
        Some(git::RemoteAddresses {
            fetch_url: "https://git.example.invalid/agentty.git".to_string(),
            push_urls: vec!["https://git.example.invalid/agentty.git".to_string()],
        }),
    )
    .await;
    let branch_publish_session = BranchPublishTaskSession {
        base_branch: "main".into(),
        folder: PathBuf::from("/tmp/session-worktree"),
        id: "session-id".into(),
        published_upstream_ref: Some("origin/wt/session-id".into()),
        review_request: None,
        status: Status::Review,
    };
    let mut mock_git_client = git::MockGitClient::new();
    mock_git_client
        .expect_repository_common_dir()
        .returning(|_| Box::pin(async { Ok(PathBuf::from("/tmp/project/.git")) }));
    expect_safe_session_branch_push(&mut mock_git_client, "session-id");
    mock_git_client
        .expect_push_session_branch()
        .once()
        .returning(|_, _, _, _, _| {
            Box::pin(async {
                Ok(ag_git::SessionBranchPush::Pushed {
                    outcome: BranchPushOutcome {
                        updated: true,
                        upstream_reference: "origin/wt/session-id".to_string(),
                    },
                    commit: "1234567890abcdef1234567890abcdef12345678".to_string(),
                })
            })
        });

    // Act
    let result = push_session_branch(
        PublishBranchAction::Push,
        &branch_publish_session,
        database,
        Arc::new(mock_git_client),
        None,
    )
    .await;

    // Assert
    assert_eq!(
        result.expect("push should succeed"),
        BranchPublishTaskSuccess::Pushed {
            branch_name: session::session_branch("session-id"),
            review_request_creation: None,
            upstream_reference: "origin/wt/session-id".to_string(),
        }
    );
}

#[tokio::test]
async fn push_shows_auth_guidance_when_push_returns_auth_error() {
    // Arrange
    let database = AppRepositories::in_memory().await.expect("db should open");
    let project_id = database
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("failed to insert project");
    database
        .sessions()
        .insert_session(
            "session-id",
            model_fixture::CODEX_MODEL_ID,
            "main",
            "Review",
            project_id,
        )
        .await
        .expect("failed to insert session");
    record_test_origin(&database, "session-id").await;
    let session_folder = PathBuf::from("/tmp/session-worktree");
    let expected_folder = session_folder.clone();
    let expected_branch = session::session_branch("session-id");
    let expected_push_command = format!("git push origin HEAD:{expected_branch}");
    let mut mock_git_client = git_client_with_common_dir();
    expect_safe_session_branch_push(&mut mock_git_client, "session-id");
    mock_git_client
        .expect_push_session_branch()
        .once()
        .withf(move |folder, _, _, branch, expectation| {
            folder == &expected_folder
                && branch == &expected_branch
                && *expectation == SessionPushExpectation::Unknown
        })
        .returning(move |_, _, _, _, _| {
            let expected_push_command = expected_push_command.clone();

            Box::pin(async {
                Err(git::GitError::CommandFailed {
                    command: expected_push_command,
                    stderr: "fatal: Authentication failed for 'https://gitlab.com/org/repo.git/'"
                        .to_string(),
                })
            })
        });

    // Act
    let result = push_session_branch_to_remote(
        &database,
        session_folder,
        Arc::new(mock_git_client),
        PublishBranchAction::Push,
        "session-id",
        None,
        None,
    )
    .await;

    // Assert
    let failure = result.expect_err("push should be blocked");
    assert_eq!(failure.title, "Branch push blocked");
    assert!(failure.message.contains("Git push requires authentication"));
    assert!(failure.message.contains("push the branch again"));
    assert!(failure.message.contains("glab auth login"));
}

#[test]
fn with_action_preserves_blocked_distinction() {
    // Arrange
    let blocked =
        BranchPublishTaskFailure::blocked(PublishBranchAction::Push, "auth error".to_string());
    let failed =
        BranchPublishTaskFailure::failed(PublishBranchAction::Push, "generic error".to_string());

    // Act
    let adjusted_blocked = blocked.with_action(PublishBranchAction::PublishPullRequest);
    let adjusted_failed = failed.with_action(PublishBranchAction::PublishPullRequest);

    // Assert
    assert_eq!(adjusted_blocked.title, "Review request publish blocked");
    assert_eq!(adjusted_blocked.message, "auth error");
    assert_eq!(adjusted_failed.title, "Review request publish failed");
    assert_eq!(adjusted_failed.message, "generic error");
}

impl BranchPublishTaskFailure {
    /// Rebuilds the popup title for a different publish action while
    /// preserving the blocked/failed distinction and original message.
    pub(crate) fn with_action(self, publish_branch_action: PublishBranchAction) -> Self {
        if self.is_blocked {
            Self::blocked(publish_branch_action, self.message)
        } else {
            Self::failed(publish_branch_action, self.message)
        }
    }
}
/// Maps one branch-publish failure into blocked or failed popup copy.
pub(crate) fn branch_push_failure(
    publish_branch_action: PublishBranchAction,
    error: &str,
) -> BranchPublishTaskFailure {
    if !is_git_push_authentication_error(error) {
        return BranchPublishTaskFailure::failed(
            publish_branch_action,
            format!("Failed to publish session branch: {error}"),
        );
    }

    BranchPublishTaskFailure::blocked(
        publish_branch_action,
        git_push_authentication_message(
            detected_forge_kind_from_git_push_error(error),
            match publish_branch_action {
                PublishBranchAction::Push => "push the branch again",
                PublishBranchAction::PublishPullRequest => "publish the review request again",
            },
        ),
    )
}

const LAST_PUSHED: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const NEW_HEAD: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SOMEONE_ELSES: &str = "cccccccccccccccccccccccccccccccccccccccc";

/// The upstream reference of the default session branch.
fn published_branch() -> String {
    format!("origin/{}", session::session_branch("session-id"))
}

/// A successful push of [`NEW_HEAD`] to the default session branch.
fn pushed_new_head() -> SessionBranchPush {
    SessionBranchPush::Pushed {
        outcome: BranchPushOutcome {
            updated: true,
            upstream_reference: published_branch(),
        },
        commit: NEW_HEAD.to_string(),
    }
}

/// A Git client whose session pushes answer `answers` in order, each only
/// for the expectation paired with it.
fn session_push_client(
    answers: Vec<(SessionPushExpectation, SessionBranchPush)>,
) -> git::MockGitClient {
    let mut mock_git_client = git_client_with_common_dir();
    expect_safe_session_branch_push(&mut mock_git_client, "session-id");
    let mut sequence = mockall::Sequence::new();
    for (expected, answer) in answers {
        mock_git_client
            .expect_push_session_branch()
            .once()
            .in_sequence(&mut sequence)
            .withf(move |_, _, _, _, expectation| *expectation == expected)
            .return_once(move |_, _, _, _, _| Box::pin(async move { Ok(answer) }));
    }

    mock_git_client
}

/// Pushes `remote_branch_name`, or the default session branch, of the
/// session in `database`, which published the default branch.
async fn push_published_branch(
    database: &AppRepositories,
    mock_git_client: git::MockGitClient,
    remote_branch_name: Option<&str>,
) -> Result<BranchPushOutcome, BranchPublishTaskFailure> {
    push_session_branch_to_remote(
        database,
        PathBuf::from("/tmp/session-worktree"),
        Arc::new(mock_git_client),
        PublishBranchAction::Push,
        "session-id",
        remote_branch_name,
        Some(&published_branch()),
    )
    .await
}

/// A review session that last pushed [`LAST_PUSHED`] to its published
/// branch.
async fn session_that_pushed() -> AppRepositories {
    let database = review_session_database().await;
    database
        .sessions()
        .record_session_published_push("session-id", &published_branch(), LAST_PUSHED)
        .await
        .expect("recorded push");

    database
}

/// The commit the session in `database` last recorded pushing.
async fn recorded_commit(database: &AppRepositories) -> Option<String> {
    database
        .sessions()
        .load_session_published_commit("session-id")
        .await
        .expect("recorded commit")
}

#[tokio::test]
async fn a_push_records_its_commit_and_the_next_push_expects_exactly_it() {
    // Arrange
    let database = session_that_pushed().await;
    let mock_git_client = session_push_client(vec![(
        SessionPushExpectation::Commit(LAST_PUSHED.to_string()),
        pushed_new_head(),
    )]);

    // Act
    let result = push_published_branch(&database, mock_git_client, None).await;

    // Assert
    assert_eq!(result.expect("push").upstream_reference, published_branch());
    assert_eq!(recorded_commit(&database).await.as_deref(), Some(NEW_HEAD));
}

#[tokio::test]
async fn a_moved_branch_is_only_fast_forwarded_or_recreated_never_overwritten() {
    // Arrange: after the lease is refused, the push without force lands
    // when the session branch contains what the remote holds or the branch
    // was deleted, and is refused otherwise.
    let lease = SessionPushExpectation::Commit(LAST_PUSHED.to_string());
    let elsewhere = Some(SOMEONE_ELSES.to_string());
    let moved = "moved since this session last pushed: it now holds commit `ccccccc`";
    let cases = [
        (
            SessionBranchPush::Moved {
                remote_head: elsewhere.clone(),
            },
            pushed_new_head(),
            None,
        ),
        (
            SessionBranchPush::Moved { remote_head: None },
            pushed_new_head(),
            None,
        ),
        (
            SessionBranchPush::Moved {
                remote_head: elsewhere.clone(),
            },
            SessionBranchPush::Diverged {
                remote_head: elsewhere.clone(),
            },
            Some(moved),
        ),
        (
            SessionBranchPush::Moved { remote_head: None },
            SessionBranchPush::Moved {
                remote_head: elsewhere.clone(),
            },
            Some(moved),
        ),
    ];

    for (refused, retried, refusal) in cases {
        let database = session_that_pushed().await;
        let mock_git_client = session_push_client(vec![
            (lease.clone(), refused),
            (SessionPushExpectation::Unknown, retried),
        ]);

        // Act
        let result = push_published_branch(&database, mock_git_client, None).await;
        let recorded = recorded_commit(&database).await;

        // Assert
        match refusal {
            None => {
                assert!(result.is_ok());
                assert_eq!(recorded.as_deref(), Some(NEW_HEAD));
            }
            Some(refusal) => {
                let failure = result.expect_err("refused");
                assert!(failure.is_blocked);
                assert!(failure.message.contains(refusal), "{}", failure.message);
                assert!(failure.message.contains("Agentty did not overwrite it"));
                assert_eq!(recorded.as_deref(), Some(LAST_PUSHED));
            }
        }
    }
}

#[tokio::test]
async fn a_branch_with_no_record_of_this_session_is_not_overwritten() {
    // Arrange: a branch published before commits were recorded, and a
    // remote branch name other than the published one.
    let cases = [
        (
            None,
            SessionBranchPush::Diverged {
                remote_head: Some(SOMEONE_ELSES.to_string()),
            },
            "has commits this session did not push: it holds commit `ccccccc`",
        ),
        (
            Some("feature/other"),
            SessionBranchPush::Moved { remote_head: None },
            "has commits this session did not push: it holds no commit Agentty can see",
        ),
    ];

    for (remote_branch_name, answer, refusal) in cases {
        let (database, pool) = review_session_database_with_pool().await;
        sqlx::query("UPDATE session SET published_upstream_ref = ? WHERE id = 'session-id'")
            .bind(published_branch())
            .execute(&pool)
            .await
            .expect("published branch");
        let mock_git_client = session_push_client(vec![(SessionPushExpectation::Unknown, answer)]);

        // Act
        let result = push_published_branch(&database, mock_git_client, remote_branch_name).await;

        // Assert
        let failure = result.expect_err("refused");
        assert!(failure.message.contains(refusal), "{}", failure.message);
        assert!(failure.message.contains("Agentty did not overwrite them"));
    }
}

#[tokio::test]
async fn a_push_whose_last_commit_cannot_be_read_stops_before_pushing() {
    // Arrange
    let (database, pool) = review_session_database_with_pool().await;
    sqlx::query("ALTER TABLE session DROP COLUMN published_commit")
        .execute(&pool)
        .await
        .expect("drop column");
    let mock_git_client = session_push_client(Vec::new());

    // Act
    let result = push_published_branch(&database, mock_git_client, None).await;

    // Assert
    let failure = result.expect_err("unreadable record");
    assert!(
        failure
            .message
            .starts_with("Failed to read what this session last pushed"),
        "{}",
        failure.message
    );
}

#[tokio::test]
async fn a_failed_push_after_a_refused_lease_reports_the_failure() {
    // Arrange
    let database = session_that_pushed().await;
    let mut mock_git_client = git_client_with_common_dir();
    expect_safe_session_branch_push(&mut mock_git_client, "session-id");
    let mut sequence = mockall::Sequence::new();
    mock_git_client
        .expect_push_session_branch()
        .once()
        .in_sequence(&mut sequence)
        .return_once(|_, _, _, _, _| {
            Box::pin(async {
                Ok(SessionBranchPush::Moved {
                    remote_head: Some(SOMEONE_ELSES.to_string()),
                })
            })
        });
    mock_git_client
        .expect_push_session_branch()
        .once()
        .in_sequence(&mut sequence)
        .withf(|_, _, _, _, expectation| *expectation == SessionPushExpectation::Unknown)
        .return_once(|_, _, _, _, _| {
            Box::pin(async {
                Err(git::GitError::CommandFailed {
                    command: "git push".to_string(),
                    stderr: "network unreachable".to_string(),
                })
            })
        });

    // Act
    let result = push_published_branch(&database, mock_git_client, None).await;

    // Assert
    let failure = result.expect_err("failed push");
    assert!(
        failure
            .message
            .starts_with("Failed to publish session branch"),
        "{}",
        failure.message
    );
    assert_eq!(
        recorded_commit(&database).await.as_deref(),
        Some(LAST_PUSHED)
    );
}

/// A mock Git client that names `/tmp/project/.git` as the common Git
/// directory of any repository, the one a session's pushes and remote reads
/// take their objects from, and [`crate::test_support::TEST_ORIGIN`] as its
/// `origin`.
fn git_client_with_common_dir() -> git::MockGitClient {
    let mut git_client = git::MockGitClient::new();
    crate::test_support::expect_session_common_dir(&mut git_client);

    git_client
}
