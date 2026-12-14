//! Crate-wide fixtures for source tests: entropy, device store, and session
//! backend doubles, server state builders, loopback listeners, and TLS
//! settings.

use std::collections::BTreeSet;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ag_session::{
    AgentModel, AnswerQuestionsRequest, CreateSessionMode, CreateSessionRequest,
    DurableMessageRequest, GenerateGraphProposalRequest, HostContext, HostProject,
    HostProjectStatus, HostProjectSync, HostProjectSyncPhase, HostSessionMode, MessageImage,
    QuestionItem, ReasoningLevel, ResponseStyle, ReviewRequest, ReviewRequestMerge,
    ReviewRequestMergeOutcome, Session, SessionBackend, SessionDiffFile, SessionDocument,
    SessionError, SessionFileEntry, SessionGraphActionRequest, SessionGraphs, SessionGraphsRequest,
    SessionId, SessionMessage, SessionMessageKind, SessionOperation, SessionService,
    SessionSettings, SessionSettingsChange, SessionStatus, SessionSummary, SpeedMode,
};
use async_trait::async_trait;
use rustls::crypto::aws_lc_rs;
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{ClientConfig, ConfigBuilder, RootCertStore, ServerConfig, WantsVerifier};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;

use crate::device::{DeviceStore, DeviceStoreError, NewRemoteDevice, RemoteDevice};
use crate::entropy::Entropy;
use crate::server::{RemoteHost, ServerState};

/// Entropy that always fails.
pub(crate) struct FailingEntropy;

impl Entropy for FailingEntropy {
    fn fill(&self, _bytes: &mut [u8]) -> bool {
        false
    }
}

/// Entropy that replays `bytes` cyclically.
pub(crate) struct ReplayEntropy {
    bytes: Vec<u8>,
    position: Mutex<usize>,
}

impl ReplayEntropy {
    /// Creates entropy that yields `bytes` in order, then repeats them.
    pub(crate) fn new(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            position: Mutex::new(0),
        }
    }
}

impl Entropy for ReplayEntropy {
    fn fill(&self, bytes: &mut [u8]) -> bool {
        let mut position = self.position.lock().expect("entropy position lock");
        for byte in bytes {
            *byte = self.bytes[*position % self.bytes.len()];
            *position += 1;
        }

        true
    }
}

/// Device store operation names that [`MemoryDeviceStore`] can fail.
pub(crate) const FIND: &str = "find";
pub(crate) const INSERT: &str = "insert";
pub(crate) const TOUCH: &str = "touch";

/// In-memory device store with injectable failures.
#[derive(Default)]
pub(crate) struct MemoryDeviceStore {
    devices: Mutex<Vec<(RemoteDevice, String)>>,
    failing: BTreeSet<&'static str>,
    touched: Mutex<Vec<String>>,
}

impl MemoryDeviceStore {
    /// Creates a store whose named operations fail.
    pub(crate) fn failing(operations: &[&'static str]) -> Self {
        Self {
            failing: operations.iter().copied().collect(),
            ..Self::default()
        }
    }

    /// Stores one device whose credential digest is `token_hash`.
    pub(crate) fn with_device(self, device_id: &str, token_hash: &str) -> Self {
        self.devices.lock().expect("devices lock").push((
            RemoteDevice {
                created_at: 1,
                id: device_id.to_string(),
                last_seen_at: None,
                name: format!("{device_id} name"),
            },
            token_hash.to_string(),
        ));

        self
    }

    /// Returns the stored device identifiers, names, and credential digests.
    pub(crate) fn stored(&self) -> Vec<(String, String, String)> {
        self.devices
            .lock()
            .expect("devices lock")
            .iter()
            .map(|(device, hash)| (device.id.clone(), device.name.clone(), hash.clone()))
            .collect()
    }

    /// Returns the devices touched so far.
    pub(crate) fn touched(&self) -> Vec<String> {
        self.touched.lock().expect("touched lock").clone()
    }

    fn check(&self, operation: &str) -> Result<(), DeviceStoreError> {
        if self.failing.contains(operation) {
            return Err(DeviceStoreError(format!("{operation} failed")));
        }

        Ok(())
    }
}

#[async_trait]
impl DeviceStore for MemoryDeviceStore {
    async fn list_devices(&self) -> Result<Vec<RemoteDevice>, DeviceStoreError> {
        Ok(self
            .devices
            .lock()
            .expect("devices lock")
            .iter()
            .map(|(device, _)| device.clone())
            .collect())
    }

