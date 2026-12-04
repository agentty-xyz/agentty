//! Task worktree creation tests against real throwaway Git repositories:
//! the base commit, stacking, retries after an interruption, and branches
//! holding other work.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use ag_contracts::{AgentError, SessionCommandClient, SessionTranscriptClient};
use ag_session::{AgentKind, GraphNode, SessionId, TaskWorktreeId};
use ag_worker::SessionRunClient;
use tokio::sync::mpsc;

use crate::app::service::test_support::TestSessionRunFactory;
use crate::app::service::{AppServiceDeps, SessionRunFactory};
use crate::app::{AppServices, SessionManager};
use crate::infra::db::{AppRepositories, Database, TaskWorktreeOwner, TaskWorktreeState};

/// Session whose worktrees the fixtures create.
pub(in crate::app::session::workflow) const SESSION: &str = "a1b2c3d4-session";

#[tokio::test]
async fn creation_starts_from_the_recorded_base_branch_and_reports_the_use() {
    // Arrange
    let fixture = Fixture::new(None).await;
    let api = fixture.reserve("api", "main").await;
    let main = fixture.git(&["rev-parse", "main"]);

    // Act
    let notice = fixture.prepare(&api, "api").await.expect("created");
    let again = fixture.prepare(&api, "api").await.expect("already ready");

    // Assert
    assert_eq!(
        notice.as_deref().map(str::trim),
        Some(
            format!(
                "[Worktree] Created {} for node api from main (1 of 10 worktrees in use)",
                api.branch()
            )
            .as_str()
        )
    );
    assert_eq!(again, None);
    let row = fixture.row(&api).await;
    assert_eq!(row.state, TaskWorktreeState::Ready);
    assert_eq!(row.base_commit.as_deref(), Some(main.as_str()));
    let folder = fixture.folder(&api);
    assert_eq!(git_in(&folder, &["rev-parse", "HEAD"]), main);
    assert_eq!(
        git_in(&folder, &["rev-parse", "--abbrev-ref", "HEAD"]),
        api.branch()
    );
}

#[tokio::test]
async fn a_session_folder_leading_to_another_repository_makes_no_node_worktree() {
    // Arrange: the session folder's `.git` pointer leads to a scratch
    // repository instead of the project's.
    let fixture = Fixture::new(None).await;
    let api = fixture.reserve("api", "main").await;
    let elsewhere = fixture.base.with_file_name("elsewhere");
    crate::test_support::setup_test_git_repo(&elsewhere);
    std::fs::write(
        fixture.session_folder.join(".git"),
        format!("gitdir: {}\n", elsewhere.join(".git").display()),
    )
    .expect("pointer");
    let project = std::fs::canonicalize(fixture.repository.join(".git")).expect("project");

    // Act
    let prepared = fixture.prepare(&api, "api").await;

    // Assert
    let recorded = fixture
        .services
        .db()
        .sessions()
        .load_session_repository_common_dir(SESSION)
        .await
        .expect("read");
    assert!(
        matches!(&prepared, Err(error) if error.to_string().contains(&project.display().to_string())),
        "{prepared:?}"
    );
    assert_eq!(recorded, Some(project.display().to_string()));
    assert!(!fixture.folder(&api).exists());
}

#[tokio::test]
async fn a_stacked_worktree_starts_from_the_branch_it_depends_on() {
    // Arrange
    let fixture = Fixture::new(None).await;
    let api = fixture.reserve("api", "main").await;
    fixture.prepare(&api, "api").await.expect("api created");
    let api_folder = fixture.folder(&api);
    std::fs::write(api_folder.join("api.txt"), "api").expect("api change");
    git_in(&api_folder, &["add", "."]);
    git_in(&api_folder, &["commit", "-m", "Add the API"]);
    let api_head = git_in(&api_folder, &["rev-parse", "HEAD"]);
    let ui = fixture.reserve("ui", &api.branch()).await;

    // Act
    let notice = fixture.prepare(&ui, "ui").await.expect("ui created");

    // Assert
    assert!(
        notice
            .expect("notice")
            .contains(&format!("from {} (2 of 10", api.branch()))
    );
    assert_eq!(
        git_in(&fixture.folder(&ui), &["rev-parse", "HEAD"]),
        api_head
    );
    assert_eq!(fixture.row(&ui).await.base_commit, Some(api_head));
}

