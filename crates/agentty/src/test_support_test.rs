//! Hidden support APIs for tests.
//!
//! These helpers intentionally live outside the production-facing module
//! surface so tests can share canonical naming and render-buffer rules without
//! widening app APIs.

#[path = "telemetry_capture_test.rs"]
pub(crate) mod telemetry;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use ag_contracts::{ActivityEvent, ActivityKind, ActivityStatus};
use ag_git as git;
use ag_session::{AgentAvailabilityProbe, StaticAgentAvailabilityProbe};
use ag_worker::test_support::{AppServerClient, MockAppServerClient};
use ratatui::buffer::{Buffer, Cell};
use tracing::field::{Field, Visit};
use tracing::subscriber::{Interest, Subscriber};
use tracing::{Event, Level, Metadata, span};

use crate::app;
use crate::app::{App, AppEvent, AppRuntimeEvent, SessionManager, SessionState};
use crate::db::Database;
use crate::domain::agent::{
    AgentKind, AgentModel, AgentSelection, HarnessModelOption, HarnessModelStatus, ModelCost,
    ReasoningLevel,
};
use crate::domain::harness::HarnessModelCatalog;
use crate::domain::input::InputState;
use crate::domain::question::QuestionItem;
use crate::domain::selection::SelectionState;
use crate::domain::session::{
    ReviewRequest, Session, SessionHandles, SessionId, SessionSize, SessionStats, Status,
};
use crate::domain::session_message::{SessionMessage, SessionMessageKind, SessionTranscript};
use crate::domain::transient_message::TransientMessageStore;
use crate::infra::browser::MockBrowserClient;
use crate::infra::project_discovery::MockProjectDiscoveryClient;
use crate::infra::resource::MockResourceClient;
use crate::infra::terminal_clipboard::MockTerminalClipboard;
use crate::presentation::api_key::ApiKeyDialog;
use crate::presentation::app_mode::{AppMode, PromptModeSnapshot};
use crate::presentation::chatgpt_sign_in::ChatGptSignInDialog;
use crate::presentation::prompt::{PromptAttachmentState, PromptHistoryState, PromptSlashState};
/// Subscriber that enables tracing fields while unit tests exercise warning
/// paths under source coverage.
#[derive(Debug)]
pub(crate) struct TestSubscriber;

impl Subscriber for TestSubscriber {
    fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, span: &span::Attributes<'_>) -> span::Id {
        span.record(&mut TestVisitor);

        span::Id::from_u64(1)
    }

    fn record(&self, _span: &span::Id, values: &span::Record<'_>) {
        values.record(&mut TestVisitor);
    }

    fn record_follows_from(&self, _span: &span::Id, _follows: &span::Id) {}

    fn event(&self, event: &Event<'_>) {
        event.record(&mut TestVisitor);
    }

    fn enter(&self, _span: &span::Id) {}

    fn exit(&self, _span: &span::Id) {}

    fn register_callsite(&self, _metadata: &'static Metadata<'static>) -> Interest {
        Interest::sometimes()
    }

    fn max_level_hint(&self) -> Option<tracing::metadata::LevelFilter> {
        Some(Level::TRACE.into())
    }
}

struct TestVisitor;

impl Visit for TestVisitor {
    fn record_debug(&mut self, _field: &Field, value: &dyn std::fmt::Debug) {
        let _rendered = format!("{value:?}");
    }
}

/// Deterministic [`crate::infra::clock::Clock`] implementation for unit-test
/// fixtures.
pub(crate) struct FixedClock {
    instant: Instant,
    system_time: SystemTime,
}

impl FixedClock {
    /// Creates a fixed clock pinned to the given monotonic and system times.
    pub(crate) fn new(instant: Instant, system_time: SystemTime) -> Self {
        Self {
            instant,
            system_time,
        }
    }

    /// Creates a fixed clock whose wall time is Unix epoch and whose instant
    /// starts at construction time.
    pub(crate) fn unix_epoch() -> Self {
        Self::new(Instant::now(), SystemTime::UNIX_EPOCH)
    }
}

impl crate::infra::clock::Clock for FixedClock {
    fn now_instant(&self) -> Instant {
        self.instant
    }

    fn now_system_time(&self) -> SystemTime {
        self.system_time
    }
}

/// Process-wide `log` sink that keeps tracing's `log` fallback enabled.
struct LogFallbackSink;

impl tracing::log::Log for LogFallbackSink {
    fn enabled(&self, _metadata: &tracing::log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &tracing::log::Record<'_>) {
        let _rendered = record.args().to_string();
    }

    fn flush(&self) {}
}

