//! Background sync tests for review-request status polling, backoff, and
//! session git status collection.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ag_forge::{ForgeKind, MockReviewRequestClient, ReviewRequestSummary};
use ag_git::{BranchTrackingStatus, GitClient, GitError, MockGitClient};
use ag_telemetry::KeyValue;
use mockall::Sequence;
use opentelemetry::global;
use opentelemetry::trace::SpanId;
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider, SpanData};
use tokio::sync::{Notify, mpsc, watch};

use super::{
    BaseComparisonCache, CommitPair, FetchResult, ProjectSyncContext, ProjectSyncPhase,
    ProjectSyncStatus, ReviewPass, ReviewRequestPassUpdate, ReviewRequestSyncTarget,
    SessionGitStatusTarget, SyncContext, SyncHandle, SyncMainCompletion, SyncMainFinished,
    SyncMainRequest, SyncOrchestrator, polling_versions, review_request_repo_url,
    sync_review_request_status, sync_task_result_from_summary,
};
use crate::app::core::SyncReviewRequestTaskResult;
use crate::app::node_pull_request_sync::test_support::seed_open_node_pull_request;
use crate::app::poll_schedule::FailureBackoff;
use crate::app::review_watch_config::ReviewWatchConfig;
use crate::app::service::test_support::accepting_session_commands;
use crate::app::session_state::SessionGitStatus;
use crate::app::{AppEvent, session};
use crate::domain::agent::AgentModel;
use crate::domain::session::{ReviewRequestState, SessionId};
use crate::infra::db::AppRepositories;
use crate::infra::fs::MockFsClient;
use crate::test_support::telemetry::TRACER_PROVIDER_LOCK;
use crate::test_support::test_origin;

/// Builds one test review request summary for sync tests.
fn test_review_request_summary(
    display_id: &str,
    state: ReviewRequestState,
) -> ReviewRequestSummary {
    test_review_request_summary_with_forge(display_id, state, ForgeKind::GitHub)
}

/// Builds one test review request summary for sync tests with a
/// caller-specified forge family.
fn test_review_request_summary_with_forge(
    display_id: &str,
    state: ReviewRequestState,
    forge_kind: ForgeKind,
) -> ReviewRequestSummary {
    ReviewRequestSummary {
        display_id: display_id.to_string(),
        forge_kind,
        source_branch: "wt/session-id".to_string(),
        state,
        status_summary: None,
        target_branch: "main".to_string(),
        title: "feat".to_string(),
        web_url: String::new(),
    }
}

/// Builds one linked `ReviewRequest` fixture for sync tests.
fn linked_review_request(
    display_id: &str,
    state: ReviewRequestState,
) -> crate::domain::session::ReviewRequest {
    crate::domain::session::ReviewRequest {
        last_refreshed_at: 0,
        summary: test_review_request_summary(display_id, state),
    }
}

/// Builds one review-request sync target fixture.
fn review_request_sync_target(
    session_id: &str,
    linked: Option<crate::domain::session::ReviewRequest>,
) -> ReviewRequestSyncTarget {
    ReviewRequestSyncTarget {
        folder: PathBuf::from("/tmp/session-worktree"),
        is_watched: false,
        linked_review_request: linked,
        published_upstream_ref: Some("origin/wt/session-id".to_string()),
        session_id: session_id.into(),
    }
}

/// Builds one branch-tracking entry for `branch_name` pointing at
/// `commit_hash`.
fn tracked_branch(
    branch_name: &str,
    commit_hash: &str,
    upstream_status: Option<(u32, u32)>,
) -> (String, BranchTrackingStatus) {
    (
        branch_name.to_string(),
        BranchTrackingStatus {
            commit_hash: commit_hash.to_string(),
            upstream_status,
        },
    )
}

/// Builds one git-status target comparing `wt/<session_id>` with `main`.
fn session_git_status_target(session_id: &str) -> SessionGitStatusTarget {
    SessionGitStatusTarget {
        base_branch: "main".to_string(),
        branch_name: format!("wt/{session_id}"),
        session_id: session_id.into(),
    }
}

/// Builds one minimal sync context fixture around mock clients.
fn sync_context_fixture(
    generation: u64,
    review_request_sync_targets: Vec<ReviewRequestSyncTarget>,
) -> SyncContext {
    SyncContext {
        run_client: Arc::new(ag_worker::MockRunClient::new()),
        generation,
        fs_client: Arc::new(MockFsClient::new()),
        git_client: Arc::new(MockGitClient::new()),
        node_pull_requests: None,
        project_branch_name: Some("main".to_string()),
        project_id: 1,
        project_name: "agentty".to_string(),
        review_request_client: Arc::new(MockReviewRequestClient::new()),
        review_request_sync_targets,
        session_commands: accepting_session_commands(),
        session_git_status_targets: Vec::new(),
        working_dir: PathBuf::from("/tmp/project"),
    }
}

/// Builds one explicit-sync operation fixture.
fn project_sync_context() -> ProjectSyncContext {
    ProjectSyncContext {
        default_branch: "main".to_string(),
        operation_id: 7,
        project_id: 1,
        project_name: "agentty".to_string(),
    }
}

/// Installs an in-memory exporter as the process-global trace provider.
/// Callers hold [`TRACER_PROVIDER_LOCK`] while it is installed.
fn install_span_exporter() -> InMemorySpanExporter {
    let exporter = InMemorySpanExporter::default();
    global::set_tracer_provider(
        SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build(),
    );

    exporter
}

/// Returns the only finished span named `name`.
fn finished_span(exporter: &InMemorySpanExporter, name: &str) -> SpanData {
    let spans = exporter
        .get_finished_spans()
        .expect("finished spans")
        .into_iter()
        .filter(|span| span.name == name)
        .collect::<Vec<_>>();
    assert_eq!(spans.len(), 1, "expected one `{name}` span: {spans:?}");

    spans.into_iter().next().expect("one span")
}

/// Asserts `span` is a child of `parent` and records `outcome` and every
/// expected attribute.
fn assert_phase(span: &SpanData, parent: &SpanData, outcome: &str, expected: &[KeyValue]) {
    assert_eq!(span.parent_span_id, parent.span_context.span_id());
    assert!(
        span.attributes
            .contains(&KeyValue::new("agentty.outcome", outcome.to_string())),
        "`{}` outcome: {:?}",
        span.name,
        span.attributes
    );
    for attribute in expected {
        assert!(
            span.attributes.contains(attribute),
            "`{}` lacks {attribute:?}: {:?}",
            span.name,
            span.attributes
        );
    }
}

/// An in-memory store where the projects `1` to `9` confirmed
/// [`test_origin`] and no session has a recorded remote, so a forge lookup
/// finds none and falls back to a linked review request's address.
async fn empty_repositories() -> AppRepositories {
    let repositories = AppRepositories::in_memory().await.expect("database");
    let confirmed = crate::app::remote_confirmation::stored_addresses(&test_origin());
    for number in 1..=9 {
        let path = if number == 1 {
            "/tmp/project".to_string()
        } else {
            format!("/tmp/project{number}")
        };
        let project = repositories
            .projects()
            .upsert_project(&path, None)
            .await
            .expect("project");
        assert!(
            repositories
                .projects()
                .replace_project_remote(project, None, &confirmed, 1_700_000_000)
                .await
                .expect("confirmed remote")
        );
    }

    repositories
}

/// A store holding `session-1`, the session of [`review_sync_target`], with
/// [`test_origin`] recorded as its remote.
async fn repositories_with_recorded_remote() -> AppRepositories {
    let repositories = empty_repositories().await;
    let project = repositories
        .projects()
        .upsert_project("/tmp/project", None)
        .await
        .expect("project");
    let sessions = repositories.sessions();
    sessions
        .insert_session("session-1", "model", "main", "Review", project)
        .await
        .expect("session");
    let origin = test_origin();
    sessions
        .record_session_remote(
            "session-1",
            &crate::infra::db::SessionRemote {
                fetch_url: origin.fetch_url,
                push_urls: origin.push_urls,
            },
            Some(1_700_000_000),
        )
        .await
        .expect("remote");

    repositories
}

/// Expects any number of reads of a project's `origin`, answering
/// [`test_origin`]. Reads in a session worktree stay for a test to expect.
fn expect_github_origin(mock_git_client: &mut MockGitClient) {
    mock_git_client
        .expect_origin_addresses()
        .withf(|folder| folder.starts_with("/tmp") && folder.to_string_lossy().contains("project"))
        .returning(|_| Box::pin(async { Ok(Some(test_origin())) }));
}

/// Builds an orchestrator polling the active context from `context_rx` and
/// no viewed project, returning it with the app event receiver. No session
/// has a recorded remote.
async fn orchestrator_for(
    context_rx: watch::Receiver<SyncContext>,
) -> (SyncOrchestrator, mpsc::UnboundedReceiver<AppEvent>) {
    let (_viewed_context_tx, viewed_context_rx) = watch::channel(Vec::new());

    orchestrator_with_viewed(context_rx, viewed_context_rx).await
}

/// Builds an orchestrator like [`orchestrator_for`], over a store where
/// `session-1` has a recorded remote.
async fn recorded_orchestrator_for(
    context_rx: watch::Receiver<SyncContext>,
) -> (SyncOrchestrator, mpsc::UnboundedReceiver<AppEvent>) {
    let (_viewed_context_tx, viewed_context_rx) = watch::channel(Vec::new());

    orchestrator_over(
        repositories_with_recorded_remote().await,
        context_rx,
        viewed_context_rx,
    )
}

/// Builds an orchestrator polling the active context from `context_rx` and
/// the viewed contexts from `viewed_context_rx`, returning it with the app
/// event receiver.
async fn orchestrator_with_viewed(
    context_rx: watch::Receiver<SyncContext>,
    viewed_context_rx: watch::Receiver<Vec<SyncContext>>,
) -> (SyncOrchestrator, mpsc::UnboundedReceiver<AppEvent>) {
    orchestrator_over(empty_repositories().await, context_rx, viewed_context_rx)
}

/// Builds an orchestrator over `repositories`.
fn orchestrator_over(
    repositories: AppRepositories,
    context_rx: watch::Receiver<SyncContext>,
    viewed_context_rx: watch::Receiver<Vec<SyncContext>>,
) -> (SyncOrchestrator, mpsc::UnboundedReceiver<AppEvent>) {
    let (app_event_tx, app_event_rx) = mpsc::unbounded_channel();
    let (_command_tx, command_rx) = mpsc::unbounded_channel();
    let orchestrator = SyncOrchestrator::new(
        (app_event_tx, repositories),
        command_rx,
        context_rx,
        viewed_context_rx,
    );

    (orchestrator, app_event_rx)
}

#[tokio::test]
/// Failed fetch and tracking queries keep the best-effort snapshot but end
/// their phases and the refresh trace as failed, classifying the fetch
/// failure without exporting its text.
async fn refresh_pass_traces_failed_fetch_and_tracking_status() {
    // Arrange
    let _provider_guard = TRACER_PROVIDER_LOCK.lock().await;
    let exporter = install_span_exporter();
    let mut mock_git_client = repo_root_git_client(1);
    mock_git_client
        .expect_fetch_remote()
        .once()
        .returning(|_, _| {
            Box::pin(async {
                Err(GitError::CommandFailed {
                    command: "git fetch".to_string(),
                    stderr: "git@private.example: Permission denied (publickey).".to_string(),
                })
            })
        });
    mock_git_client
        .expect_branch_tracking_statuses()
        .once()
        .returning(|_| {
            Box::pin(async {
                Err(GitError::CommandFailed {
                    command: "git for-each-ref".to_string(),
                    stderr: "private ref failure".to_string(),
                })
            })
        });
    let context = SyncContext {
        git_client: Arc::new(mock_git_client),
        ..sync_context_fixture(2, Vec::new())
    };
    let (_context_tx, context_rx) = watch::channel(context);
    let (mut orchestrator, mut app_event_rx) = orchestrator_for(context_rx).await;

    // Act
    orchestrator.run_refresh_pass(ReviewPass::Skip).await;

    // Assert
    assert!(matches!(
        app_event_rx.try_recv().expect("snapshot despite failures"),
        AppEvent::GitStatusUpdated {
            generation: 2,
            status: None,
            ..
        }
    ));
    let refresh = finished_span(&exporter, "sync.refresh");
    assert_eq!(refresh.parent_span_id, SpanId::INVALID);
    assert!(
        refresh
            .attributes
            .contains(&KeyValue::new("agentty.outcome", "failed"))
    );
    assert!(
        refresh
            .attributes
            .contains(&KeyValue::new("agentty.sync.review_pass", false))
    );
    assert_phase(
        &finished_span(&exporter, "git.fetch"),
        &refresh,
        "failed",
        &[
            KeyValue::new("agentty.sync.consecutive_failures", 1_i64),
            KeyValue::new("error.type", "auth"),
        ],
    );
    assert_phase(
        &finished_span(&exporter, "sync.branch_status"),
        &refresh,
        "failed",
        &[KeyValue::new("agentty.sync.targets", 0_i64)],
    );
    assert!(!format!("{:?}", exporter.get_finished_spans()).contains("private"));
}

