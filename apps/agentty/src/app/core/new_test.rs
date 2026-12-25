//! `App` startup and version display unit tests.

use std::fs;
use std::num::NonZeroU64;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ag_telemetry::{FutureExt as _, KeyValue, Outcome, Span, TraceContextExt as _};
use opentelemetry::global;
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
use tempfile::tempdir;
use tokio::process::Command;

use super::super::state::{App, AppClients};
use super::{AppRoots, E2E_DISPLAY_VERSION, current_version_display_text};
use crate::app::AppError;
use crate::app::startup::AppStartup;
use crate::domain::agent::AgentModel;
use crate::domain::harness::HarnessAvailability;
use crate::domain::session::Status;
use crate::domain::session_message::SessionMessageKind;
use crate::infra::db;
use crate::infra::db::{AppRepositories, Database};
use crate::test_support::telemetry::TRACER_PROVIDER_LOCK;

const PUBLIC_CONSTRUCTOR_COVERAGE_ENV: &str = "AGENTTY_PUBLIC_CONSTRUCTOR_COVERAGE";
const PUBLIC_CONSTRUCTOR_NO_BACKEND_ENV: &str = "AGENTTY_PUBLIC_CONSTRUCTOR_NO_BACKEND";

#[test]
fn current_version_display_text_pins_only_explicit_feature_runs() {
    // Arrange / Act
    let pinned_single_digit =
        current_version_display_text(Some(std::ffi::OsStr::new("1")), "0.15.9");
    let pinned_double_digit =
        current_version_display_text(Some(std::ffi::OsStr::new("1")), "0.15.10");
    let unpinned = current_version_display_text(None, "0.15.10");
    let invalid = current_version_display_text(Some(std::ffi::OsStr::new("true")), "0.15.10");

    // Assert
    assert_eq!(pinned_single_digit, E2E_DISPLAY_VERSION);
    assert_eq!(pinned_double_digit, pinned_single_digit);
    assert_eq!(unpinned, "v0.15.10");
    assert_eq!(invalid, unpinned);
}

#[tokio::test]
async fn startup_preserves_unregistered_replay_history() {
    // Arrange
    let root = tempdir().expect("worktrees");
    let archive = root.path().join("session/.agentty-replay-orphan");
    fs::create_dir_all(&archive).expect("archive");
    fs::write(archive.join(".gitignore"), "*\n").expect("marker");
    fs::write(archive.join("history.md"), "private history").expect("history");
    let db = AppRepositories::in_memory().await.expect("database");

    // Act
    let result = App::new_with_clients(
        root.path().to_owned(),
        root.path().to_owned(),
        None,
        db,
        crate::test_support::test_app_clients(),
    )
    .await;

    // Assert
    assert!(result.is_ok());
    assert_eq!(
        fs::read_to_string(archive.join("history.md")).expect("preserved history"),
        "private history"
    );
}

#[tokio::test]
async fn startup_traces_its_expensive_phases_beneath_the_callers_trace() {
    // Arrange
    let _provider_guard = TRACER_PROVIDER_LOCK.lock().await;
    let exporter = InMemorySpanExporter::default();
    global::set_tracer_provider(
        SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build(),
    );
    let root = tempdir().expect("worktrees");
    let db = AppRepositories::in_memory().await.expect("database");
    let startup = Span::root("app.startup", Vec::new());
    let startup_id = startup.context().span().span_context().span_id();

    // Act
    let result = App::new_with_clients(
        root.path().to_owned(),
        root.path().to_owned(),
        None,
        db,
        crate::test_support::test_app_clients(),
    )
    .with_context(startup.context())
    .await;
    startup.finish(Outcome::Completed);

    // Assert
    assert!(result.is_ok());
    let spans = exporter.get_finished_spans().expect("finished spans");
    for name in [
        "project.load",
        "agents.detect",
        "runs.recover",
        "sessions.load",
        "review_watch.resume",
    ] {
        let phase = spans
            .iter()
            .find(|span| span.name == name)
            .expect("startup phase span");
        assert_eq!(phase.parent_span_id, startup_id, "`{name}` parent");
        assert!(
            phase
                .attributes
                .contains(&KeyValue::new("agentty.outcome", "completed")),
            "`{name}` outcome: {:?}",
            phase.attributes
        );
    }
    assert!(spans.iter().any(|span| {
        span.name == "sessions.load"
            && span
                .attributes
                .contains(&KeyValue::new("agentty.sessions.loaded", 0_i64))
    }));
}