/// Routes tracing events without a dispatcher through a process-wide `log`
/// sink, so warning paths evaluate their fields under source coverage.
///
/// Nextest runs every test in its own process, so the calling test owns the
/// logger and no tracing dispatcher is set. Do not combine it with
/// [`TestSubscriber`]: any dispatcher disables the `log` fallback. Under a
/// shared-process runner the fallback may stay disabled, which changes no
/// behavior the tests assert.
pub(crate) fn enable_tracing_log_fallback() {
    static SINK: LogFallbackSink = LogFallbackSink;
    let _ = tracing::log::set_logger(&SINK);
    tracing::log::set_max_level(tracing::log::LevelFilter::Trace);
}

/// Poisons one shared mutex by unwinding a helper thread while it holds the
/// lock, without invoking the panic hook.
pub(crate) fn poison_lock<Value: Send + 'static>(lock: Arc<std::sync::Mutex<Value>>) {
    let _ = std::thread::spawn(move || {
        let _guard = lock.lock().expect("test lock");
        std::panic::resume_unwind(Box::new("poison test lock"));
    })
    .join();
}

/// Writer that keeps everything written in a buffer shared with its clones,
/// standing in for terminal output.
#[derive(Clone, Default)]
pub(crate) struct SharedBuffer(Arc<std::sync::Mutex<Vec<u8>>>);

impl SharedBuffer {
    /// Returns and forgets everything written so far.
    pub(crate) fn take(&self) -> Vec<u8> {
        std::mem::take(&mut *self.bytes())
    }

    /// Returns everything written so far as text.
    pub(crate) fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes()).into_owned()
    }

    /// Locks the written bytes, recovering them from a poisoned lock.
    fn bytes(&self) -> std::sync::MutexGuard<'_, Vec<u8>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl std::io::Write for SharedBuffer {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.bytes().extend_from_slice(buffer);

        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Chainable builder that produces deterministic [`Session`] values for unit
/// tests.
pub(crate) struct SessionFixtureBuilder {
    session: Session,
}

impl SessionFixtureBuilder {
    /// Creates a builder seeded with minimal deterministic defaults that match
    /// the common session snapshot used across app, runtime, and UI tests.
    pub(crate) fn new() -> Self {
        Self {
            session: Session {
                agent: AgentSelection::new(AgentKind::Antigravity, AgentModel::Gemini38Flash),
                base_branch: "main".to_string(),
                created_at: 0,
                draft_attachments: Vec::new(),
                folder: PathBuf::new(),
                follow_up_tasks: Vec::new(),
                has_archived_diff: false,
                id: SessionId::from("session-id"),
                in_progress_started_at: None,
                in_progress_total_seconds: 0,
                is_draft: false,
                project_name: "project".to_string(),
                prompt: String::new(),
                queued_messages: Vec::new(),
                reasoning_level_override: None,
                response_style: crate::domain::agent::ResponseStyle::default(),
                published_upstream_ref: None,
                questions: Vec::new(),
                review_request: None,
                size: SessionSize::Xs,
                speed_mode: crate::domain::agent::SpeedMode::default(),
                stats: SessionStats::default(),
                status: Status::Review,
                title: None,
                transcript: None,
                updated_at: 0,
                transient_messages: TransientMessageStore::default(),
            },
        }
    }

    /// Overrides the selected agent.
    pub(crate) fn agent(mut self, agent: AgentSelection) -> Self {
        self.session.agent = agent;

        self
    }

    /// Overrides the draft flag.
    pub(crate) fn draft(mut self, is_draft: bool) -> Self {
        self.session.is_draft = is_draft;

        self
    }

    /// Overrides the worktree folder.
    pub(crate) fn folder(mut self, folder: PathBuf) -> Self {
        self.session.folder = folder;

        self
    }

    /// Overrides the stable session identifier.
    pub(crate) fn id(mut self, id: impl Into<SessionId>) -> Self {
        self.session.id = id.into();

        self
    }

    /// Overrides the agent model while preserving the current agent kind.
    pub(crate) fn model(mut self, model: AgentModel) -> Self {
        self.session.agent = AgentSelection::new(self.session.agent.kind(), model);

        self
    }

    /// Overrides the captured transcript using already formatted text.
    pub(crate) fn transcript(mut self, transcript: impl Into<String>) -> Self {
        self.session.transcript = Some(assistant_transcript(transcript.into()));

        self
    }

    /// Overrides the project name.
    pub(crate) fn project_name(mut self, project_name: impl Into<String>) -> Self {
        self.session.project_name = project_name.into();

        self
    }

    /// Overrides the user prompt text.
    pub(crate) fn prompt(mut self, prompt: impl Into<String>) -> Self {
        self.session.prompt = prompt.into();

        self
    }

    /// Overrides the pending clarification questions.
    pub(crate) fn questions(mut self, questions: Vec<QuestionItem>) -> Self {
        self.session.questions = questions;

        self
    }

    /// Overrides the session-scoped reasoning level override.
    pub(crate) fn reasoning_level_override(
        mut self,
        reasoning_level_override: Option<ReasoningLevel>,
    ) -> Self {
        self.session.reasoning_level_override = reasoning_level_override;

        self
    }