    async fn find_device_by_token_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<RemoteDevice>, DeviceStoreError> {
        self.check(FIND)?;

        Ok(self
            .devices
            .lock()
            .expect("devices lock")
            .iter()
            .find(|(_, hash)| hash == token_hash)
            .map(|(device, _)| device.clone()))
    }

    async fn insert_device(&self, device: NewRemoteDevice) -> Result<(), DeviceStoreError> {
        self.check(INSERT)?;
        self.devices.lock().expect("devices lock").push((
            RemoteDevice {
                created_at: 1,
                id: device.id,
                last_seen_at: None,
                name: device.name,
            },
            device.token_hash,
        ));

        Ok(())
    }

    async fn touch_device(&self, device_id: &str) -> Result<(), DeviceStoreError> {
        self.check(TOUCH)?;
        self.touched
            .lock()
            .expect("touched lock")
            .push(device_id.to_string());

        Ok(())
    }

    async fn delete_device(&self, device_id: &str) -> Result<(), DeviceStoreError> {
        self.devices
            .lock()
            .expect("devices lock")
            .retain(|(device, _)| device.id != device_id);

        Ok(())
    }
}

/// Session backend that records calls and answers every operation alike.
#[derive(Default)]
pub(crate) struct RecordingBackend {
    calls: Mutex<Vec<String>>,
    diff_files: Option<Vec<SessionDiffFile>>,
    document: SessionDocument,
    graphs: Option<SessionGraphs>,
    is_failing: bool,
    is_serving_everything: bool,
    session_files: Option<Vec<SessionFileEntry>>,
    supported: Vec<SessionOperation>,
}

impl RecordingBackend {
    /// Creates a backend that serves graph reads and reports `graphs` for
    /// every session.
    pub(crate) fn with_graphs(graphs: SessionGraphs) -> Self {
        Self {
            graphs: Some(graphs),
            supported: vec![SessionOperation::Graphs],
            ..Self::default()
        }
    }

    /// Creates a backend that serves document reads and reports `document`
    /// as the notes document of every session.
    pub(crate) fn with_document(document: SessionDocument) -> Self {
        Self {
            document,
            supported: vec![SessionOperation::SessionDocument],
            ..Self::default()
        }
    }

    /// Creates a backend that serves diffs and reports `files` as the
    /// changes of every session, or `None` as a session it has not loaded.
    pub(crate) fn with_diff(files: Option<Vec<SessionDiffFile>>) -> Self {
        Self {
            diff_files: files,
            supported: vec![SessionOperation::SessionDiff],
            ..Self::default()
        }
    }

    /// Creates a backend that serves file listings and reports `entries` as
    /// the worktree of every session, or `None` as a session it has not
    /// loaded.
    pub(crate) fn with_files(entries: Option<Vec<SessionFileEntry>>) -> Self {
        Self {
            session_files: entries,
            supported: vec![SessionOperation::SessionFiles],
            ..Self::default()
        }
    }

    /// Creates a backend that serves project file listings and reports
    /// `entries` as the active project's checkout.
    pub(crate) fn with_project_files(entries: Vec<SessionFileEntry>) -> Self {
        Self {
            session_files: Some(entries),
            supported: vec![SessionOperation::ProjectFiles],
            ..Self::default()
        }
    }

    /// Returns this backend serving `operations` too.
    pub(crate) fn and_supporting(mut self, operations: &[SessionOperation]) -> Self {
        self.supported.extend_from_slice(operations);

        self
    }

    /// Creates a backend that serves the optional `operations`.
    pub(crate) fn supporting(operations: &[SessionOperation]) -> Self {
        Self {
            supported: operations.to_vec(),
            ..Self::default()
        }
    }

