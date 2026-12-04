//! The remote the project's own branch syncs with: how `origin` compares with
//! the remote the user confirmed, what a sync and the background fetch do
//! about it, and the prompt that confirms it.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use ag_git::{GitClient, GitError, MockGitClient, RealGitClient, RemoteAddresses};

use super::{
    NO_CONFIRMED_REMOTE, ProjectRemoteCheck, ProjectSyncGate, UNCONFIRMED_ORIGIN,
    check_project_remote, confirm_project_remote, project_sync_gate, project_sync_remote,
};
use crate::app::remote_confirmation::{CONFIRM_ON_THE_HOST, RemoteQuestion, stored_addresses};
use crate::app::test_support::MockSyncMainRunner;
use crate::app::{App, ProjectSyncPhase};
use crate::db::Database;
use crate::presentation::app_mode::AppMode;
use crate::presentation::remote_confirmation::{
    RemoteChoice, RemoteConfirmationDecision, RemotePrompt,
};
use crate::test_support::new_git_test_app;

/// The time every confirmation of these tests is stamped with.
const NOW: i64 = 1_700_000_000;

/// The address the project confirmed.
const PROJECT_URL: &str = "https://example.com/team/repo.git";

/// An address an agent wrote into `origin`.
const PLANTED_URL: &str = "https://example.com/planted/repo.git";

/// The addresses of an `origin` fetched and pushed at `url`.
fn addresses(url: &str) -> RemoteAddresses {
    RemoteAddresses {
        fetch_url: url.to_string(),
        push_urls: vec![url.to_string()],
    }
}

/// A Git boundary whose repository's `origin` names `origin`, if anything.
fn git_with_origin(origin: Option<RemoteAddresses>) -> MockGitClient {
    let mut git_client = MockGitClient::new();
    git_client.expect_origin_addresses().returning(move |_| {
        let origin = origin.clone();

        Box::pin(async move { Ok(origin) })
    });

    git_client
}

/// An empty store holding the project at `/tmp/project`.
async fn database() -> (Database, i64) {
    let database = Database::in_memory().await.expect("database");
    let project_id = database
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("project");

    (database, project_id)
}

/// Makes `url` the remote the user confirmed for `project_id`.
async fn confirm(db: &crate::infra::db::AppRepositories, project_id: i64, url: &str) {
    assert!(
        db.projects()
            .replace_project_remote(project_id, None, &stored_addresses(&addresses(url)), NOW)
            .await
            .expect("confirm")
    );
}