    /// Overrides the persisted forge review request.
    pub(crate) fn review_request(mut self, review_request: Option<ReviewRequest>) -> Self {
        self.session.review_request = review_request;

        self
    }

    /// Overrides the lifecycle status.
    pub(crate) fn status(mut self, status: Status) -> Self {
        self.session.status = status;

        self
    }

    /// Overrides the optional explicit session title.
    pub(crate) fn title(mut self, title: Option<String>) -> Self {
        self.session.title = title;

        self
    }

    /// Consumes the builder and returns the fully populated fixture.
    pub(crate) fn build(self) -> Session {
        self.session
    }
}

/// Makes `git_client` name `/tmp/project/.git` as the common Git directory of
/// any repository, the one a session's pushes and remote reads take their
/// objects from, and [`TEST_ORIGIN`] as the address its `origin` fetches
/// from and pushes to, the one they reach.
pub(crate) fn expect_session_common_dir(git_client: &mut git::MockGitClient) {
    git_client
        .expect_repository_common_dir()
        .returning(|_| Box::pin(async { Ok(PathBuf::from("/tmp/project/.git")) }));
    git_client
        .expect_origin_addresses()
        .returning(|_| Box::pin(async { Ok(Some(test_origin())) }));
}

/// Makes `git_client` read [`test_origin`] as the `origin` of any
/// repository, the one a project's sync and fetch reach.
pub(crate) fn expect_test_origin(git_client: &mut git::MockGitClient) {
    git_client
        .expect_origin_addresses()
        .returning(|_| Box::pin(async { Ok(Some(test_origin())) }));
}

/// Makes `git_client` find no `origin` in any repository, so making a
/// session's worktree records no remote.
pub(crate) fn expect_no_origin(git_client: &mut git::MockGitClient) {
    git_client
        .expect_origin_addresses()
        .returning(|_| Box::pin(async { Ok(None) }));
}

/// The address the `origin` of a test repository names.
pub(crate) const TEST_ORIGIN: &str = "https://github.com/agentty-xyz/agentty.git";

/// The addresses of an `origin` at [`TEST_ORIGIN`], as the host records
/// them.
pub(crate) fn test_origin() -> git::RemoteAddresses {
    git::RemoteAddresses {
        fetch_url: TEST_ORIGIN.to_string(),
        push_urls: vec![TEST_ORIGIN.to_string()],
    }
}

/// Records [`test_origin`] as the remote of the session `session_id`, as the
/// host does when it makes the session's worktree.
pub(crate) async fn record_test_origin(db: &crate::infra::db::AppRepositories, session_id: &str) {
    let origin = test_origin();
    db.sessions()
        .record_session_remote(
            session_id,
            &crate::infra::db::SessionRemote {
                fetch_url: origin.fetch_url,
                push_urls: origin.push_urls,
            },
            Some(1_700_000_000),
        )
        .await
        .expect("remote");
}

/// A store holding the session `session_id` in the project at
/// `/tmp/project`, with `remote` recorded as the session's remote when it is
/// given and none recorded otherwise, as a session older than the record is.
pub(crate) async fn database_with_session(
    session_id: &str,
    remote: Option<git::RemoteAddresses>,
) -> crate::infra::db::AppRepositories {
    let db = crate::infra::db::AppRepositories::in_memory()
        .await
        .expect("database");
    let project_id = db
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("project");
    db.sessions()
        .insert_session(
            session_id,
            ag_session::test_support::CODEX_MODEL_ID,
            "main",
            "Review",
            project_id,
        )
        .await
        .expect("session");
    if let Some(remote) = remote {
        db.sessions()
            .record_session_remote(
                session_id,
                &crate::infra::db::SessionRemote {
                    fetch_url: remote.fetch_url,
                    push_urls: remote.push_urls,
                },
                Some(1_700_000_000),
            )
            .await
            .expect("remote");
    }

    db
}

/// Starts an in-process relay on a free loopback port, for remote control
/// to register with.
pub(crate) async fn start_relay() -> ag_relay::RelayHandle {
    ag_relay::start(ag_relay::RelayConfig {
        bind_addr: std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, 0)),
        client_address_header: None,
        limits: ag_relay::RelayLimits::default(),
    })
    .await
    .expect("relay should start on a free port")
}

/// Builds a running command activity `id` with no facts, for tests to
/// adjust with struct-update syntax.
pub(crate) fn activity_event(id: &str) -> ActivityEvent {
    ActivityEvent {
        attempt_id: "attempt".into(),
        exit_code: None,
        facts: Box::default(),
        id: id.into(),
        input: None,
        kind: ActivityKind::Command,
        name: "shell".into(),
        observed_at: SystemTime::UNIX_EPOCH,
        output: None,
        parent_id: None,
        status: ActivityStatus::Running,
    }
}

/// Builds a typed transcript containing one assistant answer.
pub(crate) fn assistant_transcript(content: impl AsRef<str>) -> SessionTranscript {
    SessionTranscript::new(vec![SessionMessage::conversation(
        0,
        SessionMessageKind::AssistantAnswer,
        content.as_ref(),
    )])
}

