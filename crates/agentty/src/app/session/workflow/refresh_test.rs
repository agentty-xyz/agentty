//! Session refresh tests covering review request remotes and refresh,
//! refresh deadlines, and mode session resolution.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use ag_forge as forge;
use ag_git as git;
use tempfile::tempdir;
use tokio::sync::mpsc;
use tracing::field::{Field, Visit};
use tracing::instrument::WithSubscriber;
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::{Layer, Registry};

use super::super::SESSION_REFRESH_INTERVAL;
use crate::app::session::{Clock, SessionDefaults};
use crate::app::{AppServices, ProjectManager, SessionManager, SessionState};
use crate::domain::agent::AgentKind;
use crate::domain::input::InputState;
use crate::domain::selection::SelectionState;
use crate::domain::session::{
    ForgeKind, PublishBranchAction, ReviewRequest, ReviewRequestState, ReviewRequestSummary,
    Session, SessionHandles, SessionId, Status,
};
use crate::domain::session_message::{SessionMessage, SessionMessageKind, SessionTranscript};
use crate::domain::session_order::ArchiveAction;
use crate::infra::db::AppRepositories;
use crate::infra::fs;
use crate::infra::fs::FsClient;
use crate::presentation::app_mode::{
    AppMode, ConfirmationViewMode, DiffFocus, DiffLineComments, DiffPreview, DiffSidebarFocus,
    HelpContext,
};
use crate::presentation::help_action::ViewSessionState;

/// Captures warning fields so refresh failures exercise and verify diagnostics.
#[derive(Clone)]
struct WarningCapture(Arc<Mutex<HashMap<String, String>>>);

impl<S: Subscriber> Layer<S> for WarningCapture {
    fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
        event.record(&mut self.clone());
    }
}

impl Visit for WarningCapture {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0
            .lock()
            .expect("warning fields lock")
            .insert(field.name().to_string(), format!("{value:?}"));
    }
}

/// Builds a filesystem mock that delegates directory checks to local disk.
fn create_passthrough_mock_fs_client() -> fs::MockFsClient {
    let mut mock_fs_client = fs::MockFsClient::new();
    mock_fs_client
        .expect_create_dir_all()
        .times(0..)
        .returning(|_| Box::pin(async { Ok(()) }));
    mock_fs_client
        .expect_remove_dir_all()
        .times(0..)
        .returning(|_| Box::pin(async { Ok(()) }));
    mock_fs_client
        .expect_read_file()
        .times(0..)
        .returning(|path| {
            Box::pin(async move { tokio::fs::read(path).await.map_err(fs::FsError::from) })
        });
    mock_fs_client
        .expect_read_file_prefix()
        .times(0..)
        .returning(|path, max_bytes| fs::RealFsClient.read_file_prefix(path, max_bytes));
    mock_fs_client
        .expect_remove_file()
        .times(0..)
        .returning(|_| Box::pin(async { Ok(()) }));
    mock_fs_client
        .expect_is_dir()
        .times(0..)
        .returning(|path| path.is_dir());

    mock_fs_client
}

/// Persists one session row that matches the in-memory fixture.
async fn database_with_session(session: &Session) -> AppRepositories {
    let database = AppRepositories::in_memory().await.expect("db should open");
    let project_id = database
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("failed to upsert project");
    database
        .sessions()
        .insert_session(
            &session.id,
            session.agent.model().as_str(),
            &session.base_branch,
            &session.status.to_string(),
            project_id,
        )
        .await
        .expect("failed to insert session");
    if let Some(review_request) = &session.review_request {
        database
            .reviews()
            .update_session_review_request(&session.id, Some(review_request.clone()))
            .await
            .expect("failed to persist session review request");
    }

    database
}

/// Builds app services with caller-provided git and forge boundaries.
fn test_services(
    database: &AppRepositories,
    git_client: Arc<dyn git::GitClient>,
    review_request_client: Arc<dyn forge::ReviewRequestClient>,
) -> AppServices {
    let (event_tx, _event_rx) = mpsc::unbounded_channel();

    AppServices::new_with_agent_clis(
        PathBuf::from("/tmp/agentty-tests"),
        Arc::new(crate::infra::clock::RealClock),
        event_tx,
        crate::app::service::AppServiceDeps {
            agentty_root: PathBuf::from("/tmp/agentty-tests"),
            session_run_factory: Arc::new(
                crate::app::service::test_support::TestSessionRunFactory::default(),
            ),
            runtime_config: ag_worker::RuntimeConfig::with_app_server(
                crate::test_support::mock_app_server(),
            ),
            available_agent_kinds: crate::domain::agent::AgentKind::ALL.to_vec(),
            build_host: crate::test_support::test_build_host(),
            clipboard_image_client_override: None,
            fs_client: Arc::new(create_passthrough_mock_fs_client()),
            git_client,
            run_client_override: None,
            agent_profile_catalog_client_override: None,
            repositories: database.clone(),
            review_request_client,
        },
        crate::domain::agent::AgentCliInfo::from_kinds(crate::domain::agent::AgentKind::ALL),
    )
}

/// Builds one session manager with deterministic time and one session.
fn session_manager_with_session(clock: Arc<dyn Clock>, session: Session) -> SessionManager {
    let mut handles = HashMap::new();
    handles.insert(
        session.id.clone(),
        SessionHandles::new_with_transcript(
            session.status,
            session.transcript.clone().unwrap_or_default(),
        ),
    );

    SessionManager::new(
        SessionDefaults {
            model: AgentKind::Antigravity.default_model(),
        },
        Arc::new(git::MockGitClient::new()),
        SessionState::new(
            handles,
            1,
            vec![session],
            SelectionState::default(),
            clock,
            1,
            0,
        ),
        Vec::new(),
    )
}

/// Builds one session fixture with optional linked review-request data.
fn test_session(folder: PathBuf, review_request: Option<ReviewRequest>, status: Status) -> Session {
    crate::test_support::SessionFixtureBuilder::new()
        .folder(folder)
        .prompt("Implement forge review support")
        .review_request(review_request)
        .status(status)
        .title(Some("Add forge review support".to_string()))
        .build()
}