#[tokio::test]
async fn a_retry_discards_what_an_interrupted_creation_left_at_the_base() {
    // Arrange: a crash after `git worktree add` left the directory, its
    // Git record, and the branch at the recorded base commit.
    let fixture = Fixture::new(None).await;
    let api = fixture.reserve("api", "main").await;
    let main = fixture.git(&["rev-parse", "main"]);
    fixture
        .services
        .db()
        .task_worktrees()
        .fix_task_worktree_base(&api, &main)
        .await
        .expect("base commit");
    let folder = fixture.folder(&api);
    fixture.git(&[
        "worktree",
        "add",
        "-b",
        &api.branch(),
        folder.to_str().expect("UTF-8 folder"),
        "main",
    ]);
    std::fs::write(folder.join("partial.txt"), "left over").expect("leftover file");

    // Act
    let created = fixture.prepare(&api, "api").await;

    // Assert
    assert!(created.expect("recreated").is_some());
    assert!(!folder.join("partial.txt").exists());
    assert_eq!(fixture.row(&api).await.state, TaskWorktreeState::Ready);
}

#[tokio::test]
async fn a_branch_holding_other_work_is_left_alone() {
    // Arrange: the branch name is taken by a checkout with uncommitted
    // work, and no base commit was recorded, so neither is one an
    // interrupted creation left.
    let fixture = Fixture::new(None).await;
    let api = fixture.reserve("api", "main").await;
    let folder = fixture.folder(&api);
    fixture.git(&[
        "worktree",
        "add",
        "-b",
        &api.branch(),
        folder.to_str().expect("UTF-8 folder"),
        "main",
    ]);
    std::fs::write(folder.join("work.txt"), "uncommitted").expect("uncommitted work");

    // Act
    let refused = fixture.prepare(&api, "api").await;

    // Assert
    let error = refused.expect_err("refused").to_string();
    assert!(error.contains("already exists with other work"));
    assert_eq!(
        std::fs::read_to_string(folder.join("work.txt")).expect("work kept"),
        "uncommitted"
    );
    assert_eq!(
        fixture.git(&["rev-parse", &api.branch()]),
        fixture.git(&["rev-parse", "main"])
    );
    assert_eq!(fixture.row(&api).await.state, TaskWorktreeState::Creating);
}

#[tokio::test]
async fn preparation_refuses_worktrees_it_cannot_use() {
    // Arrange
    let fixture = Fixture::new(None).await;
    let records = fixture.services.db().task_worktrees();
    let missing = worktree("missing");
    let removed = fixture.reserve("removed", "main").await;
    records
        .begin_task_worktree_removal(&removed)
        .await
        .expect("removal");
    let vanished = fixture.reserve("vanished", "main").await;
    fixture
        .prepare(&vanished, "vanished")
        .await
        .expect("created");
    std::fs::remove_dir_all(fixture.folder(&vanished)).expect("folder removed");

    // Act
    let errors = [
        fixture.prepare(&missing, "missing").await,
        fixture.prepare(&removed, "removed").await,
        fixture.prepare(&vanished, "vanished").await,
    ]
    .map(|result| result.expect_err("refused").to_string());

    // Assert
    assert_eq!(
        errors,
        [
            format!("Task worktree `{}` has no record", missing.branch()),
            format!("Task worktree `{}` is being removed", removed.branch()),
            format!(
                "Task worktree `{}` is ready but its folder is missing",
                vanished.branch()
            ),
        ]
    );
}

#[tokio::test]
async fn a_record_that_stops_being_created_fails_the_creation() {
    for (trigger, case) in [
        (
            "CREATE TRIGGER keep_base BEFORE UPDATE OF base_commit ON task_worktree BEGIN SELECT \
             RAISE(IGNORE); END",
            "base",
        ),
        (
            "CREATE TRIGGER keep_creating BEFORE UPDATE OF state ON task_worktree BEGIN SELECT \
             RAISE(IGNORE); END",
            "ready",
        ),
    ] {
        // Arrange
        let fixture = Fixture::new(None).await;
        let api = fixture.reserve("api", "main").await;
        sqlx::query(trigger)
            .execute(&fixture.pool)
            .await
            .expect("trigger");

        // Act
        let error = fixture.prepare(&api, "api").await.expect_err(case);

        // Assert
        assert_eq!(
            error.to_string(),
            format!("Task worktree `{}` stopped being created", api.branch()),
            "{case}"
        );
    }
}