/// Builds a minimal session fixture with the given identifier and status.
pub(crate) fn session_fixture(session_id: &str, status: Status) -> Session {
    SessionFixtureBuilder::new()
        .id(session_id)
        .status(status)
        .folder(PathBuf::from("/tmp/test"))
        .build()
}

/// Builds a session fixture whose title matches its identifier.
pub(crate) fn titled_session_fixture(session_id: &str, status: Status) -> Session {
    SessionFixtureBuilder::new()
        .id(session_id)
        .status(status)
        .title(Some(session_id.to_string()))
        .build()
}

/// Builds a review-state session fixture rooted at the given folder.
pub(crate) fn session_fixture_with_folder(session_folder: PathBuf) -> Session {
    SessionFixtureBuilder::new()
        .id("session-1")
        .folder(session_folder)
        .project_name("test-project")
        .prompt("test prompt")
        .build()
}

/// Returns a mock app-server client wrapped in `Arc` for test injection.
pub(crate) fn mock_app_server() -> Arc<dyn AppServerClient> {
    Arc::new(MockAppServerClient::new())
}

/// Loads `(model, purpose, input_tokens, output_tokens)` of every persisted
/// usage row of `session_id`, ordered by model and purpose.
pub(crate) async fn session_usage_by_purpose(
    pool: &sqlx::SqlitePool,
    session_id: &str,
) -> Vec<(String, String, i64, i64)> {
    sqlx::query_as(
        "SELECT model, purpose, input_tokens, output_tokens FROM session_usage WHERE session_id = \
         ? ORDER BY model, purpose",
    )
    .bind(session_id)
    .fetch_all(pool)
    .await
    .expect("session usage rows should load")
}

/// Agentty home of test client bundles: it does not exist, so a forge
/// command that reached the real client would fail to create its directory
/// rather than run.
const UNUSED_AGENTTY_ROOT: &str = "/dev/null/agentty-test-home";

/// Builds one client bundle with a caller-provided agent availability
/// snapshot.
pub(crate) fn test_app_clients_with_available_agent_kinds(
    available_agent_kinds: Vec<AgentKind>,
) -> app::test_support::AppClients {
    let mut project_discovery_client = MockProjectDiscoveryClient::new();
    project_discovery_client
        .expect_discover_project_paths()
        .times(0);
    let mut browser_client = MockBrowserClient::new();
    browser_client.expect_open().return_const(());
    // Host process sampling would make idle redraws depend on machine load.
    let mut resource_client = MockResourceClient::new();
    resource_client.expect_sample().returning(|| None);
    // The real clipboard would reach the terminal or `tmux` running the tests.
    let mut terminal_clipboard = MockTerminalClipboard::new();
    terminal_clipboard
        .expect_copy_through_tmux()
        .return_const(true);
    terminal_clipboard
        .expect_copy_through_terminal()
        .return_const(true);

    app::test_support::AppClients::new(Path::new(UNUSED_AGENTTY_ROOT))
        .with_background_tasks_disabled()
        .with_browser_client(Arc::new(browser_client))
        .with_terminal_clipboard(Arc::new(terminal_clipboard))
        .with_session_run_factory(Arc::new(app::test_support::TestSessionRunFactory::default()))
        .with_agent_availability_probe(Arc::new(StaticAgentAvailabilityProbe {
            available_agent_kinds,
        }))
        .with_project_discovery_client(Arc::new(project_discovery_client))
        .with_project_discovery_home(None)
        .with_resource_client(Arc::new(resource_client))
        // The machine's cores and environment would size graph writers.
        .with_build_host(test_build_host())
}

/// Returns a four-core host whose user environment sets nothing.
pub(crate) fn test_build_host() -> crate::infra::build_host::BuildHost {
    crate::infra::build_host::BuildHost::new(
        std::num::NonZeroUsize::new(4).unwrap_or(std::num::NonZeroUsize::MIN),
        std::collections::BTreeMap::new(),
    )
}

/// Builds one client bundle with deterministic agent availability for test
/// app startup.
pub(crate) fn test_app_clients() -> app::test_support::AppClients {
    test_app_clients_with_available_agent_kinds(AgentKind::ALL.to_vec())
}

/// Builds one client bundle with deterministic agent availability and a mock
/// app-server override.
pub(crate) fn test_app_clients_with_mock_app_server() -> app::test_support::AppClients {
    test_app_clients().with_app_server_client_override(mock_app_server())
}

/// Reports no backend CLI and one configured Harness provider.
struct HarnessOnlyAvailabilityProbe;

#[async_trait::async_trait]
impl AgentAvailabilityProbe for HarnessOnlyAvailabilityProbe {
    fn available_agent_kinds(&self) -> Vec<AgentKind> {
        Vec::new()
    }