/// Builds one normalized GitHub review-request summary.
fn review_request_summary(display_id: &str, state: ReviewRequestState) -> ReviewRequestSummary {
    ReviewRequestSummary {
        display_id: display_id.to_string(),
        forge_kind: ForgeKind::GitHub,
        source_branch: "wt/session-".to_string(),
        state,
        status_summary: Some("Checks pending".to_string()),
        target_branch: "main".to_string(),
        title: "Add forge review support".to_string(),
        web_url: format!(
            "https://github.com/agentty-xyz/agentty/pull/{}",
            &display_id[1..]
        ),
    }
}

#[tokio::test]
async fn review_request_remote_uses_live_worktree_for_detected_remote() {
    // Arrange
    let session_folder = PathBuf::from("/tmp/session");
    let session = test_session(session_folder.clone(), None, Status::Review);
    let database = database_with_session(&session).await;
    let now = Instant::now();
    let fake_clock = Arc::new(FakeClock::new(now, SystemTime::UNIX_EPOCH));
    let clock: Arc<dyn Clock> = fake_clock;
    let session_manager = session_manager_with_session(clock, session);
    let mut mock_git_client = git::MockGitClient::new();
    mock_git_client
        .expect_repo_url()
        .once()
        .withf({
            let session_folder = session_folder.clone();
            move |candidate_folder| candidate_folder == &session_folder
        })
        .returning(|_| {
            Box::pin(async { Ok("https://github.com/agentty-xyz/agentty".to_string()) })
        });
    let mut mock_review_request_client = forge::MockReviewRequestClient::new();
    mock_review_request_client
        .expect_detect_remote()
        .once()
        .withf(|repo_url| repo_url == "https://github.com/agentty-xyz/agentty")
        .returning(|_| {
            Ok(forge::ForgeRemote {
                command_working_directory: None,
                forge_kind: ForgeKind::GitHub,
                host: "github.com".to_string(),
                namespace: "agentty-xyz".to_string(),
                project: "agentty".to_string(),
                repo_url: "https://github.com/agentty-xyz/agentty".to_string(),
                web_url: "https://github.com/agentty-xyz/agentty".to_string(),
            })
        });
    let services = test_services(
        &database,
        Arc::new(mock_git_client),
        Arc::new(mock_review_request_client),
    );

    // Act
    let remote = session_manager
        .review_request_remote(&services, &session_manager.state.sessions()[0], None)
        .await
        .expect("remote should resolve");

    // Assert
    assert_eq!(remote.command_working_directory, Some(session_folder));
    assert_eq!(remote.forge_kind, ForgeKind::GitHub);
}

#[tokio::test]
async fn review_request_remote_reports_unresolvable_remotes() {
    // Arrange
    let stored_review_request = ReviewRequest {
        last_refreshed_at: 12,
        summary: review_request_summary("#42", ReviewRequestState::Open),
    };
    let cases = [
        (
            Some("https://example.com/live"),
            None,
            "This repository remote is not supported: `https://example.com/live`.",
        ),
        (
            None,
            None,
            "Failed to resolve repository remote for linked review request",
        ),
        (
            None,
            Some(stored_review_request),
            "This repository remote is not supported: `https://github.com/agentty-xyz/agentty`.",
        ),
    ];

    for (live_repo_url, review_request, expected_error) in cases {
        let session = test_session(PathBuf::from("/tmp/session"), None, Status::Done);
        let database = database_with_session(&session).await;
        let clock: Arc<dyn Clock> =
            Arc::new(FakeClock::new(Instant::now(), SystemTime::UNIX_EPOCH));
        let session_manager = session_manager_with_session(clock, session);
        let mut mock_git_client = git::MockGitClient::new();
        mock_git_client
            .expect_repo_url()
            .once()
            .returning(move |_| {
                Box::pin(async move {
                    live_repo_url.map(str::to_string).ok_or_else(|| {
                        git::GitError::OutputParse("missing worktree remote".to_string())
                    })
                })
            });
        let mut mock_review_request_client = forge::MockReviewRequestClient::new();
        mock_review_request_client
            .expect_detect_remote()
            .times(0..=1)
            .returning(|repo_url| Err(forge::ReviewRequestError::UnsupportedRemote { repo_url }));
        let services = test_services(
            &database,
            Arc::new(mock_git_client),
            Arc::new(mock_review_request_client),
        );

        // Act
        let error = session_manager
            .review_request_remote(
                &services,
                &session_manager.state.sessions()[0],
                review_request.as_ref(),
            )
            .await
            .expect_err("remote resolution should fail");

        // Assert
        assert!(
            error.to_string().contains(expected_error),
            "unexpected error: {error}"
        );
    }
}

#[test]
fn review_request_repo_url_derives_gitlab_project_url() {
    // Arrange
    let web_urls = [
        "https://gitlab.com/agentty-xyz/agentty/-/merge_requests/42",
        "https://gitlab.com/agentty-xyz/agentty/merge_requests/42/",
    ];

    for web_url in web_urls {
        let review_request = ReviewRequest {
            last_refreshed_at: 10,
            summary: ReviewRequestSummary {
                display_id: "!42".to_string(),
                forge_kind: ForgeKind::GitLab,
                source_branch: "wt/session-".to_string(),
                state: ReviewRequestState::Open,
                status_summary: Some("Draft".to_string()),
                target_branch: "main".to_string(),
                title: "Add forge review support".to_string(),
                web_url: web_url.to_string(),
            },
        };

        // Act
        let repo_url = SessionManager::review_request_repo_url(&review_request);

        // Assert
        assert_eq!(
            repo_url.as_deref(),
            Some("https://gitlab.com/agentty-xyz/agentty"),
            "web URL: {web_url}"
        );
    }
}

#[tokio::test]
async fn refresh_review_request_rejects_session_without_linked_review_request() {
    // Arrange
    let session = test_session(PathBuf::from("/tmp/session"), None, Status::Review);
    let database = database_with_session(&session).await;
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new(Instant::now(), SystemTime::UNIX_EPOCH));
    let mut session_manager = session_manager_with_session(clock, session);
    let services = test_services(
        &database,
        Arc::new(git::MockGitClient::new()),
        Arc::new(forge::MockReviewRequestClient::new()),
    );

    // Act
    let error = session_manager
        .refresh_review_request(&services, "session-id")
        .await
        .expect_err("session without a review request should fail");

    // Assert
    assert_eq!(error.to_string(), "Session has no linked review request");
}