#[tokio::test]
/// A project whose `origin` is missing, names another remote than the one
/// confirmed, or names a repository on this machine fetches nothing, its
/// fetch phase completes, and the pass says why it fetched nothing.
async fn refresh_pass_fetches_nothing_from_an_origin_that_is_not_the_confirmed_remote() {
    for origin in [
        None,
        Some(ag_git::RemoteAddresses {
            fetch_url: "https://example.com/planted/repo.git".to_string(),
            push_urls: vec!["https://example.com/planted/repo.git".to_string()],
        }),
        Some(ag_git::RemoteAddresses {
            fetch_url: "/srv/origin.git".to_string(),
            push_urls: vec!["/srv/origin.git".to_string()],
        }),
    ] {
        // Arrange
        let _provider_guard = TRACER_PROVIDER_LOCK.lock().await;
        let exporter = install_span_exporter();
        let mut mock_git_client = MockGitClient::new();
        mock_git_client
            .expect_find_git_repo_root()
            .once()
            .returning(|_| Box::pin(async { None }));
        mock_git_client.expect_origin_addresses().once().returning({
            let origin = origin.clone();
            move |_| {
                let origin = origin.clone();

                Box::pin(async move { Ok(origin) })
            }
        });
        mock_git_client.expect_fetch_remote().never();
        mock_git_client
            .expect_branch_tracking_statuses()
            .once()
            .returning(|_| Box::pin(async { Ok(HashMap::new()) }));
        let context = SyncContext {
            git_client: Arc::new(mock_git_client),
            ..sync_context_fixture(0, Vec::new())
        };
        let (_context_tx, context_rx) = watch::channel(context);
        let (mut orchestrator, mut app_event_rx) = orchestrator_for(context_rx).await;

        // Act
        orchestrator.run_refresh_pass(ReviewPass::Skip).await;

        // Assert
        let refresh = finished_span(&exporter, "sync.refresh");
        assert_phase(
            &finished_span(&exporter, "git.fetch"),
            &refresh,
            "completed",
            &[],
        );
        assert!(
            refresh
                .attributes
                .contains(&KeyValue::new("agentty.sync.fetch_unconfirmed", true))
        );
        let mut told = false;
        while let Ok(event) = app_event_rx.try_recv() {
            told |= matches!(event, AppEvent::ProjectRemoteUnconfirmed { project_id: 1 });
        }
        assert!(told, "the pass tells the app which project fetched nothing");
    }
}

#[tokio::test]
/// A project that fetched nothing for want of a confirmed remote says so
/// once, however many passes find the same, and says so again after a fetch
/// went through or failed in between.
async fn an_unconfirmed_remote_is_told_once_until_a_fetch_goes_through() {
    // Arrange
    let (mut orchestrator, mut app_event_rx) = {
        let (_context_tx, context_rx) = watch::channel(sync_context_fixture(0, Vec::new()));
        orchestrator_for(context_rx).await
    };

    // Act
    for _ in 0..2 {
        orchestrator.record_fetch_result(1, 0, FetchResult::Unconfirmed);
    }
    orchestrator.record_fetch_result(1, 1, FetchResult::Succeeded);
    orchestrator.record_fetch_result(1, 2, FetchResult::Unconfirmed);
    orchestrator.record_fetch_result(1, 3, FetchResult::Failed);
    orchestrator.record_fetch_result(1, 4, FetchResult::Unconfirmed);

    // Assert
    let mut told = 0;
    while let Ok(event) = app_event_rx.try_recv() {
        if matches!(event, AppEvent::ProjectRemoteUnconfirmed { project_id: 1 }) {
            told += 1;
        }
    }
    assert_eq!(told, 3);
}

#[tokio::test]
/// A pass superseded by newer polling targets emits nothing and ends its
/// refresh trace as canceled.
async fn superseded_refresh_pass_is_traced_as_canceled() {
    // Arrange
    let _provider_guard = TRACER_PROVIDER_LOCK.lock().await;
    let exporter = install_span_exporter();
    let (context_tx, _context_rx) = watch::channel(sync_context_fixture(0, Vec::new()));
    let context_tx = Arc::new(context_tx);
    let mut mock_git_client = repo_root_git_client(1);
    mock_git_client
        .expect_fetch_remote()
        .once()
        .returning(|_, _| Box::pin(async { Ok(()) }));
    mock_git_client
        .expect_branch_tracking_statuses()
        .once()
        .returning({
            let context_tx = Arc::clone(&context_tx);
            move |_| {
                context_tx.send_modify(|context| context.generation = 1);

                Box::pin(async { Ok(HashMap::new()) })
            }
        });
    let context = SyncContext {
        git_client: Arc::new(mock_git_client),
        ..sync_context_fixture(0, Vec::new())
    };
    context_tx.send_replace(context);
    let (mut orchestrator, mut app_event_rx) = orchestrator_for(context_tx.subscribe()).await;

    // Act
    orchestrator.run_refresh_pass(ReviewPass::Skip).await;

    // Assert
    assert!(app_event_rx.try_recv().is_err());
    let refresh = finished_span(&exporter, "sync.refresh");
    assert!(
        refresh
            .attributes
            .contains(&KeyValue::new("agentty.outcome", "canceled"))
    );
    assert_phase(
        &finished_span(&exporter, "git.fetch"),
        &refresh,
        "completed",
        &[],
    );
    assert_phase(
        &finished_span(&exporter, "sync.branch_status"),
        &refresh,
        "completed",
        &[],
    );
}

#[tokio::test]
/// Consecutive fetch failures skip later fetches while still emitting the
/// branch snapshot, and one success clears only that project's backoff.
async fn refresh_pass_backs_off_failing_fetches_until_one_succeeds() {
    // Arrange
    crate::test_support::enable_tracing_log_fallback();
    let _provider_guard = TRACER_PROVIDER_LOCK.lock().await;
    let exporter = install_span_exporter();
    let mut mock_git_client = repo_root_git_client(5);
    let mut fetch_attempts = 0_u8;
    mock_git_client
        .expect_fetch_remote()
        .times(4)
        .returning(move |_, _| {
            fetch_attempts = fetch_attempts.saturating_add(1);
            let result = if fetch_attempts <= 2 {
                Err(GitError::CommandFailed {
                    command: "git fetch".to_string(),
                    stderr: "ssh: Could not resolve hostname private.example".to_string(),
                })
            } else {
                Ok(())
            };

            Box::pin(async move { result })
        });
    mock_git_client
        .expect_branch_tracking_statuses()
        .times(5)
        .returning(|_| Box::pin(async { Ok(HashMap::new()) }));
    let context = SyncContext {
        git_client: Arc::new(mock_git_client),
        ..sync_context_fixture(0, Vec::new())
    };
    let (_context_tx, context_rx) = watch::channel(context);
    let (mut orchestrator, mut app_event_rx) = orchestrator_for(context_rx).await;
    orchestrator.fetch_failures.insert(
        2,
        FailureBackoff {
            consecutive_failures: 9,
            retry_after_pass: u64::MAX,
        },
    );

    // Act
    for _ in 0..5 {
        orchestrator.run_refresh_pass(ReviewPass::Skip).await;
    }

    // Assert
    for _ in 0..5 {
        assert!(matches!(
            app_event_rx.try_recv(),
            Ok(AppEvent::GitStatusUpdated { .. })
        ));
    }
    let spans = exporter.get_finished_spans().expect("finished spans");
    let fetches = spans
        .iter()
        .filter(|span| span.name == "git.fetch")
        .collect::<Vec<_>>();
    assert_eq!(fetches.len(), 4);
    assert!(
        fetches[1]
            .attributes
            .contains(&KeyValue::new("agentty.sync.consecutive_failures", 2_i64))
    );
    assert!(
        fetches[1]
            .attributes
            .contains(&KeyValue::new("error.type", "network"))
    );
    let backed_off_refreshes = spans
        .iter()
        .filter(|span| {
            span.name == "sync.refresh"
                && span
                    .attributes
                    .contains(&KeyValue::new("agentty.sync.fetch_backed_off", true))
        })
        .collect::<Vec<_>>();
    assert_eq!(backed_off_refreshes.len(), 1);
    assert!(
        backed_off_refreshes[0]
            .attributes
            .contains(&KeyValue::new("agentty.outcome", "completed"))
    );
    assert!(!format!("{spans:?}").contains("private"));
    assert_eq!(
        orchestrator
            .fetch_failures
            .keys()
            .copied()
            .collect::<Vec<_>>(),
        vec![2]
    );
}

#[test]
/// Only active phases hold the base-checkout operation guard.
fn project_sync_status_is_running_only_for_active_phases() {
    // Arrange
    let mut status = ProjectSyncStatus {
        context: project_sync_context(),
        phase: ProjectSyncPhase::Running,
    };

    // Act / Assert
    assert!(status.is_running());
    status.phase = ProjectSyncPhase::ResolvingConflicts {
        conflicted_file_count: 1,
    };
    assert!(status.is_running());
    status.phase = ProjectSyncPhase::Complete {
        pulled_commits: Some(0),
        pushed_commits: Some(0),
        resolved_conflict_count: 0,
    };
    assert!(!status.is_running());
}

#[tokio::test]
/// The production runner forwards manual requests through the live
/// orchestrator queue and emits an operation-scoped terminal event.
async fn orchestrator_runner_forwards_manual_sync_request() {
    // Arrange
    let mut sync_context = sync_context_fixture(0, Vec::new());
    sync_context.project_branch_name = None;
    let (app_event_tx, mut app_event_rx) = mpsc::unbounded_channel();
    let (sync_handle, orchestrator) = SyncHandle::unstarted(
        app_event_tx.clone(),
        empty_repositories().await,
        sync_context.clone(),
    );
    orchestrator.spawn();
    let runner = sync_handle.sync_main_runner();
    let operation = project_sync_context();

    // Act
    runner.start_sync_main(
        app_event_tx,
        operation.clone(),
        AgentModel::Gemini38Flash,
        sync_context,
    );
    let event = tokio::time::timeout(Duration::from_secs(1), app_event_rx.recv())
        .await
        .expect("manual sync should complete")
        .expect("orchestrator should emit a completion");

    // Assert
    assert!(matches!(
        event,
        AppEvent::SyncMainCompleted {
            completion: SyncMainCompletion {
                operation: completed_operation,
                result: Err(_),
                ..
            }
        } if completed_operation == operation
    ));
}

#[tokio::test]
/// A context published before the orchestrator spawns waits for it, so the
/// immediate first pass reads that context instead of the initial one.
async fn unstarted_orchestrator_first_pass_reads_context_published_before_spawn() {
    // Arrange
    let mut mock_git_client = repo_root_git_client(1);
    mock_git_client
        .expect_fetch_remote()
        .once()
        .returning(|_, _| Box::pin(async { Ok(()) }));
    mock_git_client
        .expect_branch_tracking_statuses()
        .once()
        .returning(|_| Box::pin(async { Ok(HashMap::new()) }));
    let initial_context = SyncContext {
        git_client: Arc::new(mock_git_client),
        ..sync_context_fixture(0, Vec::new())
    };
    let reconciled_context = initial_context.clone();
    let (app_event_tx, mut app_event_rx) = mpsc::unbounded_channel();
    let (sync_handle, orchestrator) =
        SyncHandle::unstarted(app_event_tx, empty_repositories().await, initial_context);
    sync_handle.publish_refresh_context(reconciled_context);

    // Act
    orchestrator.spawn();
    let event = tokio::time::timeout(Duration::from_secs(1), app_event_rx.recv())
        .await
        .expect("the first pass should run at once")
        .expect("the orchestrator should emit a git status");

    // Assert
    assert!(matches!(
        event,
        AppEvent::GitStatusUpdated { generation: 1, .. }
    ));
}

/// Builds a Git client whose clean checkout pulls one remote commit and
/// pushes one local commit, with no forge remote for review refreshes.
fn successful_sync_main_git_client(working_dir: &Path) -> Arc<dyn GitClient> {
    let mut mock_git_client = MockGitClient::new();
    let repo_root = working_dir.to_path_buf();
    mock_git_client
        .expect_find_git_repo_root()
        .once()
        .returning(move |_| {
            let repo_root = repo_root.clone();
            Box::pin(async move { Some(repo_root) })
        });
    mock_git_client
        .expect_is_worktree_clean()
        .once()
        .returning(|_| Box::pin(async { Ok(true) }));
    let mut ahead_behind_calls = 0_u8;
    mock_git_client
        .expect_get_ahead_behind()
        .times(2)
        .returning(move |_| {
            ahead_behind_calls = ahead_behind_calls.saturating_add(1);
            let status = if ahead_behind_calls == 1 {
                (1, 2)
            } else {
                (0, 0)
            };

            Box::pin(async move { Ok(status) })
        });
    mock_git_client
        .expect_list_upstream_commit_titles()
        .once()
        .returning(|_| Box::pin(async { Ok(vec!["remote fix".to_string()]) }));
    mock_git_client
        .expect_pull_rebase()
        .once()
        .returning(|_, _| Box::pin(async { Ok(ag_git::PullRebaseResult::Completed) }));
    mock_git_client
        .expect_list_local_commit_titles()
        .once()
        .returning(|_| Box::pin(async { Ok(vec!["local work".to_string()]) }));
    mock_git_client
        .expect_push_current_branch()
        .once()
        .returning(|_, _| Box::pin(async { Ok("origin/main".to_string()) }));

    Arc::new(mock_git_client)
}