    /// Creates a backend that serves every optional operation, including
    /// ones added after this fixture was written.
    pub(crate) fn serving_everything() -> Self {
        Self {
            is_serving_everything: true,
            ..Self::default()
        }
    }

    /// Creates a backend whose every operation fails.
    pub(crate) fn failing() -> Self {
        Self {
            is_failing: true,
            ..Self::default()
        }
    }

    /// Returns the recorded calls.
    pub(crate) fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("calls lock").clone()
    }

    fn record<Value>(&self, call: String, value: Value) -> Result<Value, SessionError> {
        self.calls.lock().expect("calls lock").push(call);
        if self.is_failing {
            return Err(SessionError::Operation("backend failed".to_string()));
        }

        Ok(value)
    }
}

#[async_trait]
impl SessionBackend for RecordingBackend {
    fn supports(&self, operation: SessionOperation) -> bool {
        self.is_serving_everything || self.supported.contains(&operation)
    }

    async fn create_session(
        &self,
        request: CreateSessionRequest,
    ) -> Result<SessionId, SessionError> {
        self.record(
            format!("create:{:?}:{}", request.mode, request.project_id),
            SessionId::from("created"),
        )
    }

    // Lists project `1`, `agentty`, which is active, and project `2`.
    async fn list_projects(&self) -> Result<Vec<HostProject>, SessionError> {
        self.record(
            "projects".to_string(),
            vec![
                HostProject {
                    active_session_count: 2,
                    id: 1,
                    is_active: true,
                    name: "agentty".to_string(),
                },
                HostProject {
                    active_session_count: 0,
                    id: 2,
                    is_active: false,
                    name: "website".to_string(),
                },
            ],
        )
    }

    async fn host_context(&self) -> Result<HostContext, SessionError> {
        self.record("host".to_string(), host_fixture())
    }

    async fn project_status(&self) -> Result<HostProjectStatus, SessionError> {
        self.record("project".to_string(), project_status_fixture())
    }

    async fn sync_project(&self) -> Result<(), SessionError> {
        self.record("sync_project".to_string(), ())
    }

    async fn get_session(&self, session_id: &SessionId) -> Result<Option<Session>, SessionError> {
        let session = (session_id.as_str() != "missing").then(|| session_fixture(session_id));

        self.record(format!("get:{session_id}"), session)
    }