#[tokio::test]
async fn refresh_review_request_reports_provider_refresh_failure() {
    // Arrange
    let linked_review_request = ReviewRequest {
        last_refreshed_at: 12,
        summary: review_request_summary("#42", ReviewRequestState::Open),
    };
    let session = test_session(
        PathBuf::from("/tmp/session"),
        Some(linked_review_request.clone()),
        Status::Review,
    );
    let database = database_with_session(&session).await;
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new(Instant::now(), SystemTime::UNIX_EPOCH));
    let mut session_manager = session_manager_with_session(clock, session);
    let mut mock_git_client = git::MockGitClient::new();
    mock_git_client.expect_repo_url().once().returning(|_| {
        Box::pin(async { Ok("https://github.com/agentty-xyz/agentty".to_string()) })
    });
    let mut mock_review_request_client = forge::MockReviewRequestClient::new();
    mock_review_request_client
        .expect_detect_remote()
        .once()
        .returning(|repo_url| {
            Ok(forge::ForgeRemote {
                command_working_directory: None,
                forge_kind: ForgeKind::GitHub,
                host: "github.com".to_string(),
                namespace: "agentty-xyz".to_string(),
                project: "agentty".to_string(),
                web_url: repo_url.clone(),
                repo_url,
            })
        });
    mock_review_request_client
        .expect_refresh_review_request()
        .once()
        .returning(|_, _| {
            Box::pin(async {
                Err(forge::ReviewRequestError::OperationFailed {
                    forge_kind: ForgeKind::GitHub,
                    message: "rate limited".to_string(),
                })
            })
        });
    let services = test_services(
        &database,
        Arc::new(mock_git_client),
        Arc::new(mock_review_request_client),
    );

    // Act
    let error = session_manager
        .refresh_review_request(&services, "session-id")
        .await
        .expect_err("provider refresh failure should fail");

    // Assert
    assert_eq!(
        error.to_string(),
        "GitHub review-request operation failed: rate limited"
    );
    assert_eq!(
        session_manager.state.sessions()[0].review_request,
        Some(linked_review_request)
    );
}

#[tokio::test]
async fn test_refresh_review_request_updates_done_session_from_stored_link_when_worktree_is_missing()
 {
    // Arrange
    let MissingWorktreeReviewRefreshFixture {
        database,
        services,
        mut session_manager,
    } = missing_worktree_review_refresh_fixture().await;

    // Act
    let review_request = session_manager
        .refresh_review_request(&services, "session-id")
        .await
        .expect("linked review request should refresh");
    let persisted_row = database
        .sessions()
        .load_sessions()
        .await
        .expect("failed to load session rows")
        .into_iter()
        .find(|row| row.id == "session-id")
        .expect("session row should exist");

    // Assert
    assert_eq!(review_request.last_refreshed_at, 77);
    assert_eq!(review_request.summary.state, ReviewRequestState::Merged);
    assert_eq!(
        session_manager.state.sessions()[0]
            .review_request
            .as_ref()
            .map(|review_request| review_request.summary.state),
        Some(ReviewRequestState::Merged)
    );
    assert_eq!(
        persisted_row
            .review_request
            .as_ref()
            .map(|row| row.state.as_str()),
        Some("Merged")
    );
}

/// Test fixture for refreshing a stored review request after its worktree
/// has been deleted.
struct MissingWorktreeReviewRefreshFixture {
    /// Repository bundle containing the linked review request session.
    database: AppRepositories,
    /// App services wired with git and forge mocks.
    services: AppServices,
    /// Session manager seeded with the linked session.
    session_manager: SessionManager,
}

/// Builds the missing-worktree review refresh fixture.
async fn missing_worktree_review_refresh_fixture() -> MissingWorktreeReviewRefreshFixture {
    let temp_dir = tempdir().expect("failed to create temp dir");
    let missing_folder = temp_dir.path().join("missing-session-folder");
    let linked_review_request = ReviewRequest {
        last_refreshed_at: 12,
        summary: review_request_summary("#42", ReviewRequestState::Open),
    };
    let session = test_session(
        missing_folder.clone(),
        Some(linked_review_request),
        Status::Done,
    );
    let database = database_with_session(&session).await;
    let now = Instant::now();
    let fake_clock = Arc::new(FakeClock::new(
        now,
        SystemTime::UNIX_EPOCH + Duration::from_secs(77),
    ));
    let clock: Arc<dyn Clock> = fake_clock;
    let session_manager = session_manager_with_session(clock, session);
    let remote = forge::ForgeRemote {
        command_working_directory: None,
        forge_kind: ForgeKind::GitHub,
        host: "github.com".to_string(),
        namespace: "agentty-xyz".to_string(),
        project: "agentty".to_string(),
        repo_url: "https://github.com/agentty-xyz/agentty".to_string(),
        web_url: "https://github.com/agentty-xyz/agentty".to_string(),
    };
    let refreshed_summary = ReviewRequestSummary {
        display_id: "#42".to_string(),
        forge_kind: ForgeKind::GitHub,
        source_branch: "wt/session-".to_string(),
        state: ReviewRequestState::Merged,
        status_summary: Some("Approved and merged".to_string()),
        target_branch: "main".to_string(),
        title: "Add forge review support".to_string(),
        web_url: "https://github.com/agentty-xyz/agentty/pull/42".to_string(),
    };
    let mut mock_git_client = git::MockGitClient::new();
    mock_git_client
        .expect_repo_url()
        .times(1)
        .withf({
            let missing_folder = missing_folder.clone();
            move |candidate_folder| candidate_folder == &missing_folder
        })
        .returning(|_| {
            Box::pin(async {
                Err(ag_git::GitError::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "missing worktree",
                )))
            })
        });
    let mut mock_review_request_client = forge::MockReviewRequestClient::new();
    mock_review_request_client
        .expect_detect_remote()
        .times(1)
        .withf(|repo_url| repo_url == "https://github.com/agentty-xyz/agentty")
        .returning({
            let remote = remote.clone();
            move |_| Ok(remote.clone())
        });
    mock_review_request_client
        .expect_refresh_review_request()
        .times(1)
        .withf(move |candidate_remote, display_id| {
            candidate_remote == &remote && display_id == "#42"
        })
        .returning(move |_, _| {
            let refreshed_summary = refreshed_summary.clone();

            Box::pin(async move { Ok(refreshed_summary) })
        });
    let services = test_services(
        &database,
        Arc::new(mock_git_client),
        Arc::new(mock_review_request_client),
    );

    MissingWorktreeReviewRefreshFixture {
        database,
        services,
        session_manager,
    }
}

