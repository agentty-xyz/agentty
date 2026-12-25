//! Test-only access to app internals shared by sibling layer suites.

use std::fs;
use std::sync::Arc;

use ag_contracts::{OneShotError, OneShotRequest, OneShotSubmission};
use ag_session::test_support as model_fixture;
use ag_worker::RunRepository;
use tempfile::TempDir;

pub(crate) use super::core::test_support::AppClients;
pub(crate) use super::review::{REVIEW_NO_DIFF_MESSAGE, diff_content_hash, review_loading_message};
pub(crate) use super::service::test_support::{SteerableSessionChannel, TestSessionRunFactory};
pub(crate) use super::session::{SyncMainOutcome, SyncSessionStartError};
pub(crate) use super::sync::{MockSyncMainRunner, ProjectSyncContext, SyncMainCompletion};
use crate::app::App;
use crate::domain::session::Status;
use crate::test_support::setup_test_git_repo;

/// Saves the project `name`, a checkout under `directory` on branch `main`,
/// and lists it as the project switcher would.
pub(crate) async fn add_listed_project(app: &mut App, directory: &TempDir, name: &str) -> i64 {
    let path = directory.path().join(name);
    fs::create_dir_all(&path).expect("project directory");
    setup_test_git_repo(&path);
    let project_id = app
        .services
        .db()
        .projects()
        .upsert_project(&path.to_string_lossy(), Some("main".to_string()))
        .await
        .expect("project should persist");
    app.reload_projects().await;

    project_id
}

/// Stores a `status` session of `project_id` with its worktree folder, so
/// opening that project loads it.
pub(crate) async fn insert_loadable_session(
    app: &App,
    session_id: &str,
    status: Status,
    project_id: i64,
) {
    app.services
        .db()
        .sessions()
        .insert_session(
            session_id,
            model_fixture::CODEX_MODEL_ID,
            "main",
            &status.to_string(),
            project_id,
        )
        .await
        .expect("session should persist");
    fs::create_dir_all(super::session::session_folder(
        app.services.base_path(),
        session_id,
    ))
    .expect("session folder");
}

/// Builds a utility worker that persists its runs, and the usage they record,
/// through `runs` while `answer` resolves every submission.
pub(crate) fn persisting_run_worker(
    runs: Arc<dyn RunRepository>,
    answer: impl Fn(OneShotRequest) -> Result<OneShotSubmission, OneShotError> + Send + 'static,
) -> Arc<ag_worker::RunWorker> {
    let mut runtime = ag_contracts::MockOneShotClient::new();
    runtime
        .expect_submit_cancellable()
        .returning(move |request, _| answer(request));
    runtime.expect_close().return_const(());

    Arc::new(ag_worker::RunWorker::with_client(
        Arc::new(runtime),
        runs,
        Arc::new(ag_worker::HeartbeatClock),
        std::num::NonZeroUsize::MIN,
    ))
}

/// Scopes `worker` the way `AppServices::session_run_client` scopes the
/// client that session workflows submit through: owned by `session_id`, with
/// the catch-all usage purpose.
pub(crate) fn session_run_client(
    worker: Arc<ag_worker::RunWorker>,
    session_id: &str,
) -> Arc<dyn ag_worker::RunClient> {
    ag_worker::scoped_client(
        worker,
        ag_worker::RunScope {
            session_id: Some(session_id.to_string()),
            usage_purpose: Some(ag_contracts::UsagePurpose::Other),
            ..ag_worker::RunScope::default()
        },
    )
}