    async fn native_harness_models(&self) -> Vec<HarnessModelOption> {
        vec![ready_harness_model(AgentModel::KimiK3)]
    }
}

/// Returns a ready paid harness model option for `model`.
pub(crate) fn ready_harness_model(model: AgentModel) -> HarnessModelOption {
    HarnessModelOption {
        configured_context_window: None,
        context_window: None,
        cost: ModelCost::Standard,
        loaded_context_window: None,
        model,
        provider: "Kimi".to_string(),
        status: HarnessModelStatus::Ready,
        trains_on_prompts: false,
    }
}

/// Returns a `ChatGPT`-plan harness option for `model` that still needs the
/// browser sign-in.
pub(crate) fn sign_in_required_harness_model(model: AgentModel) -> HarnessModelOption {
    HarnessModelOption {
        cost: ModelCost::Plan,
        provider: "ChatGPT".to_string(),
        status: HarnessModelStatus::SignInRequired("ag-harness login chatgpt"),
        ..ready_harness_model(model)
    }
}

/// Returns a Kimi harness option for `model` that still needs the `kimi`
/// API key.
pub(crate) fn api_key_required_harness_model(model: AgentModel) -> HarnessModelOption {
    HarnessModelOption {
        status: HarnessModelStatus::ApiKeyRequired("kimi"),
        ..ready_harness_model(model)
    }
}

/// Builds the API key popup for `kimi-k3` above a composer of `session_id`
/// holding a draft.
pub(crate) fn api_key_input_mode(session_id: &str) -> AppMode {
    AppMode::ApiKeyInput {
        dialog: Box::new(ApiKeyDialog::new(
            AgentSelection::new(AgentKind::Harness, AgentModel::KimiK3),
            "kimi",
            "Kimi".to_string(),
            prompt_mode_snapshot(session_id, "draft"),
        )),
    }
}

/// Builds one restorable prompt composer for `session_id` holding `text`.
pub(crate) fn prompt_mode_snapshot(session_id: &str, text: &str) -> PromptModeSnapshot {
    PromptModeSnapshot {
        at_mention_state: None,
        attachment_state: PromptAttachmentState::default(),
        history_state: PromptHistoryState::new(Vec::new()),
        input: InputState::with_text(text.to_string()),
        scroll_offset: None,
        session_id: session_id.into(),
        slash_state: PromptSlashState::default(),
    }
}

/// Builds the `ChatGPT` sign-in confirmation popup for `chatgpt/gpt-6-sol`
/// above a composer of `session_id` holding a draft.
pub(crate) fn chatgpt_sign_in_mode(session_id: &str) -> AppMode {
    AppMode::ChatGptSignIn {
        dialog: Box::new(ChatGptSignInDialog::new(
            AgentSelection::new(AgentKind::Harness, AgentModel::ChatGptGpt6Sol),
            prompt_mode_snapshot(session_id, "draft"),
        )),
    }
}

/// Builds the question that asks to allow publishing the node branches of
/// `session_id` over its session view.
pub(crate) fn node_publish_consent_mode(session_id: &str) -> AppMode {
    AppMode::NodePublishConsent {
        prompt: Box::new(
            crate::presentation::node_publish_consent::NodePublishConsentPrompt::new(
                session_id.into(),
                ag_forge::ForgeKind::GitHub,
                ("origin", "https://github.com/acme/repo"),
                ag_session::CommitIdentity {
                    name: "Ada".into(),
                    email: "ada@example.com".into(),
                },
            ),
        ),
        restore: crate::presentation::session_document::SessionDocumentRestore::View(
            crate::presentation::app_mode::ConfirmationViewMode {
                scroll_offset: Some(1),
                session_id: session_id.into(),
            },
        ),
    }
}

/// Lists one fixed set of harness models on every refresh.
struct ListedHarnessModelsProbe {
    options: Vec<HarnessModelOption>,
}

#[async_trait::async_trait]
impl AgentAvailabilityProbe for ListedHarnessModelsProbe {
    fn available_agent_kinds(&self) -> Vec<AgentKind> {
        Vec::new()
    }

    async fn native_harness_models(&self) -> Vec<HarnessModelOption> {
        self.options.clone()
    }
}

/// Offers Harness sessions on `ready_model`, or no runnable harness model
/// without one; refreshes list the same models.
pub(crate) fn set_test_harness_models(
    services: &mut app::AppServices,
    ready_model: Option<AgentModel>,
) {
    set_test_harness_options(
        services,
        ready_model.map(ready_harness_model).into_iter().collect(),
    );
}

/// Lists exactly `options` as this launch's harness models, now and on
/// every refresh.
pub(crate) fn set_test_harness_options(
    services: &mut app::AppServices,
    options: Vec<HarnessModelOption>,
) {
    services.set_harness_models(
        HarnessModelCatalog::new(options.clone(), None),
        Arc::new(ListedHarnessModelsProbe { options }),
    );
}