#[test]
fn test_is_session_refresh_due_returns_false_before_deadline() {
    // Arrange
    let now = Instant::now();
    let fake_clock = Arc::new(FakeClock::new(now, SystemTime::UNIX_EPOCH));
    let clock: Arc<dyn Clock> = fake_clock;
    let session_manager = session_manager_fixture(clock);

    // Act
    let refresh_due = session_manager.is_session_refresh_due();
    let wall_clock = session_manager.state().clock.now_system_time();

    // Assert
    assert!(!refresh_due);
    assert_eq!(wall_clock, SystemTime::UNIX_EPOCH);
}

#[test]
fn test_is_session_refresh_due_returns_true_at_deadline() {
    // Arrange
    let now = Instant::now();
    let fake_clock = Arc::new(FakeClock::new(now, SystemTime::UNIX_EPOCH));
    let clock: Arc<dyn Clock> = fake_clock.clone();
    let session_manager = session_manager_fixture(clock);
    fake_clock.set_now_instant(now + SESSION_REFRESH_INTERVAL);

    // Act
    let refresh_due = session_manager.is_session_refresh_due();

    // Assert
    assert!(refresh_due);
}

#[test]
fn mode_session_id_uses_view_info_popup_restore_view() {
    // Arrange
    let mode = AppMode::ViewInfoPopup {
        is_loading: false,
        loading_label: "Refreshing review request...".to_string(),
        message: "Review request refreshed.".to_string(),
        restore_view: ConfirmationViewMode {
            scroll_offset: Some(2),
            session_id: "popup-session".into(),
        },
        title: "Review request refreshed".to_string(),
    };

    // Act
    let session_id = SessionManager::mode_session_id(&mode);

    // Assert
    assert_eq!(session_id.map(SessionId::as_str), Some("popup-session"));
}

#[test]
fn mode_session_id_uses_chatgpt_sign_in_composer() {
    // Arrange
    let mode = crate::test_support::chatgpt_sign_in_mode("sign-in-session");

    // Act
    let session_id = SessionManager::mode_session_id(&mode);

    // Assert
    assert_eq!(session_id.map(SessionId::as_str), Some("sign-in-session"));
}

#[test]
fn mode_session_id_uses_api_key_composer() {
    // Arrange
    let mode = crate::test_support::api_key_input_mode("key-session");

    // Act
    let session_id = SessionManager::mode_session_id(&mode);

    // Assert
    assert_eq!(session_id.map(SessionId::as_str), Some("key-session"));
}

#[test]
fn mode_session_id_uses_view_help_context() {
    // Arrange
    let mode = AppMode::Help {
        context: HelpContext::View {
            can_fork_session: false,
            can_merge_session_branch: false,
            can_open_worktree: false,
            can_start_staged_session: false,
            can_steer_queued_messages: false,
            can_view_review_comments: false,
            platform_task_choice: None,
            publish_pull_request_action: None,
            review_request_merge_action: None,
            review_watch_toggle: None,
            scroll_offset: Some(2),
            session_id: "help-session".into(),
            session_state: ViewSessionState::Review,
        },
        scroll_offset: 0,
    };

    // Act
    let session_id = SessionManager::mode_session_id(&mode);

    // Assert
    assert_eq!(session_id.map(SessionId::as_str), Some("help-session"));
}

#[test]
fn mode_session_id_uses_diff_and_session_overlay_contexts() {
    // Arrange
    let modes = [
        AppMode::ExecutionGraph(Box::new(
            crate::presentation::execution_graph::tests::graph_view(),
        )),
        AppMode::DiffLoading {
            fallback_view_scroll_offset: None,
            request_id: 1,
            restore: None,
            session_id: "loading-session".into(),
            sidebar_focus: DiffSidebarFocus::Files,
        },
        AppMode::Diff {
            diff: String::new(),
            file_explorer_selected_index: 0,
            focus: DiffFocus::Files,
            line_comments: DiffLineComments::default(),
            selected_diff_line_index: 0,
            preview: DiffPreview::default(),
            review_comments: None,
            restore: None,
            scroll_cache: None,
            scroll_offset: 0,
            session_id: "diff-session".into(),
        },
        AppMode::LaunchConfigurationSelector {
            commands: vec!["cargo test".to_string()],
            restore_view: ConfirmationViewMode {
                scroll_offset: None,
                session_id: "launch-session".into(),
            },
            selected_command_index: 0,
        },
        AppMode::PublishBranchInput {
            default_branch_name: "wt/session".to_string(),
            input: InputState::default(),
            locked_upstream_ref: None,
            publish_branch_action: PublishBranchAction::Push,
            restore_view: ConfirmationViewMode {
                scroll_offset: None,
                session_id: "publish-session".into(),
            },
        },
    ];

    // Act
    let session_ids = modes
        .iter()
        .map(SessionManager::mode_session_id)
        .map(|session_id| session_id.map(SessionId::as_str))
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(
        session_ids,
        [
            Some("sess"),
            Some("loading-session"),
            Some("diff-session"),
            Some("launch-session"),
            Some("publish-session"),
        ]
    );
}

#[test]
fn test_ensure_mode_session_exists_closes_missing_diff_comments() {
    // Arrange
    let now = Instant::now();
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new(now, SystemTime::UNIX_EPOCH));
    let session_manager = session_manager_fixture(clock);
    let mut mode = AppMode::Diff {
        diff: String::new(),
        file_explorer_selected_index: 0,
        focus: DiffFocus::Files,
        line_comments: DiffLineComments::default(),
        selected_diff_line_index: 0,
        preview: DiffPreview::default(),
        review_comments: Some(crate::presentation::app_mode::DiffReviewComments::loading(
            1,
        )),
        restore: None,
        scroll_cache: None,
        session_id: "missing-session".into(),
        scroll_offset: 0,
    };

    // Act
    session_manager.ensure_mode_session_exists(&mut mode);

    // Assert
    assert!(matches!(mode, AppMode::List));
}

/// Builds a session manager with deterministic time and empty state.
fn session_manager_fixture(clock: Arc<dyn Clock>) -> SessionManager {
    let git_client: Arc<dyn git::GitClient> = Arc::new(git::MockGitClient::new());

    SessionManager::new(
        SessionDefaults {
            model: AgentKind::Antigravity.default_model(),
        },
        git_client,
        SessionState::new(
            HashMap::new(),
            1,
            Vec::new(),
            SelectionState::default(),
            clock,
            0,
            0,
        ),
        Vec::new(),
    )
}

