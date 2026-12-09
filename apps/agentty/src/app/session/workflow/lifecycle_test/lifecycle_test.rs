//! Session lifecycle workflow tests covering creation, rollback, draft
//! staging and materialization, and title generation.

#[cfg(unix)]
use std::ffi::OsStr;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use ag_forge as forge;
use ag_git as git;
use serde_json::Value;
use tracing::instrument::WithSubscriber;

use super::support::{
    create_passthrough_mock_fs_client, database_with_session, database_with_session_and_pool,
    load_persisted_session_row, session_manager_with_one_session, test_services,
    test_services_with_fs_client, test_session,
};
use crate::app::session::{SessionCreationSettings, SessionError};
use crate::app::{ProjectManager, SessionManager};
use crate::domain::agent::{AgentSelection, AgentSelectionMetadata, ResponseStyle};
use crate::domain::session::{SessionHandles, Status};
use crate::domain::session_message::SessionMessageKind;
use crate::domain::setting::SettingName;
use crate::domain::turn_prompt::{TurnPrompt, TurnPromptAttachment, TurnPromptTextSource};
use crate::infra::clock::RealClock;
use crate::infra::db::AppRepositories;
use crate::infra::fs;
use crate::test_support::telemetry::capture_events;
use crate::test_support::{FixedClock, TestSubscriber, enable_tracing_log_fallback};

#[tokio::test]
async fn draft_creation_uses_the_active_project_and_requires_a_git_branch() {
    for branch in [None, Some("active-branch")] {
        // Arrange
        let source = test_session("", Status::Draft, None, "");
        let database = database_with_session(&source).await;
        let project_id = database
            .sessions()
            .load_session_project_id(&source.id)
            .await
            .expect("project lookup")
            .expect("project");
        let projects = ProjectManager::new(
            project_id,
            "active project".into(),
            branch.map(ToString::to_string),
            None,
            Vec::new(),
            PathBuf::from("."),
        );
        let mut git = git::MockGitClient::new();
        git.expect_create_worktree().never();
        let services = test_services(
            &database,
            Arc::new(git),
            Arc::new(forge::MockReviewRequestClient::new()),
        );
        let mut manager = session_manager_with_one_session(source);

        // Act
        let result = manager.create_draft_session(&projects, &services).await;

        // Assert
        if let Some(branch) = branch {
            let id = result.expect("draft creation");
            let draft = database
                .sessions()
                .load_session(&id)
                .await
                .expect("persisted draft")
                .expect("draft exists");
            assert_eq!(draft.project_id, Some(project_id));
            assert_eq!(draft.base_branch, branch);
            assert!(draft.is_draft);
            assert_eq!(draft.status, "Draft");
        } else {
            assert!(matches!(result, Err(SessionError::Workflow(ref message))
                if message == "Git branch is required to create a session"));
            assert_eq!(
                database
                    .sessions()
                    .load_sessions_metadata(project_id)
                    .await
                    .expect("session count")
                    .0,
                1
            );
        }
    }
}

#[tokio::test]
async fn successful_reservations_report_creation_types() {
    // Arrange
    let source = test_session("private prompt", Status::Review, Some("Source"), "history");
    let source_id = source.id.clone();
    let database = database_with_session(&source).await;
    let project_id = database
        .sessions()
        .load_session_project_id(&source_id)
        .await
        .expect("project lookup")
        .expect("source project");
    let mut git = git::MockGitClient::new();
    git.expect_find_git_repo_root()
        .returning(|path| Box::pin(async move { Some(path) }));
    git.expect_ref_hash()
        .returning(|_, _| Box::pin(async { Ok("frozen-source-commit".to_string()) }));
    let mut services = test_services_with_fs_client(
        &database,
        Arc::new(RealClock),
        Arc::new(create_passthrough_mock_fs_client()),
        Arc::new(git),
        Arc::new(forge::MockReviewRequestClient::new()),
    );
    let settings = SessionCreationSettings {
        agent: source.agent,
        reasoning_level: source.reasoning_level_override.unwrap_or_default(),
        response_style: source.response_style,
        speed_mode: source.speed_mode,
    };
    let mut manager = session_manager_with_one_session(source);
    let (analytics, receiver) = capture_events(3);
    services.set_analytics(Some(analytics));

    // Act
    manager
        .create_draft_session_for_project_with_settings(
            &services,
            project_id,
            "main",
            Some(settings.clone()),
        )
        .await
        .expect("draft reservation");
    let fork_id = manager
        .reserve_fork_session(&services, &source_id)
        .await
        .expect("fork reservation");
    SessionManager::reserve_session(&services, project_id, "main", settings.clone())
        .await
        .expect("regular reservation");
    services.wait_for_cleanup_tasks(None).await;
    let events = receiver.join().expect("telemetry receiver");

    // Assert
    let mut types = events
        .iter()
        .map(|event| {
            assert_session_start_metadata(event, settings.agent, &source_id);

            event["properties"]["session_type"]
                .as_str()
                .expect("session type")
        })
        .collect::<Vec<_>>();
    types.sort_unstable();
    assert_eq!(types, vec!["draft", "fork", "regular"]);
    // The fork takes what its source holds, here nothing, and never a record
    // read from the repository's current configuration.
    assert!(matches!(
        crate::app::node_pull_request::session_remote_record(&database, &fork_id).await,
        Ok(crate::app::node_pull_request::SessionRemoteRecord::Unavailable(reason))
            if reason.contains("forked from")
    ));
}