/// Builds one client bundle for a launch whose only backend is Harness on
/// `AgentModel::KimiK3`, keeping scripted session runs.
pub(crate) fn harness_only_test_app_clients(
    harness_data_root: PathBuf,
) -> app::test_support::AppClients {
    test_app_clients_with_available_agent_kinds(Vec::new())
        .with_agent_availability_probe(Arc::new(HarnessOnlyAvailabilityProbe))
        .with_harness_data_root(harness_data_root)
        .with_session_run_factory(Arc::new(app::test_support::TestSessionRunFactory::default()))
}

/// Builds one app rooted at a retained temporary directory using the given
/// clients.
pub(crate) async fn new_test_app_with_clients(
    clients: app::test_support::AppClients,
) -> (App, tempfile::TempDir) {
    let (app, base_dir, _pool) = new_test_app_with_clients_and_pool(clients).await;

    (app, base_dir)
}

/// Builds one app like [`new_test_app_with_clients`], plus its shared
/// database pool.
pub(crate) async fn new_test_app_with_clients_and_pool(
    clients: app::test_support::AppClients,
) -> (App, tempfile::TempDir, sqlx::SqlitePool) {
    let base_dir = tempfile::tempdir().expect("failed to create temp dir");
    let base_path = base_dir.path().to_path_buf();
    let database = Database::in_memory()
        .await
        .expect("failed to open in-memory db");
    let pool = database.pool().clone();
    let app = App::new_with_clients(base_path.clone(), base_path, None, database, clients)
        .await
        .expect("failed to build app");

    (app, base_dir, pool)
}

/// Builds one app rooted at a retained temporary directory.
pub(crate) async fn new_test_app() -> (App, tempfile::TempDir) {
    new_test_app_with_clients(test_app_clients()).await
}

/// Builds one app rooted at a retained temporary directory with a mocked tmux
/// boundary and app-server override.
pub(crate) async fn new_test_app_with_mock_tmux_client() -> (App, tempfile::TempDir) {
    new_test_app_with_tmux_client(Arc::new(crate::infra::tmux::MockTmuxClient::new())).await
}

/// Builds one app rooted at a retained temporary directory with an injected
/// tmux boundary and app-server override.
pub(crate) async fn new_test_app_with_tmux_client(
    tmux_client: Arc<dyn crate::infra::tmux::TmuxClient>,
) -> (App, tempfile::TempDir) {
    let clients = test_app_clients_with_mock_app_server().with_tmux_client(tmux_client);

    new_test_app_with_clients(clients).await
}

/// Builds one app with an injected tmux boundary, then intentionally drops
/// the temporary directory guard before returning.
pub(crate) async fn new_test_app_with_tmux_client_without_retained_base_dir(
    tmux_client: Arc<dyn crate::infra::tmux::TmuxClient>,
) -> App {
    let (app, _base_dir) = new_test_app_with_tmux_client(tmux_client).await;

    app
}

/// Builds one app and intentionally drops the temporary directory guard before
/// returning, matching tests that only need in-memory state.
pub(crate) async fn new_test_app_without_retained_base_dir() -> App {
    let (app, _base_dir) = new_test_app().await;

    app
}

/// Waits for the startup version-check report of a test app, applying it and
/// every runtime event that arrives before it.
///
/// Test apps start a background version check whose report races any loop
/// signal a test queues; awaiting it first leaves the test's own signals as
/// the only ready ones.
///
/// # Panics
///
/// Panics when the report does not arrive within five seconds.
pub(crate) async fn settle_startup_version_check(app: &mut App) {
    let wait = async {
        loop {
            let event = app.next_runtime_event().await;
            let is_version_report = matches!(
                &event,
                AppRuntimeEvent::App(app_event)
                    if matches!(**app_event, AppEvent::VersionAvailabilityUpdated { .. })
            );
            app.apply_runtime_event(event).await;
            if is_version_report {
                break;
            }
        }
    };

    tokio::time::timeout(Duration::from_secs(5), wait)
        .await
        .expect("the startup version check should report");
}

/// Copies a minimal committed git repository into `path` for retained-tempdir
/// app fixtures.
///
/// Test runners such as `cargo-nextest` start one process per test, so the
/// repository is built once into a shared temporary directory and copied,
/// avoiding six git subprocesses per fixture.
pub(crate) fn setup_test_git_repo(path: &Path) {
    let (template, _staging) = shared_git_repo_template();
    copy_directory(&template, path);
}

/// Returns the shared committed repository, publishing it atomically so
/// concurrent test processes see either no template or a complete one.
fn shared_git_repo_template() -> (PathBuf, Option<tempfile::TempDir>) {
    let template = std::env::temp_dir().join(format!(
        "agentty-test-git-template-v{GIT_REPO_TEMPLATE_REVISION}"
    ));
    git_repo_template_at(template)
}