/// Builds an empty project manager rooted at a temporary working directory.
fn empty_project_manager(working_dir: PathBuf) -> ProjectManager {
    ProjectManager::new(
        1,
        "project".to_string(),
        Some("main".to_string()),
        None,
        Vec::new(),
        working_dir,
    )
}

#[tokio::test]
async fn refresh_sessions_if_needed_skips_db_call_before_deadline_and_preserves_deadline() {
    // Arrange
    let database = AppRepositories::in_memory().await.expect("db should open");
    let now = Instant::now();
    let fake_clock = Arc::new(FakeClock::new(now, SystemTime::UNIX_EPOCH));
    let clock: Arc<dyn Clock> = fake_clock;
    let mut session_manager = session_manager_fixture(clock);
    let original_deadline = session_manager.state.refresh_deadline;
    let services = test_services(
        &database,
        Arc::new(git::MockGitClient::new()),
        Arc::new(forge::MockReviewRequestClient::new()),
    );
    let temp_dir = tempdir().expect("temp dir should be created");
    let projects = empty_project_manager(temp_dir.path().to_path_buf());
    let mut mode = AppMode::List;

    // Act
    session_manager
        .refresh_sessions_if_needed(&mut mode, &projects, &services)
        .await;

    // Assert
    assert_eq!(session_manager.state.refresh_deadline, original_deadline);
    assert_eq!(session_manager.state.active_page().row_count, 0);
    assert_eq!(session_manager.state.active_page().updated_at_max, 0);
}

#[tokio::test]
async fn refresh_sessions_if_needed_advances_deadline_and_skips_reload_when_metadata_unchanged() {
    // Arrange
    let database = AppRepositories::in_memory().await.expect("db should open");
    let now = Instant::now();
    let fake_clock = Arc::new(FakeClock::new(now, SystemTime::UNIX_EPOCH));
    let clock: Arc<dyn Clock> = fake_clock.clone();
    let mut session_manager = session_manager_fixture(clock);
    let services = test_services(
        &database,
        Arc::new(git::MockGitClient::new()),
        Arc::new(forge::MockReviewRequestClient::new()),
    );
    let temp_dir = tempdir().expect("temp dir should be created");
    let projects = empty_project_manager(temp_dir.path().to_path_buf());
    let mut mode = AppMode::List;
    let original_deadline = session_manager.state.refresh_deadline;
    fake_clock.set_now_instant(now + SESSION_REFRESH_INTERVAL);

    // Act
    session_manager
        .refresh_sessions_if_needed(&mut mode, &projects, &services)
        .await;

    // Assert
    assert!(session_manager.state.refresh_deadline > original_deadline);
    assert_eq!(session_manager.state.active_page().row_count, 0);
    assert_eq!(session_manager.state.active_page().updated_at_max, 0);
}

#[tokio::test]
async fn session_metadata_failures_keep_cached_counts() {
    // Arrange
    let (database, pool) = AppRepositories::in_memory_with_pool()
        .await
        .expect("db should open");
    let now = Instant::now();
    let fake_clock = Arc::new(FakeClock::new(now, SystemTime::UNIX_EPOCH));
    let clock: Arc<dyn Clock> = fake_clock.clone();
    let mut session_manager = session_manager_fixture(clock);
    session_manager.state.active_page_mut().row_count = 5;
    session_manager.state.active_page_mut().updated_at_max = 7;
    let services = test_services(
        &database,
        Arc::new(git::MockGitClient::new()),
        Arc::new(forge::MockReviewRequestClient::new()),
    );
    let temp_dir = tempdir().expect("temp dir should be created");
    let projects = empty_project_manager(temp_dir.path().to_path_buf());
    let mut mode = AppMode::List;
    let original_deadline = session_manager.state.refresh_deadline;
    fake_clock.set_now_instant(now + SESSION_REFRESH_INTERVAL);
    pool.close().await;

    // Act
    let refreshed = session_manager
        .refresh_sessions_if_needed(&mut mode, &projects, &services)
        .await;
    session_manager
        .update_sessions_metadata_cache(&services)
        .await;

    // Assert
    assert!(!refreshed);
    assert!(session_manager.state.refresh_deadline > original_deadline);
    assert_eq!(session_manager.state.active_page().row_count, 5);
    assert_eq!(session_manager.state.active_page().updated_at_max, 7);
}

/// Verifies a reload after the active project changes retargets the page at
/// that project and caches that project's metadata, not the previous one's.
#[tokio::test]
async fn reload_after_project_change_retargets_page_and_its_metadata() {
    // Arrange
    let session = test_session(PathBuf::from("/tmp/session"), None, Status::Done);
    let database = database_with_session(&session).await;
    let other_project_id = database
        .projects()
        .upsert_project("/tmp/other-project", Some("main".to_string()))
        .await
        .expect("failed to upsert other project");
    database
        .sessions()
        .insert_session(
            "other-session",
            session.agent.model().as_str(),
            &session.base_branch,
            &Status::Done.to_string(),
            other_project_id,
        )
        .await
        .expect("failed to insert other session");
    for (session_id, updated_at) in [(session.id.as_str(), 10_000), ("other-session", 30_000)] {
        database
            .sessions()
            .update_session_updated_at(session_id, updated_at)
            .await
            .expect("failed to seed updated_at");
    }
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new(Instant::now(), SystemTime::UNIX_EPOCH));
    let mut session_manager = session_manager_fixture(clock);
    let services = test_services(
        &database,
        Arc::new(git::MockGitClient::new()),
        Arc::new(forge::MockReviewRequestClient::new()),
    );
    let temp_dir = tempdir().expect("temp dir should be created");
    let projects = ProjectManager::new(
        other_project_id,
        "other-project".to_string(),
        Some("main".to_string()),
        None,
        Vec::new(),
        temp_dir.path().to_path_buf(),
    );
    let mut mode = AppMode::List;
    assert_eq!(session_manager.state.active_page().project_id(), 1);
    assert_ne!(other_project_id, 1);

    // Act
    session_manager
        .load_more_archived_sessions(&mut mode, &projects, &services)
        .await;

    // Assert
    let page = session_manager.state.active_page();
    assert_eq!(page.project_id(), other_project_id);
    assert_eq!(page.sessions_metadata(), (2, 30_000));
    assert_eq!(
        session_manager
            .sessions()
            .iter()
            .map(|session| session.id.as_str())
            .collect::<Vec<_>>(),
        vec!["other-session"]
    );
}