#[tokio::test]
async fn record_session_creation_activity_uses_injected_clock() {
    for activity_rejected in [false, true] {
        // Arrange
        let timestamp_seconds = 123_i64;
        let session = test_session("", Status::Draft, None, "");
        let (database, pool) = database_with_session_and_pool(&session).await;
        if activity_rejected {
            sqlx::query(
                "CREATE TRIGGER reject_activity BEFORE INSERT ON session_activity BEGIN SELECT \
                 RAISE(FAIL, 'activity rejected'); END",
            )
            .execute(&pool)
            .await
            .expect("failure trigger");
        }
        let clock = Arc::new(FixedClock::new(
            Instant::now(),
            SystemTime::UNIX_EPOCH + Duration::from_secs(123),
        ));
        let services = test_services_with_fs_client(
            &database,
            clock,
            Arc::new(create_passthrough_mock_fs_client()),
            Arc::new(git::MockGitClient::new()),
            Arc::new(forge::MockReviewRequestClient::new()),
        );
        enable_tracing_log_fallback();

        // Act
        SessionManager::record_session_creation_activity(&services, "session-id").await;
        let activity_timestamps = database
            .activity()
            .load_session_activity_timestamps()
            .await
            .expect("activity timestamps should load");

        // Assert: a rejected analytics write does not fail session creation.
        let expected_timestamps = if activity_rejected {
            Vec::new()
        } else {
            vec![timestamp_seconds]
        };
        assert_eq!(activity_timestamps, expected_timestamps);
    }
}

#[tokio::test]
async fn reply_keeps_history_pending_when_detail_or_transcript_load_fails() {
    for failed_read in ["DROP TABLE session", "DROP TABLE session_message"] {
        // Arrange
        let session = test_session("", Status::Review, Some("Existing"), "");
        let (database, pool) = database_with_session_and_pool(&session).await;
        database
            .sessions()
            .append_session_message(
                "session-id",
                SessionMessageKind::UserPrompt,
                "Saved history",
            )
            .await
            .expect("saved history");
        let services = test_services(
            &database,
            Arc::new(git::MockGitClient::new()),
            Arc::new(forge::MockReviewRequestClient::new()),
        );
        let mut manager = session_manager_with_one_session(session);
        manager.state.handles_mut().insert(
            "session-id".into(),
            SessionHandles::new_unloaded(Status::Review),
        );
        manager.mark_history_replay_pending("session-id");
        sqlx::query(failed_read)
            .execute(&pool)
            .await
            .expect("read should fail");

        // Act
        let accepted = manager.reply(&services, "session-id", "New reply").await;

        // Assert
        assert!(!accepted, "reply should stop after {failed_read}");
        assert!(manager.should_replay_history("session-id"));
        assert!(
            manager
                .state
                .handle("session-id")
                .expect("session handle")
                .needs_transcript_hydration()
        );
    }
}

#[tokio::test]
async fn test_create_session_worktree_uses_local_base_branch_ref() {
    // Arrange
    let session = test_session("", Status::Draft, None, "");
    let database = database_with_session(&session).await;
    let repo_root = PathBuf::from("/tmp/project");
    let folder = PathBuf::from("/tmp/session-worktree");
    let expected_repo_root = repo_root.clone();
    let expected_folder = folder.clone();
    // The record is read before the worktree exists, so before any agent.
    let mut order = mockall::Sequence::new();
    let mut mock_git_client = git::MockGitClient::new();
    // The user's `origin` is a local path, kept since no agent has worked
    // in the session yet.
    let local_origin = git::RemoteAddresses {
        fetch_url: "/srv/origin.git".to_string(),
        push_urls: vec!["/srv/origin.git".to_string()],
    };
    let found = local_origin.clone();
    mock_git_client
        .expect_origin_addresses()
        .once()
        .in_sequence(&mut order)
        .withf(|candidate_repo_root| candidate_repo_root == Path::new("/tmp/project"))
        .returning(move |_| {
            let found = found.clone();

            Box::pin(async move { Ok(Some(found)) })
        });
    mock_git_client
        .expect_create_worktree()
        .once()
        .in_sequence(&mut order)
        .withf(
            move |candidate_repo_root, candidate_folder, worktree_branch, start_ref| {
                candidate_repo_root == &expected_repo_root
                    && candidate_folder == &expected_folder
                    && worktree_branch == "wt/session-id"
                    && start_ref == "main"
            },
        )
        .returning(|_, _, _, _| Box::pin(async { Ok(()) }));
    let services = test_services_with_fs_client(
        &database,
        Arc::new(crate::infra::clock::RealClock),
        Arc::new(create_passthrough_mock_fs_client()),
        Arc::new(mock_git_client),
        Arc::new(forge::MockReviewRequestClient::new()),
    );

    // Act
    let result = SessionManager::create_session_worktree(
        &services,
        &session.id,
        folder.as_path(),
        repo_root.as_path(),
        ("wt/session-id", "main"),
    )
    .await;

    // Assert
    assert!(result.is_ok());
    let recorded = database
        .sessions()
        .load_session_remote(&session.id)
        .await
        .expect("remote record");
    assert_eq!(
        recorded,
        Some(crate::infra::db::SessionRemote {
            fetch_url: local_origin.fetch_url,
            push_urls: local_origin.push_urls,
        })
    );
}