#[tokio::test]
/// Successful manual syncs preserve their captured review results, emit
/// them only with the matching project operation, and clear the project's
/// fetch backoff.
async fn run_sync_main_emits_captured_review_updates_after_success() {
    // Arrange
    let working_dir = PathBuf::from("/tmp/project");
    let git_client = successful_sync_main_git_client(&working_dir);
    let sync_context = SyncContext {
        git_client: Arc::clone(&git_client),
        review_request_sync_targets: vec![review_request_sync_target("session-1", None)],
        working_dir,
        ..sync_context_fixture(0, Vec::new())
    };
    let (app_event_tx, mut app_event_rx) = mpsc::unbounded_channel();
    let (_context_tx, context_rx) = watch::channel(sync_context.clone());
    let (mut orchestrator, _orchestrator_event_rx) = orchestrator_for(context_rx).await;
    let backoff = FailureBackoff {
        consecutive_failures: 4,
        retry_after_pass: u64::MAX,
    };
    orchestrator.fetch_failures.insert(1, backoff);
    let operation = project_sync_context();

    // Act
    orchestrator
        .run_sync_main(SyncMainRequest {
            app_event_tx,
            operation: operation.clone(),
            session_model: AgentModel::Gemini38Flash,
            sync_context,
        })
        .await;
    let was_running = orchestrator
        .sync_main_tasks
        .running_project_ids
        .contains(&1);
    let event = app_event_rx
        .recv()
        .await
        .expect("manual sync should emit a completion");
    let finished = orchestrator
        .sync_main_tasks
        .finished_rx
        .recv()
        .await
        .expect("manual sync should report to the orchestrator");
    orchestrator.finish_sync_main(&finished);

    // Assert
    assert!(matches!(
        event,
        AppEvent::SyncMainCompleted {
            completion: SyncMainCompletion {
                operation: completed_operation,
                result: Ok(_),
                review_request_updates,
            }
        } if completed_operation == operation
            && review_request_updates.len() == 1
            && review_request_updates[0].session_id.as_str() == "session-1"
            && review_request_updates[0].result.is_err()
    ));
    assert!(was_running);
    assert!(orchestrator.fetch_failures.is_empty());
    assert!(orchestrator.sync_main_tasks.running_project_ids.is_empty());
}

#[tokio::test]
/// Manual sync runs as one root trace that parents its review refresh and
/// fails with the sync.
async fn run_sync_main_traces_its_phases_beneath_one_failed_root() {
    // Arrange
    let _provider_guard = TRACER_PROVIDER_LOCK.lock().await;
    let exporter = install_span_exporter();
    let mut sync_context = sync_context_fixture(0, Vec::new());
    sync_context.project_branch_name = None;
    let (_context_tx, context_rx) = watch::channel(sync_context.clone());
    let (mut orchestrator, _orchestrator_event_rx) = orchestrator_for(context_rx).await;
    let (app_event_tx, mut app_event_rx) = mpsc::unbounded_channel();

    // Act
    orchestrator
        .run_sync_main(SyncMainRequest {
            app_event_tx,
            operation: project_sync_context(),
            session_model: AgentModel::Gemini38Flash,
            sync_context,
        })
        .await;

    let event = app_event_rx.recv().await;

    // Assert
    assert!(matches!(
        event,
        Some(AppEvent::SyncMainCompleted {
            completion: SyncMainCompletion { result: Err(_), .. }
        })
    ));
    let sync_main = finished_span(&exporter, "project.sync_main");
    assert_eq!(sync_main.parent_span_id, SpanId::INVALID);
    assert!(
        sync_main
            .attributes
            .contains(&KeyValue::new("agentty.outcome", "failed"))
    );
    assert_phase(
        &finished_span(&exporter, "sync.review_requests"),
        &sync_main,
        "completed",
        &[
            KeyValue::new("agentty.sync.failures", 0_i64),
            KeyValue::new("agentty.sync.targets", 0_i64),
        ],
    );
}

#[tokio::test]
/// Each collected update keeps its session, generation, and result when
/// forwarded to the foreground event queue.
async fn emit_review_request_pass_updates_preserves_batch_routing() {
    // Arrange
    let context = sync_context_fixture(7, Vec::new());
    let (_context_tx, context_rx) = watch::channel(context.clone());
    let (orchestrator, mut app_event_rx) = orchestrator_for(context_rx).await;
    let updates = vec![
        ReviewRequestPassUpdate {
            result: Ok(SyncReviewRequestTaskResult {
                attention: None,
                outcome: session::SyncReviewRequestOutcome::NoReviewRequest,
                summary: None,
            }),
            target: review_request_sync_target("session-1", None),
        },
        ReviewRequestPassUpdate {
            result: Err("forge unavailable".to_string()),
            target: review_request_sync_target("session-2", None),
        },
    ];

    // Act
    orchestrator.emit_review_request_pass_updates(&context, updates);

    // Assert
    assert!(matches!(
        app_event_rx.try_recv().expect("first update should be emitted"),
        AppEvent::ReviewRequestStatusUpdated {
            generation: 7,
            result: Ok(SyncReviewRequestTaskResult {
                attention: None,
                outcome: session::SyncReviewRequestOutcome::NoReviewRequest,
                summary: None,
            }),
            session_id,
        } if session_id.as_str() == "session-1"
    ));
    assert!(matches!(
        app_event_rx.try_recv().expect("second update should be emitted"),
        AppEvent::ReviewRequestStatusUpdated {
            generation: 7,
            result: Err(error),
            session_id,
        } if session_id.as_str() == "session-2" && error == "forge unavailable"
    ));
    assert!(app_event_rx.try_recv().is_err());
}

#[test]
/// Same polling inputs keep the published generation stable while changed
/// inputs bump it, so in-flight results are only discarded when targets
/// actually moved.
fn publish_context_bumps_generation_only_on_changed_inputs() {
    // Arrange
    let (command_tx, _command_rx) = mpsc::unbounded_channel();
    let initial_context = sync_context_fixture(0, Vec::new());
    let (context_tx, context_rx) = watch::channel(initial_context);
    let (sync_handle, _viewed_context_rx) = SyncHandle::new(command_tx, context_tx);

    // Act
    sync_handle.publish_context(sync_context_fixture(0, Vec::new()));
    let unchanged_generation = context_rx.borrow().generation;
    sync_handle.publish_context(sync_context_fixture(
        0,
        vec![review_request_sync_target("session-1", None)],
    ));
    let changed_generation = context_rx.borrow().generation;

    // Assert
    assert_eq!(unchanged_generation, 0);
    assert_eq!(changed_generation, 1);
}

#[test]
/// Refresh-timestamp churn on a linked review request must not register
/// as a polling-input change, otherwise every successful refresh would
/// invalidate in-flight results of the same pass.
fn same_polling_inputs_ignores_linked_refresh_timestamp() {
    // Arrange
    let mut earlier_linked = linked_review_request("#42", ReviewRequestState::Open);
    earlier_linked.last_refreshed_at = 100;
    let mut later_linked = linked_review_request("#42", ReviewRequestState::Open);
    later_linked.last_refreshed_at = 200;
    let earlier_context = sync_context_fixture(
        0,
        vec![review_request_sync_target(
            "session-1",
            Some(earlier_linked),
        )],
    );
    let later_context = sync_context_fixture(
        0,
        vec![review_request_sync_target("session-1", Some(later_linked))],
    );

    // Act
    let same_inputs = earlier_context.same_polling_inputs(&later_context);

    // Assert
    assert!(same_inputs);
}

#[test]
/// A linked review request changing state is a polling-input change so
/// the generation bumps and stale results are discarded.
fn same_polling_inputs_detects_linked_state_change() {
    // Arrange
    let open_context = sync_context_fixture(
        0,
        vec![review_request_sync_target(
            "session-1",
            Some(linked_review_request("#42", ReviewRequestState::Open)),
        )],
    );
    let merged_context = sync_context_fixture(
        0,
        vec![review_request_sync_target(
            "session-1",
            Some(linked_review_request("#42", ReviewRequestState::Merged)),
        )],
    );

    // Act
    let same_inputs = open_context.same_polling_inputs(&merged_context);

    // Assert
    assert!(!same_inputs);
}

#[tokio::test]
/// A project whose explicit sync is still running skips its background
/// fetch, so the fetch cannot race the sync's pull and push, and fetches
/// again once that sync reports back.
async fn refresh_pass_defers_fetch_while_project_sync_runs() {
    // Arrange
    let mut mock_git_client = repo_root_git_client(2);
    mock_git_client
        .expect_fetch_remote()
        .once()
        .returning(|_, _| Box::pin(async { Ok(()) }));
    mock_git_client
        .expect_branch_tracking_statuses()
        .times(2)
        .returning(|_| Box::pin(async { Ok(HashMap::new()) }));
    let context = SyncContext {
        git_client: Arc::new(mock_git_client),
        ..sync_context_fixture(0, Vec::new())
    };
    let project_id = context.project_id;
    let (_context_tx, context_rx) = watch::channel(context);
    let (mut orchestrator, mut app_event_rx) = orchestrator_for(context_rx).await;
    orchestrator
        .sync_main_tasks
        .running_project_ids
        .insert(project_id);

    // Act
    orchestrator.run_refresh_pass(ReviewPass::Skip).await;
    orchestrator.finish_sync_main(&SyncMainFinished {
        project_id,
        succeeded: false,
    });
    orchestrator.run_refresh_pass(ReviewPass::Skip).await;

    // Assert
    for _ in 0..2 {
        assert!(matches!(
            app_event_rx.try_recv(),
            Ok(AppEvent::GitStatusUpdated { .. })
        ));
    }
    assert!(orchestrator.sync_main_tasks.running_project_ids.is_empty());
}

#[tokio::test]
/// Repeated failures back the target off and surface one workflow notice
/// at the threshold instead of retrying silently at full rate.
async fn record_review_sync_outcome_backs_off_and_notifies_after_threshold() {
    // Arrange
    let (_context_tx, context_rx) = watch::channel(sync_context_fixture(0, Vec::new()));
    let (mut orchestrator, mut app_event_rx) = orchestrator_for(context_rx).await;
    let target = review_request_sync_target("session-1", None);
    let failure: Result<SyncReviewRequestTaskResult, String> = Err("gh exploded".to_string());

    // Act
    orchestrator.record_review_sync_outcome(&target, &failure, 0);
    let retryable_next_pass = !orchestrator.is_target_backed_off(&target.session_id, 1);
    orchestrator.record_review_sync_outcome(&target, &failure, 1);
    orchestrator.record_review_sync_outcome(&target, &failure, 3);

    // Assert
    assert!(retryable_next_pass);
    assert!(orchestrator.is_target_backed_off(&target.session_id, 6));
    assert!(!orchestrator.is_target_backed_off(&target.session_id, 7));
    let notice_event = app_event_rx
        .try_recv()
        .expect("third consecutive failure should surface one notice");
    assert!(matches!(
        notice_event,
        AppEvent::SessionWorkflowNoticeUpdated { ref notice, ref session_id }
            if session_id.as_str() == "session-1"
                && notice.contains("3 consecutive failures")
                && notice.contains("gh exploded")
    ));
    assert!(
        app_event_rx.try_recv().is_err(),
        "only the threshold failure should emit a notice"
    );
}

#[tokio::test]
/// One success clears the failure state so the target is polled at the
/// normal cadence again.
async fn record_review_sync_outcome_success_resets_backoff() {
    // Arrange
    let (_context_tx, context_rx) = watch::channel(sync_context_fixture(0, Vec::new()));
    let (mut orchestrator, _app_event_rx) = orchestrator_for(context_rx).await;
    let target = review_request_sync_target("session-1", None);
    let failure: Result<SyncReviewRequestTaskResult, String> = Err("gh exploded".to_string());
    let success = Ok(SyncReviewRequestTaskResult {
        attention: None,
        outcome: session::SyncReviewRequestOutcome::NoReviewRequest,
        summary: None,
    });

    // Act
    orchestrator.record_review_sync_outcome(&target, &failure, 0);
    orchestrator.record_review_sync_outcome(&target, &failure, 1);
    orchestrator.record_review_sync_outcome(&target, &success, 4);

    // Assert
    assert!(!orchestrator.is_target_backed_off(&target.session_id, 5));
    assert!(!orchestrator.is_target_backed_off(&target.session_id, 0));
}