#[tokio::test]
async fn refresh_sessions_if_needed_reloads_sessions_when_metadata_row_count_changed() {
    // Arrange
    let session = test_session(PathBuf::from("/tmp/session"), None, Status::Done);
    let database = database_with_session(&session).await;
    let now = Instant::now();
    let fake_clock = Arc::new(FakeClock::new(now, SystemTime::UNIX_EPOCH));
    let clock: Arc<dyn Clock> = fake_clock.clone();
    let mut session_manager = session_manager_fixture(clock);
    let services = test_services(
        &database,
        Arc::new(git::MockGitClient::new()),
        Arc::new(forge::MockReviewRequestClient::new()),
    );
    let temp_dir = tempdir().expect("temp dir should be created");
    let projects = empty_project_manager(temp_dir.path().to_path_buf());
    let mut mode = AppMode::List;
    fake_clock.set_now_instant(now + SESSION_REFRESH_INTERVAL);

    // Act
    session_manager
        .refresh_sessions_if_needed(&mut mode, &projects, &services)
        .await;

    // Assert
    assert_eq!(session_manager.state.active_page().row_count, 1);
    assert_eq!(session_manager.state.sessions().len(), 1);
    assert_eq!(session_manager.state.sessions()[0].id, "session-id");
}

#[tokio::test]
async fn refresh_selected_list_session_defers_detail_until_viewed() {
    // Arrange
    let session = test_session(PathBuf::from("/tmp/session"), None, Status::Done);
    let database = database_with_session(&session).await;
    database
        .sessions()
        .update_session_prompt(&session.id, "persisted prompt")
        .await
        .expect("prompt");
    database
        .sessions()
        .append_session_message(
            &session.id,
            SessionMessageKind::AssistantAnswer,
            "persisted output",
        )
        .await
        .expect("message");
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new(Instant::now(), SystemTime::UNIX_EPOCH));
    let mut session_manager = session_manager_with_session(clock, session);
    session_manager.state.table_state.select(Some(0));
    session_manager.state.handles_mut().insert(
        "session-id".into(),
        SessionHandles::new_unloaded(Status::Done),
    );
    let mut branch_client = git::MockGitClient::new();
    branch_client
        .expect_detect_git_info()
        .times(2)
        .returning(|_| Box::pin(async { None }));
    session_manager.git_client = Arc::new(branch_client);
    let services = test_services(
        &database,
        Arc::new(git::MockGitClient::new()),
        Arc::new(forge::MockReviewRequestClient::new()),
    );
    let temp_dir = tempdir().expect("temp dir");
    let projects = empty_project_manager(temp_dir.path().to_path_buf());
    let mut mode = AppMode::List;

    // Act
    session_manager
        .refresh_sessions_now(&mut mode, &projects, &services)
        .await;

    // Assert
    let selected = session_manager
        .selected_session()
        .expect("selected session");
    assert_eq!(selected.prompt, "");
    assert!(selected.transcript.is_none());

    // Act
    mode = AppMode::View {
        session_id: selected.id.clone(),
        scroll_offset: None,
    };
    session_manager
        .refresh_sessions_now(&mut mode, &projects, &services)
        .await;

    // Assert
    let viewed = session_manager.selected_session().expect("viewed session");
    assert_eq!(viewed.prompt, "persisted prompt");
    assert!(viewed.transcript.is_some());
}

#[tokio::test]
async fn refresh_sessions_if_needed_ignores_updates_in_other_projects() {
    // Arrange
    let session = test_session(PathBuf::from("/tmp/session"), None, Status::Done);
    let database = database_with_session(&session).await;
    let other_project_id = database
        .projects()
        .upsert_project("/tmp/other-project", Some("main".to_string()))
        .await
        .expect("failed to upsert other project");
    database
        .sessions()
        .insert_session(
            "other-session",
            "gpt-5.6-sol",
            "main",
            "Done",
            other_project_id,
        )
        .await
        .expect("failed to insert other session");
    for (session_id, updated_at) in [(session.id.as_str(), 100), ("other-session", 200)] {
        database
            .sessions()
            .update_session_updated_at(session_id, updated_at)
            .await
            .expect("failed to seed updated_at");
    }
    let now = Instant::now();
    let fake_clock = Arc::new(FakeClock::new(now, SystemTime::UNIX_EPOCH));
    let clock: Arc<dyn Clock> = fake_clock.clone();
    let mut session_manager = session_manager_fixture(clock);
    let services = test_services(
        &database,
        Arc::new(git::MockGitClient::new()),
        Arc::new(forge::MockReviewRequestClient::new()),
    );
    let temp_dir = tempdir().expect("temp dir should be created");
    let projects = empty_project_manager(temp_dir.path().to_path_buf());
    let mut mode = AppMode::List;
    session_manager
        .refresh_sessions_now(&mut mode, &projects, &services)
        .await;
    database
        .sessions()
        .update_session_updated_at("other-session", 10_000)
        .await
        .expect("failed to update other session");
    fake_clock.set_now_instant(now + SESSION_REFRESH_INTERVAL);

    // Act
    let refreshed_for_other_project = session_manager
        .refresh_sessions_if_needed(&mut mode, &projects, &services)
        .await;
    database
        .sessions()
        .update_session_updated_at(&session.id, 20_000)
        .await
        .expect("failed to update active project session");
    fake_clock.set_now_instant(now + SESSION_REFRESH_INTERVAL * 2);
    let refreshed_for_active_project = session_manager
        .refresh_sessions_if_needed(&mut mode, &projects, &services)
        .await;

    // Assert
    assert!(!refreshed_for_other_project);
    assert!(refreshed_for_active_project);
    assert_eq!(session_manager.state.active_page().row_count, 2);
    assert_eq!(session_manager.state.active_page().updated_at_max, 20_000);
    assert_eq!(session_manager.state.sessions()[0].updated_at, 20_000);
}