#[tokio::test]
async fn test_create_session_worktree_says_why_publishing_is_unavailable_when_no_remote_is_recorded()
 {
    for (case, found, expected_reason, expects_notice) in [
        (
            "unreadable origin",
            Err(git::GitError::OutputParse("unreadable".to_string())),
            "Agentty could not read `origin` when the session started",
            true,
        ),
        (
            "origin where agents write",
            Ok(Some(git::RemoteAddresses {
                fetch_url: "/tmp/project/.git/planted.git".to_string(),
                push_urls: vec!["/tmp/project/.git/planted.git".to_string()],
            })),
            "inside the project or Agentty's session folders",
            true,
        ),
        (
            "no origin",
            Ok(None),
            "the repository has no `origin` remote",
            false,
        ),
    ] {
        // Arrange
        let session = test_session("", Status::Draft, None, "");
        let database = database_with_session(&session).await;
        let mut mock_git_client = git::MockGitClient::new();
        mock_git_client
            .expect_create_worktree()
            .once()
            .returning(|_, _, _, _| Box::pin(async { Ok(()) }));
        let found = std::sync::Mutex::new(Some(found));
        mock_git_client
            .expect_origin_addresses()
            .once()
            .returning(move |_| {
                let found = found.lock().expect("lock").take().expect("one read");

                Box::pin(async move { found })
            });
        let services = test_services_with_fs_client(
            &database,
            Arc::new(crate::infra::clock::RealClock),
            Arc::new(create_passthrough_mock_fs_client()),
            Arc::new(mock_git_client),
            Arc::new(forge::MockReviewRequestClient::new()),
        );

        // Act
        let result = SessionManager::create_session_worktree(
            &services,
            &session.id,
            Path::new("/tmp/session-worktree"),
            Path::new("/tmp/project"),
            ("wt/session-id", "main"),
        )
        .await;

        // Assert
        assert!(result.is_ok(), "{case}");
        assert_eq!(
            database
                .sessions()
                .load_session_remote(&session.id)
                .await
                .expect("remote record"),
            None,
            "{case}"
        );
        let reason = database
            .sessions()
            .load_session_remote_unavailable(&session.id)
            .await
            .expect("reason")
            .unwrap_or_default();
        assert!(reason.contains(expected_reason), "{case}: {reason}");
        let notices = database
            .sessions()
            .load_session_messages(&session.id)
            .await
            .expect("messages")
            .into_iter()
            .filter(|message| message.kind == "workflow_notice")
            .map(|message| message.content)
            .collect::<Vec<_>>();
        assert_eq!(notices.len(), usize::from(expects_notice), "{case}");
        if let Some(notice) = notices.first() {
            assert!(
                notice.starts_with("Publishing is unavailable for this session: ")
                    && notice.contains(expected_reason),
                "{case}: {notice}"
            );
        }
        let refusal = crate::app::node_pull_request::session_remote(&database, &session.id)
            .await
            .expect_err(case)
            .to_string();
        assert!(refusal.contains(expected_reason), "{case}: {refusal}");
    }
}

#[tokio::test]
async fn test_create_session_worktree_leaves_no_notice_when_the_worktree_fails_or_a_remote_is_recorded()
 {
    for (case, creates, origin) in [
        ("worktree fails", false, Err(())),
        ("recorded", true, Ok(Some(()))),
    ] {
        // Arrange
        let session = test_session("", Status::Draft, None, "");
        let database = database_with_session(&session).await;
        let mut mock_git_client = git::MockGitClient::new();
        mock_git_client
            .expect_create_worktree()
            .once()
            .returning(move |_, _, _, _| {
                Box::pin(async move {
                    if creates {
                        Ok(())
                    } else {
                        Err(git::GitError::OutputParse("no worktree".to_string()))
                    }
                })
            });
        mock_git_client
            .expect_origin_addresses()
            .returning(move |_| {
                Box::pin(async move {
                    origin
                        .map(|found| found.map(|()| crate::test_support::test_origin()))
                        .map_err(|()| git::GitError::OutputParse("unreadable".to_string()))
                })
            });
        let services = test_services_with_fs_client(
            &database,
            Arc::new(crate::infra::clock::RealClock),
            Arc::new(create_passthrough_mock_fs_client()),
            Arc::new(mock_git_client),
            Arc::new(forge::MockReviewRequestClient::new()),
        );

        // Act
        let result = SessionManager::create_session_worktree(
            &services,
            &session.id,
            Path::new("/tmp/session-worktree"),
            Path::new("/tmp/project"),
            ("wt/session-id", "main"),
        )
        .await;

        // Assert
        assert_eq!(result.is_ok(), creates, "{case}");
        let messages = database
            .sessions()
            .load_session_messages(&session.id)
            .await
            .expect("messages");
        assert!(
            messages
                .iter()
                .all(|message| message.kind != "workflow_notice"),
            "{case}"
        );
    }
}