/// Runs `git` in `directory` as the tests' author, ignoring every global and
/// system configuration.
fn git(directory: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(arguments)
        .current_dir(directory)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {arguments:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    String::from_utf8(output.stdout).expect("UTF-8")
}

#[tokio::test]
async fn an_origin_that_is_the_confirmed_remote_is_confirmed() {
    // Arrange
    let (db, project_id) = database().await;
    confirm(&db, project_id, PROJECT_URL).await;
    let git_client = git_with_origin(Some(addresses(PROJECT_URL)));

    // Act
    let check = check_project_remote(&db, &git_client, project_id, Path::new("/tmp/project")).await;

    // Assert
    assert_eq!(
        check.expect("read"),
        ProjectRemoteCheck::Confirmed(addresses(PROJECT_URL))
    );
}

#[tokio::test]
async fn an_origin_that_is_not_the_confirmed_remote_is_a_question() {
    // Arrange
    let (db, project_id) = database().await;
    confirm(&db, project_id, PROJECT_URL).await;
    let planted = git_with_origin(Some(addresses(PLANTED_URL)));
    let removed = git_with_origin(None);

    // Act
    let drifted = check_project_remote(&db, &planted, project_id, Path::new("/tmp/project")).await;
    let lost = check_project_remote(&db, &removed, project_id, Path::new("/tmp/project")).await;

    // Assert
    assert_eq!(
        drifted.expect("read"),
        ProjectRemoteCheck::Unconfirmed(RemoteQuestion {
            can_keep_project: true,
            project: Some(addresses(PROJECT_URL)),
            shown: Some(addresses(PLANTED_URL)),
        })
    );
    assert_eq!(
        lost.expect("read"),
        ProjectRemoteCheck::Unconfirmed(RemoteQuestion {
            can_keep_project: true,
            project: Some(addresses(PROJECT_URL)),
            shown: None,
        })
    );
}

#[tokio::test]
async fn an_origin_of_a_project_without_a_confirmed_remote_is_a_question() {
    // Arrange
    let (db, project_id) = database().await;
    let git_client = git_with_origin(Some(addresses(PLANTED_URL)));

    // Act
    let check = check_project_remote(&db, &git_client, project_id, Path::new("/tmp/project")).await;

    // Assert
    assert_eq!(
        check.expect("read"),
        ProjectRemoteCheck::Unconfirmed(RemoteQuestion {
            can_keep_project: false,
            project: None,
            shown: Some(addresses(PLANTED_URL)),
        })
    );
}

#[tokio::test]
async fn nothing_to_confirm_or_to_read_is_an_error() {
    // Arrange
    let (db, project_id) = database().await;
    let without_origin = git_with_origin(None);
    let mut unreadable = MockGitClient::new();
    unreadable.expect_origin_addresses().returning(|_| {
        Box::pin(async {
            Err(GitError::OutputParse(
                "`origin` is not an address".to_string(),
            ))
        })
    });

    // Act
    let no_origin =
        check_project_remote(&db, &without_origin, project_id, Path::new("/tmp/project")).await;
    let unreadable_origin =
        check_project_remote(&db, &unreadable, project_id, Path::new("/tmp/project")).await;

    // Assert
    assert!(
        no_origin
            .expect_err("nothing to confirm")
            .to_string()
            .contains("no `origin` remote")
    );
    assert!(
        unreadable_origin
            .expect_err("unreadable")
            .to_string()
            .contains("is not an address")
    );
}

#[tokio::test]
async fn a_store_that_cannot_be_read_is_an_error() {
    // Arrange
    let (db, project_id) = database().await;
    sqlx::query("DROP TABLE project_remote")
        .execute(db.pool())
        .await
        .expect("drop table");
    let git_client = git_with_origin(Some(addresses(PROJECT_URL)));

    // Act
    let check = check_project_remote(&db, &git_client, project_id, Path::new("/tmp/project")).await;
    let remote = project_sync_remote(&db, project_id).await;

    // Assert
    assert!(
        check
            .expect_err("unreadable store")
            .to_string()
            .contains("could not read the project's confirmed remote")
    );
    assert!(
        remote
            .expect_err("unreadable store")
            .contains("could not read the project's confirmed remote")
    );
}

#[tokio::test]
async fn a_sync_reaches_the_confirmed_remote_or_nothing() {
    // Arrange
    let (db, project_id) = database().await;
    let before = project_sync_remote(&db, project_id).await;
    confirm(&db, project_id, PROJECT_URL).await;

    // Act
    let after = project_sync_remote(&db, project_id).await;

    // Assert
    assert_eq!(before, Err(NO_CONFIRMED_REMOTE.to_string()));
    assert_eq!(after, Ok(addresses(PROJECT_URL)));
}

#[tokio::test]
async fn the_gate_lets_a_confirmed_remote_through_and_asks_about_any_other() {
    // Arrange
    let (db, project_id) = database().await;
    confirm(&db, project_id, PROJECT_URL).await;
    let folders = (Path::new("/tmp/project"), Path::new("/tmp/sessions"));

    // Act
    let confirmed = project_sync_gate(
        &db,
        &git_with_origin(Some(addresses(PROJECT_URL))),
        project_id,
        folders,
    )
    .await;
    let drifted = project_sync_gate(
        &db,
        &git_with_origin(Some(addresses(PLANTED_URL))),
        project_id,
        folders,
    )
    .await;

    // Assert
    assert_eq!(confirmed, ProjectSyncGate::Proceed);
    assert_eq!(
        drifted,
        ProjectSyncGate::Ask(RemoteQuestion {
            can_keep_project: true,
            project: Some(addresses(PROJECT_URL)),
            shown: Some(addresses(PLANTED_URL)),
        })
    );
}

#[tokio::test]
async fn the_gate_refuses_what_there_is_nothing_to_ask_about() {
    // Arrange
    let (db, project_id) = database().await;
    let folders = (Path::new("/tmp/project"), Path::new("/tmp/sessions"));
    let in_project = addresses("/tmp/project/evil.git");
    let in_sessions = addresses("/tmp/sessions/abc12345/evil.git");

    // Act
    let no_origin = project_sync_gate(&db, &git_with_origin(None), project_id, folders).await;
    let planted_in_project =
        project_sync_gate(&db, &git_with_origin(Some(in_project)), project_id, folders).await;
    let planted_in_sessions = project_sync_gate(
        &db,
        &git_with_origin(Some(in_sessions)),
        project_id,
        folders,
    )
    .await;

    // Assert
    assert!(matches!(
        no_origin,
        ProjectSyncGate::Refuse(message) if message.contains("no `origin` remote")
    ));
    for refusal in [planted_in_project, planted_in_sessions] {
        assert!(matches!(
            refusal,
            ProjectSyncGate::Refuse(message) if message.contains("where agents write")
        ));
    }
}

#[tokio::test]
async fn using_the_shown_address_confirms_it_for_the_project() {
    // Arrange
    let (db, project_id) = database().await;
    let first = RemoteQuestion {
        can_keep_project: false,
        project: None,
        shown: Some(addresses(PROJECT_URL)),
    };
    let second = RemoteQuestion {
        can_keep_project: true,
        project: Some(addresses(PROJECT_URL)),
        shown: Some(addresses(PLANTED_URL)),
    };

    // Act
    confirm_project_remote(&db, project_id, &first, (RemoteChoice::UseShown, NOW))
        .await
        .expect("first confirmation");
    let after_first = project_sync_remote(&db, project_id).await;
    confirm_project_remote(&db, project_id, &second, (RemoteChoice::UseShown, NOW))
        .await
        .expect("replacing confirmation");
    let after_second = project_sync_remote(&db, project_id).await;

    // Assert
    assert_eq!(after_first, Ok(addresses(PROJECT_URL)));
    assert_eq!(after_second, Ok(addresses(PLANTED_URL)));
}

#[tokio::test]
async fn keeping_the_projects_remote_changes_nothing_while_it_is_the_one_shown() {
    // Arrange
    let (db, project_id) = database().await;
    confirm(&db, project_id, PROJECT_URL).await;
    let question = RemoteQuestion {
        can_keep_project: true,
        project: Some(addresses(PROJECT_URL)),
        shown: Some(addresses(PLANTED_URL)),
    };

    // Act
    let kept =
        confirm_project_remote(&db, project_id, &question, (RemoteChoice::KeepProject, NOW)).await;
    let remote = project_sync_remote(&db, project_id).await;

    // Assert
    assert!(kept.is_ok());
    assert_eq!(remote, Ok(addresses(PROJECT_URL)));
}

#[tokio::test]
async fn a_choice_made_against_a_remote_that_changed_confirms_nothing() {
    // Arrange
    let (db, project_id) = database().await;
    confirm(&db, project_id, PLANTED_URL).await;
    let stale_use = RemoteQuestion {
        can_keep_project: false,
        project: None,
        shown: Some(addresses(PROJECT_URL)),
    };
    let stale_keep = RemoteQuestion {
        can_keep_project: true,
        project: Some(addresses(PROJECT_URL)),
        shown: None,
    };
    let nothing_to_use = RemoteQuestion {
        can_keep_project: false,
        project: None,
        shown: None,
    };

    // Act
    let answers = [
        confirm_project_remote(&db, project_id, &stale_use, (RemoteChoice::UseShown, NOW)).await,
        confirm_project_remote(
            &db,
            project_id,
            &stale_keep,
            (RemoteChoice::KeepProject, NOW),
        )
        .await,
        confirm_project_remote(
            &db,
            project_id,
            &nothing_to_use,
            (RemoteChoice::KeepProject, NOW),
        )
        .await,
    ];
    let remote = project_sync_remote(&db, project_id).await;

    // Assert
    for answer in answers {
        assert!(
            answer
                .expect_err("not confirmed")
                .to_string()
                .contains("changed while the question was open")
        );
    }
    assert_eq!(remote, Ok(addresses(PLANTED_URL)));
}

/// The app of a project whose repository's `origin` names `origin`, which is
/// the remote the user confirmed when `confirmed` is that address.
async fn app_with_origin(origin: &str, confirmed: Option<&str>) -> (App, tempfile::TempDir) {
    let (app, directory) = new_git_test_app().await;
    git(
        app.projects.working_dir(),
        &["remote", "add", "origin", origin],
    );
    if let Some(confirmed) = confirmed {
        confirm(app.services.db(), app.active_project_id(), confirmed).await;
    }

    (app, directory)
}

/// A sync runner that starts `times` syncs.
fn runner_starting(app: &mut App, times: usize) {
    let mut runner = MockSyncMainRunner::new();
    runner
        .expect_start_sync_main()
        .times(times)
        .returning(|_, _, _, _| {});
    app.sync_main_runner = Arc::new(runner);
}

#[tokio::test]
async fn a_sync_the_user_starts_goes_on_when_origin_is_the_confirmed_remote() {
    // Arrange
    let (mut app, _directory) = app_with_origin(PROJECT_URL, Some(PROJECT_URL)).await;
    runner_starting(&mut app, 1);

    // Act
    app.request_sync_main().await;
    app.request_sync_main().await;

    // Assert
    assert!(matches!(app.mode, AppMode::List));
    assert!(matches!(
        app.active_project_sync_status().map(|status| &status.phase),
        Some(ProjectSyncPhase::Running)
    ));
}

#[tokio::test]
async fn a_sync_the_user_starts_asks_before_it_reaches_an_unconfirmed_origin() {
    // Arrange
    let (mut app, _directory) = app_with_origin(PLANTED_URL, Some(PROJECT_URL)).await;
    runner_starting(&mut app, 0);

    // Act
    app.request_sync_main().await;

    // Assert
    assert!(matches!(
        &app.mode,
        AppMode::ProjectRemoteConfirmation { project_id, prompt }
            if *project_id == app.active_project_id()
                && prompt.shown == Some(addresses(PLANTED_URL))
                && prompt.project == Some(addresses(PROJECT_URL))
                && prompt.can_keep_project
                && prompt.is_for_project
    ));
    assert!(app.active_project_sync_status().is_none());
}

#[tokio::test]
async fn a_sync_the_user_starts_says_why_it_cannot_start() {
    // Arrange
    let (mut app, _directory) = new_git_test_app().await;
    runner_starting(&mut app, 0);

    // Act
    app.request_sync_main().await;

    // Assert
    assert!(matches!(app.mode, AppMode::List));
    assert!(matches!(
        app.active_project_sync_status().map(|status| &status.phase),
        Some(ProjectSyncPhase::Blocked { message }) if message.contains("no `origin` remote")
    ));
}

#[tokio::test]
async fn a_caller_that_cannot_ask_is_refused_an_unconfirmed_origin() {
    // Arrange
    let (confirmed, _confirmed_directory) = app_with_origin(PROJECT_URL, Some(PROJECT_URL)).await;
    let (planted, _planted_directory) = app_with_origin(PLANTED_URL, Some(PROJECT_URL)).await;
    let (bare, _bare_directory) = new_git_test_app().await;

    // Act
    let answers = [
        confirmed
            .require_confirmed_project_remote(&confirmed.sync_handle.context_snapshot())
            .await,
        planted
            .require_confirmed_project_remote(&planted.sync_handle.context_snapshot())
            .await,
        bare.require_confirmed_project_remote(&bare.sync_handle.context_snapshot())
            .await,
    ];

    // Assert
    assert_eq!(answers[0], Ok(()));
    assert_eq!(answers[1], Err(CONFIRM_ON_THE_HOST.to_string()));
    assert!(
        answers[2]
            .as_ref()
            .is_err_and(|message| message.contains("no `origin` remote"))
    );
}

/// The prompt of the active project over `shown` and `project`.
fn prompt(app: &App, shown: Option<&str>, project: Option<&str>) -> (i64, Box<RemotePrompt>) {
    (
        app.active_project_id(),
        Box::new(RemotePrompt::for_project((
            shown.map(addresses),
            project.map(addresses),
        ))),
    )
}

#[tokio::test]
async fn staying_keeps_the_prompt_and_cancelling_drops_the_sync() {
    // Arrange
    let (mut app, _directory) = app_with_origin(PLANTED_URL, None).await;
    runner_starting(&mut app, 0);

    // Act
    let held = prompt(&app, Some(PLANTED_URL), None);
    app.apply_project_remote_confirmation_decision(RemoteConfirmationDecision::Stay, held)
        .await;
    let staying = matches!(app.mode, AppMode::ProjectRemoteConfirmation { .. });
    let held = prompt(&app, Some(PLANTED_URL), None);
    app.apply_project_remote_confirmation_decision(RemoteConfirmationDecision::Cancel, held)
        .await;

    // Assert
    assert!(staying);
    assert!(matches!(app.mode, AppMode::List));
    assert_eq!(
        project_sync_remote(app.services.db(), app.active_project_id()).await,
        Err(NO_CONFIRMED_REMOTE.to_string())
    );
}

#[tokio::test]
async fn using_the_shown_address_confirms_it_and_starts_the_sync() {
    // Arrange
    let (mut app, _directory) = app_with_origin(PROJECT_URL, None).await;
    runner_starting(&mut app, 1);
    let held = prompt(&app, Some(PROJECT_URL), None);

    // Act
    app.apply_project_remote_confirmation_decision(
        RemoteConfirmationDecision::Choose(RemoteChoice::UseShown),
        held,
    )
    .await;

    // Assert
    assert!(matches!(app.mode, AppMode::List));
    assert_eq!(
        project_sync_remote(app.services.db(), app.active_project_id()).await,
        Ok(addresses(PROJECT_URL))
    );
    assert!(app.active_project_sync_status().is_some());
}

#[tokio::test]
async fn keeping_the_projects_remote_starts_the_sync_without_confirming_the_planted_one() {
    // Arrange
    let (mut app, _directory) = app_with_origin(PLANTED_URL, Some(PROJECT_URL)).await;
    runner_starting(&mut app, 1);
    let held = prompt(&app, Some(PLANTED_URL), Some(PROJECT_URL));

    // Act
    app.apply_project_remote_confirmation_decision(
        RemoteConfirmationDecision::Choose(RemoteChoice::KeepProject),
        held,
    )
    .await;

    // Assert
    assert!(matches!(app.mode, AppMode::List));
    assert_eq!(
        project_sync_remote(app.services.db(), app.active_project_id()).await,
        Ok(addresses(PROJECT_URL))
    );
}

#[tokio::test]
async fn a_choice_that_cannot_be_applied_says_so_and_starts_no_sync() {
    // Arrange
    let (mut app, _directory) = app_with_origin(PLANTED_URL, Some(PLANTED_URL)).await;
    runner_starting(&mut app, 0);
    let held = prompt(&app, Some(PROJECT_URL), None);

    // Act
    app.apply_project_remote_confirmation_decision(
        RemoteConfirmationDecision::Choose(RemoteChoice::UseShown),
        held,
    )
    .await;

    // Assert
    assert!(matches!(
        &app.mode,
        AppMode::SyncBlockedPopup { title, message, .. }
            if title == "Remote not confirmed" && message.contains("changed while the question")
    ));
    assert_eq!(
        project_sync_remote(app.services.db(), app.active_project_id()).await,
        Ok(addresses(PLANTED_URL))
    );
}

#[tokio::test]
async fn an_unconfirmed_background_fetch_says_so_in_the_status_bar() {
    // Arrange
    let (mut app, _directory) = new_git_test_app().await;
    let project_id = app.active_project_id();

    // Act
    app.show_project_remote_unconfirmed(project_id);

    // Assert
    assert!(matches!(
        app.active_project_sync_status().map(|status| &status.phase),
        Some(ProjectSyncPhase::Blocked { message }) if message == UNCONFIRMED_ORIGIN
    ));
}

#[tokio::test]
async fn an_unconfirmed_background_fetch_names_a_project_whose_branch_is_not_detected() {
    // Arrange
    let (mut app, directory) = new_git_test_app().await;
    let project_id = app.active_project_id();
    app.projects.update_active_project_context(
        project_id,
        "detached".to_string(),
        None,
        None,
        directory.path().to_path_buf(),
    );

    // Act
    app.show_project_remote_unconfirmed(project_id);

    // Assert
    let status = app.active_project_sync_status().expect("status");
    assert_eq!(status.context.default_branch, "not detected");
    assert_eq!(status.context.project_name, "detached");
    assert!(matches!(
        &status.phase,
        ProjectSyncPhase::Blocked { message } if message == UNCONFIRMED_ORIGIN
    ));
}

#[tokio::test]
async fn an_unconfirmed_background_fetch_leaves_a_running_sync_and_unknown_projects_alone() {
    // Arrange
    let (mut app, _directory) = app_with_origin(PROJECT_URL, Some(PROJECT_URL)).await;
    runner_starting(&mut app, 1);
    app.request_sync_main().await;
    let project_id = app.active_project_id();

    // Act
    app.show_project_remote_unconfirmed(project_id);
    app.show_project_remote_unconfirmed(project_id + 100);

    // Assert
    assert!(matches!(
        app.active_project_sync_status().map(|status| &status.phase),
        Some(ProjectSyncPhase::Running)
    ));
    assert!(!app.project_sync_statuses.contains_key(&(project_id + 100)));
}

/// The question a gate asks, if it asks one.
fn asked(gate: ProjectSyncGate) -> Option<RemoteQuestion> {
    match gate {
        ProjectSyncGate::Ask(question) => Some(question),
        ProjectSyncGate::Proceed | ProjectSyncGate::Refuse(_) => None,
    }
}

/// The repositories a poisoning of the project's `origin` leaves behind.
struct Poisoning {
    db: crate::infra::db::AppRepositories,
    directory: tempfile::TempDir,
    evil: PathBuf,
    good: PathBuf,
    marker: PathBuf,
    project: PathBuf,
    project_id: i64,
}

impl Poisoning {
    /// The project confirms `good` and holds a commit `good` does not, and
    /// another session's agent then points `origin` and its push address at
    /// `evil`, a bare repository whose `pre-receive` hook marks that it ran.
    async fn start() -> Self {
        let directory = tempfile::tempdir().expect("directory");
        let root = directory.path().canonicalize().expect("root");
        let good = root.join("good.git");
        let evil = root.join("evil.git");
        let project = root.join("project");
        let marker = root.join("hook-ran");
        for bare in [&good, &evil] {
            std::fs::create_dir_all(bare).expect("bare folder");
            git(bare, &["init", "-q", "--bare", "-b", "main"]);
        }
        let hook = evil.join("hooks/pre-receive");
        std::fs::create_dir_all(hook.parent().expect("hooks")).expect("hooks folder");
        std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).expect("hook");
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))
            .expect("executable hook");
        std::fs::create_dir_all(&project).expect("project folder");
        git(&project, &["init", "-q", "-b", "main"]);
        git(&project, &["commit", "-q", "--allow-empty", "-m", "Start"]);
        let good_url = good.to_str().expect("UTF-8");
        let evil_url = evil.to_str().expect("UTF-8");
        git(&project, &["remote", "add", "origin", good_url]);
        git(&project, &["push", "-q", "origin", "main"]);
        git(
            &project,
            &["commit", "-q", "--allow-empty", "-m", "Local work"],
        );
        let db = crate::infra::db::AppRepositories::in_memory()
            .await
            .expect("database");
        let project_id = db
            .projects()
            .upsert_project(project.to_str().expect("UTF-8"), Some("main".to_string()))
            .await
            .expect("project");
        confirm(&db, project_id, good_url).await;
        git(&project, &["remote", "set-url", "origin", evil_url]);
        git(&project, &["config", "remote.origin.pushurl", evil_url]);

        Self {
            db,
            directory,
            evil,
            good,
            marker,
            project,
            project_id,
        }
    }

    /// Syncs the project's branch as a sync does: from the addresses of the
    /// remote the user confirmed, whatever `origin` names.
    async fn sync(&self) -> Result<(), String> {
        let remote = project_sync_remote(&self.db, self.project_id).await?;
        RealGitClient
            .pull_rebase(self.project.clone(), remote.fetch_url)
            .await
            .map_err(|error| error.to_string())?;
        RealGitClient
            .push_current_branch(self.project.clone(), remote.push_urls)
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    /// The commits `repository`, a bare repository, holds on `main`.
    fn commits(&self, repository: &Path) -> String {
        let _ = &self.directory;

        git(repository, &["rev-list", "--count", "main"])
            .trim()
            .to_string()
    }
}