    async fn get_session_diff(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<Vec<SessionDiffFile>>, SessionError> {
        self.record(format!("diff:{session_id}"), self.diff_files.clone())
    }

    async fn get_session_document(
        &self,
        session_id: &SessionId,
    ) -> Result<SessionDocument, SessionError> {
        self.record(format!("document:{session_id}"), self.document.clone())
    }

    async fn list_session_files(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<Vec<SessionFileEntry>>, SessionError> {
        self.record(format!("files:{session_id}"), self.session_files.clone())
    }

    async fn session_graphs(
        &self,
        request: SessionGraphsRequest,
    ) -> Result<SessionGraphs, SessionError> {
        let call = format!(
            "graphs:{}:{}:{}",
            request.session_id,
            request.graph_id.as_deref().unwrap_or("-"),
            request.node_id.as_deref().unwrap_or("-")
        );
        let graphs = self.record(call, self.graphs.clone())?;

        graphs.ok_or(SessionError::NotFound)
    }

    // Records the action as
    // `graph_action:<session>:<graph>:<snapshot>:<action>`.
    async fn act_on_session_graph(
        &self,
        request: SessionGraphActionRequest,
    ) -> Result<(), SessionError> {
        let call = format!(
            "graph_action:{}:{}:{}:{:?}",
            request.session_id, request.graph_id, request.snapshot, request.action
        );

        self.record(call, ())
    }

    async fn list_project_files(&self) -> Result<Vec<SessionFileEntry>, SessionError> {
        self.record(
            "project_files".to_string(),
            self.session_files.clone().unwrap_or_default(),
        )
    }

    async fn list_sessions(&self) -> Result<Vec<SessionSummary>, SessionError> {
        self.record(
            "list".to_string(),
            vec![SessionSummary {
                id: SessionId::from("session-1"),
                status: SessionStatus::InProgress,
                title: Some("Build it".to_string()),
                updated_at: 20,
            }],
        )
    }

    async fn send_message(
        &self,
        session_id: &SessionId,
        message: String,
    ) -> Result<(), SessionError> {
        self.record(format!("send:{session_id}:{message}"), ())
    }

    // Records the request as `send:<session>:<message>:<extensions>`.
    async fn send_message_with_images(
        &self,
        session_id: &SessionId,
        message: String,
        images: Vec<MessageImage>,
    ) -> Result<(), SessionError> {
        let extensions: Vec<&str> = images
            .iter()
            .map(|image| image.format().extension())
            .collect();

        self.record(
            format!("send:{session_id}:{message}:{}", extensions.join(",")),
            (),
        )
    }

    // Records the request as `graph_proposal:<session>:<id>:<task>`.
    async fn generate_graph_proposal(
        &self,
        request: GenerateGraphProposalRequest,
    ) -> Result<(), SessionError> {
        let call = format!(
            "graph_proposal:{}:{}:{}",
            request.session_id, request.id, request.request.text
        );

        self.record(call, ())
    }

    async fn submit_durable_message(
        &self,
        session_id: &SessionId,
        _request: DurableMessageRequest,
    ) -> Result<(), SessionError> {
        self.record(format!("durable:{session_id}"), ())
    }

    async fn answer_questions(
        &self,
        session_id: &SessionId,
        request: AnswerQuestionsRequest,
    ) -> Result<(), SessionError> {
        let answers: Vec<String> = request
            .answers
            .iter()
            .map(|answer| format!("{}={}", answer.question, answer.answer))
            .collect();

        // Answers for graph work end with `@` and the work's key.
        let target = request
            .graph_question_target
            .map_or_default(|target| format!("@{target}"));

        self.record(
            format!(
                "answer:{session_id}:{}:{}{target}",
                answers.join(","),
                request.attachments.len()
            ),
            (),
        )
    }

    async fn cancel_session(&self, session_id: &SessionId) -> Result<(), SessionError> {
        self.record(format!("cancel:{session_id}"), ())
    }

    async fn stop_turn(&self, session_id: &SessionId) -> Result<(), SessionError> {
        self.record(format!("stop:{session_id}"), ())
    }

    async fn rebase_session(&self, session_id: &SessionId) -> Result<(), SessionError> {
        self.record(format!("sync:{session_id}"), ())
    }

    async fn update_session_settings(
        &self,
        session_id: &SessionId,
        change: SessionSettingsChange,
    ) -> Result<(), SessionError> {
        let agent = change
            .agent
            .map_or_else(|| "-".to_string(), |agent| agent.to_string());
        let model = change.model.map_or("-", AgentModel::as_str);
        let reasoning = change.reasoning_level.map_or("-", ReasoningLevel::as_str);
        let style = change.response_style.map_or("-", ResponseStyle::as_str);
        let speed = change.speed_mode.map_or("-", SpeedMode::as_str);

        self.record(
            format!("settings:{session_id}:{agent}:{model}:{reasoning}:{style}:{speed}"),
            (),
        )
    }

    async fn merge_session(&self, session_id: &SessionId) -> Result<(), SessionError> {
        self.record(format!("merge:{session_id}"), ())
    }

    // A bypass merges as commit `7a1c0de`; a merge without one is refused.
    async fn merge_review_request(
        &self,
        session_id: &SessionId,
        bypass: bool,
    ) -> Result<ReviewRequestMerge, SessionError> {
        let outcome = if bypass {
            ReviewRequestMergeOutcome::Merged {
                merge_commit: Some("7a1c0de".to_string()),
            }
        } else {
            ReviewRequestMergeOutcome::Refused {
                reason: "Pull request #7 is no longer ready to merge (Checks pending)".to_string(),
            }
        };

        self.record(
            format!("merge_review_request:{session_id}:{bypass}"),
            ReviewRequestMerge {
                outcome,
                review_request: None,
            },
        )
    }

    async fn create_review_request(
        &self,
        session_id: &SessionId,
    ) -> Result<ReviewRequest, SessionError> {
        self.calls
            .lock()
            .expect("calls lock")
            .push(format!("review:{session_id}"));

        Err(SessionError::Operation("unsupported".to_string()))
    }
}

/// Describes project `1` on `main`, which serves regular sessions and
/// drafts but not the harness.
pub(crate) fn host_fixture() -> HostContext {
    HostContext {
        base_branch: "main".to_string(),
        default_model: ag_session::test_support::CODEX_MODEL,
        models: vec![ag_session::test_support::codex_selection()],
        project_id: 1,
        project_name: "agentty".to_string(),
        session_modes: vec![
            HostSessionMode {
                agent: ag_session::test_support::codex_selection(),
                mode: CreateSessionMode::Regular,
                reasoning_level: ReasoningLevel::High,
                response_style: ResponseStyle::Balanced,
                speed_mode: SpeedMode::Fast,
            },
            HostSessionMode {
                agent: ag_session::test_support::codex_selection(),
                mode: CreateSessionMode::Draft,
                reasoning_level: ReasoningLevel::High,
                response_style: ResponseStyle::Balanced,
                speed_mode: SpeedMode::Fast,
            },
        ],
    }
}

/// Describes project `agentty` on `main`, one commit ahead of and two
/// behind its upstream, while a sync resolves three conflicted files.
pub(crate) fn project_status_fixture() -> HostProjectStatus {
    HostProjectStatus {
        ahead_behind: Some((1, 2)),
        branch: Some("main".to_string()),
        project_name: "agentty".to_string(),
        sync: Some(HostProjectSync {
            branch: "main".to_string(),
            phase: HostProjectSyncPhase::ResolvingConflicts {
                conflicted_file_count: 3,
            },
        }),
    }
}

/// Builds a session with every transcript message kind, one question, and
/// one queued message and action.
pub(crate) fn session_fixture(session_id: &SessionId) -> Session {
    Session {
        created_at: 10,
        draft_prompt: None,
        focused_review: None,
        graph: None,
        graph_question_target: None,
        id: session_id.clone(),
        messages: vec![
            SessionMessage::new(0, SessionMessageKind::UserPrompt, "build it"),
            SessionMessage::new(1, SessionMessageKind::AgentPrompt, "hidden context"),
            SessionMessage::new(2, SessionMessageKind::ActivitySummary, "ran tests"),
            SessionMessage::new(3, SessionMessageKind::AssistantAnswer, "done"),
            SessionMessage::new(4, SessionMessageKind::WorkflowNotice, "committed"),
        ],
        progress: None,
        published_upstream_ref: None,
        questions: vec![QuestionItem {
            options: vec!["main".to_string(), "develop".to_string()],
            text: "Which branch?".to_string(),
        }],
        queued_actions: vec!["sync after this turn".to_string()],
        queued_messages: vec!["next".to_string()],
        review_request: None,
        settings: SessionSettings {
            agent: ag_session::test_support::codex_selection(),
            base_branch: "main".to_string(),
            is_draft: false,
            project_id: 7,
            reasoning_level: ReasoningLevel::High,
            response_style: ResponseStyle::Balanced,
            speed_mode: SpeedMode::Normal,
        },
        status: SessionStatus::Question,
        title: Some("Build it".to_string()),
        updated_at: 20,
    }
}

/// Server state wired to the given doubles, with revision `7`.
pub(crate) struct StateFixture {
    pub(crate) backend: Arc<RecordingBackend>,
    pub(crate) devices: Arc<MemoryDeviceStore>,
    pub(crate) revisions_tx: watch::Sender<u64>,
    pub(crate) state: Arc<ServerState>,
}

impl StateFixture {
    /// Builds state over `devices`, `backend`, and `entropy`.
    pub(crate) fn new(
        devices: MemoryDeviceStore,
        backend: RecordingBackend,
        entropy: Arc<dyn Entropy>,
    ) -> Self {
        let backend = Arc::new(backend);
        let devices = Arc::new(devices);
        let (revisions_tx, revisions_rx) = watch::channel(7);
        let shutdown_rx = watch::Sender::new(false).subscribe();
        let state = Arc::new(ServerState::new(
            RemoteHost {
                devices: Arc::clone(&devices) as Arc<dyn DeviceStore>,
                revisions: revisions_rx,
                sessions: SessionService::new(Arc::clone(&backend) as Arc<dyn SessionBackend>),
            },
            entropy,
            shutdown_rx,
        ));

        Self {
            backend,
            devices,
            revisions_tx,
            state,
        }
    }

    /// Builds state over `devices` with a succeeding backend that serves no
    /// optional operation, and entropy that yields zeros.
    pub(crate) fn with_devices(devices: MemoryDeviceStore) -> Self {
        Self::new(
            devices,
            RecordingBackend::default(),
            Arc::new(ReplayEntropy::new(vec![0])),
        )
    }

    /// Builds state over `devices` with a succeeding backend that serves the
    /// optional `operations`, and entropy that yields zeros.
    pub(crate) fn supporting(devices: MemoryDeviceStore, operations: &[SessionOperation]) -> Self {
        Self::new(
            devices,
            RecordingBackend::supporting(operations),
            Arc::new(ReplayEntropy::new(vec![0])),
        )
    }
}

/// First byte of every TLS handshake record, such as a `ClientHello`.
pub(crate) const TLS_HANDSHAKE_RECORD: u8 = 0x16;

/// Longest real wait for a loopback peer to connect or answer before a
/// test fails. Passing tests never wait for it.
pub(crate) const LOOPBACK_GUARD: Duration = Duration::from_secs(5);

/// Binds a listener on a free loopback port and returns it with its
/// address.
pub(crate) async fn loopback_listener() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("listener should bind");
    let address = listener
        .local_addr()
        .expect("listener should have an address");

    (listener, address)
}

/// Names the [`TlsFixture`] certificate is valid for.
pub(crate) const TLS_FIXTURE_NAMES: [&str; 2] = ["relay.example", "127.0.0.1"];

/// Client TLS settings that trust no certificate, for dials whose TLS
/// handshake a test stalls or refuses. Skips the slow system trust store.
pub(crate) fn untrusting_tls_config() -> Arc<ClientConfig> {
    Arc::new(
        client_config_builder()
            .with_root_certificates(RootCertStore::empty())
            .with_no_client_auth(),
    )
}

/// Matching TLS settings for a loopback server and its clients, around a
/// self-signed certificate for [`TLS_FIXTURE_NAMES`] generated per fixture.
pub(crate) struct TlsFixture {
    /// Server that presents the fixture certificate.
    pub(crate) acceptor: TlsAcceptor,
    /// Client settings that trust only the fixture certificate.
    pub(crate) client: Arc<ClientConfig>,
}

impl TlsFixture {
    /// Generates a certificate and builds both sides' settings.
    pub(crate) fn new() -> Self {
        let certified = rcgen::generate_simple_self_signed(TLS_FIXTURE_NAMES.map(String::from))
            .expect("certificate should generate");
        let certificate = certified.cert.der().clone();
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            certified.signing_key.serialize_der(),
        ));
        let mut roots = RootCertStore::empty();
        roots
            .add(certificate.clone())
            .expect("certificate should be a valid root");
        let server = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("aws-lc-rs should support the default protocol versions")
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key)
            .expect("certificate and key should match");

        Self {
            acceptor: TlsAcceptor::from(Arc::new(server)),
            client: Arc::new(
                client_config_builder()
                    .with_root_certificates(roots)
                    .with_no_client_auth(),
            ),
        }
    }
}

/// Client settings builder on the `aws-lc-rs` provider, which the crate's TLS
/// settings use.
fn client_config_builder() -> ConfigBuilder<ClientConfig, WantsVerifier> {
    ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("aws-lc-rs should support the default protocol versions")
}