#[tokio::test]
/// Ensures prompt attachment cleanup removes temp files and their image
/// directory after handoff.
async fn test_cleanup_prompt_attachment_paths_removes_files_and_directory() {
    // Arrange
    let temp_dir = tempfile::tempdir().expect("temp dir should exist");
    let managed_tmp_root = temp_dir.path().join("tmp");
    let image_directory = managed_tmp_root.join("session-id").join("images");
    std::fs::create_dir_all(&image_directory).expect("image directory should exist");
    let first_image = image_directory.join("image-1.png");
    let second_image = image_directory.join("image-2.png");
    std::fs::write(&first_image, b"png").expect("first image should exist");
    std::fs::write(&second_image, b"png").expect("second image should exist");

    // Act
    SessionManager::cleanup_prompt_attachment_paths_in_root(
        Arc::new(fs::RealFsClient),
        &managed_tmp_root,
        vec![first_image.clone(), second_image.clone()],
    )
    .await;

    // Assert
    assert!(!first_image.exists());
    assert!(!second_image.exists());
    assert!(!image_directory.exists());
}

#[tokio::test]
async fn creation_and_fork_reserve_metadata_before_checkout() {
    for fork in [false, true] {
        // Arrange
        let source = test_session("source", Status::Review, Some("Source"), "history");
        let source_id = source.id.clone();
        let (database, pool) = database_with_session_and_pool(&source).await;
        let project_id = database
            .sessions()
            .load_session_project_id(&source_id)
            .await
            .expect("project lookup")
            .expect("source project");
        sqlx::query(
            "CREATE TRIGGER reject_creation BEFORE INSERT ON session BEGIN SELECT RAISE(ABORT, \
             'creation rejected'); END",
        )
        .execute(&pool)
        .await
        .expect("failure trigger");
        let mut manager = session_manager_with_one_session(source);
        let mut git = git::MockGitClient::new();
        if fork {
            git.expect_find_git_repo_root()
                .once()
                .returning(|path| Box::pin(async move { Some(path) }));
            git.expect_ref_hash()
                .once()
                .returning(|_, _| Box::pin(async { Ok("frozen-source-commit".to_string()) }));
        }
        git.expect_create_worktree().never();
        let services = test_services_with_fs_client(
            &database,
            Arc::new(RealClock),
            Arc::new(create_passthrough_mock_fs_client()),
            Arc::new(git),
            Arc::new(forge::MockReviewRequestClient::new()),
        );

        // Act
        let result = if fork {
            manager.fork_session(&services, &source_id).await
        } else {
            manager
                .create_session_for_project(
                    &services,
                    project_id,
                    "main",
                    PathBuf::from("/tmp/project"),
                    None,
                )
                .await
        };

        // Assert
        assert!(
            result
                .expect_err("persistence must fail")
                .to_string()
                .contains("creation rejected")
        );
        assert!(
            database
                .sessions()
                .load_session(&source_id)
                .await
                .expect("source lookup")
                .is_some()
        );
        assert_eq!(
            database
                .sessions()
                .load_sessions_metadata(project_id)
                .await
                .expect("session count")
                .0,
            1
        );
    }
}

#[tokio::test]
async fn test_ensure_session_worktree_ready_skips_non_draft_sessions() {
    // Arrange
    let session = test_session("", Status::Draft, None, "");
    let database = database_with_session(&session).await;
    let mut session_manager = session_manager_with_one_session(session);
    let mut mock_fs_client = fs::MockFsClient::new();
    mock_fs_client.expect_is_dir().times(0);
    let mut mock_git_client = git::MockGitClient::new();
    mock_git_client.expect_create_worktree().times(0);
    mock_git_client.expect_find_git_repo_root().times(0);
    let services = test_services_with_fs_client(
        &database,
        Arc::new(crate::infra::clock::RealClock),
        Arc::new(mock_fs_client),
        Arc::new(mock_git_client),
        Arc::new(forge::MockReviewRequestClient::new()),
    );

    // Act
    let result = session_manager
        .ensure_session_worktree_ready(&services, "session-id")
        .await;

    // Assert
    assert!(result.is_ok());
}