#[tokio::test]
async fn startup_loads_list_selection_with_its_staged_prompt_but_no_transcript() {
    // Arrange
    let root = tempdir().expect("worktrees");
    let project_path = root.path().to_string_lossy();
    let database = AppRepositories::in_memory().await.expect("database");
    let project_id = database
        .projects()
        .upsert_project(&project_path, None)
        .await
        .expect("project");
    database
        .sessions()
        .insert_draft_session(
            "draft-session",
            "gemini-3.8-flash",
            "main",
            "Draft",
            project_id,
        )
        .await
        .expect("session");
    database
        .sessions()
        .update_session_prompt("draft-session", "staged prompt")
        .await
        .expect("prompt");
    database
        .sessions()
        .append_session_message(
            "draft-session",
            SessionMessageKind::AssistantAnswer,
            "large persisted output",
        )
        .await
        .expect("message");

    // Act
    let app = App::new_with_clients(
        root.path().to_owned(),
        root.path().to_owned(),
        None,
        database,
        crate::test_support::test_app_clients(),
    )
    .await
    .expect("app");

    // Assert
    let selected = app.selected_session().expect("selected session");
    assert_eq!(selected.id, "draft-session");
    assert_eq!(selected.prompt, "staged prompt");
    assert!(selected.transcript.is_none());
}

#[tokio::test]
async fn startup_reports_archive_cleanup_failures() {
    // Arrange
    let root = tempdir().expect("worktrees");
    let db = AppRepositories::in_memory().await.expect("database");
    let mut fs_client = crate::infra::fs::MockFsClient::new();
    fs_client
        .expect_cleanup_agent_artifacts()
        .once()
        .returning(|_| {
            Box::pin(async { Err(std::io::Error::other("archive cleanup failed").into()) })
        });
    let mut clients = crate::test_support::test_app_clients();
    clients.fs_client = Arc::new(fs_client);

    // Act
    let result = App::new_with_clients(
        root.path().to_owned(),
        root.path().to_owned(),
        None,
        db,
        clients,
    )
    .await;

    // Assert
    let error = result.err().expect("startup must stop");
    assert!(error.to_string().contains("archive cleanup failed"));
    assert!(
        error
            .to_string()
            .contains("Startup recovery did not complete")
    );
}

#[tokio::test]
/// Verifies the public constructor starts with its production client
/// bundle in an isolated environment.
async fn test_new_uses_production_client_bundle() {
    if std::env::var_os(PUBLIC_CONSTRUCTOR_COVERAGE_ENV).is_some() {
        // Arrange
        let base_dir = tempdir().expect("failed to create temp dir");
        let base_path = base_dir.path().to_path_buf();
        let database = Database::open_in_memory()
            .await
            .expect("failed to open in-memory database");

        // Act
        let app = App::new(
            false,
            base_path.clone(),
            base_path,
            None,
            database,
            Some(ag_worker::HarnessCostCap::new(NonZeroU64::MIN)),
        )
        .await
        .expect("public constructor should build app");

        // Assert
        assert!(app.selected_session().is_none());
        assert_eq!(
            app.services.harness_availability(),
            HarnessAvailability::Available(AgentModel::MuseSpark13)
        );

        return;
    }

    // Arrange
    let base_dir = tempdir().expect("failed to create temp dir");
    let stub_bin = base_dir.path().join("stub-bin");
    fs::create_dir_all(&stub_bin).expect("failed to create stub bin directory");
    let codex_stub = stub_bin.join("codex");
    fs::write(&codex_stub, "#!/bin/sh\nexit 0\n").expect("failed to write codex stub");
    fs::set_permissions(&codex_stub, fs::Permissions::from_mode(0o750))
        .expect("failed to mark codex stub executable");
    let test_binary = std::env::current_exe().expect("failed to locate test binary");
    let child_path = format!("{}:/usr/bin:/bin", stub_bin.display());
    let child_coverage_profile = std::env::var_os("LLVM_PROFILE_FILE").map(|profile| {
        profile
            .to_string_lossy()
            .replace(".profraw", "-child.profraw")
    });

    // Act
    // `AGENTTY_ROOT` outranks `HOME` when the harness locates its data
    // directory, so the caller's value would replace the temporary home.
    let mut child = Command::new(test_binary);
    child
        .arg("--exact")
        .arg("app::core::new::tests::test_new_uses_production_client_bundle")
        .arg("--nocapture")
        .env(PUBLIC_CONSTRUCTOR_COVERAGE_ENV, "1")
        .env("HOME", base_dir.path())
        .env_remove("AGENTTY_ROOT")
        .env("MODEL_API_KEY", "test-key")
        .env("OPENAI_COMPATIBLE_BASE_URL", "http://127.0.0.1:9/v1")
        .env_remove("OPENAI_COMPATIBLE_MODEL")
        .env("PATH", child_path);
    if let Some(profile) = child_coverage_profile {
        child.env("LLVM_PROFILE_FILE", profile);
    }
    let child_status = child
        .status()
        .await
        .expect("failed to run isolated constructor test");

    // Assert
    assert!(child_status.success());
}