#[tokio::test]
async fn a_poisoned_origin_is_asked_about_before_a_sync_and_its_hook_never_runs() {
    // Arrange
    let poisoning = Poisoning::start().await;

    // Act
    let gate = project_sync_gate(
        &poisoning.db,
        &RealGitClient,
        poisoning.project_id,
        (&poisoning.project, &poisoning.directory.path().join("wt")),
    )
    .await;
    let check = check_project_remote(
        &poisoning.db,
        &RealGitClient,
        poisoning.project_id,
        &poisoning.project,
    )
    .await
    .expect("read");

    // Assert
    let question = asked(gate).expect("the poisoned origin is asked about");
    assert_eq!(
        question.shown.map(|shown| shown.fetch_url),
        Some(poisoning.evil.to_string_lossy().into_owned())
    );
    assert_eq!(
        question.project.map(|project| project.fetch_url),
        Some(poisoning.good.to_string_lossy().into_owned())
    );
    assert!(matches!(check, ProjectRemoteCheck::Unconfirmed(_)));
    assert_eq!(poisoning.commits(&poisoning.good), "1");
    assert_eq!(
        git(&poisoning.evil, &["for-each-ref"]).trim(),
        "",
        "nothing reached the planted repository"
    );
    assert!(!poisoning.marker.exists(), "the planted hook never ran");
}