#[tokio::test]
async fn test_ensure_session_worktree_ready_reuses_existing_draft_worktree() {
    // Arrange
    let mut session = test_session("", Status::Draft, None, "");
    session.is_draft = true;
    let database = database_with_session(&session).await;
    let mut session_manager = session_manager_with_one_session(session);
    let mut mock_fs_client = fs::MockFsClient::new();
    mock_fs_client.expect_is_dir().times(3).return_const(true);
    mock_fs_client
        .expect_canonicalize()
        .times(2)
        .returning(|path| {
            Box::pin(async move {
                if path == Path::new("/tmp/project") {
                    Ok(PathBuf::from("/tmp/project"))
                } else {
                    Ok(PathBuf::from("/tmp/session"))
                }
            })
        });
    let mut mock_git_client = git::MockGitClient::new();
    mock_git_client
        .expect_detect_git_info()
        .once()
        .returning(|_| Box::pin(async { Some("wt/session-".to_string()) }));
    mock_git_client
        .expect_main_checkout_working_tree()
        .once()
        .returning(|_| Box::pin(async { Ok(Some(PathBuf::from("/tmp/project"))) }));
    mock_git_client.expect_create_worktree().times(0);
    mock_git_client.expect_find_git_repo_root().times(0);
    let services = test_services_with_fs_client(
        &database,
        Arc::new(crate::infra::clock::RealClock),
        Arc::new(mock_fs_client),
        Arc::new(mock_git_client),
        Arc::new(forge::MockReviewRequestClient::new()),
    );

    // Act
    let result = session_manager
        .ensure_session_worktree_ready(&services, "session-id")
        .await;

    // Assert
    assert!(result.is_ok());
}

#[test]
fn test_formatted_prompt_output_formats_multiline_prompt_with_continuation_prefix() {
    // Arrange
    let prompt = TurnPrompt::from_text("first line\n\n\nafter gap".to_string());

    // Act
    let formatted_prompt = SessionManager::formatted_prompt_output(&prompt, false);

    // Assert
    assert_eq!(
        formatted_prompt,
        " › first line\n   \n   \n   after gap\n\n"
    );
}