#[tokio::test]
/// Verifies a launch with no agent CLI and no ready harness model fails
/// with the no-backend error, even though the real harness listing offers
/// models that still need a key or a `ChatGPT` sign-in.
async fn test_new_rejects_a_launch_without_cli_or_ready_harness_model() {
    if std::env::var_os(PUBLIC_CONSTRUCTOR_NO_BACKEND_ENV).is_some() {
        // Arrange
        let base_dir = tempdir().expect("failed to create temp dir");
        let base_path = base_dir.path().to_path_buf();
        let database = Database::open_in_memory()
            .await
            .expect("failed to open in-memory database");

        // Act
        let result = App::new(false, base_path.clone(), base_path, None, database, None).await;

        // Assert
        let error = result
            .err()
            .expect("startup should reject a launch without a backend");
        assert!(matches!(error, AppError::NoAgentAvailable));

        return;
    }

    // Arrange
    let base_dir = tempdir().expect("failed to create temp dir");
    let empty_bin = base_dir.path().join("empty-bin");
    fs::create_dir_all(&empty_bin).expect("failed to create empty bin directory");
    let test_binary = std::env::current_exe().expect("failed to locate test binary");
    let child_coverage_profile = std::env::var_os("LLVM_PROFILE_FILE").map(|profile| {
        profile
            .to_string_lossy()
            .replace(".profraw", "-no-backend-child.profraw")
    });

    // Act
    // The child starts from an empty environment, so no exported provider
    // key, sign-in file, or agent CLI on the host can make a backend ready.
    let mut child = Command::new(test_binary);
    child
        .arg("--exact")
        .arg("app::core::new::tests::test_new_rejects_a_launch_without_cli_or_ready_harness_model")
        .arg("--nocapture")
        .env_clear()
        .env(PUBLIC_CONSTRUCTOR_NO_BACKEND_ENV, "1")
        .env("HOME", base_dir.path())
        .env("OPENAI_COMPATIBLE_BASE_URL", "http://127.0.0.1:9/v1")
        .env("PATH", &empty_bin);
    if let Some(temp_dir) = std::env::var_os("TMPDIR") {
        child.env("TMPDIR", temp_dir);
    }
    if let Some(profile) = child_coverage_profile {
        child.env("LLVM_PROFILE_FILE", profile);
    }
    let child_status = child
        .status()
        .await
        .expect("failed to run isolated constructor test");

    // Assert
    assert!(child_status.success());
}

#[tokio::test]
/// Verifies incomplete recovery prevents startup from admitting sessions.
async fn test_new_with_clients_returns_actionable_error_when_recovery_fails() {
    // Arrange
    let base_dir = tempdir().expect("failed to create temp dir");
    let base_path = base_dir.path().to_path_buf();
    let (database, pool) = AppRepositories::in_memory_with_pool()
        .await
        .expect("db should open");
    sqlx::query("DROP TABLE session_operation")
        .execute(&pool)
        .await
        .expect("failed to remove session operation table");

    // Act
    let error = App::new_with_clients(
        base_path.clone(),
        base_path,
        None,
        database,
        crate::test_support::test_app_clients(),
    )
    .await
    .err();

    // Assert
    assert!(
        error.is_some(),
        "incomplete recovery should prevent app startup"
    );
    if let Some(error) = error {
        assert!(matches!(error, AppError::Workflow(_)));
        assert!(
            error
                .to_string()
                .contains("Startup recovery did not complete")
        );
        assert!(error.to_string().contains("restart Agentty"));
    }
}