#[tokio::test]
/// A scheduled review pass also reads the active page's open node pull
/// requests and sends each reading with the context's generation; a forced
/// one leaves them to the schedule.
async fn scheduled_refresh_pass_polls_the_active_page_node_pull_requests() {
    // Arrange: a pass traces its phases, which span-counting tests read.
    let _provider_guard = TRACER_PROVIDER_LOCK.lock().await;
    let db = crate::infra::db::AppRepositories::in_memory()
        .await
        .expect("store");
    let project = db
        .projects()
        .upsert_project("/tmp/project", None)
        .await
        .expect("project");
    db.sessions()
        .insert_session("session-1", "gpt-5.6-sol", "main", "Review", project)
        .await
        .expect("session");
    let worktree = ag_session::TaskWorktreeId {
        session_id: "session-1".into(),
        worktree_id: "api".to_string(),
    };
    seed_open_node_pull_request(&db, &worktree, 1, &"1".repeat(40)).await;
    let mut review_request_client = MockReviewRequestClient::new();
    review_request_client
        .expect_detect_remote()
        .returning(|url| ag_forge::detect_remote(&url));
    review_request_client
        .expect_review_request_head()
        .once()
        .returning(move |_, display_id| {
            let head = ag_forge::ReviewRequestHead {
                display_id,
                head_commit: "1".repeat(40),
                is_draft: false,
                state: ag_forge::ReviewRequestState::Merged,
                target_branch: "main".to_string(),
                title: "Add api".to_string(),
                web_url: String::new(),
            };

            Box::pin(async move { Ok(head) })
        });
    let context = SyncContext {
        git_client: Arc::new(quiet_git_client(2, 2)),
        node_pull_requests: Some(crate::app::node_pull_request_sync::NodePullRequestSources {
            clock: crate::infra::clock::from_environment(),
            db,
            session_ids: vec!["session-1".into()],
        }),
        review_request_client: Arc::new(review_request_client),
        ..sync_context_fixture(4, Vec::new())
    };
    let (_context_tx, context_rx) = watch::channel(context);
    let (mut orchestrator, mut app_event_rx) = orchestrator_for(context_rx).await;

    // Act
    orchestrator.run_refresh_pass(ReviewPass::Forced).await;
    orchestrator.run_refresh_pass(ReviewPass::Scheduled).await;

    // Assert: the head mock answers once, so only one pass read it.
    let polls = std::iter::from_fn(|| app_event_rx.try_recv().ok())
        .filter_map(|event| match event {
            AppEvent::NodePullRequestPolled { generation, poll } => {
                Some((generation, poll.display_id, poll.reading.state))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        polls,
        [(
            4,
            "#1".to_string(),
            ag_session::NodePullRequestState::Merged
        )]
    );
}

#[test]
/// Every second periodic tick includes a scheduled review-request pass.
fn review_pass_for_tick_schedules_every_second_tick() {
    // Arrange / Act / Assert
    assert_eq!(ReviewPass::for_tick(0), ReviewPass::Scheduled);
    assert_eq!(ReviewPass::for_tick(1), ReviewPass::Skip);
    assert_eq!(ReviewPass::for_tick(2), ReviewPass::Scheduled);
}

#[tokio::test]
/// A target whose result repeats for the idle threshold is polled once per
/// idle interval, unless its watched checks are still running or it waits in
/// the merge queue.
async fn record_review_sync_outcome_idles_unchanged_targets_unless_checks_run() {
    // Arrange
    let open_result = sync_task_result_from_summary(
        test_review_request_summary("#42", ReviewRequestState::Open),
        None,
    );
    let mut queued_summary = test_review_request_summary("#42", ReviewRequestState::Open);
    queued_summary.status_summary = Some("Mergeable, In merge queue".to_string());
    let queued_result = sync_task_result_from_summary(queued_summary, None);
    let watched_result = |has_pending_checks| SyncReviewRequestTaskResult {
        attention: Some(Ok(ag_forge::ReviewRequestAttention {
            has_pending_checks,
            head_commit: "abc1234".to_string(),
            ..ag_forge::ReviewRequestAttention::default()
        })),
        ..open_result.clone()
    };
    let cases = [
        ("unwatched", open_result.clone(), true),
        ("watched_checks_settled", watched_result(false), true),
        ("watched_checks_running", watched_result(true), false),
        ("in_merge_queue", queued_result, false),
    ];
    let target = review_request_sync_target(
        "session-1",
        Some(linked_review_request("#42", ReviewRequestState::Open)),
    );
    for (case, task_result, expects_idle) in cases {
        let (_context_tx, context_rx) = watch::channel(sync_context_fixture(0, Vec::new()));
        let (mut orchestrator, _app_event_rx) = orchestrator_for(context_rx).await;
        let result = Ok(task_result);

        // Act
        for review_pass_index in 0..3 {
            orchestrator.record_review_sync_outcome(&target, &result, review_pass_index);
        }
        let idle_below_threshold = orchestrator.is_target_idle(&target, 3);
        orchestrator.record_review_sync_outcome(&target, &result, 3);

        // Assert
        assert!(!idle_below_threshold, "{case}");
        assert_eq!(
            orchestrator.is_target_idle(&target, 4),
            expects_idle,
            "{case}"
        );
        assert_eq!(
            orchestrator.is_target_idle(&target, 7),
            expects_idle,
            "{case}"
        );
        assert!(!orchestrator.is_target_idle(&target, 8), "{case}");
    }
}

#[tokio::test]
/// A changed polling key, a changed result, or a failure returns an idle
/// target to the full cadence, while an unchanged idle poll keeps it idle.
async fn idle_review_target_returns_to_full_cadence_on_change() {
    // Arrange
    let (_context_tx, context_rx) = watch::channel(sync_context_fixture(0, Vec::new()));
    let (mut orchestrator, _app_event_rx) = orchestrator_for(context_rx).await;
    let target = review_request_sync_target(
        "session-1",
        Some(linked_review_request("#42", ReviewRequestState::Open)),
    );
    let mut watched_target = target.clone();
    watched_target.is_watched = true;
    let unchanged = Ok(sync_task_result_from_summary(
        test_review_request_summary("#42", ReviewRequestState::Open),
        None,
    ));
    let changed = Ok(sync_task_result_from_summary(
        ReviewRequestSummary {
            status_summary: Some("Approved".to_string()),
            ..test_review_request_summary("#42", ReviewRequestState::Open)
        },
        None,
    ));
    let failure: Result<SyncReviewRequestTaskResult, String> = Err("gh exploded".to_string());
    for review_pass_index in 0..4 {
        orchestrator.record_review_sync_outcome(&target, &unchanged, review_pass_index);
    }

    // Act
    let idle_after_key_change = orchestrator.is_target_idle(&watched_target, 4);
    orchestrator.record_review_sync_outcome(&target, &unchanged, 8);
    let idle_after_unchanged_idle_poll = orchestrator.is_target_idle(&target, 12);
    orchestrator.record_review_sync_outcome(&target, &changed, 13);
    let idle_after_changed_result = orchestrator.is_target_idle(&target, 14);
    orchestrator.record_review_sync_outcome(&target, &failure, 14);

    // Assert
    assert!(!idle_after_key_change);
    assert!(idle_after_unchanged_idle_poll);
    assert!(!idle_after_changed_result);
    assert!(!orchestrator.is_target_idle(&target, 0));
}

#[tokio::test]
/// Scheduled passes leave an idle target without forge calls and count it,
/// while a forced pass polls it at once.
async fn collect_review_request_updates_skips_idle_targets_unless_forced() {
    // Arrange
    let mock_git_client = MockGitClient::new();
    let mut mock_review_request_client = MockReviewRequestClient::new();
    mock_review_request_client
        .expect_detect_remote()
        .times(5)
        .returning(|repo_url| ag_forge::detect_remote(&repo_url));
    mock_review_request_client
        .expect_refresh_review_request()
        .times(5)
        .returning(|_, _| {
            Box::pin(async { Ok(test_review_request_summary("#42", ReviewRequestState::Open)) })
        });
    let context = SyncContext {
        git_client: Arc::new(mock_git_client),
        review_request_client: Arc::new(mock_review_request_client),
        ..sync_context_fixture(
            0,
            vec![review_request_sync_target(
                "session-1",
                Some(linked_review_request("#42", ReviewRequestState::Open)),
            )],
        )
    };
    let (_context_tx, context_rx) = watch::channel(sync_context_fixture(0, Vec::new()));
    let (mut orchestrator, _app_event_rx) = recorded_orchestrator_for(context_rx).await;
    for _ in 0..4 {
        orchestrator
            .collect_review_request_updates(&context, true, false)
            .await;
    }

    // Act
    let (scheduled_updates, scheduled_idle_targets) = orchestrator
        .collect_review_request_updates(&context, true, false)
        .await;
    let (forced_updates, forced_idle_targets) = orchestrator
        .collect_review_request_updates(&context, true, true)
        .await;

    // Assert
    assert!(scheduled_updates.is_empty());
    assert_eq!(scheduled_idle_targets, 1);
    assert_eq!(forced_updates.len(), 1);
    assert_eq!(forced_idle_targets, 0);
}

#[tokio::test]
/// A project sync's review pass, whose targets may be another project's,
/// keeps the backoff of the polled targets, which only a polling pass
/// forgets once they leave its targets.
async fn only_a_polling_review_pass_forgets_targets_it_does_not_hold() {
    // Arrange
    let (_context_tx, context_rx) = watch::channel(sync_context_fixture(0, Vec::new()));
    let (mut orchestrator, _app_event_rx) = orchestrator_for(context_rx).await;
    let polled_target = review_request_sync_target("polled-session", None);
    let failure: Result<SyncReviewRequestTaskResult, String> = Err("gh exploded".to_string());
    orchestrator.record_review_sync_outcome(&polled_target, &failure, 0);
    let other_targets_context = sync_context_fixture(0, Vec::new());

    // Act
    orchestrator
        .collect_review_request_updates(&other_targets_context, false, true)
        .await;
    let is_kept_by_sync = orchestrator.is_target_backed_off(&polled_target.session_id, 0);
    orchestrator
        .collect_review_request_updates(&other_targets_context, true, false)
        .await;

    // Assert
    assert!(is_kept_by_sync);
    assert!(!orchestrator.is_target_backed_off(&polled_target.session_id, 0));
}

#[tokio::test]
/// Verifies session git-status selection maps branch comparisons back to
/// session ids, comparing by name when the base is not a local branch.
async fn session_git_statuses_collects_all_target_statuses() {
    // Arrange
    let repo_root = Path::new("/tmp/sync-session-statuses");
    let branch_tracking_statuses = HashMap::from([
        tracked_branch("wt/session-a", "a1", Some((7, 0))),
        tracked_branch("wt/session-b", "b1", Some((0, 4))),
    ]);
    let session_git_status_targets = vec![
        SessionGitStatusTarget {
            base_branch: "main".to_string(),
            branch_name: "wt/session-a".to_string(),
            session_id: "session-a".into(),
        },
        SessionGitStatusTarget {
            base_branch: "develop".to_string(),
            branch_name: "wt/session-b".to_string(),
            session_id: "session-b".into(),
        },
    ];
    let mut mock_git_client = MockGitClient::new();
    mock_git_client
        .expect_get_ref_ahead_behind()
        .times(2)
        .returning(|_, left_ref, right_ref| {
            Box::pin(async move {
                match (left_ref.as_str(), right_ref.as_str()) {
                    ("wt/session-a", "main") => Ok((2, 1)),
                    ("wt/session-b", "develop") => Ok((0, 0)),
                    _ => Err(GitError::OutputParse("unexpected ref pair".to_string())),
                }
            })
        });
    mock_git_client
        .expect_has_merge_conflicts()
        .once()
        .withf(|repo_path, source_branch, target_branch| {
            repo_path == Path::new("/tmp/sync-session-statuses")
                && source_branch == "wt/session-a"
                && target_branch == "main"
        })
        .returning(|_, _, _| Box::pin(async { Ok(true) }));

    // Act
    let statuses = BaseComparisonCache::default()
        .session_git_statuses(
            &branch_tracking_statuses,
            repo_root,
            &session_git_status_targets,
            &mock_git_client,
        )
        .await;

    // Assert
    assert_eq!(
        statuses.get("session-a"),
        Some(&SessionGitStatus {
            base_status: Some((2, 1)),
            has_merge_conflict: Some(true),
            remote_status: Some((7, 0)),
        })
    );
    assert_eq!(
        statuses.get("session-b"),
        Some(&SessionGitStatus {
            base_status: Some((0, 0)),
            has_merge_conflict: Some(false),
            remote_status: Some((0, 4)),
        })
    );
}

#[tokio::test]
/// Verifies session branches without tracked status degrade to `None`
/// without affecting the rest of the snapshot.
async fn session_git_statuses_keeps_failed_targets_as_none() {
    // Arrange
    let repo_root = Path::new("/tmp/sync-session-statuses-error");
    let branch_tracking_statuses = HashMap::new();
    let session_git_status_targets = vec![SessionGitStatusTarget {
        base_branch: "main".to_string(),
        branch_name: "wt/session-a".to_string(),
        session_id: "session-a".into(),
    }];
    let mut mock_git_client = MockGitClient::new();
    mock_git_client
        .expect_get_ref_ahead_behind()
        .once()
        .returning(|_, _, _| {
            Box::pin(async {
                Err(GitError::OutputParse(
                    "failed to compare session branch".to_string(),
                ))
            })
        });

    // Act
    let statuses = BaseComparisonCache::default()
        .session_git_statuses(
            &branch_tracking_statuses,
            repo_root,
            &session_git_status_targets,
            &mock_git_client,
        )
        .await;

    // Assert
    assert_eq!(
        statuses.get("session-a"),
        Some(&SessionGitStatus {
            base_status: None,
            has_merge_conflict: None,
            remote_status: None,
        })
    );
}

#[tokio::test]
/// Verifies a failed conflict probe stays unknown without dropping valid
/// ahead/behind information, and is retried on the next pass instead of
/// being reused.
async fn session_git_statuses_keeps_failed_conflict_probe_unknown() {
    // Arrange
    let repo_root = Path::new("/tmp/sync-session-conflict-error");
    let branch_tracking_statuses = HashMap::from([
        tracked_branch("main", "m1", None),
        tracked_branch("wt/session-a", "a1", None),
    ]);
    let session_git_status_targets = vec![session_git_status_target("session-a")];
    let mut mock_git_client = MockGitClient::new();
    mock_git_client
        .expect_get_ref_ahead_behind()
        .times(2)
        .returning(|_, _, _| Box::pin(async { Ok((1, 2)) }));
    mock_git_client
        .expect_has_merge_conflicts()
        .times(2)
        .returning(|_, _, _| {
            Box::pin(async {
                Err(GitError::OutputParse(
                    "failed to compute merge tree".to_string(),
                ))
            })
        });
    let mut base_comparison_cache = BaseComparisonCache::default();

    // Act
    for _ in 0..2 {
        let statuses = base_comparison_cache
            .session_git_statuses(
                &branch_tracking_statuses,
                repo_root,
                &session_git_status_targets,
                &mock_git_client,
            )
            .await;

        // Assert
        assert_eq!(
            statuses.get("session-a"),
            Some(&SessionGitStatus {
                base_status: Some((1, 2)),
                has_merge_conflict: None,
                remote_status: None,
            })
        );
    }
    assert!(base_comparison_cache.comparisons.is_empty());
}

#[tokio::test]
/// Verifies unchanged commit pairs are compared once across passes and
/// shared between sessions, and branches at their base tip skip Git.
async fn session_git_statuses_reuses_unchanged_commit_comparisons() {
    // Arrange
    let repo_root = Path::new("/tmp/sync-session-cache");
    let branch_tracking_statuses = HashMap::from([
        tracked_branch("main", "m1", None),
        tracked_branch("wt/session-a", "a1", Some((1, 0))),
        tracked_branch("wt/session-b", "a1", None),
        tracked_branch("wt/session-c", "m1", None),
    ]);
    let session_git_status_targets = vec![
        session_git_status_target("session-a"),
        session_git_status_target("session-b"),
        session_git_status_target("session-c"),
    ];
    let mut mock_git_client = MockGitClient::new();
    mock_git_client
        .expect_get_ref_ahead_behind()
        .once()
        .withf(|repo_path, left_ref, right_ref| {
            repo_path == Path::new("/tmp/sync-session-cache")
                && left_ref == "a1"
                && right_ref == "m1"
        })
        .returning(|_, _, _| Box::pin(async { Ok((2, 1)) }));
    mock_git_client
        .expect_has_merge_conflicts()
        .once()
        .withf(|_, source_branch, target_branch| source_branch == "a1" && target_branch == "m1")
        .returning(|_, _, _| Box::pin(async { Ok(true) }));
    let mut base_comparison_cache = BaseComparisonCache::default();
    let diverged = SessionGitStatus {
        base_status: Some((2, 1)),
        has_merge_conflict: Some(true),
        remote_status: None,
    };

    // Act
    for _ in 0..2 {
        let statuses = base_comparison_cache
            .session_git_statuses(
                &branch_tracking_statuses,
                repo_root,
                &session_git_status_targets,
                &mock_git_client,
            )
            .await;

        // Assert
        assert_eq!(
            statuses.get("session-a"),
            Some(&SessionGitStatus {
                remote_status: Some((1, 0)),
                ..diverged
            })
        );
        assert_eq!(statuses.get("session-b"), Some(&diverged));
        assert_eq!(
            statuses.get("session-c"),
            Some(&SessionGitStatus {
                base_status: Some((0, 0)),
                has_merge_conflict: Some(false),
                remote_status: None,
            })
        );
    }
}

#[tokio::test]
/// Verifies moved commits and a different repository are compared again,
/// and only the latest pass's commit pairs stay cached.
async fn session_git_statuses_recompares_moved_commits_and_other_repositories() {
    // Arrange
    let session_git_status_targets = vec![session_git_status_target("session-a")];
    let mut mock_git_client = MockGitClient::new();
    let mut sequence = Sequence::new();
    for (repo_root, head_commit, ahead) in [
        ("/tmp/sync-repo-a", "a1", 1),
        ("/tmp/sync-repo-a", "a2", 2),
        ("/tmp/sync-repo-b", "a2", 3),
    ] {
        mock_git_client
            .expect_get_ref_ahead_behind()
            .once()
            .in_sequence(&mut sequence)
            .withf(move |repo_path, left_ref, right_ref| {
                repo_path == Path::new(repo_root) && left_ref == head_commit && right_ref == "m1"
            })
            .returning(move |_, _, _| Box::pin(async move { Ok((ahead, 0)) }));
    }
    let mut base_comparison_cache = BaseComparisonCache::default();
    let mut base_statuses = Vec::new();

    // Act
    for (repo_root, head_commit) in [
        ("/tmp/sync-repo-a", "a1"),
        ("/tmp/sync-repo-a", "a2"),
        ("/tmp/sync-repo-b", "a2"),
    ] {
        let branch_tracking_statuses = HashMap::from([
            tracked_branch("main", "m1", None),
            tracked_branch("wt/session-a", head_commit, None),
        ]);
        let statuses = base_comparison_cache
            .session_git_statuses(
                &branch_tracking_statuses,
                Path::new(repo_root),
                &session_git_status_targets,
                &mock_git_client,
            )
            .await;
        base_statuses.push(statuses["session-a"].base_status);
    }

    // Assert
    assert_eq!(base_statuses, [Some((1, 0)), Some((2, 0)), Some((3, 0))]);
    assert_eq!(
        base_comparison_cache.comparisons.keys().collect::<Vec<_>>(),
        [&CommitPair {
            base_commit: "m1".to_string(),
            head_commit: "a2".to_string(),
        }]
    );
}

#[test]
/// Verifies open summaries keep their forge status text in the sync
/// outcome.
fn sync_task_result_from_open_summary_maps_open_outcome() {
    // Arrange
    let mut summary = test_review_request_summary("#42", ReviewRequestState::Open);
    summary.status_summary = Some("Checks passing".to_string());

    // Act
    let result = sync_task_result_from_summary(summary, None);

    // Assert
    assert_eq!(
        result.outcome,
        session::SyncReviewRequestOutcome::Open {
            display_id: "#42".to_string(),
            status_summary: Some("Checks passing".to_string()),
        }
    );
    assert!(result.summary.is_some());
}

#[tokio::test]
/// Verifies refresh requests act on the repository the session's recorded
/// remote names, never reading the worktree's configuration.
async fn sync_review_request_status_acts_on_the_recorded_remote() {
    // Arrange
    let folder = PathBuf::from("/tmp/session-worktree");
    let linked = crate::domain::session::ReviewRequest {
        last_refreshed_at: 42,
        summary: test_review_request_summary("#42", ReviewRequestState::Open),
    };
    let expected_remote = ag_forge::ForgeRemote {
        forge_kind: ForgeKind::GitHub,
        host: "github.com".to_string(),
        namespace: "agentty-xyz".to_string(),
        project: "agentty".to_string(),
        repo_url: "https://github.com/agentty-xyz/agentty.git".to_string(),
        web_url: "https://github.com/agentty-xyz/agentty".to_string(),
    };
    let expected_summary = test_review_request_summary("#42", ReviewRequestState::Merged);
    let repositories = repositories_with_recorded_remote().await;
    let mut mock_git_client = MockGitClient::new();
    mock_git_client
        .expect_head_hash()
        .once()
        .returning(|_| Box::pin(async { Ok("abc1234def5678".to_string()) }));
    let mut mock_review_request_client = MockReviewRequestClient::new();
    mock_review_request_client
        .expect_detect_remote()
        .once()
        .withf(|repo_url| repo_url == "https://github.com/agentty-xyz/agentty")
        .returning(|_| {
            Ok(ag_forge::ForgeRemote {
                forge_kind: ForgeKind::GitHub,
                host: "github.com".to_string(),
                namespace: "agentty-xyz".to_string(),
                project: "agentty".to_string(),
                repo_url: "https://github.com/agentty-xyz/agentty.git".to_string(),
                web_url: "https://github.com/agentty-xyz/agentty".to_string(),
            })
        });
    mock_review_request_client
        .expect_refresh_review_request()
        .once()
        .withf({
            let expected_remote = expected_remote.clone();
            move |candidate_remote, display_id| {
                candidate_remote == &expected_remote && display_id == "#42"
            }
        })
        .returning({
            let expected_summary = expected_summary.clone();
            move |_, _| {
                let expected_summary = expected_summary.clone();

                Box::pin(async move { Ok(expected_summary) })
            }
        });

    // Act
    let result = sync_review_request_status(
        &review_sync_target(folder, Some(linked), None, false),
        (&repositories, &mock_git_client),
        &mock_review_request_client,
        &Ok(ReviewWatchConfig::default()),
    )
    .await
    .expect("sync should succeed");

    // Assert
    assert_eq!(
        result.outcome,
        session::SyncReviewRequestOutcome::Merged {
            display_id: "#42".to_string(),
            session_head_hash: Some("abc1234def5678".to_string()),
        }
    );
}

#[tokio::test]
/// Verifies linked review-request sync can still observe terminal PR state
/// after the session worktree remote can no longer be resolved.
async fn sync_review_request_status_falls_back_to_linked_web_url() {
    // Arrange
    let folder = PathBuf::from("/tmp/missing-session-worktree");
    let linked = crate::domain::session::ReviewRequest {
        last_refreshed_at: 42,
        summary: ReviewRequestSummary {
            web_url: "https://github.com/agentty-xyz/agentty/pull/42".to_string(),
            ..test_review_request_summary("#42", ReviewRequestState::Open)
        },
    };
    let expected_remote = ag_forge::ForgeRemote {
        forge_kind: ForgeKind::GitHub,
        host: "github.com".to_string(),
        namespace: "agentty-xyz".to_string(),
        project: "agentty".to_string(),
        repo_url: "https://github.com/agentty-xyz/agentty".to_string(),
        web_url: "https://github.com/agentty-xyz/agentty".to_string(),
    };
    let expected_summary = test_review_request_summary("#42", ReviewRequestState::Merged);
    let mut mock_git_client = MockGitClient::new();
    mock_git_client.expect_head_hash().once().returning(|_| {
        Box::pin(async {
            Err(GitError::CommandFailed {
                command: "git rev-parse HEAD".to_string(),
                stderr: "not a git repository".to_string(),
            })
        })
    });
    let mut mock_review_request_client = MockReviewRequestClient::new();
    mock_review_request_client
        .expect_detect_remote()
        .once()
        .withf(|repo_url| repo_url == "https://github.com/agentty-xyz/agentty")
        .returning({
            let expected_remote = expected_remote.clone();
            move |_| Ok(expected_remote.clone())
        });
    mock_review_request_client
        .expect_refresh_review_request()
        .once()
        .withf({
            let expected_remote = expected_remote.clone();
            move |candidate_remote, display_id| {
                candidate_remote == &expected_remote && display_id == "#42"
            }
        })
        .returning({
            let expected_summary = expected_summary.clone();
            move |_, _| {
                let expected_summary = expected_summary.clone();

                Box::pin(async move { Ok(expected_summary) })
            }
        });

    // Act
    let result = sync_review_request_status(
        &review_sync_target(folder, Some(linked), None, false),
        (&empty_repositories().await, &mock_git_client),
        &mock_review_request_client,
        &Ok(ReviewWatchConfig::default()),
    )
    .await
    .expect("sync should use the linked review-request URL fallback");

    // Assert
    assert_eq!(
        result.outcome,
        session::SyncReviewRequestOutcome::Merged {
            display_id: "#42".to_string(),
            session_head_hash: None,
        }
    );
}

#[tokio::test]
/// Verifies refresh, discovery, and fallback failures surface as sync errors
/// while discovered or missing review requests map to their outcomes.
async fn sync_review_request_status_maps_refresh_and_discovery_outcomes() {
    // Arrange
    let gitlab_linked = crate::domain::session::ReviewRequest {
        last_refreshed_at: 0,
        summary: ReviewRequestSummary {
            web_url: "https://gitlab.com/org/repo/-/merge_requests/5".to_string(),
            ..test_review_request_summary_with_forge(
                "!5",
                ReviewRequestState::Open,
                ForgeKind::GitLab,
            )
        },
    };
    let cases: [(
        &str,
        Option<crate::domain::session::ReviewRequest>,
        Result<session::SyncReviewRequestOutcome, &str>,
    ); 6] = [
        (
            "refresh_error",
            Some(linked_review_request("#42", ReviewRequestState::Open)),
            Err("GitHub review-request operation failed: refresh failed"),
        ),
        (
            "unpublished",
            None,
            Err("Session branch has not been published yet"),
        ),
        (
            "find_error",
            None,
            Err("GitHub review-request operation failed: lookup failed"),
        ),
        (
            "found_open",
            None,
            Ok(session::SyncReviewRequestOutcome::Open {
                display_id: "#42".to_string(),
                status_summary: None,
            }),
        ),
        (
            "not_found",
            None,
            Ok(session::SyncReviewRequestOutcome::NoReviewRequest),
        ),
        (
            "fallback_detect_error",
            Some(gitlab_linked),
            Err("GitLab review-request operation failed: remote rejected"),
        ),
    ];
    for (case, linked, expected) in cases {
        let (mock_git_client, mock_review_request_client) = review_status_sync_clients(case);
        let published_upstream_ref =
            (case != "unpublished").then(|| "origin/wt/session-id".to_string());

        // Act
        let result = sync_review_request_status(
            &review_sync_target(
                PathBuf::from("/tmp/session-worktree"),
                linked,
                published_upstream_ref,
                false,
            ),
            (
                &if case == "fallback_detect_error" {
                    empty_repositories().await
                } else {
                    repositories_with_recorded_remote().await
                },
                &mock_git_client,
            ),
            &mock_review_request_client,
            &Ok(ReviewWatchConfig::default()),
        )
        .await;

        // Assert
        match expected {
            Ok(expected_outcome) => {
                assert_eq!(result.expect(case).outcome, expected_outcome, "{case}");
            }
            Err(expected_error) => {
                let error = result.expect_err(case);
                assert!(error.contains(expected_error), "{case}: {error}");
            }
        }
    }
}

/// Builds one forge operation failure carrying `message`.
fn forge_failure(forge_kind: ForgeKind, message: &str) -> ag_forge::ReviewRequestError {
    ag_forge::ReviewRequestError::OperationFailed {
        forge_kind,
        message: message.to_string(),
    }
}

/// Builds Git and forge clients that drive one review-status sync `case`.
fn review_status_sync_clients(case: &'static str) -> (MockGitClient, MockReviewRequestClient) {
    let mock_git_client = MockGitClient::new();
    let mut mock_review_request_client = MockReviewRequestClient::new();
    mock_review_request_client
        .expect_detect_remote()
        .once()
        .returning(move |repo_url| {
            if case == "fallback_detect_error" {
                assert_eq!(repo_url, "https://gitlab.com/org/repo");

                return Err(forge_failure(ForgeKind::GitLab, "remote rejected"));
            }

            ag_forge::detect_remote(&repo_url)
        });
    mock_review_request_client
        .expect_refresh_review_request()
        .times(usize::from(case == "refresh_error"))
        .returning(move |_, _| {
            Box::pin(async move { Err(forge_failure(ForgeKind::GitHub, "refresh failed")) })
        });
    mock_review_request_client
        .expect_find_by_source_branch()
        .times(usize::from(matches!(
            case,
            "find_error" | "found_open" | "not_found"
        )))
        .withf(|_, source_branch| source_branch == "wt/session-id")
        .returning(move |_, _| {
            Box::pin(async move {
                match case {
                    "find_error" => Err(forge_failure(ForgeKind::GitHub, "lookup failed")),
                    "found_open" => Ok(Some(test_review_request_summary(
                        "#42",
                        ReviewRequestState::Open,
                    ))),
                    _ => Ok(None),
                }
            })
        });

    (mock_git_client, mock_review_request_client)
}

#[test]
/// Verifies GitLab merge-request URLs with and without the `/-/` separator
/// resolve back to their repository URL.
fn review_request_repo_url_supports_gitlab_merge_request_paths() {
    // Arrange
    let cases = [
        (
            "https://gitlab.com/org/repo/-/merge_requests/5/",
            Some("https://gitlab.com/org/repo"),
        ),
        (
            "https://gitlab.example.com/org/repo/merge_requests/6",
            Some("https://gitlab.example.com/org/repo"),
        ),
        ("https://gitlab.example.com/org/repo", None),
    ];

    for (web_url, expected_repo_url) in cases {
        let review_request = crate::domain::session::ReviewRequest {
            last_refreshed_at: 0,
            summary: ReviewRequestSummary {
                web_url: web_url.to_string(),
                ..test_review_request_summary_with_forge(
                    "!5",
                    ReviewRequestState::Open,
                    ForgeKind::GitLab,
                )
            },
        };

        // Act
        let repo_url = review_request_repo_url(&review_request);

        // Assert
        assert_eq!(repo_url.as_deref(), expected_repo_url, "{web_url}");
    }
}

#[tokio::test]
/// Backed-off targets are skipped, and stale contexts stop the pass before
/// or after a target refresh without returning updates.
async fn collect_review_request_pass_updates_skips_backed_off_and_stale_targets() {
    // Arrange
    let targets = vec![review_request_sync_target("session-1", None)];
    let (context_tx, context_rx) = watch::channel(sync_context_fixture(0, targets.clone()));
    let context_tx = Arc::new(context_tx);
    let (mut orchestrator, _app_event_rx) = recorded_orchestrator_for(context_rx).await;
    let failure: Result<SyncReviewRequestTaskResult, String> = Err("gh exploded".to_string());
    orchestrator.record_review_sync_outcome(&targets[0], &failure, 0);
    orchestrator.record_review_sync_outcome(&targets[0], &failure, 1);
    let backed_off_context = sync_context_fixture(0, targets.clone());
    let mut mock_review_request_client = MockReviewRequestClient::new();
    mock_review_request_client
        .expect_detect_remote()
        .once()
        .returning({
            let context_tx = Arc::clone(&context_tx);
            move |repo_url| {
                context_tx.send_modify(|context| context.generation = 1);

                Err(ag_forge::ReviewRequestError::UnsupportedRemote { repo_url })
            }
        });
    let stale_after_refresh_context = SyncContext {
        review_request_client: Arc::new(mock_review_request_client),
        ..sync_context_fixture(0, targets.clone())
    };
    let stale_before_refresh_context = sync_context_fixture(0, targets);

    // Act
    let backed_off_updates = orchestrator
        .collect_review_request_pass_updates(&backed_off_context, true, false)
        .await;
    orchestrator.review_schedule.retain(|_| false);
    let stale_after_refresh_updates = orchestrator
        .collect_review_request_pass_updates(&stale_after_refresh_context, true, false)
        .await;
    let stale_before_refresh_updates = orchestrator
        .collect_review_request_pass_updates(&stale_before_refresh_context, true, false)
        .await;

    // Assert
    assert!(backed_off_updates.is_empty());
    assert!(stale_after_refresh_updates.is_empty());
    assert!(stale_before_refresh_updates.is_empty());
    assert!(!orchestrator.is_target_backed_off(&SessionId::from("session-1"), 0));
}

#[tokio::test]
/// A git-only refresh pass emits just the git snapshot, while a
/// review-including pass also emits one review-request update per target.
async fn refresh_pass_emits_review_updates_only_when_requested() {
    // Arrange
    let _provider_guard = TRACER_PROVIDER_LOCK.lock().await;
    let exporter = install_span_exporter();
    let mut mock_git_client = repo_root_git_client(2);
    mock_git_client
        .expect_fetch_remote()
        .times(2)
        .returning(|_, _| Box::pin(async { Ok(()) }));
    mock_git_client
        .expect_branch_tracking_statuses()
        .times(2)
        .returning(|_| {
            Box::pin(async { Ok(HashMap::from([tracked_branch("main", "m1", Some((1, 0)))])) })
        });
    let context = SyncContext {
        git_client: Arc::new(mock_git_client),
        ..sync_context_fixture(3, vec![review_request_sync_target("session-1", None)])
    };
    let (_context_tx, context_rx) = watch::channel(context);
    let (mut orchestrator, mut app_event_rx) = orchestrator_for(context_rx).await;
    crate::test_support::enable_tracing_log_fallback();

    // Act
    orchestrator.run_refresh_pass(ReviewPass::Skip).await;
    let git_only_events = std::iter::from_fn(|| app_event_rx.try_recv().ok()).count();
    orchestrator.run_refresh_pass(ReviewPass::Scheduled).await;

    // Assert
    assert_eq!(git_only_events, 1);
    assert!(matches!(
        app_event_rx
            .try_recv()
            .expect("git status should be emitted"),
        AppEvent::GitStatusUpdated {
            generation: 3,
            status: Some((1, 0)),
            ..
        }
    ));
    assert!(matches!(
        app_event_rx.try_recv().expect("review update should be emitted"),
        AppEvent::ReviewRequestStatusUpdated {
            generation: 3,
            result: Err(error),
            session_id,
        } if session_id.as_str() == "session-1"
            && error.contains("Failed to resolve repository remote")
    ));
    assert!(app_event_rx.try_recv().is_err());
    let review_requests = finished_span(&exporter, "sync.review_requests");
    let refreshes = exporter
        .get_finished_spans()
        .expect("finished spans")
        .into_iter()
        .filter(|span| span.name == "sync.refresh")
        .collect::<Vec<_>>();
    assert_eq!(refreshes.len(), 2);
    assert!(
        refreshes[0]
            .attributes
            .contains(&KeyValue::new("agentty.outcome", "completed"))
    );
    assert!(
        refreshes[1]
            .attributes
            .contains(&KeyValue::new("agentty.sync.review_pass", true))
    );
    assert_phase(
        &review_requests,
        &refreshes[1],
        "failed",
        &[
            KeyValue::new("agentty.sync.failures", 1_i64),
            KeyValue::new("agentty.sync.idle_targets", 0_i64),
            KeyValue::new("agentty.sync.targets", 1_i64),
        ],
    );
    assert!(
        refreshes[1]
            .attributes
            .contains(&KeyValue::new("agentty.outcome", "failed"))
    );
}

#[test]
/// Verifies merged summaries map to the merged sync outcome.
fn sync_task_result_from_merged_summary_maps_merged_outcome() {
    // Arrange
    let summary = test_review_request_summary("#99", ReviewRequestState::Merged);
    let session_head_hash = Some("9f00d1".to_string());

    // Act
    let result = sync_task_result_from_summary(summary, session_head_hash.clone());

    // Assert
    assert_eq!(
        result.outcome,
        session::SyncReviewRequestOutcome::Merged {
            display_id: "#99".to_string(),
            session_head_hash
        }
    );
    assert!(result.summary.is_some());
}

#[test]
/// Verifies closed summaries map to the canceled-session sync outcome.
fn sync_task_result_from_closed_summary_maps_closed_outcome() {
    // Arrange
    let summary = test_review_request_summary("#7", ReviewRequestState::Closed);

    // Act
    let result = sync_task_result_from_summary(summary, None);

    // Assert
    assert_eq!(
        result.outcome,
        session::SyncReviewRequestOutcome::Closed {
            display_id: "#7".to_string(),
        }
    );
    assert!(result.summary.is_some());
}

/// Builds one review-status sync target with explicit polling inputs.
fn review_sync_target(
    folder: PathBuf,
    linked: Option<crate::domain::session::ReviewRequest>,
    published_upstream_ref: Option<String>,
    is_watched: bool,
) -> ReviewRequestSyncTarget {
    ReviewRequestSyncTarget {
        folder,
        is_watched,
        linked_review_request: linked,
        published_upstream_ref,
        session_id: "session-1".into(),
    }
}

/// Builds mock clients whose linked review request refreshes into `state`.
fn watched_review_status_sync_clients(
    state: ReviewRequestState,
) -> (MockGitClient, MockReviewRequestClient) {
    let mut mock_git_client = MockGitClient::new();
    mock_git_client
        .expect_head_hash()
        .returning(|_| Box::pin(async { Ok("abc1234def5678".to_string()) }));
    let mut mock_review_request_client = MockReviewRequestClient::new();
    mock_review_request_client
        .expect_detect_remote()
        .returning(|repo_url| ag_forge::detect_remote(&repo_url));
    mock_review_request_client
        .expect_refresh_review_request()
        .returning(move |_, _| {
            Box::pin(async move { Ok(test_review_request_summary("#42", state)) })
        });

    (mock_git_client, mock_review_request_client)
}

#[tokio::test]
/// A watched open review request also reports the forge facts that may need
/// automatic follow-up; unwatched and merged targets never fetch them.
async fn sync_review_request_status_reports_attention_only_for_watched_open_requests() {
    // Arrange
    let attention = ag_forge::ReviewRequestAttention {
        has_merge_conflict: true,
        head_commit: "abc1234".to_string(),
        ..ag_forge::ReviewRequestAttention::default()
    };
    let cases = [
        ("watched_open", true, ReviewRequestState::Open, true),
        ("unwatched_open", false, ReviewRequestState::Open, false),
        ("watched_merged", true, ReviewRequestState::Merged, false),
    ];
    let review_watch_config = Ok(ReviewWatchConfig {
        trusted_bots: vec!["greptile-apps".to_string()],
    });
    for (case, is_watched, state, expects_attention) in cases {
        let (mock_git_client, mut mock_review_request_client) =
            watched_review_status_sync_clients(state);
        if expects_attention {
            let attention = attention.clone();
            mock_review_request_client
                .expect_fetch_review_request_attention()
                .once()
                .withf(|_, display_id, trusted_bots| {
                    display_id == "#42" && trusted_bots == &["greptile-apps".to_string()]
                })
                .returning(move |_, _, _| {
                    let attention = attention.clone();

                    Box::pin(async move { Ok(attention) })
                });
        }
        let target = review_sync_target(
            PathBuf::from("/tmp/session-worktree"),
            Some(linked_review_request("#42", ReviewRequestState::Open)),
            None,
            is_watched,
        );

        // Act
        let result = sync_review_request_status(
            &target,
            (&repositories_with_recorded_remote().await, &mock_git_client),
            &mock_review_request_client,
            &review_watch_config,
        )
        .await
        .expect(case);

        // Assert
        assert_eq!(
            result.attention,
            expects_attention.then(|| Ok(attention.clone())),
            "{case}"
        );
    }
}

#[tokio::test]
/// A failed follow-up lookup, or a configuration that cannot be read, is
/// reported next to the refreshed summary, so watching never costs a session
/// its ordinary review-request refresh.
async fn sync_review_request_status_keeps_summary_when_attention_lookup_fails() {
    // Arrange
    let cases = [
        (Ok(ReviewWatchConfig::default()), "checks unavailable"),
        (
            Err("Invalid `.agentty/review-watch.json`".to_string()),
            "Invalid `.agentty/review-watch.json`",
        ),
    ];
    for (review_watch_config, expected_error) in cases {
        let (mock_git_client, mut mock_review_request_client) =
            watched_review_status_sync_clients(ReviewRequestState::Open);
        mock_review_request_client
            .expect_fetch_review_request_attention()
            .times(usize::from(review_watch_config.is_ok()))
            .returning(|_, _, _| {
                Box::pin(async { Err(forge_failure(ForgeKind::GitHub, "checks unavailable")) })
            });
        let target = review_sync_target(
            PathBuf::from("/tmp/session-worktree"),
            Some(linked_review_request("#42", ReviewRequestState::Open)),
            None,
            true,
        );

        // Act
        let result = sync_review_request_status(
            &target,
            (&repositories_with_recorded_remote().await, &mock_git_client),
            &mock_review_request_client,
            &review_watch_config,
        )
        .await
        .expect("attention failure should not fail the sync");

        // Assert
        assert_eq!(
            result.summary,
            Some(test_review_request_summary("#42", ReviewRequestState::Open))
        );
        let error = result
            .attention
            .expect("attention lookup should be reported")
            .expect_err("attention lookup should fail");
        assert!(error.contains(expected_error), "{error}");
    }
}

#[tokio::test]
/// A pass reads the project's review-watch configuration only when one of
/// its targets is watched.
async fn collect_review_request_pass_updates_loads_configuration_only_for_watched_targets() {
    // Arrange
    let mut fs_client = MockFsClient::new();
    fs_client
        .expect_read_file_prefix()
        .once()
        .withf(|path, _| path == Path::new("/tmp/project/.agentty/review-watch.json"))
        .returning(|_, _| Box::pin(async { Ok(br#"{"trusted_bots":[""]}"#.to_vec()) }));
    let (mock_git_client, mock_review_request_client) =
        watched_review_status_sync_clients(ReviewRequestState::Open);
    let mut watched_target = review_request_sync_target(
        "session-1",
        Some(linked_review_request("#42", ReviewRequestState::Open)),
    );
    watched_target.is_watched = true;
    let watched_context = SyncContext {
        fs_client: Arc::new(fs_client),
        git_client: Arc::new(mock_git_client),
        review_request_client: Arc::new(mock_review_request_client),
        ..sync_context_fixture(0, vec![watched_target])
    };
    let unwatched_context = sync_context_fixture(0, Vec::new());
    let (_context_tx, context_rx) = watch::channel(sync_context_fixture(0, Vec::new()));
    let (mut orchestrator, _app_event_rx) = recorded_orchestrator_for(context_rx).await;

    // Act
    let unwatched_updates = orchestrator
        .collect_review_request_pass_updates(&unwatched_context, true, false)
        .await;
    let watched_updates = orchestrator
        .collect_review_request_pass_updates(&watched_context, true, false)
        .await;

    // Assert
    assert!(unwatched_updates.is_empty());
    assert_eq!(watched_updates.len(), 1);
    let error = watched_updates[0]
        .result
        .as_ref()
        .expect("refresh should succeed")
        .attention
        .clone()
        .expect("watched target should report attention")
        .expect_err("invalid configuration should be reported");
    assert!(
        error.starts_with("`.agentty/review-watch.json` needs nonempty"),
        "{error}"
    );
}

#[test]
/// Starting or stopping a watch changes what each pass fetches, so it must
/// register as a polling-input change.
fn same_polling_inputs_detects_watch_change() {
    // Arrange
    let linked = linked_review_request("#42", ReviewRequestState::Open);
    let unwatched_context = sync_context_fixture(
        0,
        vec![review_request_sync_target(
            "session-1",
            Some(linked.clone()),
        )],
    );
    let mut watched_target = review_request_sync_target("session-1", Some(linked));
    watched_target.is_watched = true;
    let watched_context = sync_context_fixture(0, vec![watched_target]);

    // Act
    let same_inputs = unwatched_context.same_polling_inputs(&watched_context);

    // Assert
    assert!(!same_inputs);
}

/// Polled status of each fixture session of a polled project: two commits
/// ahead of `main` and one ahead of its remote branch.
const POLLED_SESSION_STATUS: SessionGitStatus = SessionGitStatus {
    base_status: Some((2, 0)),
    has_merge_conflict: Some(false),
    remote_status: Some((1, 0)),
};

/// One git status event as its project, generation, project-branch counts,
/// and session statuses.
type ReceivedGitStatus = (
    i64,
    u64,
    Option<(u32, u32)>,
    HashMap<SessionId, SessionGitStatus>,
);

/// Builds the git-status polling context of viewed project `project_id` at
/// `generation`, which polls session `viewed<project_id>` through
/// `git_client`.
fn viewed_sync_context(project_id: i64, generation: u64, git_client: MockGitClient) -> SyncContext {
    SyncContext {
        git_client: Arc::new(git_client),
        project_id,
        project_name: format!("project{project_id}"),
        session_git_status_targets: vec![session_git_status_target(&format!("viewed{project_id}"))],
        working_dir: PathBuf::from(format!("/tmp/project{project_id}")),
        ..sync_context_fixture(generation, Vec::new())
    }
}

/// Builds a Git client for one pass of project `project_id` that fetches,
/// reports `upstream_status` for `main`, and finds the project's session at
/// [`POLLED_SESSION_STATUS`].
fn polled_git_client(project_id: i64, upstream_status: (u32, u32)) -> MockGitClient {
    let mut mock_git_client = repo_root_git_client(1);
    mock_git_client
        .expect_fetch_remote()
        .once()
        .returning(|_, _| Box::pin(async { Ok(()) }));
    let session_branch = format!("wt/viewed{project_id}");
    mock_git_client
        .expect_branch_tracking_statuses()
        .once()
        .returning(move |_| {
            let branch_tracking_statuses = HashMap::from([
                tracked_branch("main", "main-tip", Some(upstream_status)),
                tracked_branch(&session_branch, "session-tip", Some((1, 0))),
            ]);

            Box::pin(async move { Ok(branch_tracking_statuses) })
        });
    mock_git_client
        .expect_get_ref_ahead_behind()
        .once()
        .returning(|_, _, _| Box::pin(async { Ok((2, 0)) }));

    mock_git_client
}

/// Builds a Git client for `passes` passes, `fetches` of which fetch
/// successfully, that finds no branches. With no fetches it expects none,
/// so a test can add its own.
fn quiet_git_client(passes: usize, fetches: usize) -> MockGitClient {
    let mut mock_git_client = repo_root_git_client(passes);
    if fetches > 0 {
        mock_git_client
            .expect_fetch_remote()
            .times(fetches)
            .returning(|_, _| Box::pin(async { Ok(()) }));
    }
    mock_git_client
        .expect_branch_tracking_statuses()
        .times(passes)
        .returning(|_| Box::pin(async { Ok(HashMap::new()) }));

    mock_git_client
}

/// Builds a Git client for `passes` passes that finds no repository root
/// above the working directory and reads `origin` on GitHub, for a test to
/// add the rest.
fn repo_root_git_client(passes: usize) -> MockGitClient {
    let mut mock_git_client = MockGitClient::new();
    mock_git_client
        .expect_find_git_repo_root()
        .times(passes)
        .returning(|_| Box::pin(async { None }));
    expect_github_origin(&mut mock_git_client);

    mock_git_client
}

/// Waits for the next git status event of `polled_project_id`, returning
/// its generation and project-branch counts.
async fn next_git_status_of(
    app_event_rx: &mut mpsc::UnboundedReceiver<AppEvent>,
    polled_project_id: i64,
) -> (u64, Option<(u32, u32)>) {
    loop {
        let event = tokio::time::timeout(Duration::from_secs(5), app_event_rx.recv())
            .await
            .expect("a git status should arrive")
            .expect("the orchestrator holds the event sender");
        if let AppEvent::GitStatusUpdated {
            generation,
            project_id,
            status,
            ..
        } = event
            && project_id == polled_project_id
        {
            return (generation, status);
        }
    }
}

/// Drains every git status event `app_event_rx` holds, ordered by project
/// and generation.
fn received_git_statuses(
    app_event_rx: &mut mpsc::UnboundedReceiver<AppEvent>,
) -> Vec<ReceivedGitStatus> {
    let mut statuses = Vec::new();
    while let Ok(event) = app_event_rx.try_recv() {
        if let AppEvent::GitStatusUpdated {
            generation,
            project_id,
            session_statuses,
            status,
        } = event
        {
            statuses.push((project_id, generation, status, session_statuses));
        }
    }
    statuses.sort_by_key(|(project_id, generation, ..)| (*project_id, *generation));

    statuses
}

/// Waits for the next viewed pass to finish and hands it back to
/// `orchestrator`.
async fn finish_next_viewed_pass(orchestrator: &mut SyncOrchestrator) {
    let finished = tokio::time::timeout(
        Duration::from_secs(5),
        orchestrator.viewed_passes.finished_rx.recv(),
    )
    .await
    .expect("a viewed pass should finish")
    .expect("the orchestrator holds the finished sender");

    orchestrator.finish_viewed_pass(finished).await;
}

#[tokio::test]
/// Each refresh pass polls every viewed project with a git branch in its
/// own task beside the active project, and each snapshot carries its
/// project and its own context's generation; the active project is polled
/// by its own pass only.
async fn refresh_pass_polls_viewed_projects_beside_the_active_one_with_their_own_generations() {
    // Arrange
    let active_context = SyncContext {
        git_client: Arc::new(polled_git_client(1, (0, 1))),
        session_git_status_targets: vec![session_git_status_target("viewed1")],
        ..sync_context_fixture(1, Vec::new())
    };
    let (_context_tx, context_rx) = watch::channel(active_context);
    let branchless_context = SyncContext {
        project_branch_name: None,
        ..viewed_sync_context(4, 7, MockGitClient::new())
    };
    let (viewed_context_tx, viewed_context_rx) = watch::channel(vec![
        viewed_sync_context(1, 9, MockGitClient::new()),
        viewed_sync_context(2, 5, polled_git_client(2, (3, 0))),
        viewed_sync_context(3, 6, polled_git_client(3, (0, 4))),
        branchless_context,
    ]);
    let (mut orchestrator, mut app_event_rx) =
        orchestrator_with_viewed(context_rx, viewed_context_rx).await;

    // Act
    orchestrator.run_refresh_pass(ReviewPass::Skip).await;
    for _ in 0..2 {
        finish_next_viewed_pass(&mut orchestrator).await;
    }
    let statuses = received_git_statuses(&mut app_event_rx);
    viewed_context_tx.send_replace(vec![viewed_sync_context(2, 5, MockGitClient::new())]);
    orchestrator.start_new_viewed_passes();

    // Assert
    let session_statuses = |project_id: i64| {
        HashMap::from([(
            SessionId::from(format!("viewed{project_id}")),
            POLLED_SESSION_STATUS,
        )])
    };
    assert_eq!(
        statuses,
        vec![
            (1, 1, Some((0, 1)), session_statuses(1)),
            (2, 5, Some((3, 0)), session_statuses(2)),
            (3, 6, Some((0, 4)), session_statuses(3)),
        ]
    );
    // A project polled before waits for the next pass, and one no longer
    // viewed is forgotten.
    assert_eq!(
        orchestrator
            .viewed_passes
            .projects
            .keys()
            .copied()
            .collect::<Vec<_>>(),
        vec![2]
    );
    assert!(!orchestrator.viewed_passes.is_running(2));
}

#[tokio::test]
/// A viewed pass whose inputs change after it emitted, but before the
/// orchestrator hears it finished, still runs again from the new inputs.
async fn viewed_pass_superseded_after_it_emitted_reruns_once_it_reports_back() {
    // Arrange
    let (_context_tx, context_rx) = watch::channel(SyncContext {
        project_branch_name: None,
        ..sync_context_fixture(0, Vec::new())
    });
    let mut mock_git_client = quiet_git_client(2, 0);
    mock_git_client
        .expect_fetch_remote()
        .once()
        .returning(|_, _| Box::pin(async { Ok(()) }));
    let (viewed_context_tx, viewed_context_rx) = watch::channel(vec![SyncContext {
        session_git_status_targets: Vec::new(),
        ..viewed_sync_context(2, 5, mock_git_client)
    }]);
    let (mut orchestrator, mut app_event_rx) =
        orchestrator_with_viewed(context_rx, viewed_context_rx).await;

    // Act
    orchestrator.run_refresh_pass(ReviewPass::Skip).await;
    let finished = tokio::time::timeout(
        Duration::from_secs(5),
        orchestrator.viewed_passes.finished_rx.recv(),
    )
    .await
    .expect("a viewed pass should finish")
    .expect("the orchestrator holds the finished sender");
    viewed_context_tx.send_modify(|contexts| contexts[0].generation = 6);
    orchestrator.finish_viewed_pass(finished).await;
    finish_next_viewed_pass(&mut orchestrator).await;

    // Assert
    assert_eq!(
        received_git_statuses(&mut app_event_rx),
        vec![(2, 5, None, HashMap::new()), (2, 6, None, HashMap::new())]
    );
}

#[tokio::test]
/// A requested refresh rereads each viewed project's branches without
/// fetching its remote, so viewed projects are fetched once per tick only.
async fn requested_refresh_reads_viewed_projects_without_fetching_them() {
    // Arrange
    let (_context_tx, context_rx) = watch::channel(SyncContext {
        project_branch_name: None,
        ..sync_context_fixture(0, Vec::new())
    });
    let (_viewed_context_tx, viewed_context_rx) = watch::channel(vec![SyncContext {
        session_git_status_targets: Vec::new(),
        ..viewed_sync_context(2, 5, quiet_git_client(1, 0))
    }]);
    let (mut orchestrator, mut app_event_rx) =
        orchestrator_with_viewed(context_rx, viewed_context_rx).await;

    // Act
    orchestrator.run_refresh_pass(ReviewPass::Forced).await;
    finish_next_viewed_pass(&mut orchestrator).await;

    // Assert
    assert_eq!(
        received_git_statuses(&mut app_event_rx),
        vec![(2, 5, None, HashMap::new())]
    );
}

#[tokio::test]
/// A viewed pass that newer polling inputs superseded emits nothing and
/// runs again at once from them, comparing against the refs it just
/// fetched.
async fn superseded_viewed_pass_reruns_from_the_new_inputs_without_fetching_again() {
    // Arrange
    let (_context_tx, context_rx) = watch::channel(SyncContext {
        project_branch_name: None,
        ..sync_context_fixture(0, Vec::new())
    });
    let (viewed_context_tx, viewed_context_rx) = watch::channel(Vec::<SyncContext>::new());
    let viewed_context_tx = Arc::new(viewed_context_tx);
    let mut mock_git_client = repo_root_git_client(2);
    mock_git_client
        .expect_fetch_remote()
        .once()
        .returning(|_, _| Box::pin(async { Ok(()) }));
    let mut branch_reads = 0_u8;
    mock_git_client
        .expect_branch_tracking_statuses()
        .times(2)
        .returning({
            let viewed_context_tx = Arc::clone(&viewed_context_tx);
            move |_| {
                branch_reads = branch_reads.saturating_add(1);
                let upstream_status = if branch_reads == 1 {
                    viewed_context_tx.send_modify(|contexts| contexts[0].generation = 6);

                    (9, 9)
                } else {
                    (1, 1)
                };

                Box::pin(async move {
                    Ok(HashMap::from([tracked_branch(
                        "main",
                        "main-tip",
                        Some(upstream_status),
                    )]))
                })
            }
        });
    viewed_context_tx.send_replace(vec![SyncContext {
        session_git_status_targets: Vec::new(),
        ..viewed_sync_context(2, 5, mock_git_client)
    }]);
    let (mut orchestrator, mut app_event_rx) =
        orchestrator_with_viewed(context_rx, viewed_context_rx).await;

    // Act
    orchestrator.run_refresh_pass(ReviewPass::Skip).await;
    finish_next_viewed_pass(&mut orchestrator).await;
    finish_next_viewed_pass(&mut orchestrator).await;

    // Assert
    assert_eq!(
        received_git_statuses(&mut app_event_rx),
        vec![(2, 6, Some((1, 1)), HashMap::new())]
    );
    assert!(!orchestrator.viewed_passes.is_running(2));
}

#[tokio::test]
/// A viewed project's fetch that hangs and then fails neither holds up the
/// active project's passes nor touches the active project's backoff, and
/// backs off its own project's later fetches.
async fn a_slow_failing_viewed_fetch_neither_delays_the_active_pass_nor_shares_its_backoff() {
    // Arrange
    let _provider_guard = TRACER_PROVIDER_LOCK.lock().await;
    let exporter = install_span_exporter();
    let (_context_tx, context_rx) = watch::channel(SyncContext {
        git_client: Arc::new(quiet_git_client(3, 3)),
        ..sync_context_fixture(1, Vec::new())
    });
    let fetch_released = Arc::new(Notify::new());
    let mut viewed_git_client = quiet_git_client(3, 0);
    let mut fetch_attempts = 0_u8;
    viewed_git_client.expect_fetch_remote().times(2).returning({
        let fetch_released = Arc::clone(&fetch_released);
        move |_, _| {
            fetch_attempts = fetch_attempts.saturating_add(1);
            let fetch_released = (fetch_attempts == 1).then(|| Arc::clone(&fetch_released));

            Box::pin(async move {
                if let Some(fetch_released) = fetch_released {
                    fetch_released.notified().await;
                }

                Err(GitError::CommandFailed {
                    command: "git fetch".to_string(),
                    stderr: "ssh: Could not resolve hostname private.example".to_string(),
                })
            })
        }
    });
    let (_viewed_context_tx, viewed_context_rx) = watch::channel(vec![SyncContext {
        session_git_status_targets: Vec::new(),
        ..viewed_sync_context(2, 5, viewed_git_client)
    }]);
    let (mut orchestrator, mut app_event_rx) =
        orchestrator_with_viewed(context_rx, viewed_context_rx).await;

    // Act
    tokio::time::timeout(
        Duration::from_secs(5),
        orchestrator.run_refresh_pass(ReviewPass::Skip),
    )
    .await
    .expect("the active pass should not wait for the viewed fetch");
    let while_viewed_fetch_hangs = received_git_statuses(&mut app_event_rx);
    fetch_released.notify_one();
    finish_next_viewed_pass(&mut orchestrator).await;
    for _ in 0..2 {
        orchestrator.run_refresh_pass(ReviewPass::Skip).await;
        finish_next_viewed_pass(&mut orchestrator).await;
    }

    // Assert
    assert_eq!(while_viewed_fetch_hangs, vec![(1, 1, None, HashMap::new())]);
    assert_eq!(
        received_git_statuses(&mut app_event_rx)
            .iter()
            .map(|(project_id, ..)| *project_id)
            .collect::<Vec<_>>(),
        vec![1, 1, 2, 2, 2]
    );
    // Two failed fetches back off the third pass of the viewed project only.
    assert_eq!(
        orchestrator
            .fetch_failures
            .iter()
            .map(|(project_id, backoff)| (*project_id, backoff.consecutive_failures))
            .collect::<Vec<_>>(),
        vec![(2, 2)]
    );
    let spans = exporter.get_finished_spans().expect("finished spans");
    let viewed_refreshes = spans
        .iter()
        .filter(|span| {
            span.name == "sync.refresh"
                && span
                    .attributes
                    .contains(&KeyValue::new("agentty.sync.viewed_project", true))
        })
        .collect::<Vec<_>>();
    assert_eq!(viewed_refreshes.len(), 3);
    assert!(
        viewed_refreshes[0]
            .attributes
            .contains(&KeyValue::new("agentty.outcome", "failed"))
    );
    assert!(
        viewed_refreshes[2]
            .attributes
            .contains(&KeyValue::new("agentty.sync.fetch_backed_off", true))
    );
    assert!(!format!("{spans:?}").contains("private"));
}

#[tokio::test]
/// Fetches of one project never overlap: once a switch makes a project
/// whose viewed pass still runs the active one, its active pass skips the
/// fetch, and an explicit sync of it waits for that pass to finish.
async fn a_running_viewed_pass_defers_its_projects_active_fetch_and_explicit_sync() {
    // Arrange
    let _provider_guard = TRACER_PROVIDER_LOCK.lock().await;
    let exporter = install_span_exporter();
    let (context_tx, context_rx) = watch::channel(SyncContext {
        project_branch_name: None,
        ..sync_context_fixture(0, Vec::new())
    });
    let fetch_released = Arc::new(Notify::new());
    let mut viewed_git_client = quiet_git_client(1, 0);
    viewed_git_client.expect_fetch_remote().once().returning({
        let fetch_released = Arc::clone(&fetch_released);
        move |_, _| {
            let fetch_released = Arc::clone(&fetch_released);

            Box::pin(async move {
                fetch_released.notified().await;

                Ok(())
            })
        }
    });
    let (viewed_context_tx, viewed_context_rx) = watch::channel(vec![SyncContext {
        session_git_status_targets: Vec::new(),
        ..viewed_sync_context(2, 5, viewed_git_client)
    }]);
    let (mut orchestrator, mut app_event_rx) =
        orchestrator_with_viewed(context_rx, viewed_context_rx).await;
    // A pass while the project's pass still runs starts no second one.
    for _ in 0..2 {
        orchestrator.run_refresh_pass(ReviewPass::Skip).await;
    }
    // The terminal switches to the viewed project.
    context_tx.send_replace(SyncContext {
        git_client: Arc::new(quiet_git_client(1, 0)),
        project_id: 2,
        ..sync_context_fixture(6, Vec::new())
    });
    viewed_context_tx.send_replace(Vec::new());
    let (sync_event_tx, _sync_event_rx) = mpsc::unbounded_channel();
    let sync_request = SyncMainRequest {
        app_event_tx: sync_event_tx,
        operation: ProjectSyncContext {
            project_id: 2,
            ..project_sync_context()
        },
        session_model: AgentModel::Gemini38Flash,
        sync_context: SyncContext {
            project_branch_name: None,
            project_id: 2,
            ..sync_context_fixture(6, Vec::new())
        },
    };

    // Act
    orchestrator.run_refresh_pass(ReviewPass::Skip).await;
    orchestrator.run_sync_main(sync_request).await;
    let is_sync_waiting = orchestrator.sync_main_tasks.running_project_ids.is_empty()
        && orchestrator.viewed_passes.waiting_sync_mains.len() == 1;
    fetch_released.notify_one();
    finish_next_viewed_pass(&mut orchestrator).await;

    // Assert
    assert!(is_sync_waiting);
    assert!(orchestrator.viewed_passes.waiting_sync_mains.is_empty());
    assert!(
        orchestrator
            .sync_main_tasks
            .running_project_ids
            .contains(&2)
    );
    assert!(orchestrator.viewed_passes.projects.is_empty());
    // The viewed pass lost its project's role, so only the active one
    // reported.
    assert_eq!(
        received_git_statuses(&mut app_event_rx),
        vec![(2, 6, None, HashMap::new())]
    );
    let deferred_refreshes = exporter
        .get_finished_spans()
        .expect("finished spans")
        .into_iter()
        .filter(|span| {
            span.name == "sync.refresh"
                && span
                    .attributes
                    .contains(&KeyValue::new("agentty.sync.fetch_deferred_for_pass", true))
        })
        .count();
    assert_eq!(deferred_refreshes, 1);
}

#[test]
/// Viewed contexts keep their generation while their inputs hold, and every
/// changed, forced, or re-added context takes one no context had before;
/// the active context answers for its own project.
fn viewed_contexts_take_generations_no_other_context_had() {
    // Arrange
    let (command_tx, _command_rx) = mpsc::unbounded_channel();
    let (context_tx, _context_rx) = watch::channel(sync_context_fixture(0, Vec::new()));
    let (sync_handle, mut viewed_context_rx) = SyncHandle::new(command_tx, context_tx);
    let viewed = |project_ids: &[i64]| {
        project_ids
            .iter()
            .map(|project_id| viewed_sync_context(*project_id, 0, MockGitClient::new()))
            .collect::<Vec<_>>()
    };
    let versions = |viewed_context_rx: &mut watch::Receiver<Vec<SyncContext>>| {
        let has_changed = viewed_context_rx
            .has_changed()
            .expect("the handle holds the sender");

        (
            has_changed,
            polling_versions(&viewed_context_rx.borrow_and_update()),
        )
    };

    // Act
    sync_handle.publish_viewed_contexts(viewed(&[2, 3]));
    let loaded = versions(&mut viewed_context_rx);
    sync_handle.publish_viewed_contexts(viewed(&[2, 3]));
    let unchanged = versions(&mut viewed_context_rx);
    sync_handle.publish_refresh_viewed_contexts(viewed(&[2, 3]));
    let forced = versions(&mut viewed_context_rx);
    sync_handle.publish_viewed_contexts(viewed(&[3]));
    let evicted = versions(&mut viewed_context_rx);
    let evicted_generation = sync_handle.generation_for(2);
    sync_handle.publish_viewed_contexts(viewed(&[1, 2, 3]));
    let reloaded = versions(&mut viewed_context_rx);
    sync_handle.publish_context(sync_context_fixture(
        0,
        vec![review_request_sync_target("session-1", None)],
    ));

    // Assert
    assert_eq!(loaded, (true, vec![(2, 1), (3, 2)]));
    // The orchestrator hears nothing when no generation changed.
    assert_eq!(unchanged, (false, vec![(2, 1), (3, 2)]));
    assert_eq!(forced, (true, vec![(2, 3), (3, 4)]));
    assert_eq!(evicted, (true, vec![(3, 4)]));
    assert_eq!(evicted_generation, None);
    // A re-added project never reuses a generation any context had.
    assert_eq!(reloaded, (true, vec![(1, 5), (2, 6), (3, 4)]));
    // The active context answers for its own project, so a viewed context
    // of it never matches.
    assert_eq!(sync_handle.current_generation(), 7);
    assert_eq!(sync_handle.generation_for(1), Some(7));
    assert_eq!(sync_handle.generation_for(3), Some(4));
    assert_eq!(sync_handle.generation_for(9), None);
}

#[tokio::test]
/// The running orchestrator polls a project as soon as it becomes viewed,
/// without waiting for the next tick, and once a pass that a refresh
/// superseded reports back, runs it again from the refreshed inputs.
async fn running_orchestrator_polls_a_newly_viewed_project_at_once_and_reruns_superseded_passes() {
    // Arrange
    let (app_event_tx, mut app_event_rx) = mpsc::unbounded_channel();
    let (sync_handle, orchestrator) = SyncHandle::unstarted(
        app_event_tx,
        empty_repositories().await,
        SyncContext {
            git_client: Arc::new(quiet_git_client(1, 1)),
            ..sync_context_fixture(0, Vec::new())
        },
    );
    let sync_handle = Arc::new(sync_handle);
    let mut rerun_git_client = repo_root_git_client(1);
    rerun_git_client
        .expect_branch_tracking_statuses()
        .once()
        .returning(|_| {
            Box::pin(async {
                Ok(HashMap::from([tracked_branch(
                    "main",
                    "main-tip",
                    Some((1, 1)),
                )]))
            })
        });
    let rerun_context = SyncContext {
        session_git_status_targets: Vec::new(),
        ..viewed_sync_context(2, 0, rerun_git_client)
    };
    let mut first_git_client = repo_root_git_client(1);
    first_git_client
        .expect_fetch_remote()
        .once()
        .returning(|_, _| Box::pin(async { Ok(()) }));
    first_git_client
        .expect_branch_tracking_statuses()
        .once()
        .returning({
            let sync_handle = Arc::clone(&sync_handle);
            move |_| {
                sync_handle.publish_refresh_viewed_contexts(vec![rerun_context.clone()]);

                Box::pin(async { Ok(HashMap::new()) })
            }
        });
    let first_context = SyncContext {
        session_git_status_targets: Vec::new(),
        ..viewed_sync_context(2, 0, first_git_client)
    };
    orchestrator.spawn();
    // The first tick polls the active project before any project is viewed.
    next_git_status_of(&mut app_event_rx, 1).await;

    // Act
    sync_handle.publish_viewed_contexts(vec![first_context]);
    let viewed_status = next_git_status_of(&mut app_event_rx, 2).await;

    // Assert
    assert_eq!(
        viewed_status,
        (
            sync_handle
                .generation_for(2)
                .expect("the viewed project is published"),
            Some((1, 1))
        )
    );
}

#[tokio::test]
async fn review_request_sync_reports_a_recorded_remote_the_forge_does_not_accept() {
    // Arrange
    let repositories = repositories_with_recorded_remote().await;
    let mock_git_client = MockGitClient::new();
    let mut mock_review_request_client = MockReviewRequestClient::new();
    mock_review_request_client
        .expect_detect_remote()
        .once()
        .returning(|_| {
            Err(ag_forge::ReviewRequestError::OperationFailed {
                forge_kind: ForgeKind::GitHub,
                message: "forge rejected remote".to_string(),
            })
        });
    let target = review_request_sync_target("session-1", None);

    // Act
    let result = sync_review_request_status(
        &target,
        (&repositories, &mock_git_client),
        &mock_review_request_client,
        &Ok(ReviewWatchConfig::default()),
    )
    .await;

    // Assert
    assert!(
        result.is_err_and(|error| error.contains("forge rejected remote")),
        "the forge's refusal should be reported"
    );
}