#[tokio::test]
async fn a_backend_that_cannot_be_set_up_fails_the_creation() {
    // Arrange
    let fixture = Fixture::new(Some(Arc::new(FailingSetup::default()))).await;
    let api = fixture.reserve("api", "main").await;

    // Act
    let error = fixture.prepare(&api, "api").await.expect_err("refused");

    // Assert
    assert_eq!(
        error.to_string(),
        "Failed to set up the node's backend: no backend here"
    );
    assert_eq!(fixture.row(&api).await.state, TaskWorktreeState::Creating);
}

/// A throwaway repository on `main`, a session worktree of [`SESSION`]
/// beside where task worktrees go, and services using real Git.
pub(in crate::app::session::workflow) struct Fixture {
    pub(in crate::app::session::workflow) base: PathBuf,
    /// Pool of the services' database, for fault triggers.
    pub(in crate::app::session::workflow) pool: sqlx::SqlitePool,
    pub(in crate::app::session::workflow) repository: PathBuf,
    pub(in crate::app::session::workflow) services: AppServices,
    pub(in crate::app::session::workflow) session_folder: PathBuf,
    _directory: tempfile::TempDir,
    /// Events the services sent, read by [`Fixture::notices`].
    events: std::sync::Mutex<mpsc::UnboundedReceiver<crate::app::AppEvent>>,
}

impl Fixture {
    pub(in crate::app::session::workflow) async fn new(
        factory: Option<Arc<dyn SessionRunFactory>>,
    ) -> Self {
        Self::with_fs_client(factory, Arc::new(crate::infra::fs::RealFsClient)).await
    }

    /// A fixture whose services reach the filesystem through `fs_client`.
    pub(in crate::app::session::workflow) async fn with_fs_client(
        factory: Option<Arc<dyn SessionRunFactory>>,
        fs_client: Arc<dyn crate::infra::fs::FsClient>,
    ) -> Self {
        let directory = tempfile::tempdir().expect("fixture directory");
        let repository = directory.path().join("repository");
        crate::test_support::setup_test_git_repo(&repository);
        git_in(&repository, &["branch", "-M", "main"]);
        let base = directory.path().join("wt");
        let session_folder = base.join(&SESSION[..8]);
        git_in(
            &repository,
            &[
                "worktree",
                "add",
                "-b",
                &format!("wt/{}", &SESSION[..8]),
                session_folder.to_str().expect("UTF-8 folder"),
            ],
        );
        let database = Database::open_in_memory().await.expect("database");
        let pool = database.pool().clone();
        let repositories = AppRepositories::from(database);
        let project = repositories
            .projects()
            .upsert_project(repository.to_str().expect("UTF-8 path"), None)
            .await
            .expect("project");
        repositories
            .sessions()
            .insert_session(SESSION, "gpt-6.1-sol", "main", "Review", project)
            .await
            .expect("session");
        let (event_tx, events) = mpsc::unbounded_channel();
        let services = AppServices::new_with_agent_clis(
            base.clone(),
            Arc::new(crate::infra::clock::RealClock),
            event_tx,
            AppServiceDeps {
                agentty_root: directory.path().to_path_buf(),
                session_run_factory: factory
                    .unwrap_or_else(|| Arc::new(TestSessionRunFactory::default())),
                runtime_config: ag_worker::RuntimeConfig::with_app_server(
                    crate::test_support::mock_app_server(),
                ),
                available_agent_kinds: AgentKind::ALL.to_vec(),
                build_host: crate::test_support::test_build_host(),
                clipboard_image_client_override: None,
                fs_client,
                git_client: Arc::new(ag_git::RealGitClient),
                run_client_override: None,
                agent_profile_catalog_client_override: None,
                repositories,
                review_request_client: Arc::new(ag_forge::MockReviewRequestClient::new()),
            },
            crate::domain::agent::AgentCliInfo::from_kinds(AgentKind::ALL),
        );

        Self {
            _directory: directory,
            events: std::sync::Mutex::new(events),
            base,
            pool,
            repository,
            services,
            session_folder,
        }
    }

    /// Records the worktree of node `node_id`, to start from `base_ref`.
    pub(in crate::app::session::workflow) async fn reserve(
        &self,
        node_id: &str,
        base_ref: &str,
    ) -> TaskWorktreeId {
        let id = worktree(node_id);
        self.services
            .db()
            .task_worktrees()
            .reserve_task_worktree(
                &id,
                &TaskWorktreeOwner {
                    graph_id: "graph".into(),
                    node_id: node_id.into(),
                },
                base_ref,
            )
            .await
            .expect("reservation");

        id
    }