/// Retains an owned fallback when an incomplete cache prevents publication.
fn git_repo_template_at(template: PathBuf) -> (PathBuf, Option<tempfile::TempDir>) {
    if template.join(".git").join("HEAD").is_file() {
        return (template, None);
    }
    let staging = tempfile::Builder::new()
        .prefix("agentty-test-git-template-")
        .tempdir_in(std::env::temp_dir())
        .expect("failed to create git template staging dir");
    build_git_repo(staging.path());
    if std::fs::rename(staging.path(), &template).is_ok()
        || template.join(".git").join("HEAD").is_file()
    {
        return (template, None);
    }

    // An occupied, incomplete cache must not replace the valid staging
    // repository. Its TempDir stays alive through the copy and then cleans up.
    (staging.path().to_path_buf(), Some(staging))
}

/// Revision of the shared repository layout; bump it when
/// `build_git_repo` changes so stale templates are not reused.
const GIT_REPO_TEMPLATE_REVISION: u32 = 1;

/// Recursively copies a fixture directory tree.
fn copy_directory(source: &Path, destination: &Path) {
    std::fs::create_dir_all(destination).expect("failed to create fixture dir");
    for entry in std::fs::read_dir(source).expect("failed to read fixture dir") {
        let entry = entry.expect("failed to read fixture entry");
        let target = destination.join(entry.file_name());
        if entry
            .file_type()
            .expect("failed to read fixture type")
            .is_dir()
        {
            copy_directory(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("failed to copy fixture file");
        }
    }
}

/// Initializes a minimal committed git repository.
///
/// Every git invocation is checked for success because a silently failing
/// setup command leaves a commit-less repository behind. Host git settings
/// such as `commit.gpgsign`, `core.hooksPath`, or `init.templateDir` can break
/// the initial commit, and an unchecked failure only resurfaces much later as
/// an opaque session-creation panic inside an unrelated test.
fn build_git_repo(path: &Path) {
    run_fixture_git_command(path, &["init"]);
    run_fixture_git_command(path, &["config", "user.name", "Test"]);
    run_fixture_git_command(path, &["config", "user.email", "test@test.com"]);

    std::fs::write(path.join("README.md"), "test").expect("write failed");

    run_fixture_git_command(path, &["add", "."]);
    run_fixture_git_command(path, &["commit", "-m", "Initial commit"]);
    run_fixture_git_command(path, &["branch", "-M", "main"]);
}

/// Runs one git command inside a fixture repository and panics with the
/// captured stderr when the command cannot spawn or exits non-zero.
///
/// Both panic messages are formatted before they are needed so the success
/// path executes every line in this helper.
fn run_fixture_git_command(path: &Path, args: &[&str]) {
    let command_label = format!("git {}", args.join(" "));
    let spawn_failure = format!("failed to run `{command_label}`");
    let output = Command::new("git")
        .args(args)
        .current_dir(path)
        .output()
        .expect(&spawn_failure);
    let exit_failure = format!(
        "`{command_label}` failed with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    assert!(output.status.success(), "{exit_failure}");
}

/// Builds one git-backed app rooted at a retained temporary directory using
/// the given clients.
pub(crate) async fn new_git_test_app_with_clients(
    clients: app::test_support::AppClients,
) -> (App, tempfile::TempDir) {
    let (app, base_dir, _pool) = new_git_test_app_with_clients_and_pool(clients).await;

    (app, base_dir)
}

/// Builds one git-backed app and exposes its shared database pool for tests
/// that need to inject a persistence failure after app construction.
pub(crate) async fn new_git_test_app_with_pool() -> (App, tempfile::TempDir, sqlx::SqlitePool) {
    new_git_test_app_with_clients_and_pool(test_app_clients()).await
}

/// Builds one git-backed app plus its shared database pool using the given
/// clients.
async fn new_git_test_app_with_clients_and_pool(
    clients: app::test_support::AppClients,
) -> (App, tempfile::TempDir, sqlx::SqlitePool) {
    let base_dir = tempfile::tempdir().expect("failed to create temp dir");
    let base_path = base_dir.path().to_path_buf();
    setup_test_git_repo(base_dir.path());
    let database = Database::in_memory()
        .await
        .expect("failed to open in-memory db");
    let pool = database.pool().clone();
    let app = App::new_with_clients(
        base_path.clone(),
        base_path,
        Some("main".to_string()),
        database,
        clients,
    )
    .await
    .expect("failed to build app");

    (app, base_dir, pool)
}

/// Drives foreground reducers until all tracked workspace setup has completed.
pub(crate) async fn finish_session_creation_tasks(app: &mut App) {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while !app.pending_session_creations.is_empty() {
            let event = app
                .next_app_event()
                .await
                .expect("workspace completion event");
            app.apply_app_events(event).await;
        }
    })
    .await
    .expect("workspace setup should complete");
}

/// Builds one git-backed app rooted at a retained temporary directory.
pub(crate) async fn new_git_test_app() -> (App, tempfile::TempDir) {
    new_git_test_app_with_clients(test_app_clients()).await
}