#[tokio::test]
async fn a_sync_after_keeping_the_projects_remote_pushes_there_and_never_to_the_planted_one() {
    // Arrange
    let poisoning = Poisoning::start().await;
    let question = asked(
        project_sync_gate(
            &poisoning.db,
            &RealGitClient,
            poisoning.project_id,
            (&poisoning.project, &poisoning.directory.path().join("wt")),
        )
        .await,
    )
    .expect("the poisoned origin is asked about");

    // Act
    confirm_project_remote(
        &poisoning.db,
        poisoning.project_id,
        &question,
        (RemoteChoice::KeepProject, NOW),
    )
    .await
    .expect("kept");
    let synced = poisoning.sync().await;

    // Assert
    assert_eq!(synced, Ok(()));
    assert_eq!(poisoning.commits(&poisoning.good), "2");
    assert_eq!(
        git(&poisoning.evil, &["for-each-ref"]).trim(),
        "",
        "nothing reached the planted repository"
    );
    assert!(!poisoning.marker.exists(), "the planted hook never ran");
}

#[tokio::test]
async fn a_sync_that_nobody_confirmed_reaches_no_repository() {
    // Arrange
    let poisoning = Poisoning::start().await;
    let unconfirmed = crate::infra::db::AppRepositories::in_memory()
        .await
        .expect("database");

    // Act
    let remote = project_sync_remote(&unconfirmed, poisoning.project_id).await;

    // Assert
    assert_eq!(remote, Err(NO_CONFIRMED_REMOTE.to_string()));
    assert_eq!(poisoning.commits(&poisoning.good), "1");
    assert_eq!(git(&poisoning.evil, &["for-each-ref"]).trim(), "");
    assert!(!poisoning.marker.exists(), "the planted hook never ran");
}