    pub(in crate::app::session::workflow) async fn prepare(
        &self,
        id: &TaskWorktreeId,
        node_id: &str,
    ) -> Result<Option<String>, crate::app::SessionError> {
        SessionManager::prepare_task_worktree(
            &self.services,
            &self.session_folder,
            id,
            &node(node_id),
        )
        .await
    }

    pub(in crate::app::session::workflow) async fn row(
        &self,
        id: &TaskWorktreeId,
    ) -> crate::infra::db::TaskWorktreeRow {
        self.services
            .db()
            .task_worktrees()
            .load_task_worktree(id)
            .await
            .expect("record read")
            .expect("record")
    }

    pub(in crate::app::session::workflow) fn folder(&self, id: &TaskWorktreeId) -> PathBuf {
        SessionManager::task_worktree_folder(&self.base, id)
    }

    /// Drains the passing chat notices the services sent so far.
    pub(in crate::app::session::workflow) fn notices(&self) -> Vec<String> {
        let mut events = self.events.lock().expect("events");

        std::iter::from_fn(|| events.try_recv().ok())
            .filter_map(|event| match event {
                crate::app::AppEvent::SessionWorkflowNoticeUpdated { notice, .. } => Some(notice),
                _ => None,
            })
            .collect()
    }

    /// Drains the lasting chat notices the services handed the reducer so
    /// far, dropping every other event.
    pub(in crate::app::session::workflow) fn written_notices(&self) -> Vec<String> {
        let mut events = self.events.lock().expect("events");

        std::iter::from_fn(|| events.try_recv().ok())
            .filter_map(|event| match event {
                crate::app::AppEvent::SessionWorkflowNoticeWritten { notice, .. } => Some(notice),
                _ => None,
            })
            .collect()
    }

    /// Drains every event the services handed the reducer so far.
    pub(in crate::app::session::workflow) fn take_events(&self) -> Vec<crate::app::AppEvent> {
        let mut events = self.events.lock().expect("events");

        std::iter::from_fn(|| events.try_recv().ok()).collect()
    }

    /// Waits, without the wall clock, until the services report the session
    /// updated, dropping the events before it.
    pub(in crate::app::session::workflow) async fn session_updated(&self) {
        loop {
            let event = self.events.lock().expect("events").try_recv();
            match event {
                Ok(crate::app::AppEvent::SessionUpdated { .. }) => return,
                Ok(_) => {}
                Err(_) => tokio::task::yield_now().await,
            }
        }
    }

    pub(in crate::app::session::workflow) fn git(&self, args: &[&str]) -> String {
        git_in(&self.repository, args)
    }
}

/// Session run factory whose backend setup always fails.
#[derive(Default)]
struct FailingSetup(TestSessionRunFactory);

impl SessionRunFactory for FailingSetup {
    fn create_graph_task(
        &self,
        context_id: &str,
        session_id: &SessionId,
        kind: AgentKind,
    ) -> Result<SessionRunClient, AgentError> {
        self.0.create_graph_task(context_id, session_id, kind)
    }

    fn create(&self, session_id: &SessionId, kind: AgentKind) -> SessionRunClient {
        self.0.create(session_id, kind)
    }

    fn create_task(
        &self,
        context: &ag_session::TaskAgentContext,
    ) -> Result<SessionRunClient, AgentError> {
        self.0.create_task(context)
    }

    fn session_commands(&self) -> Arc<dyn SessionCommandClient> {
        self.0.session_commands()
    }

    fn session_transcripts(&self) -> Arc<dyn SessionTranscriptClient> {
        self.0.session_transcripts()
    }

    fn setup_backend(&self, _kind: AgentKind, _folder: &Path) -> Result<(), AgentError> {
        Err(AgentError::Backend("no backend here".into()))
    }
}

pub(in crate::app::session::workflow) fn worktree(node_id: &str) -> TaskWorktreeId {
    TaskWorktreeId::for_node(&SESSION.into(), "graph", node_id)
}

fn node(id: &str) -> GraphNode {
    GraphNode {
        id: id.into(),
        ..ag_session::test_support::graph_node(id, SESSION)
    }
}

/// Runs `git` with `args` in `folder` and returns its trimmed output. A
/// failure reports only the exit status, so no identifier in the arguments
/// or in Git's output reaches the message.
pub(in crate::app::session::workflow) fn git_in(folder: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(folder)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("git runs");
    assert!(output.status.success(), "git exited with {}", output.status);

    String::from_utf8_lossy(&output.stdout).trim().to_string()
}