/// Builds one git-backed app like [`new_git_test_app`] whose repository has
/// an `origin` the project confirmed, so a sync of its branch goes ahead
/// without asking; see [`confirm_test_origin`].
pub(crate) async fn new_git_test_app_with_confirmed_origin() -> (App, tempfile::TempDir) {
    let (app, base_dir) = new_git_test_app().await;
    confirm_test_origin(&app, base_dir.path(), app.active_project_id()).await;

    (app, base_dir)
}

/// Makes an empty bare repository inside the `.git` directory of the
/// repository at `folder` the `origin` of that repository, the checkout of
/// the project `project_id`, and the remote that project confirmed, so a
/// sync or fetch of its branch goes ahead without asking and reaches nothing
/// beyond the machine.
pub(crate) async fn confirm_test_origin(app: &App, folder: &Path, project_id: i64) {
    let origin = folder.join(".git").join("agentty-test-origin.git");
    let address = origin.to_string_lossy().into_owned();
    run_fixture_git_command(folder, &["init", "--bare", "--quiet", &address]);
    run_fixture_git_command(folder, &["remote", "add", "origin", &address]);
    assert!(
        app.services
            .db()
            .projects()
            .replace_project_remote(
                project_id,
                None,
                &crate::infra::db::SessionRemote {
                    fetch_url: address.clone(),
                    push_urls: vec![address],
                },
                1_700_000_000,
            )
            .await
            .expect("confirmed remote")
    );
}

/// Builds one git-backed app rooted at a retained temporary directory with a
/// mocked tmux boundary and app-server override.
pub(crate) async fn new_git_test_app_with_mock_tmux_client() -> (App, tempfile::TempDir) {
    new_git_test_app_with_tmux_client(Arc::new(crate::infra::tmux::MockTmuxClient::new())).await
}

/// Builds one git-backed app rooted at a retained temporary directory with an
/// injected tmux boundary and app-server override.
pub(crate) async fn new_git_test_app_with_tmux_client(
    tmux_client: Arc<dyn crate::infra::tmux::TmuxClient>,
) -> (App, tempfile::TempDir) {
    let clients = test_app_clients_with_mock_app_server().with_tmux_client(tmux_client);

    new_git_test_app_with_clients(clients).await
}

/// Builds a session manager fixture with the provided sessions and handles.
pub(crate) fn session_manager_with_handles(
    sessions: Vec<Session>,
    handles: std::collections::HashMap<SessionId, SessionHandles>,
) -> SessionManager {
    SessionManager::new(
        app::session::SessionDefaults {
            model: AgentKind::Antigravity.default_model(),
        },
        Arc::new(git::MockGitClient::new()),
        SessionState::new(
            handles,
            1,
            sessions,
            SelectionState::default(),
            Arc::new(FixedClock::unix_epoch()),
            0,
            0,
        ),
        Vec::new(),
    )
}

/// Builds a session manager fixture with the provided sessions and no runtime
/// handles.
pub(crate) fn session_manager_with_sessions(sessions: Vec<Session>) -> SessionManager {
    session_manager_with_handles(sessions, std::collections::HashMap::new())
}

/// Sets a session status in both the session snapshot and its live handles,
/// when either exists.
pub(crate) fn set_session_status_for_test(app: &mut App, session_id: &str, status: Status) {
    if let Some(session) = app
        .sessions
        .sessions_mut()
        .iter_mut()
        .find(|session| session.id == session_id)
    {
        session.status = status;
    }

    if let Some(handles) = app.sessions.session_handles().get(session_id)
        && let Ok(mut current_status) = handles.status.lock()
    {
        *current_status = status;
    }
}

/// Returns the first rendered cell for a contiguous text match in a test
/// buffer.
pub(crate) fn rendered_text_start_cell<'a>(buffer: &'a Buffer, needle: &str) -> Option<&'a Cell> {
    rendered_text_start_cells(buffer, needle).into_iter().next()
}

/// Returns rendered start cells for every contiguous text match in a test
/// buffer.
pub(crate) fn rendered_text_start_cells<'a>(buffer: &'a Buffer, needle: &str) -> Vec<&'a Cell> {
    let width = usize::from(buffer.area.width.max(1));
    let needle_symbols = needle.chars().map(|character| character.to_string());
    let needle_symbols = needle_symbols.collect::<Vec<_>>();
    let content = buffer.content();
    let mut cells = Vec::new();

    for row_start in (0..content.len()).step_by(width) {
        let row_end = row_start + width.min(content.len().saturating_sub(row_start));
        let row = &content[row_start..row_end];

        for (index, window) in row.windows(needle_symbols.len()).enumerate() {
            let window_matches = window
                .iter()
                .zip(&needle_symbols)
                .all(|(cell, symbol)| cell.symbol() == symbol);

            if window_matches {
                cells.push(&row[index]);
            }
        }
    }

    cells
}

#[cfg(test)]
#[path = "test_support_assertion_test.rs"]
mod tests;