#[tokio::test]
async fn refresh_failure_restores_loaded_session_transcripts() {
    // Arrange
    let (database, pool) = AppRepositories::in_memory_with_pool()
        .await
        .expect("db should open");
    let mut session = test_session(PathBuf::from("/tmp/session"), None, Status::Review);
    let transcript = SessionTranscript::new(vec![SessionMessage::conversation(
        0,
        SessionMessageKind::AssistantAnswer,
        "live output",
    )]);
    session.transcript = Some(transcript.clone());
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new(Instant::now(), SystemTime::UNIX_EPOCH));
    let mut session_manager = session_manager_with_session(clock, session);
    let services = test_services(
        &database,
        Arc::new(git::MockGitClient::new()),
        Arc::new(forge::MockReviewRequestClient::new()),
    );
    let temp_dir = tempdir().expect("temp dir should be created");
    let projects = empty_project_manager(temp_dir.path().to_path_buf());
    let mut mode = AppMode::List;
    pool.close().await;

    // Act
    session_manager
        .refresh_sessions_now(&mut mode, &projects, &services)
        .await;

    // Assert
    assert_eq!(session_manager.state.sessions().len(), 1);
    assert_eq!(
        session_manager.state.sessions()[0].transcript,
        Some(transcript)
    );
}

/// Test clock implementation with mutable `Instant` and `SystemTime`.
struct FakeClock {
    instant: Mutex<Instant>,
    system_time: Mutex<SystemTime>,
}

impl FakeClock {
    /// Creates a fake clock seeded with deterministic wall-clock values.
    fn new(instant: Instant, system_time: SystemTime) -> Self {
        Self {
            instant: Mutex::new(instant),
            system_time: Mutex::new(system_time),
        }
    }

    /// Overrides the fake monotonic instant used by refresh checks.
    fn set_now_instant(&self, instant: Instant) {
        let mut current_instant = self
            .instant
            .lock()
            .expect("fake clock instant lock should not be poisoned");
        *current_instant = instant;
    }
}

impl Clock for FakeClock {
    fn now_instant(&self) -> Instant {
        *self
            .instant
            .lock()
            .expect("fake clock instant lock should not be poisoned")
    }

    fn now_system_time(&self) -> SystemTime {
        *self
            .system_time
            .lock()
            .expect("fake clock system-time lock should not be poisoned")
    }
}

/// Session manager, services, and pool loaded with 21 archived sessions.
struct ArchiveFixture {
    _temp_dir: tempfile::TempDir,
    manager: SessionManager,
    mode: AppMode,
    pool: sqlx::SqlitePool,
    projects: ProjectManager,
    services: AppServices,
}

/// Seeds 21 archived sessions and loads their first archive page.
async fn archive_fixture() -> ArchiveFixture {
    let (database, pool) = AppRepositories::in_memory_with_pool()
        .await
        .expect("database");
    let project = database
        .projects()
        .upsert_project("archive-project", None)
        .await
        .expect("project");
    for index in 0..21 {
        let id = format!("archive-{index:02}");
        database
            .sessions()
            .insert_session(&id, "gpt-5.6-sol", "main", "Done", project)
            .await
            .expect("archive");
        database
            .sessions()
            .update_session_updated_at(&id, 100 - index)
            .await
            .expect("timestamp");
    }
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new(Instant::now(), SystemTime::UNIX_EPOCH));
    let mut manager = session_manager_fixture(clock);
    let mut git_client = git::MockGitClient::new();
    git_client
        .expect_detect_git_info()
        .times(0..)
        .returning(|_| Box::pin(async { None }));
    manager.git_client = Arc::new(git_client);
    let services = test_services(
        &database,
        Arc::new(git::MockGitClient::new()),
        Arc::new(forge::MockReviewRequestClient::new()),
    );
    let temp_dir = tempdir().expect("project dir");
    let projects = empty_project_manager(temp_dir.path().to_path_buf());
    let mut mode = AppMode::List;
    manager
        .refresh_sessions_now(&mut mode, &projects, &services)
        .await;

    ArchiveFixture {
        _temp_dir: temp_dir,
        manager,
        mode,
        pool,
        projects,
        services,
    }
}

#[tokio::test]
async fn viewed_pages_keep_the_first_archive_page_and_survive_failed_reloads() {
    // Arrange
    let ArchiveFixture {
        _temp_dir,
        mut manager,
        mode: _,
        pool,
        projects: _,
        services,
    } = archive_fixture().await;
    let viewed_project_id = services
        .db()
        .projects()
        .upsert_project("viewed-project", None)
        .await
        .expect("project");
    for index in 0..12 {
        let id = format!("viewed-{index:02}");
        services
            .db()
            .sessions()
            .insert_session(&id, "gpt-5.6-sol", "main", "Done", viewed_project_id)
            .await
            .expect("archive");
        services
            .db()
            .sessions()
            .update_session_updated_at(&id, 100 - index)
            .await
            .expect("timestamp");
    }
    let working_dir = PathBuf::from("/projects/viewed-project");
    let now = Instant::now();

    // Act
    let loaded = manager
        .load_viewed_page(&services, viewed_project_id, &working_dir)
        .await;
    manager.state.renew_project_page(viewed_project_id, now);
    let reloaded = manager
        .load_viewed_page(&services, viewed_project_id, &working_dir)
        .await;
    manager
        .state
        .session_mut_for_id("viewed-00")
        .expect("viewed session should be loaded")
        .transcript = Some(crate::test_support::assistant_transcript("kept"));
    pool.close().await;
    let failed = manager
        .load_viewed_page(&services, viewed_project_id, &working_dir)
        .await;
    manager.state.evict_idle_viewed_pages(now);

    // Assert
    assert_eq!([loaded, reloaded, failed], [true, true, false]);
    let page = manager
        .state
        .viewed_page(viewed_project_id)
        .expect("a reload keeps the page and its lease");
    // A viewed page keeps the first archive page; the terminal's archive
    // window is the active page's alone.
    assert_eq!(page.sessions().len(), 10);
    assert!(page.has_more_archived_sessions);
    assert_eq!(page.archived_session_count(), 12);
    assert_eq!(page.sessions()[0].project_name, "viewed-project");
    assert!(
        manager
            .state
            .session_for_id("viewed-00")
            .is_some_and(|session| session.transcript.is_some())
    );
    assert_eq!(manager.sessions().len(), 10);
    assert!(
        manager
            .sessions()
            .iter()
            .all(|session| session.id.starts_with("archive-"))
    );
}