#[tokio::test]
/// Ensures an unavailable replacement clears an older tracked draft-title
/// task.
async fn test_track_draft_title_generation_task_clears_older_task() {
    // Arrange
    let session = test_session("Draft prompt", Status::Draft, Some("Draft prompt"), "");
    let mut session_manager = session_manager_with_one_session(session);
    let title_generation_task = tokio::spawn(std::future::pending::<()>());
    session_manager.track_draft_title_generation_task("session-id", 1, Some(title_generation_task));

    // Act
    session_manager.track_draft_title_generation_task("session-id", 2, None);

    // Assert
    assert!(
        session_manager
            .workflow_state
            .title_generation_tasks
            .is_empty()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn test_stage_draft_message_preserves_persisted_prompt_when_attachment_serialization_fails() {
    // Arrange
    let mut session = test_session("", Status::Draft, None, "");
    session.is_draft = true;
    let database = database_with_session(&session).await;
    let mut session_manager = session_manager_with_one_session(session);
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
        .returning(|_| Box::pin(async { Ok(Vec::new()) }));
    mock_fs_client
        .expect_remove_file()
        .times(0..)
        .returning(|_| Box::pin(async { Ok(()) }));
    mock_fs_client
        .expect_exists()
        .times(0..)
        .returning(|path| path.exists());
    mock_fs_client
        .expect_is_dir()
        .times(0..)
        .returning(|path| path.is_dir());
    let services = test_services_with_fs_client(
        &database,
        Arc::new(crate::infra::clock::RealClock),
        Arc::new(mock_fs_client),
        Arc::new(git::MockGitClient::new()),
        Arc::new(forge::MockReviewRequestClient::new()),
    );
    let prompt = TurnPrompt {
        attachments: vec![TurnPromptAttachment {
            placeholder: "[Image #1]".to_string(),
            local_image_path: PathBuf::from(OsStr::from_bytes(b"/tmp/image-\xff.png")),
        }],
        text: "Review [Image #1]".to_string(),
        text_source: TurnPromptTextSource::UserPrompt,
    };

    // Act
    let error = session_manager
        .stage_draft_message(&services, "session-id", prompt)
        .await
        .expect_err("attachment serialization failure should abort draft staging");
    let persisted_session = load_persisted_session_row(&database).await;

    // Assert
    assert!(matches!(error, SessionError::Workflow(_)));
    assert_eq!(persisted_session.prompt, "");
    assert_eq!(session_manager.sessions()[0].prompt, "");
    assert_eq!(
        session_manager.sessions()[0].draft_attachments,
        [] as [ag_protocol::TurnPromptAttachment; 0]
    );
}

#[tokio::test]
async fn resolve_session_creation_settings_uses_project_response_style_default() {
    // Arrange
    let database = AppRepositories::in_memory().await.expect("db should open");
    let project_id = database
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("failed to upsert project");
    database
        .settings()
        .upsert_project_setting(
            project_id,
            SettingName::DefaultResponseStyle,
            ResponseStyle::Detailed.as_str(),
        )
        .await
        .expect("failed to persist response style default");
    let services = test_services(
        &database,
        Arc::new(git::MockGitClient::new()),
        Arc::new(forge::MockReviewRequestClient::new()),
    );
    let session = test_session("Prompt", Status::Review, Some("Title"), "");
    let mut session_manager = session_manager_with_one_session(session);

    // Act
    let creation_settings = session_manager
        .resolve_session_creation_settings(&services, project_id, None)
        .await
        .expect("session creation settings should resolve");

    // Assert
    assert_eq!(creation_settings.response_style, ResponseStyle::Detailed);
}

fn assert_session_start_metadata(event: &Value, agent: AgentSelection, private_session_id: &str) {
    assert_eq!(event["event"], "agentty_session_start");
    assert_eq!(event["properties"]["agent"], agent.kind().name());
    assert_eq!(event["properties"]["model"], agent.model().as_str());
    assert!(!event.to_string().contains("private prompt"));
    assert!(!event.to_string().contains(private_session_id));
}

#[tokio::test]
/// Removes each session's harness history and tolerates sessions without one.
async fn harness_directory_cleanup_tolerates_missing_history() {
    // Arrange
    let removed_paths = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut filesystem = fs::MockFsClient::new();
    let recorded_paths = Arc::clone(&removed_paths);
    let mut results = vec![
        Err(fs::FsError::Io(std::io::Error::from(
            std::io::ErrorKind::PermissionDenied,
        ))),
        Err(fs::FsError::Io(std::io::Error::from(
            std::io::ErrorKind::NotFound,
        ))),
        Ok(()),
    ];
    filesystem
        .expect_remove_dir_all()
        .times(3)
        .returning(move |path| {
            recorded_paths.lock().expect("paths lock").push(path);
            let result = results.pop().expect("one result per call");

            Box::pin(async move { result })
        });
    let filesystem: Arc<dyn fs::FsClient> = Arc::new(filesystem);

    // Act
    for session_id in ["removed", "missing", "denied"] {
        SessionManager::cleanup_session_harness_directory(
            Arc::clone(&filesystem),
            Path::new("/agentty-root"),
            session_id,
        )
        .with_subscriber(TestSubscriber)
        .await;
    }

    // Assert
    let removed_paths = removed_paths.lock().expect("paths lock");
    assert_eq!(removed_paths.len(), 3);
    assert_eq!(removed_paths[0], Path::new("/agentty-root/harness/removed"));
    assert_eq!(removed_paths[2], Path::new("/agentty-root/harness/denied"));
}

/// One rejected session-creation precondition.
#[derive(Clone, Copy, Debug)]
enum CreationFailure {
    DraftFolderExists,
    DraftMetadataRejected,
    ForkFolderExists,
    ForkWithoutProject,
}

#[tokio::test]
async fn creation_rejects_unowned_projects_existing_folders_and_unsaved_metadata() {
    for (failure, expected_error) in [
        (CreationFailure::DraftFolderExists, "already exists"),
        (
            CreationFailure::DraftMetadataRejected,
            "Failed to save session metadata",
        ),
        (CreationFailure::ForkFolderExists, "already exists"),
        (
            CreationFailure::ForkWithoutProject,
            "Source session has no project association",
        ),
    ] {
        // Arrange
        let source = test_session("source", Status::Review, Some("Source"), "history");
        let (database, pool) = database_with_session_and_pool(&source).await;
        let project_id = database
            .sessions()
            .load_session_project_id("session-id")
            .await
            .expect("project lookup")
            .expect("source project");
        let failure_sql = match failure {
            CreationFailure::DraftMetadataRejected => Some(
                "CREATE TRIGGER reject_creation BEFORE INSERT ON session BEGIN SELECT \
                 RAISE(ABORT, 'creation rejected'); END",
            ),
            CreationFailure::ForkWithoutProject => {
                Some("UPDATE session SET project_id = NULL WHERE id = 'session-id'")
            }
            CreationFailure::DraftFolderExists | CreationFailure::ForkFolderExists => None,
        };
        if let Some(failure_sql) = failure_sql {
            sqlx::query(failure_sql)
                .execute(&pool)
                .await
                .expect("failure injection");
        }
        let folder_exists = matches!(
            failure,
            CreationFailure::DraftFolderExists | CreationFailure::ForkFolderExists
        );
        let mut filesystem = fs::MockFsClient::new();
        filesystem.expect_exists().return_const(folder_exists);
        let mut git = git::MockGitClient::new();
        git.expect_find_git_repo_root()
            .times(usize::from(matches!(
                failure,
                CreationFailure::ForkFolderExists
            )))
            .returning(|path| Box::pin(async move { Some(path) }));
        git.expect_create_worktree().never();
        let services = test_services_with_fs_client(
            &database,
            Arc::new(RealClock),
            Arc::new(filesystem),
            Arc::new(git),
            Arc::new(forge::MockReviewRequestClient::new()),
        );
        let mut manager = session_manager_with_one_session(source);

        // Act
        let result = match failure {
            CreationFailure::DraftFolderExists | CreationFailure::DraftMetadataRejected => {
                manager
                    .create_draft_session_for_project(&services, project_id, "main")
                    .await
            }
            CreationFailure::ForkFolderExists | CreationFailure::ForkWithoutProject => {
                manager.fork_session(&services, "session-id").await
            }
        };

        // Assert
        let error = result.expect_err("creation must fail");
        assert!(
            error.to_string().contains(expected_error),
            "{failure:?}: {error}"
        );
        assert_eq!(
            database
                .sessions()
                .load_sessions_metadata(project_id)
                .await
                .expect("session count")
                .0,
            1,
            "{failure:?}"
        );
    }
}

#[tokio::test]
async fn draft_materialization_creates_the_session_worktree() {
    // Arrange
    let mut session = test_session("", Status::Draft, None, "");
    session.is_draft = true;
    let database = database_with_session(&session).await;
    let mut manager = session_manager_with_one_session(session);
    let mut filesystem = fs::MockFsClient::new();
    filesystem.expect_is_dir().once().return_const(false);
    let mut git = git::MockGitClient::new();
    git.expect_find_git_repo_root()
        .once()
        .returning(|path| Box::pin(async move { Some(path) }));
    crate::test_support::expect_no_origin(&mut git);
    git.expect_create_worktree()
        .once()
        .returning(|_, _, _, _| Box::pin(async { Ok(()) }));
    let services = test_services_with_fs_client(
        &database,
        Arc::new(RealClock),
        Arc::new(filesystem),
        Arc::new(git),
        Arc::new(forge::MockReviewRequestClient::new()),
    );

    // Act
    let result = manager
        .ensure_session_worktree_ready(&services, "session-id")
        .await;

    // Assert
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(manager.session_worktree_available("session-id"), Some(true));
}

#[tokio::test]
async fn draft_materialization_requires_a_project_and_repository_root() {
    for (failure_sql, finds_repository, expected_error) in [
        (
            &["UPDATE session SET project_id = NULL WHERE id = 'session-id'"][..],
            false,
            "Session project is required to create a worktree",
        ),
        (
            &[
                "PRAGMA foreign_keys = OFF",
                "UPDATE session SET project_id = 999 WHERE id = 'session-id'",
            ][..],
            false,
            "Project with id `999` was not found",
        ),
        (&[][..], true, "Failed to find git repository root"),
    ] {
        // Arrange
        let mut session = test_session("", Status::Draft, None, "");
        session.is_draft = true;
        let (database, pool) = database_with_session_and_pool(&session).await;
        for &statement in failure_sql {
            sqlx::query(statement)
                .execute(&pool)
                .await
                .expect("failure injection");
        }
        let mut manager = session_manager_with_one_session(session);
        let mut filesystem = fs::MockFsClient::new();
        filesystem.expect_is_dir().once().return_const(false);
        let mut git = git::MockGitClient::new();
        git.expect_find_git_repo_root()
            .times(usize::from(finds_repository))
            .returning(|_| Box::pin(async { None }));
        git.expect_create_worktree().never();
        let services = test_services_with_fs_client(
            &database,
            Arc::new(RealClock),
            Arc::new(filesystem),
            Arc::new(git),
            Arc::new(forge::MockReviewRequestClient::new()),
        );

        // Act
        let result = manager
            .ensure_session_worktree_ready(&services, "session-id")
            .await;

        // Assert
        let error = result.expect_err("materialization must fail");
        assert!(error.to_string().contains(expected_error), "{error}");
    }
}

#[tokio::test]
async fn draft_staging_requires_a_draft_session_in_draft_status_with_a_project() {
    for (is_draft, status, failure_sql, expected_error) in [
        (
            false,
            Status::Draft,
            None,
            "Only draft sessions can stage drafts",
        ),
        (
            true,
            Status::Review,
            None,
            "Only `Draft` sessions can stage drafts",
        ),
        (
            true,
            Status::Draft,
            Some("UPDATE session SET project_id = NULL WHERE id = 'session-id'"),
            "Session project is required to stage draft prompts",
        ),
    ] {
        // Arrange
        let mut session = test_session("", status, None, "");
        session.is_draft = is_draft;
        let (database, pool) = database_with_session_and_pool(&session).await;
        if let Some(failure_sql) = failure_sql {
            sqlx::query(failure_sql)
                .execute(&pool)
                .await
                .expect("failure injection");
        }
        let mut manager = session_manager_with_one_session(session);
        let services = test_services(
            &database,
            Arc::new(git::MockGitClient::new()),
            Arc::new(forge::MockReviewRequestClient::new()),
        );

        // Act
        let result = manager
            .stage_draft_message(&services, "session-id", "Staged request")
            .await;

        // Assert
        let error = result.expect_err("staging must fail");
        assert!(error.to_string().contains(expected_error), "{error}");
        assert_eq!(load_persisted_session_row(&database).await.prompt, "");
    }
}

#[tokio::test]
async fn draft_title_generation_runs_in_the_worktree_once_it_exists() {
    for worktree_exists in [true, false] {
        // Arrange
        let mut session = test_session("", Status::Draft, None, "");
        session.is_draft = true;
        let agent = session.agent;
        let database = database_with_session(&session).await;
        let project_id = database
            .sessions()
            .load_session_project_id("session-id")
            .await
            .expect("project lookup")
            .expect("session project");
        let manager = session_manager_with_one_session(session);
        let mut filesystem = fs::MockFsClient::new();
        filesystem.expect_is_dir().return_const(worktree_exists);
        let services = test_services_with_fs_client(
            &database,
            Arc::new(RealClock),
            Arc::new(filesystem),
            Arc::new(git::MockGitClient::new()),
            Arc::new(forge::MockReviewRequestClient::new()),
        );

        // Act
        let context = manager
            .draft_title_generation_context(
                &services,
                project_id,
                agent,
                PathBuf::from("/tmp/session"),
            )
            .await
            .expect("title context");

        // Assert
        let expected_folder = if worktree_exists {
            "/tmp/session"
        } else {
            "/tmp/project"
        };
        assert_eq!(context.folder, PathBuf::from(expected_folder));
    }
}

#[tokio::test]
async fn staged_session_start_requires_a_startable_staged_draft() {
    for (is_draft, status, prompt, expected_error) in [
        (
            false,
            Status::Draft,
            "Staged",
            "Only draft sessions can be started from staged drafts",
        ),
        (
            true,
            Status::Review,
            "Staged",
            "Only `Draft` sessions can be started from staged drafts",
        ),
        (
            true,
            Status::Draft,
            "",
            "Stage at least one draft before starting the session",
        ),
    ] {
        // Arrange
        let mut session = test_session(prompt, status, None, "");
        session.is_draft = is_draft;
        let database = database_with_session(&session).await;
        let mut manager = session_manager_with_one_session(session);
        let services = test_services(
            &database,
            Arc::new(git::MockGitClient::new()),
            Arc::new(forge::MockReviewRequestClient::new()),
        );

        // Act
        let result = manager.start_staged_session(&services, "session-id").await;

        // Assert
        let error = result.expect_err("start must be rejected");
        assert!(error.to_string().contains(expected_error), "{error}");
    }
}

#[tokio::test]
async fn started_draft_attachment_cleanup_tolerates_missing_sessions_and_persistence_failures() {
    // Arrange
    let mut session = test_session("", Status::Draft, None, "");
    session.draft_attachments = vec![TurnPromptAttachment {
        placeholder: "[Image #1]".to_string(),
        local_image_path: PathBuf::from("/tmp/image-1.png"),
    }];
    let (database, pool) = database_with_session_and_pool(&session).await;
    sqlx::query(
        "CREATE TRIGGER reject_draft_clear BEFORE UPDATE ON session BEGIN SELECT RAISE(FAIL, \
         'update rejected'); END",
    )
    .execute(&pool)
    .await
    .expect("failure trigger");
    let mut manager = session_manager_with_one_session(session);
    let services = test_services_with_fs_client(
        &database,
        Arc::new(RealClock),
        Arc::new(fs::MockFsClient::new()),
        Arc::new(git::MockGitClient::new()),
        Arc::new(forge::MockReviewRequestClient::new()),
    );
    enable_tracing_log_fallback();

    // Act
    manager
        .clear_started_draft_attachments(&services, "missing-session")
        .await;
    let attachment_count_after_missing = manager.sessions()[0].draft_attachments.len();
    manager
        .clear_started_draft_attachments(&services, "session-id")
        .await;

    // Assert: other sessions keep their staged attachments, and a rejected
    // database clear still releases the accepted in-memory staging.
    assert_eq!(attachment_count_after_missing, 1);
    assert_eq!(
        manager.sessions()[0].draft_attachments,
        [] as [ag_protocol::TurnPromptAttachment; 0]
    );
}

#[tokio::test]
async fn creation_rollback_attempts_every_cleanup_step_after_failures() {
    // Arrange
    let session = test_session("", Status::Draft, None, "");
    let (database, pool) = database_with_session_and_pool(&session).await;
    sqlx::query(
        "CREATE TRIGGER reject_rollback BEFORE DELETE ON session BEGIN SELECT RAISE(FAIL, 'delete \
         rejected'); END",
    )
    .execute(&pool)
    .await
    .expect("failure trigger");
    let mut git = git::MockGitClient::new();
    git.expect_remove_worktree().once().returning(|_| {
        Box::pin(async {
            Err(git::GitError::OutputParse(
                "worktree removal failed".to_string(),
            ))
        })
    });
    git.expect_delete_branch().once().returning(|_, _| {
        Box::pin(async {
            Err(git::GitError::OutputParse(
                "branch deletion failed".to_string(),
            ))
        })
    });
    let mut filesystem = fs::MockFsClient::new();
    filesystem
        .expect_remove_dir_all()
        .times(3)
        .returning(|_| Box::pin(async { Err(fs::FsError::Io(std::io::Error::other("busy"))) }));
    let services = test_services_with_fs_client(
        &database,
        Arc::new(RealClock),
        Arc::new(filesystem),
        Arc::new(git),
        Arc::new(forge::MockReviewRequestClient::new()),
    );
    enable_tracing_log_fallback();

    // Act
    SessionManager::rollback_failed_session_creation(
        &services,
        Path::new("/tmp/session"),
        Path::new("/tmp/project"),
        "session-id",
        "wt/session-id",
        true,
    )
    .await;

    // Assert: the mocks verify every cleanup step still ran.
    assert!(
        database
            .sessions()
            .load_session("session-id")
            .await
            .expect("session lookup")
            .is_some()
    );
}