#[tokio::test]
/// Verifies a subsequent startup admits sessions after recovery is
/// retried following a transient operation-update failure.
async fn test_new_with_clients_retries_recovery_after_operation_update_failure() {
    // Arrange
    let base_dir = tempdir().expect("failed to create temp dir");
    let base_path = base_dir.path().to_path_buf();
    let (database, pool) = AppRepositories::in_memory_with_pool()
        .await
        .expect("db should open");
    let project_id = database
        .projects()
        .upsert_project(&base_path.to_string_lossy(), None)
        .await
        .expect("failed to upsert project");
    database
        .sessions()
        .insert_session(
            "sess1",
            "gemini-3.8-flash",
            "main",
            &Status::InProgress.to_string(),
            project_id,
        )
        .await
        .expect("failed to insert session");
    database
        .operations()
        .insert_session_operation("op-1", "sess1", "reply")
        .await
        .expect("failed to insert session operation");
    sqlx::query(
        "CREATE TRIGGER fail_startup_recovery BEFORE UPDATE OF status ON session_operation BEGIN \
         SELECT RAISE(FAIL, 'operation update failed'); END",
    )
    .execute(&pool)
    .await
    .expect("failed to create recovery trigger");

    // Act
    let failed_startup = App::new_with_clients(
        base_path.clone(),
        base_path.clone(),
        None,
        database.clone(),
        crate::test_support::test_app_clients(),
    )
    .await;
    sqlx::query("DROP TRIGGER fail_startup_recovery")
        .execute(&pool)
        .await
        .expect("failed to remove recovery trigger");
    let retried_startup = App::new_with_clients(
        base_path.clone(),
        base_path,
        None,
        database,
        crate::test_support::test_app_clients(),
    )
    .await;

    // Assert
    assert!(matches!(failed_startup, Err(AppError::Workflow(_))));
    assert!(retried_startup.is_ok());
}

#[tokio::test]
/// Verifies a failed refusal of a previous run's orchestrator directives
/// fails startup like the other recoveries, so none is applied late.
async fn test_new_with_clients_fails_when_leftover_directives_cannot_be_refused() {
    // Arrange
    let base_dir = tempdir().expect("failed to create temp dir");
    let base_path = base_dir.path().to_path_buf();
    let (database, pool) = AppRepositories::in_memory_with_pool()
        .await
        .expect("db should open");
    let project_id = database
        .projects()
        .upsert_project(&base_path.to_string_lossy(), None)
        .await
        .expect("failed to upsert project");
    database
        .sessions()
        .insert_session("sess1", "gemini-3.8-flash", "main", "Review", project_id)
        .await
        .expect("failed to insert session");
    sqlx::query(
        "INSERT INTO session_orchestration_directive (batch_id, position, session_id, directive, \
         state, created_at) VALUES ('batch', 0, 'sess1', '{}', 'pending', 1)",
    )
    .execute(&pool)
    .await
    .expect("failed to insert directive");
    sqlx::query(
        "CREATE TRIGGER fail_directive_refusal BEFORE UPDATE OF state ON \
         session_orchestration_directive BEGIN SELECT RAISE(FAIL, 'refusal failed'); END",
    )
    .execute(&pool)
    .await
    .expect("failed to create refusal trigger");

    // Act
    let failed_startup = App::new_with_clients(
        base_path.clone(),
        base_path,
        None,
        database,
        crate::test_support::test_app_clients(),
    )
    .await;

    // Assert
    let error = failed_startup.err().expect("startup should fail");
    assert!(matches!(error, AppError::Workflow(_)));
    assert!(
        error
            .to_string()
            .contains("Startup recovery did not complete")
    );
}

impl App {
    /// Builds app state from persisted data with explicit external clients.
    ///
    /// `base_path` also serves as Agentty's data directory, so each test app
    /// keeps its pasted images and Harness history inside the temporary
    /// directory its test owns rather than the user's Agentty home.
    ///
    /// Auto-update is disabled by default; use [`App::new`] with an explicit
    /// `auto_update` flag for production startup.
    ///
    /// # Errors
    /// Returns an error if startup project metadata cannot be persisted,
    /// required startup state cannot be loaded from the database, or restart
    /// recovery cannot complete.
    pub(crate) async fn new_with_clients(
        base_path: PathBuf,
        working_dir: PathBuf,
        git_branch: Option<String>,
        repositories: impl Into<AppRepositories>,
        clients: AppClients,
    ) -> Result<Self, AppError> {
        let roots = AppRoots {
            agentty_root: base_path.clone(),
            base_path,
        };

        Box::pin(Self::new_with_options(
            false,
            roots,
            working_dir,
            git_branch,
            format!("v{}", env!("CARGO_PKG_VERSION")),
            repositories.into(),
            clients,
        ))
        .await
    }

    /// Returns whether a persisted project path points to an agentty session
    /// worktree under `~/.agentty/wt`.
    pub(in crate::app::core) fn is_session_worktree_project_path(
        project_path: &str,
        session_worktree_root: &Path,
    ) -> bool {
        AppStartup::is_session_worktree_project_path(project_path, session_worktree_root)
    }

    /// Filters persisted project rows down to git repository entries that
    /// should remain visible in the Projects tab.
    pub(in crate::app::core) fn visible_project_rows(
        project_rows: Vec<db::ProjectListRow>,
        session_worktree_root: &Path,
    ) -> Vec<db::ProjectListRow> {
        AppStartup::visible_project_rows(project_rows, session_worktree_root)
    }
}