#[tokio::test]
async fn archive_pages_survive_refresh_and_retry_failed_reads() {
    // Arrange
    let ArchiveFixture {
        _temp_dir,
        mut manager,
        mut mode,
        pool,
        projects,
        services,
    } = archive_fixture().await;

    // Act
    manager
        .state
        .table_state
        .select(Some(manager.state.sessions().len()));
    manager
        .refresh_sessions_now(&mut mode, &projects, &services)
        .await;

    // Assert
    assert_eq!(manager.sessions().len(), 10);
    assert_eq!(
        manager.selected_archive_action(),
        Some(ArchiveAction::LoadMore)
    );

    // Act
    manager
        .load_more_archived_sessions(&mut mode, &projects, &services)
        .await;
    manager
        .refresh_sessions_now(&mut mode, &projects, &services)
        .await;

    // Assert
    assert_eq!(manager.sessions().len(), 20);
    assert_eq!(
        manager.selected_session().expect("first new row").id,
        "archive-10"
    );
    assert_eq!(manager.state.active_page().archive_limit, 20);

    // Act: database failure preserves the page and action for retry.
    manager.state.table_state.select(Some(20));
    pool.close().await;
    let warning_fields = Arc::new(Mutex::new(HashMap::new()));
    let subscriber = Registry::default().with(WarningCapture(Arc::clone(&warning_fields)));
    manager
        .load_more_archived_sessions(&mut mode, &projects, &services)
        .with_subscriber(subscriber)
        .await;

    // Assert
    assert_eq!(manager.sessions().len(), 20);
    assert_eq!(manager.state.active_page().archive_limit, 20);
    assert_eq!(
        manager.selected_archive_action(),
        Some(ArchiveAction::LoadMore)
    );
    let warning_fields = warning_fields.lock().expect("warning fields lock");
    assert_eq!(
        warning_fields.get("message").map(String::as_str),
        Some("preserving active session state after refresh failure")
    );
    assert!(
        warning_fields
            .get("error")
            .is_some_and(|error| !error.is_empty())
    );
}

#[tokio::test]
async fn archive_show_less_collapses_window_and_retries_failed_reads() {
    // Arrange
    let ArchiveFixture {
        _temp_dir,
        mut manager,
        mut mode,
        pool,
        projects,
        services,
    } = archive_fixture().await;
    manager
        .load_more_archived_sessions(&mut mode, &projects, &services)
        .await;
    manager.state.table_state.select(Some(21));

    // Act
    manager
        .refresh_sessions_now(&mut mode, &projects, &services)
        .await;
    let show_less_survives_refresh = manager.selected_archive_action();
    manager
        .show_less_archived_sessions(&mut mode, &projects, &services)
        .await;

    // Assert
    assert_eq!(show_less_survives_refresh, Some(ArchiveAction::ShowLess));
    assert_eq!(manager.sessions().len(), 10);
    assert_eq!(manager.state.active_page().archive_limit, 10);
    assert!(!manager.is_archive_expanded());
    assert_eq!(
        manager.selected_archive_action(),
        Some(ArchiveAction::LoadMore)
    );

    // Arrange
    manager
        .load_more_archived_sessions(&mut mode, &projects, &services)
        .await;
    manager.state.table_state.select(Some(21));
    pool.close().await;

    // Act: database failure preserves the expanded page and action for retry.
    manager
        .show_less_archived_sessions(&mut mode, &projects, &services)
        .await;

    // Assert
    assert_eq!(manager.sessions().len(), 20);
    assert_eq!(manager.state.active_page().archive_limit, 20);
    assert_eq!(
        manager.selected_archive_action(),
        Some(ArchiveAction::ShowLess)
    );
}

#[tokio::test]
async fn archive_load_more_reconciles_when_no_additional_rows_remain() {
    // Arrange
    let database = AppRepositories::in_memory().await.expect("database");
    let project = database
        .projects()
        .upsert_project("archive-project", None)
        .await
        .expect("project");
    database
        .sessions()
        .insert_session("archive", "gpt-5.6-sol", "main", "Done", project)
        .await
        .expect("row");
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new(Instant::now(), SystemTime::UNIX_EPOCH));
    let mut manager = session_manager_fixture(clock);
    let mut git_client = git::MockGitClient::new();
    git_client
        .expect_detect_git_info()
        .times(0..)
        .returning(|_| Box::pin(async { None }));
    manager.git_client = Arc::new(git_client);
    let services = test_services(
        &database,
        Arc::new(git::MockGitClient::new()),
        Arc::new(forge::MockReviewRequestClient::new()),
    );
    let temp_dir = tempdir().expect("project dir");
    let projects = empty_project_manager(temp_dir.path().to_path_buf());
    let mut mode = AppMode::List;
    manager
        .refresh_sessions_now(&mut mode, &projects, &services)
        .await;
    manager.state.active_page_mut().has_more_archived_sessions = true;
    manager.state.table_state.select(Some(1));

    // Act
    manager
        .load_more_archived_sessions(&mut mode, &projects, &services)
        .await;

    // Assert
    assert_eq!(
        manager.selected_session().expect("remaining row").id,
        "archive"
    );
    assert!(!manager.has_more_archived_sessions());
    assert_eq!(
        manager.state.archive_actions(),
        vec![ArchiveAction::ShowLess]
    );

    // Act
    manager.next();
    let show_less_selected = manager.selected_archive_action();
    manager
        .show_less_archived_sessions(&mut mode, &projects, &services)
        .await;

    // Assert
    assert_eq!(show_less_selected, Some(ArchiveAction::ShowLess));
    assert_eq!(manager.state.archive_actions(), Vec::<ArchiveAction>::new());
    assert_eq!(
        manager.selected_session().expect("last remaining row").id,
        "archive"
    );
}

#[tokio::test]
async fn archive_load_more_clears_selection_when_all_rows_were_deleted() {
    // Arrange
    let session = test_session(PathBuf::from("/tmp/session"), None, Status::Done);
    let database = database_with_session(&session).await;
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new(Instant::now(), SystemTime::UNIX_EPOCH));
    let mut manager = session_manager_with_session(clock, session);
    manager.state.active_page_mut().has_more_archived_sessions = true;
    manager.state.table_state.select(Some(1));
    let services = test_services(
        &database,
        Arc::new(git::MockGitClient::new()),
        Arc::new(forge::MockReviewRequestClient::new()),
    );
    let temp_dir = tempdir().expect("project dir");
    let projects = empty_project_manager(temp_dir.path().to_path_buf());
    let mut mode = AppMode::List;
    database
        .sessions()
        .delete_session("session-id")
        .await
        .expect("delete row");

    // Act
    manager
        .load_more_archived_sessions(&mut mode, &projects, &services)
        .await;

    // Assert
    assert!(manager.sessions().is_empty());
    assert_eq!(manager.selected_session_index(), None);
    assert!(!manager.has_more_archived_sessions());
}
