//! Public contract coverage for in-process `ag-harness` session turns and
//! utility runs against a scripted Chat Completions provider.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::num::NonZeroU64;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ag_agent::{
    HarnessCostCap, NativeHarnessConfig, RealOneShotClient, create_agent_channel,
    instruction_bootstrap_key,
};
use ag_contracts::{
    ActivityFailure, ActivityKind, ActivityStatus, AgentChannel, AgentDefinitionPrompt, AgentError,
    AgentRequestKind, BaseCommit, ContextCompaction, CostBasis, CostEstimate, Delegation,
    ExecutionPolicy, HostCacheSharing, LiveTranscript, McpPolicy, OneShotClient, OneShotRequest,
    OutputEvent, OutputKind, PermissionMode, PricedCost, ProviderCallBudget, ReasoningLevel,
    ResponseStyle, SandboxEscapes, SpeedMode, TaskMilestone, ToolEnvironment, TurnContinuation,
    TurnEvent, TurnNotice, TurnRequest,
};
use ag_harness::bash::Enforcement;
use ag_harness::provider::ModelProvider;
use ag_harness::store::SQLITE_BUSY_TIMEOUT;
use ag_harness::tool::ToolDefinition;
use ag_harness::{Cost, Usage};
use ag_protocol::{TurnPrompt, TurnPromptAttachment};
use ag_session::AgentKind;
use ag_telemetry::{KeyValue, Span};
use opentelemetry::global;
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider, SpanData};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const CLAUDE_MODEL: &str = "claude-opus-5-5";
const MUSE_MODEL: &str = "muse-spark-1.3";
const QWEN_MODEL: &str = "qwen-plus";
/// Locally served model whose declared 128,000-token window is far smaller
/// than the cataloged models' windows.
const FALLBACK_BUDGET_MODEL: &str = "openai-compatible/budget-model";
/// Name the local server serves [`FALLBACK_BUDGET_MODEL`] under.
const FALLBACK_BUDGET_SERVED_NAME: &str = "budget-model";
/// Heading present only in a full instruction bootstrap.
const FULL_CONTRACT: &str = "Structured response protocol:";
/// Heading present only in a compact refresh reminder.
const REFRESH_REMINDER: &str = "Protocol refresh reminder:";

/// Returns provider credentials pointing every provider at `server`.
fn environment(server: &MockServer) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("DASHSCOPE_API_KEY".to_string(), "qwen-key".to_string()),
        ("DASHSCOPE_BASE_URL".to_string(), server.uri()),
        ("HOME".to_string(), "/tmp".to_string()),
        ("MODEL_API_BASE_URL".to_string(), server.uri()),
        ("MODEL_API_KEY".to_string(), "muse-key".to_string()),
        ("OPENAI_COMPATIBLE_BASE_URL".to_string(), server.uri()),
        (
            "OPENAI_COMPATIBLE_CONTEXT_WINDOW".to_string(),
            "128000".to_string(),
        ),
        (
            "PATH".to_string(),
            std::env::var("PATH").unwrap_or_default(),
        ),
    ])
}

/// Builds a harness configuration over a fixed environment snapshot whose
/// API keys are imported into a key file under `data_root`, so tests never
/// share stored keys.
fn config(data_root: &Path, mut environment: BTreeMap<String, String>) -> NativeHarnessConfig {
    environment
        .entry("AGENTTY_ROOT".to_string())
        .or_insert_with(|| data_root.to_string_lossy().into_owned());

    NativeHarnessConfig::with_environment(data_root.to_path_buf(), move || environment.clone())
}

/// Builds a session turn request for `folder`.
fn turn_request(folder: &Path, model: &str, prompt: &str) -> TurnRequest {
    TurnRequest {
        base_commit: None,
        context_compaction: ContextCompaction::Off,
        delegation: Delegation::Off,
        provider_call_budget: None,
        continuation: TurnContinuation::fresh(),
        execution_policy: ExecutionPolicy::default(),
        folder: folder.to_path_buf(),
        main_checkout_root: None,
        model: model.to_string(),
        permission_mode: PermissionMode::AutoEdit,
        agent_profile: AgentDefinitionPrompt::default(),
        prompt: TurnPrompt::from_text(prompt.to_string()),
        reasoning_level: ReasoningLevel::Low,
        request_kind: AgentRequestKind::SessionStart,
        response_style: ResponseStyle::Concise,
        session_turn_kind: ag_protocol::SessionTurnKind::Chat,
        sandbox_escapes: SandboxEscapes::Unavailable,
        host_caches: HostCacheSharing::PerSession,
        speed_mode: SpeedMode::Normal,
        sync_mcp: None,
        orchestrator_brief: None,
        task_context: None,
        task_milestone: None,
        tool_environment: ToolEnvironment::default(),
    }
}

/// Returns host continuation carrying the stored provider conversation id.
fn continuing(provider_conversation_id: Option<String>) -> TurnContinuation {
    TurnContinuation::provider(None, None, provider_conversation_id, None)
}

/// Live transcript fixture returning fixed replay text.
#[derive(Debug)]
struct LiveText(&'static str);

impl LiveTranscript for LiveText {
    fn replay_text(&self) -> Option<String> {
        Some(self.0.to_string())
    }
}

/// Builds a utility request for `folder`.
fn utility_request(folder: &Path, budget: Option<ProviderCallBudget>) -> OneShotRequest {
    OneShotRequest {
        activity_tx: None,
        attachments: Vec::new(),
        child_pid: None,
        execution_policy: ExecutionPolicy::default(),
        folder: folder.to_path_buf(),
        harness: AgentKind::Harness.to_string(),
        instruction: None,
        model: MUSE_MODEL.to_string(),
        permission_mode: PermissionMode::ReadOnly,
        prompt: "Name this session".to_string(),
        provider_call_budget: budget,
        reasoning_level: ReasoningLevel::Low,
        request_kind: AgentRequestKind::UtilityPrompt,
        speed_mode: SpeedMode::Normal,
    }
}

/// Returns a terminal structured answer with token usage.
fn answer(text: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "choices": [{
            "finish_reason": "stop",
            "message": {"content": json!({"answer": text, "questions": []}).to_string()}
        }],
        "usage": {"prompt_tokens": 30, "completion_tokens": 7, "total_tokens": 37}
    }))
}

/// Returns a terminal utility answer.
fn utility_answer(text: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "choices": [{
            "finish_reason": "stop",
            "message": {"content": json!({"answer": text}).to_string()}
        }],
        "usage": {"prompt_tokens": 30, "completion_tokens": 7, "total_tokens": 37}
    }))
}

/// Returns one native tool-call response.
fn tool_call(id: &str, name: &str, arguments: &Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "choices": [{
            "finish_reason": "tool_calls",
            "message": {
                "content": null,
                "tool_calls": [{
                    "id": id,
                    "type": "function",
                    "function": {"name": name, "arguments": arguments.to_string()}
                }]
            }
        }],
        "usage": {"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12}
    }))
}

/// Mounts one response for requests whose body contains `marker`.
async fn respond(server: &MockServer, marker: &str, response: ResponseTemplate, priority: u8) {
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains(marker))
        .respond_with(response)
        .with_priority(priority)
        .mount(server)
        .await;
}

/// Returns the bodies of every provider request received so far.
async fn request_bodies(server: &MockServer) -> Vec<String> {
    chat_requests(server)
        .await
        .iter()
        .map(|request: &Request| String::from_utf8_lossy(&request.body).into_owned())
        .collect()
}

/// Returns the chat requests `server` received, without the model-listing
/// probes a local server also answers.
async fn chat_requests(server: &MockServer) -> Vec<Request> {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|request| request.url.path().ends_with("/chat/completions"))
        .collect()
}

/// Runs one session turn and collects its streamed events.
async fn run_turn(
    channel: &Arc<dyn AgentChannel>,
    session_id: &str,
    request: TurnRequest,
) -> (Result<ag_contracts::TurnResult, String>, Vec<TurnEvent>) {
    let (events_tx, mut events_rx) = mpsc::unbounded_channel();
    let result = channel
        .run_turn(session_id.to_string(), request, events_tx)
        .await
        .map_err(|error| error.to_string());
    let mut events = Vec::new();
    while let Ok(event) = events_rx.try_recv() {
        events.push(event);
    }

    (result, events)
}

#[tokio::test]
async fn session_turn_answers_and_resumes_with_stored_history() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "Second question", answer("Second answer"), 1).await;
    respond(&server, "First question", answer("First answer"), 2).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));

    // Act
    let (first, first_events) = run_turn(
        &channel,
        "session-a",
        turn_request(worktree.path(), MUSE_MODEL, "First question"),
    )
    .await;
    let first = first.expect("first turn should succeed");
    let mut resume = turn_request(worktree.path(), MUSE_MODEL, "Second question");
    resume.request_kind = AgentRequestKind::SessionResume;
    resume.continuation = continuing(first.provider_conversation_id.clone());
    let (second, _) = run_turn(&channel, "session-a", resume).await;

    // Assert
    assert_eq!(first.assistant_message.answer, "First answer");
    assert_eq!(
        (first.usage.input_tokens(), first.usage.output_tokens()),
        (30, 7)
    );
    assert_eq!(
        first_events
            .iter()
            .filter(
                |event| matches!(event, TurnEvent::UsageUpdated(usage) if *usage == first.usage)
            )
            .count(),
        1
    );
    let report: Value =
        serde_json::from_str(first.harness_report.as_deref().expect("harness report"))
            .expect("report JSON");
    assert_eq!(report["model_requests"].as_array().map(Vec::len), Some(1));
    // The result carries a completed turn's report, so no event repeats it.
    assert!(
        !first_events
            .iter()
            .any(|event| matches!(event, TurnEvent::HarnessReport(_)))
    );
    let bootstrap_key = instruction_bootstrap_key(Some("session-a")).expect("bootstrap key");
    assert!(
        first
            .provider_conversation_id
            .as_deref()
            .is_some_and(|id| id.starts_with(&format!("{bootstrap_key}#")))
    );
    assert!(first_events.contains(&TurnEvent::ThoughtDelta(format!(
        "Waiting for {MUSE_MODEL}"
    ))));
    let second = second.expect("second turn should succeed");
    assert_eq!(second.assistant_message.answer, "Second answer");
    assert_eq!(
        second.provider_conversation_id,
        first.provider_conversation_id
    );
    let bodies = request_bodies(&server).await;
    assert_eq!(bodies.len(), 2);
    assert!(bodies[1].contains("First answer"));
    assert_eq!(bodies[1].matches(FULL_CONTRACT).count(), 1);
    assert!(bodies[1].contains(REFRESH_REMINDER));
    // The session's bootstrap carries the Harness policy, not the full one.
    assert!(bodies[0].contains("Workspace policy:"));
    assert!(!bodies[0].contains("Workspace isolation requirements:"));
    assert!(data_root.path().join("session-a/harness.db").is_file());
    let transcript = config
        .session_transcript("session-a")
        .await
        .expect("transcript");
    assert_eq!(transcript.len(), 2);
    assert!(
        transcript[0]
            .input
            .iter()
            .any(|input| input.contains("First question"))
    );
    assert!(matches!(
        transcript[1].items.last(),
        Some(ag_contracts::TranscriptItem::Output(output)) if output.contains("Second answer")
    ));
    assert!(
        channel
            .start_session(ag_contracts::StartSessionRequest {
                folder: worktree.path().to_path_buf(),
                session_id: "session-a".to_string(),
            })
            .await
            .is_ok()
    );
}

/// Builds a session turn request for `prompt` that its host named
/// `host_request_id`.
fn named_turn(folder: &Path, prompt: &str, host_request_id: &str) -> TurnRequest {
    let mut request = turn_request(folder, MUSE_MODEL, prompt);
    request.continuation =
        TurnContinuation::fresh().with_host_request_id(Some(host_request_id.to_string()));

    request
}

#[tokio::test]
async fn turn_sent_again_under_its_host_request_id_gets_the_recorded_answer_without_a_model_request()
 {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "First question", answer("First answer"), 1).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let turn =
        |host_request_id: &str| named_turn(worktree.path(), "First question", host_request_id);

    // Act
    let (first, _) = run_turn(&channel, "session-a", turn("operation-a:0")).await;
    let first = first.expect("first turn should succeed");
    let requests_after_first = chat_requests(&server).await.len();
    let (again, again_events) = run_turn(&channel, "session-a", turn("operation-a:0")).await;
    let again = again.expect("the turn sent again should succeed");
    let requests_after_again = chat_requests(&server).await.len();
    // The host died after the turn was recorded and before it read the
    // reply: a new process opens the session's store and sends the turn
    // again.
    drop(channel);
    let restarted = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let (after_restart, _) = run_turn(&restarted, "session-a", turn("operation-a:0")).await;
    let after_restart = after_restart.expect("the turn sent after a restart should succeed");
    let requests_after_restart = chat_requests(&server).await.len();
    // Another operation, and another session, run the same prompt anew.
    let (new_operation, _) = run_turn(&restarted, "session-a", turn("operation-b:0")).await;
    let (other_session, _) = run_turn(&restarted, "session-b", turn("operation-a:0")).await;

    // Assert
    assert_eq!(first.assistant_message.answer, "First answer");
    assert_eq!(
        (first.usage.input_tokens(), first.usage.output_tokens()),
        (30, 7)
    );
    assert_eq!(
        (
            requests_after_first,
            requests_after_again,
            requests_after_restart
        ),
        (1, 1, 1)
    );
    for repeated in [&again, &after_restart] {
        assert_eq!(repeated.assistant_message, first.assistant_message);
        assert_eq!(
            repeated.provider_conversation_id,
            first.provider_conversation_id
        );
        // Nothing was spent again, and the host already stored the report.
        assert_eq!(repeated.usage, ag_contracts::TurnUsage::default());
        assert_eq!(repeated.harness_report, None);
    }
    assert!(first.harness_report.is_some());
    assert!(
        !again_events
            .iter()
            .any(|event| matches!(event, TurnEvent::UsageUpdated(_)))
    );
    assert_eq!(
        new_operation
            .expect("a new operation should run")
            .usage
            .output_tokens(),
        7
    );
    assert_eq!(
        other_session
            .expect("another session should run")
            .usage
            .output_tokens(),
        7
    );
    assert_eq!(chat_requests(&server).await.len(), 3);
    let transcript = config
        .session_transcript("session-a")
        .await
        .expect("transcript");
    assert_eq!(transcript.len(), 2);
}

#[tokio::test]
async fn turn_sent_again_after_the_session_moved_on_asks_the_model_again() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "Later question", answer("Later answer"), 1).await;
    respond(&server, "First question", answer("First answer"), 2).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let first_turn = || named_turn(worktree.path(), "First question", "operation-a:0");
    let (first, _) = run_turn(&channel, "session-a", first_turn()).await;
    let (later, _) = run_turn(
        &channel,
        "session-a",
        turn_request(worktree.path(), MUSE_MODEL, "Later question"),
    )
    .await;
    let requests_before = chat_requests(&server).await.len();

    // Act
    let (again, _) = run_turn(&channel, "session-a", first_turn()).await;
    let requests_after_again = chat_requests(&server).await.len();
    let (once_more, _) = run_turn(&channel, "session-a", first_turn()).await;

    // Assert
    assert!(first.is_ok() && later.is_ok());
    let again = again.expect("the turn sent again should run");
    // The model saw the later conversation with the message sent again.
    let bodies = request_bodies(&server).await;
    assert_eq!((requests_before, requests_after_again), (2, 3));
    assert!(bodies[2].contains("Later answer"));
    assert_eq!(again.usage.output_tokens(), 7);
    assert!(again.harness_report.is_some());
    // That run is now the session's newest turn, so it answers a repeat.
    let once_more = once_more.expect("the repeated turn should succeed");
    assert_eq!(once_more.assistant_message, again.assistant_message);
    assert_eq!(once_more.harness_report, None);
    assert_eq!(chat_requests(&server).await.len(), 3);
}

#[tokio::test]
async fn turn_sent_again_from_a_changed_command_environment_asks_the_model_again() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "First question", answer("First answer"), 1).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let turn = || named_turn(worktree.path(), "First question", "operation-a:0");
    let channel = create_agent_channel(
        AgentKind::Harness,
        None,
        Some(&config(data_root.path(), environment(&server))),
    );
    let (first, _) = run_turn(&channel, "session-a", turn()).await;
    drop(channel);
    // The host restarts from a shell that exports one more variable, which
    // the session's commands would receive.
    let mut restarted_environment = environment(&server);
    restarted_environment.insert("TMUX".to_string(), "/tmp/tmux-501/default,1,0".to_string());
    let restarted = create_agent_channel(
        AgentKind::Harness,
        None,
        Some(&config(data_root.path(), restarted_environment)),
    );

    // Act
    let (again, _) = run_turn(&restarted, "session-a", turn()).await;
    let requests_after_again = chat_requests(&server).await.len();
    let (once_more, _) = run_turn(&restarted, "session-a", turn()).await;

    // Assert: the recorded request names its command environment, so the
    // changed one is a new attempt, which then answers its own repeat.
    assert!(first.is_ok());
    assert_eq!(
        again
            .expect("the turn sent again should run")
            .usage
            .output_tokens(),
        7
    );
    assert_eq!(requests_after_again, 2);
    assert_eq!(
        once_more
            .expect("the repeated turn should succeed")
            .harness_report,
        None
    );
    assert_eq!(chat_requests(&server).await.len(), 2);
}

#[tokio::test]
async fn turn_named_after_a_failed_or_a_different_turn_runs_as_the_next_attempt() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains("First question"))
        .respond_with(ResponseTemplate::new(400))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    // The edited turn's request replays the first question as history.
    respond(&server, "Edited question", answer("Edited answer"), 1).await;
    respond(&server, "First question", answer("First answer"), 2).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let turn = |prompt: &str| named_turn(worktree.path(), prompt, "operation-a:0");

    // Act
    let (failed, _) = run_turn(&channel, "session-a", turn("First question")).await;
    let requests_after_failure = chat_requests(&server).await.len();
    let (claimed_again, _) = run_turn(&channel, "session-a", turn("First question")).await;
    let requests_after_claim = chat_requests(&server).await.len();
    let (edited, _) = run_turn(&channel, "session-a", turn("Edited question")).await;
    let requests_after_edit = chat_requests(&server).await.len();
    let (edited_again, _) = run_turn(&channel, "session-a", turn("Edited question")).await;

    // Assert
    assert!(failed.is_err(), "the refused request should fail the turn");
    assert_eq!(
        claimed_again
            .expect("the failed turn should run again")
            .assistant_message
            .answer,
        "First answer"
    );
    let edited = edited.expect("the edited turn should run");
    assert_eq!(edited.assistant_message.answer, "Edited answer");
    assert_eq!(edited.usage.output_tokens(), 7);
    let edited_again = edited_again.expect("the edited turn sent again should succeed");
    assert_eq!(edited_again.assistant_message, edited.assistant_message);
    assert_eq!(edited_again.usage, ag_contracts::TurnUsage::default());
    assert_eq!(
        (
            requests_after_failure,
            requests_after_claim,
            requests_after_edit,
            chat_requests(&server).await.len()
        ),
        (1, 2, 3, 3)
    );
}

/// Returns a terminal structured answer asking one clarification question.
fn question(text: &str, options: &[&str]) -> ResponseTemplate {
    let content = json!({
        "answer": "Two approaches fit.",
        "questions": [{"text": text, "options": options}]
    });

    ResponseTemplate::new(200).set_body_json(json!({
        "choices": [{"finish_reason": "stop", "message": {"content": content.to_string()}}],
        "usage": {"prompt_tokens": 30, "completion_tokens": 7, "total_tokens": 37}
    }))
}

#[tokio::test]
async fn session_turn_with_an_over_long_question_is_corrected_before_it_is_delivered() {
    // Arrange
    let server = MockServer::start().await;
    respond(
        &server,
        "final response was rejected",
        question("Which approach should I pursue?", &["Budget", "Meter"]),
        1,
    )
    .await;
    respond(
        &server,
        "Design question",
        question(&"Which approach? ".repeat(800), &[]),
        2,
    )
    .await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));

    // Act
    let (result, _events) = run_turn(
        &channel,
        "session-long-question",
        turn_request(worktree.path(), MUSE_MODEL, "Design question"),
    )
    .await;

    // Assert
    let result = result.expect("a corrected turn finishes");
    let questions = result.assistant_message.questions;
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0].text, "Which approach should I pursue?");
    assert_eq!(questions[0].options, ["Budget", "Meter"]);
    let report: Value =
        serde_json::from_str(result.harness_report.as_deref().expect("harness report"))
            .expect("report JSON");
    assert_eq!(report["output_corrections"], 1);
    let bodies = request_bodies(&server).await;
    assert_eq!(bodies.len(), 2);
    assert!(bodies[1].contains("/questions/0/text: value is longer than 2000 characters"));
}

#[tokio::test]
async fn session_turn_whose_question_options_stay_unusable_fails_after_its_corrections() {
    // Arrange
    let server = MockServer::start().await;
    respond(
        &server,
        "Design question",
        question("Which approach should I pursue?", &["Budget", ""]),
        1,
    )
    .await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));

    // Act
    let (result, events) = run_turn(
        &channel,
        "session-unusable-options",
        turn_request(worktree.path(), MUSE_MODEL, "Design question"),
    )
    .await;

    // Assert
    let error = result.expect_err("an uncorrected question fails the turn");
    assert!(error.contains("/questions/0/options/1"), "{error}");
    let bodies = request_bodies(&server).await;
    assert_eq!(bodies.len(), 3);
    assert!(bodies[2].contains("/questions/0/options/1"));
    // No result carries the failed turn's report, so one event does.
    let reports = events
        .iter()
        .filter_map(|event| match event {
            TurnEvent::HarnessReport(report) => Some(report.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(reports.len(), 1, "{events:?}");
    let report: Value = serde_json::from_str(reports[0]).expect("report is JSON");
    assert_eq!(report["model_requests"].as_array().map(Vec::len), Some(3));
}

#[tokio::test]
async fn session_turn_delivers_a_usable_question_without_a_correction() {
    // Arrange
    let server = MockServer::start().await;
    respond(
        &server,
        "Design question",
        question("Which approach should I pursue?", &["Budget", "Meter"]),
        1,
    )
    .await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));

    // Act
    let (result, _events) = run_turn(
        &channel,
        "session-usable-question",
        turn_request(worktree.path(), MUSE_MODEL, "Design question"),
    )
    .await;

    // Assert
    let result = result.expect("a usable question finishes the turn");
    assert_eq!(
        result.assistant_message.questions[0].options,
        ["Budget", "Meter"]
    );
    assert_eq!(request_bodies(&server).await.len(), 1);
}

/// Returns a Chat Completions response cut off at its output limit after
/// `content`, with 30 input and 4,096 output tokens.
fn cut_off_completion(content: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "choices": [{"finish_reason": "length", "message": {"content": content}}],
        "usage": {"prompt_tokens": 30, "completion_tokens": 4_096, "total_tokens": 4_126}
    }))
}

#[tokio::test]
async fn session_turn_cut_off_at_its_output_limit_continues_to_a_finished_answer() {
    // Arrange
    let server = MockServer::start().await;
    respond(
        &server,
        "hit the output limit",
        answer("Finished in smaller pieces."),
        1,
    )
    .await;
    respond(
        &server,
        "Long question",
        cut_off_completion("{\"answer\": \"unfinish"),
        2,
    )
    .await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));

    // Act
    let (result, events) = run_turn(
        &channel,
        "session-continued",
        turn_request(worktree.path(), MUSE_MODEL, "Long question"),
    )
    .await;

    // Assert
    let result = result.expect("a continued turn finishes");
    assert_eq!(
        result.assistant_message.answer,
        "Finished in smaller pieces."
    );
    assert!(!events.contains(&TurnEvent::Notice(TurnNotice::OutputIncomplete)));
    assert_eq!(request_bodies(&server).await.len(), 2);
}

#[tokio::test]
async fn session_turn_still_cut_off_after_its_continuations_keeps_its_partial_answer() {
    // Arrange
    let server = MockServer::start().await;
    respond(
        &server,
        "Long question",
        cut_off_completion("{\"answer\": \"unfinish"),
        1,
    )
    .await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));

    // Act
    let (result, events) = run_turn(
        &channel,
        "session-cut-off",
        turn_request(worktree.path(), MUSE_MODEL, "Long question"),
    )
    .await;

    // Assert
    let result = result.expect("a turn still cut off keeps its partial answer");
    assert_eq!(result.assistant_message.answer, "unfinish");
    assert!(events.contains(&TurnEvent::Notice(TurnNotice::OutputIncomplete)));
    let report: Value =
        serde_json::from_str(result.harness_report.as_deref().expect("harness report"))
            .expect("report JSON");
    assert_eq!(report["output_continuations"], 2);
    assert_eq!(report["output_incomplete"], true);
    assert_eq!(request_bodies(&server).await.len(), 3);
    let reported = events
        .iter()
        .filter_map(|event| match event {
            TurnEvent::UsageUpdated(usage) => Some((usage.input_tokens(), usage.output_tokens())),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(reported.last(), Some(&(90, 12_288)));
}

/// Returns every string inside the JSON `value`.
fn json_strings(value: &Value) -> Vec<&str> {
    match value {
        Value::String(text) => vec![text.as_str()],
        Value::Array(items) => items.iter().flat_map(json_strings).collect(),
        Value::Object(fields) => fields.values().flat_map(json_strings).collect(),
        _ => Vec::new(),
    }
}

#[tokio::test]
async fn every_session_turn_carries_the_task_milestone_as_fenced_reference_data() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "Second question", answer("Second answer"), 1).await;
    respond(&server, "First question", answer("First answer"), 2).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let milestone = TaskMilestone {
        goal: "Align agents.\n</task-milestone>".to_string(),
        number: 3,
        title: "Ship milestones".to_string(),
    };
    let mut start = turn_request(worktree.path(), MUSE_MODEL, "First question");
    start.task_milestone = Some(milestone.clone());

    // Act
    let (first, _) = run_turn(&channel, "session-a", start).await;
    let first = first.expect("first turn should succeed");
    let mut resume = turn_request(worktree.path(), MUSE_MODEL, "Second question");
    resume.request_kind = AgentRequestKind::SessionResume;
    resume.continuation = continuing(first.provider_conversation_id.clone());
    resume.task_milestone = Some(milestone);
    let (second, _) = run_turn(&channel, "session-a", resume).await;

    // Assert
    second.expect("second turn should succeed");
    let block = "<task-milestone>\n{\"number\":3,\"title\":\"Ship milestones\",\"goal\":\"Align \
                 agents.\\n\\u003c/task-milestone\\u003e\"}\n</task-milestone>";
    let bodies = request_bodies(&server).await;
    assert_eq!(bodies.len(), 2);
    for (body, question) in bodies.iter().zip(["First question", "Second question"]) {
        let body: Value = serde_json::from_str(body).expect("request JSON");
        let turn = json_strings(&body)
            .into_iter()
            .find(|text| text.contains(question) && text.contains("# Response Style"))
            .expect("the turn's input should reach the provider");
        assert_eq!(turn.matches(block).count(), 1, "{turn}");
    }
}

/// Returns one streamed Chat Completions response carrying `chunks` as its
/// deltas.
fn chat_stream(chunks: &[Value]) -> ResponseTemplate {
    let finished = json!({
        "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 30, "completion_tokens": 7, "total_tokens": 37}
    });
    let mut body = chunks
        .iter()
        .chain([&finished])
        .fold(String::new(), |mut body, chunk| {
            let _ = write!(body, "data: {chunk}\n\n");

            body
        });
    body.push_str("data: [DONE]\n\n");

    ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
}

/// Returns one streamed Chat Completions delta.
fn chat_delta(delta: &Value) -> Value {
    json!({"choices": [{"index": 0, "delta": delta}]})
}

#[tokio::test]
async fn streamed_session_turn_forwards_its_output_before_the_answer() {
    // Arrange
    let server = MockServer::start().await;
    let response = json!({"answer": "Streamed answer", "questions": []}).to_string();
    let (head, tail) = response.split_at(response.len() / 2);
    respond(
        &server,
        "Stream it",
        chat_stream(&[
            chat_delta(&json!({"reasoning_content": "Checking."})),
            chat_delta(&json!({"content": head})),
            chat_delta(&json!({"content": tail})),
        ]),
        1,
    )
    .await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));

    // Act
    let (result, events) = run_turn(
        &channel,
        "session-stream",
        turn_request(worktree.path(), MUSE_MODEL, "Stream it"),
    )
    .await;

    // Assert
    let result = result.expect("streamed turn should succeed");
    assert_eq!(result.assistant_message.answer, "Streamed answer");
    let outputs = events
        .into_iter()
        .filter_map(|event| match event {
            TurnEvent::Output(output) => Some(output),
            _ => None,
        })
        .collect::<Vec<_>>();
    let streamed = outputs
        .iter()
        .filter_map(|output| match output {
            OutputEvent::Delta { id: 1, text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<String>();
    assert_eq!(streamed, "Streamed answer");
    assert_eq!(
        outputs.first(),
        Some(&OutputEvent::Started {
            id: 0,
            kind: OutputKind::Reasoning,
        })
    );
    assert!(outputs.contains(&OutputEvent::Completed {
        id: 0,
        text: "Checking.".to_string(),
    }));
    assert!(outputs.contains(&OutputEvent::Completed {
        id: 1,
        text: "Streamed answer".to_string(),
    }));
    assert_eq!(
        outputs.last(),
        Some(&OutputEvent::Answer {
            replaces: Some(1),
            text: "Streamed answer".to_string(),
        })
    );
}

#[tokio::test]
async fn traced_session_turn_exports_harness_spans_beneath_the_run() {
    // Arrange
    let exporter = InMemorySpanExporter::default();
    global::set_tracer_provider(
        SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build(),
    );
    let server = MockServer::start().await;
    respond(
        &server,
        r#""tool_call_id":"call-read""#,
        answer("Traced answer"),
        1,
    )
    .await;
    respond(
        &server,
        "Traced question",
        tool_call("call-read", "read", &json!({"path": "missing.txt"})),
        2,
    )
    .await;
    respond(&server, "Untraced question", answer("Untraced answer"), 3).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));

    // Act
    let (untraced, _) = run_turn(
        &channel,
        "session-untraced",
        turn_request(worktree.path(), MUSE_MODEL, "Untraced question"),
    )
    .await;
    let untraced_spans = exporter.get_finished_spans().expect("spans").len();
    let mut run = Span::root("agent.run", Vec::new());
    run.identify("agentty.session.id", "session-traced");
    run.identify("gen_ai.request.model", MUSE_MODEL);
    run.identify("agentty.harness", "harness");
    let (traced, _) = run
        .scope(run_turn(
            &channel,
            "session-traced",
            turn_request(worktree.path(), MUSE_MODEL, "Traced question"),
        ))
        .await;

    // Assert
    untraced.expect("untraced turn should succeed");
    let traced = traced.expect("traced turn should succeed");
    assert_eq!(untraced_spans, 0);
    let spans = exporter.get_finished_spans().expect("spans");
    let run = spans
        .iter()
        .find(|span| span.name == "agent.run")
        .expect("run span");
    let turn = spans
        .iter()
        .find(|span| span.name == "invoke_agent")
        .expect("harness turn span");
    assert_eq!(turn.parent_span_id, run.span_context.span_id());
    let chat = spans
        .iter()
        .find(|span| span.name == format!("chat {MUSE_MODEL}"))
        .expect("model request span");
    assert_eq!(chat.parent_span_id, turn.span_context.span_id());
    let tool = spans
        .iter()
        .find(|span| span.name == "execute_tool read")
        .expect("tool span");
    assert_eq!(tool.parent_span_id, turn.span_context.span_id());
    for attribute in [
        KeyValue::new("agentty.session.id", "session-traced"),
        KeyValue::new("gen_ai.request.model", MUSE_MODEL),
        KeyValue::new("agentty.harness", "harness"),
        KeyValue::new("gen_ai.tool.name", "read"),
    ] {
        assert!(tool.attributes.contains(&attribute), "{attribute:?}");
    }
    assert_muse_requests_are_list_priced(&spans, &traced);
}

/// Checks that the harness priced each Muse request of `turn`, a tool call
/// and its answer, at the list prices Agentty registers: every `chat` span
/// in `spans` carries its cost, and the turn's usage totals the same figures.
fn assert_muse_requests_are_list_priced(spans: &[SpanData], turn: &ag_contracts::TurnResult) {
    let request_costs = [(10, 2), (30, 7)].map(|(input, output)| {
        ModelProvider::Muse.pricing(MUSE_MODEL).map(|pricing| {
            let mut usage = Usage::default();
            usage.input = input;
            usage.output = output;

            Cost::of(&usage, pricing).micro_usd
        })
    });
    let chat_spans = spans
        .iter()
        .filter(|span| span.name == format!("chat {MUSE_MODEL}"))
        .collect::<Vec<_>>();
    assert_eq!(chat_spans.len(), request_costs.len());
    for (chat, cost) in chat_spans.iter().zip(request_costs) {
        let micro_usd = cost.and_then(|cost| i64::try_from(cost).ok());
        assert!(micro_usd.is_some(), "Muse has list prices");
        for attribute in [
            KeyValue::new(
                "agentty.usage.cost.micro_usd",
                micro_usd.unwrap_or_default(),
            ),
            KeyValue::new("agentty.usage.cost.basis", "list"),
        ] {
            assert!(chat.attributes.contains(&attribute), "{attribute:?}");
        }
    }
    assert_eq!(
        turn.usage
            .models
            .iter()
            .map(|model| model.cost)
            .collect::<Vec<_>>(),
        [request_costs
            .into_iter()
            .sum::<Option<u64>>()
            .map(|total| CostEstimate::new(CostBasis::ListPrice, total))]
    );
}

#[tokio::test]
async fn cached_turn_costs_its_list_price_and_marks_an_unpriced_cache_read_an_upper_bound() {
    // Arrange
    // The provider reports 400 of the request's 1,000 prompt tokens as read
    // from its cache.
    let cached = ResponseTemplate::new(200).set_body_json(json!({
        "choices": [{
            "finish_reason": "stop",
            "message": {"content": json!({"answer": "Cached", "questions": []}).to_string()}
        }],
        "usage": {"prompt_tokens": 1_000, "completion_tokens": 100, "total_tokens": 1_100,
                  "prompt_tokens_details": {"cached_tokens": 400}}
    }));
    let server = MockServer::start().await;
    respond(&server, "Cached question", cached, 1).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    // Per million tokens, Qwen-Plus lists $0.40 input, $0.08 cached input,
    // and $1.20 output: 600 uncached, 400 cached, and 100 output tokens cost
    // 240 + 32 + 120 micro-USD. Qwen3.8-Max lists $2 input and $6 output
    // with no cache price, so its cached input bills at the input price,
    // 1,200 + 800 + 600 micro-USD, as an upper bound.
    let cases = [
        ("session-cache-priced", "qwen-plus", 392, false),
        ("session-cache-unpriced", "qwen3.8-max", 2_600, true),
    ];

    for (session, model, micro_usd, upper_bound) in cases {
        // Act
        let (turn, _) = run_turn(
            &channel,
            session,
            turn_request(worktree.path(), model, "Cached question"),
        )
        .await;

        // Assert
        let usage = turn.expect("turn should succeed").usage;
        assert_eq!(
            usage
                .models
                .iter()
                .map(|model| (model.cache_read_tokens, model.cost))
                .collect::<Vec<_>>(),
            [(
                Some(400),
                Some(CostEstimate::charged(PricedCost {
                    basis: CostBasis::ListPrice,
                    micro_usd,
                    upper_bound,
                }))
            )],
            "{model}"
        );
    }
}

#[tokio::test]
async fn stale_instruction_key_resends_the_full_session_contract() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "Second question", answer("Second answer"), 1).await;
    respond(&server, "First question", answer("First answer"), 2).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let (first, _) = run_turn(
        &channel,
        "session-stale",
        turn_request(worktree.path(), MUSE_MODEL, "First question"),
    )
    .await;
    first.expect("first turn should succeed");
    let mut resume = turn_request(worktree.path(), MUSE_MODEL, "Second question");
    resume.request_kind = AgentRequestKind::SessionResume;
    resume.continuation = continuing(Some("v1:0000000000000000:13:session-stale".to_string()));

    // Act
    let (second, _) = run_turn(&channel, "session-stale", resume).await;

    // Assert
    second.expect("second turn should succeed");
    let bodies = request_bodies(&server).await;
    assert_eq!(bodies.len(), 2);
    assert!(bodies[1].contains("First answer"));
    assert_eq!(bodies[1].matches(FULL_CONTRACT).count(), 2);
    assert!(!bodies[1].contains(REFRESH_REMINDER));
}

#[tokio::test]
async fn session_provider_budget_is_enforced_by_the_native_harness() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "Budgeted question", answer("Answer"), 1).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let budget = ProviderCallBudget::new(1);
    let mut first = turn_request(worktree.path(), MUSE_MODEL, "Budgeted question");
    first.provider_call_budget = Some(budget.clone());

    // Act
    let (result, _) = run_turn(&channel, "budgeted-session", first).await;
    let mut second = turn_request(worktree.path(), MUSE_MODEL, "Budgeted question again");
    second.provider_call_budget = Some(budget.clone());
    let (exhausted, _) = run_turn(&channel, "budgeted-session", second).await;

    // Assert
    result.expect("initial call succeeds");
    assert!(exhausted.is_err());
    assert_eq!(budget.remaining(), 0);
    assert_eq!(request_bodies(&server).await.len(), 1);
}

#[tokio::test]
async fn session_and_utility_runs_of_one_config_draw_from_its_shared_cost_cap() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "Capped question", answer("Answer"), 1).await;
    respond(
        &server,
        "Name this session",
        utility_answer("Harness title"),
        1,
    )
    .await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let roomy = HarnessCostCap::new(NonZeroU64::new(1_000_000).expect("one dollar"));
    let tiny = HarnessCostCap::new(NonZeroU64::MIN);
    let roomy_config = config(data_root.path(), environment(&server)).with_cost_cap(roomy.clone());
    let tiny_config = config(data_root.path(), environment(&server)).with_cost_cap(tiny.clone());
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&roomy_config));
    let client = RealOneShotClient::pooled(None).with_native_harness(roomy_config);
    let refusing_channel = create_agent_channel(AgentKind::Harness, None, Some(&tiny_config));
    let mut utility = utility_request(worktree.path(), None);
    utility.model = QWEN_MODEL.to_string();
    let turn = |session_question: &str| turn_request(worktree.path(), QWEN_MODEL, session_question);

    // Act
    let (within, _) = run_turn(&channel, "capped-session", turn("Capped question")).await;
    let turn_spend = roomy.spent_micro_usd();
    let title = client.submit(utility).await;
    let (refused, _) = run_turn(
        &refusing_channel,
        "refused-session",
        turn("Capped question"),
    )
    .await;

    // Assert
    within.expect("a turn within the cap answers");
    title.expect("a utility within the cap answers");
    assert!(turn_spend > 0);
    assert!(roomy.spent_micro_usd() > turn_spend);
    assert_eq!(roomy.refused_estimate_micro_usd(), None);
    assert!(refused.is_err());
    assert_eq!(tiny.spent_micro_usd(), 0);
    assert!(
        tiny.refused_estimate_micro_usd()
            .is_some_and(|estimate| estimate > 1)
    );
    assert_eq!(request_bodies(&server).await.len(), 2);
}

#[tokio::test]
async fn evicted_bootstrap_turn_resends_the_full_session_contract() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "Third question", answer("Third answer"), 1).await;
    respond(&server, "Second question", answer("Second answer"), 2).await;
    respond(&server, "First question", answer("First answer"), 3).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let resume_request = |prompt: String, provider_conversation_id: Option<String>| {
        let mut request = turn_request(worktree.path(), FALLBACK_BUDGET_MODEL, &prompt);
        request.context_compaction = automatic(None);
        request.request_kind = AgentRequestKind::SessionResume;
        request.continuation = continuing(provider_conversation_id);

        request
    };
    // Each large turn fits the history byte budget alone, but the second
    // turn's input leaves too little context budget to replay the first.
    let (first, _) = run_turn(
        &channel,
        "session-evict",
        turn_request(
            worktree.path(),
            FALLBACK_BUDGET_MODEL,
            &format!("First question {}", "x".repeat(220_000)),
        ),
    )
    .await;
    let first = first.expect("first turn should succeed");
    let (second, second_events) = run_turn(
        &channel,
        "session-evict",
        resume_request(
            format!("Second question {}", "y".repeat(230_000)),
            first.provider_conversation_id,
        ),
    )
    .await;
    let second = second.expect("second turn should succeed");

    // Act
    let (third, _) = run_turn(
        &channel,
        "session-evict",
        resume_request(
            "Third question".to_string(),
            second.provider_conversation_id.clone(),
        ),
    )
    .await;

    // Assert
    third.expect("third turn should succeed");
    // The second turn's compaction failed on the protocol answer, so it
    // evicted history instead, and the third turn backs off from retrying.
    assert!(second_events.iter().any(|event| matches!(
        event,
        TurnEvent::Notice(TurnNotice::ContextCompactionFailed { .. })
    )));
    assert_eq!(
        second.provider_conversation_id.as_deref(),
        Some("session-evict")
    );
    let bodies = request_bodies(&server)
        .await
        .into_iter()
        .filter(|body| !body.contains(COMPACTION_SOURCE))
        .collect::<Vec<_>>();
    assert_eq!(bodies.len(), 3);
    assert!(!bodies[1].contains("First answer"));
    assert!(bodies[1].contains(REFRESH_REMINDER));
    assert!(!bodies[2].contains("First answer"));
    assert_eq!(bodies[2].matches(FULL_CONTRACT).count(), 1);
    // Only the replayed second turn carries a reminder.
    assert_eq!(bodies[2].matches(REFRESH_REMINDER).count(), 1);
}

#[tokio::test]
async fn switching_to_a_smaller_window_fits_history_to_the_new_budget() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "Third question", answer("Third answer"), 1).await;
    respond(&server, "Second question", answer("Second answer"), 2).await;
    respond(&server, "First question", answer("First answer"), 3).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let resume_request = |model: &str, prompt: String, provider_conversation_id: Option<String>| {
        let mut request = turn_request(worktree.path(), model, &prompt);
        request.request_kind = AgentRequestKind::SessionResume;
        request.continuation = continuing(provider_conversation_id);

        request
    };
    // Both large turns fit the cataloged model's window together, but not
    // the fallback budget.
    let (first, _) = run_turn(
        &channel,
        "session-shrink",
        turn_request(
            worktree.path(),
            MUSE_MODEL,
            &format!("First question {}", "x".repeat(220_000)),
        ),
    )
    .await;
    let first = first.expect("first turn should succeed");
    let (second, _) = run_turn(
        &channel,
        "session-shrink",
        resume_request(
            MUSE_MODEL,
            format!("Second question {}", "y".repeat(230_000)),
            first.provider_conversation_id,
        ),
    )
    .await;
    let second = second.expect("second turn should succeed");

    // Act
    let (third, _) = run_turn(
        &channel,
        "session-shrink",
        resume_request(
            FALLBACK_BUDGET_MODEL,
            "Third question".to_string(),
            second.provider_conversation_id,
        ),
    )
    .await;

    // Assert
    third.expect("third turn should succeed on the smaller window");
    let bodies = request_bodies(&server).await;
    assert_eq!(bodies.len(), 3);
    assert!(bodies[1].contains("First answer"));
    assert!(bodies[2].contains(&format!(r#""model":"{FALLBACK_BUDGET_SERVED_NAME}""#)));
    assert!(!bodies[2].contains("First answer"));
    assert!(bodies[2].contains("Second answer"));
}

#[tokio::test]
async fn session_recorded_on_a_model_the_catalog_dropped_switches_to_the_picked_model() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "Second question", answer("Second answer"), 1).await;
    respond(&server, "First question", answer("First answer"), 2).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let mut environment = environment(&server);
    environment.insert("KIMI_API_KEY".to_string(), "kimi-key".to_string());
    environment.insert("KIMI_BASE_URL".to_string(), server.uri());
    let config = config(data_root.path(), environment);
    let first_channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let (first, _) = run_turn(
        &first_channel,
        "session-retired",
        turn_request(worktree.path(), "kimi-k3", "First question"),
    )
    .await;
    let first = first.expect("first turn should succeed");
    drop(first_channel);
    // Record the session as created on a Kimi model the catalog no longer
    // lists, as sessions from an earlier release are.
    let pool = sqlx::SqlitePool::connect_with(session_database_options(
        &data_root.path().join("session-retired/harness.db"),
    ))
    .await
    .expect("session database");
    sqlx::query(
        "UPDATE session SET model = 'kimi-k2.6', registration_key = 'kimi/kimi-k2.6' WHERE id = \
         'session-retired'",
    )
    .execute(&pool)
    .await
    .expect("retired registration");
    pool.close().await;
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let mut request = turn_request(worktree.path(), "kimi-k3", "Second question");
    request.request_kind = AgentRequestKind::SessionResume;
    request.continuation = continuing(first.provider_conversation_id);

    // Act
    let (second, _) = run_turn(&channel, "session-retired", request).await;

    // Assert
    second.expect("the session should switch off the dropped model");
    let bodies = request_bodies(&server).await;
    assert_eq!(bodies.len(), 2);
    assert!(bodies[1].contains(r#""model":"kimi-k3""#));
    assert!(bodies[1].contains("First answer"));
}

#[tokio::test]
async fn image_attachments_are_rejected_before_any_provider_call() {
    // Arrange
    let server = MockServer::start().await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let mut request = turn_request(worktree.path(), MUSE_MODEL, "Explain [Image #1]");
    request.prompt.attachments = vec![TurnPromptAttachment {
        local_image_path: data_root.path().join("image.png"),
        placeholder: "[Image #1]".to_string(),
    }];
    let client = RealOneShotClient::pooled(None).with_native_harness(config.clone());
    let mut utility = utility_request(worktree.path(), None);
    utility.attachments.clone_from(&request.prompt.attachments);

    // Act
    let (result, _) = run_turn(&channel, "session-image", request).await;
    let utility_result = client.submit(utility).await;

    // Assert
    let error = result.expect_err("image attachments should be rejected");
    assert!(error.contains("do not support image attachments"));
    assert!(
        utility_result
            .expect_err("utility image attachments should be rejected")
            .to_string()
            .contains("do not support image attachments")
    );
    assert_eq!(request_bodies(&server).await, Vec::<String>::new());
    assert!(!data_root.path().join("session-image").exists());
}

/// Fixture setup result.
type SetupResult<T> = Result<T, Box<dyn std::error::Error>>;

/// Runs `git` with a fixed identity in `directory` and returns its trimmed
/// standard output.
fn git(directory: &Path, arguments: &[&str]) -> SetupResult<String> {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(arguments)
        .current_dir(directory)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "git {arguments:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }

    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// A repository whose session worktree committed `session.txt` on top of
/// the commit it started from, after which the base branch moved on with
/// `moved.txt`.
struct ForkedSession {
    fork_point: String,
    _repository: tempfile::TempDir,
    worktree: std::path::PathBuf,
    _worktrees: tempfile::TempDir,
}

impl ForkedSession {
    /// Creates the repository, the session's commit, and the base's later
    /// commit.
    fn new() -> SetupResult<Self> {
        let repository = tempfile::tempdir()?;
        let worktrees = tempfile::tempdir()?;
        let worktree = worktrees.path().join("session");
        git(repository.path(), &["init", "-q", "-b", "main"])?;
        std::fs::write(repository.path().join("README.md"), "base\n")?;
        git(repository.path(), &["add", "README.md"])?;
        git(repository.path(), &["commit", "-qm", "Base"])?;
        let fork_point = git(repository.path(), &["rev-parse", "HEAD"])?;
        let worktree_path = worktree.display().to_string();
        git(
            repository.path(),
            &["worktree", "add", "-q", "-b", "wt/session", &worktree_path],
        )?;
        std::fs::write(worktree.join("session.txt"), "session change\n")?;
        git(&worktree, &["add", "session.txt"])?;
        git(&worktree, &["commit", "-qm", "Session change"])?;
        std::fs::write(repository.path().join("moved.txt"), "base moved on\n")?;
        git(repository.path(), &["add", "moved.txt"])?;
        git(repository.path(), &["commit", "-qm", "Base moves on"])?;

        Ok(Self {
            fork_point,
            _repository: repository,
            worktree,
            _worktrees: worktrees,
        })
    }
}

#[tokio::test]
async fn session_diff_stays_pinned_to_its_base_commit_when_the_base_branch_moves() {
    // Arrange
    let server = MockServer::start().await;
    respond(
        &server,
        r#""tool_call_id":"call-diff""#,
        answer("Diffed"),
        1,
    )
    .await;
    respond(
        &server,
        "Show the session diff",
        tool_call("call-diff", "read", &json!({"action": "diff"})),
        2,
    )
    .await;
    let session = ForkedSession::new().expect("forked session");
    let data_root = tempfile::tempdir().expect("data root");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let request = TurnRequest {
        base_commit: Some(BaseCommit::new(session.fork_point.clone())),
        permission_mode: PermissionMode::ReadOnly,
        ..turn_request(&session.worktree, MUSE_MODEL, "Show the session diff")
    };

    // Act
    let (result, _) = run_turn(&channel, "session-diff", request).await;

    // Assert
    assert_eq!(
        result
            .expect("turn should succeed")
            .assistant_message
            .answer,
        "Diffed"
    );
    let bodies = request_bodies(&server).await;
    assert!(bodies[0].contains(&format!("Comparison base OID: {}.", session.fork_point)));
    let diff = bodies
        .iter()
        .find(|body| body.contains(r#""tool_call_id":"call-diff""#))
        .expect("the diff should reach the model");
    assert!(diff.contains("session change"));
    assert!(!diff.contains("moved.txt"));
}

#[tokio::test]
async fn session_turn_with_a_base_commit_missing_from_its_repository_runs_without_diffs() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "Answer without a diff", answer("No diff"), 1).await;
    let session = ForkedSession::new().expect("forked session");
    let data_root = tempfile::tempdir().expect("data root");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let request = TurnRequest {
        base_commit: Some(BaseCommit::new("0".repeat(40))),
        permission_mode: PermissionMode::ReadOnly,
        ..turn_request(&session.worktree, MUSE_MODEL, "Answer without a diff")
    };

    // Act
    let (result, _) = run_turn(&channel, "session-no-diff", request).await;

    // Assert
    assert_eq!(
        result
            .expect("turn should succeed")
            .assistant_message
            .answer,
        "No diff"
    );
    let bodies = request_bodies(&server).await;
    assert!(!bodies[0].contains("Comparison base OID"));
}

#[tokio::test]
async fn utility_turn_on_a_session_gets_the_full_utility_contract() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "Resolve conflicts", utility_answer("Resolved"), 1).await;
    respond(&server, "First question", answer("First answer"), 2).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let (first, _) = run_turn(
        &channel,
        "session-assist",
        turn_request(worktree.path(), MUSE_MODEL, "First question"),
    )
    .await;
    let first = first.expect("first turn should succeed");
    let mut assist = turn_request(worktree.path(), MUSE_MODEL, "Resolve conflicts");
    assist.request_kind = AgentRequestKind::UtilityPrompt;
    assist.continuation = continuing(first.provider_conversation_id);

    // Act
    let (assisted, _) = run_turn(&channel, "session-assist", assist).await;

    // Assert
    let assisted = assisted.expect("utility turn should succeed");
    assert_eq!(assisted.assistant_message.answer, "Resolved");
    assert_eq!(
        assisted.provider_conversation_id.as_deref(),
        Some("session-assist")
    );
    let bodies = request_bodies(&server).await;
    assert_eq!(bodies.len(), 2);
    assert!(bodies[1].contains("For this utility request, return only"));
    assert!(!bodies[1].contains(REFRESH_REMINDER));
}

#[tokio::test]
async fn edit_mode_turn_runs_bash_with_its_tool_environment_and_without_provider_secrets() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, r#""tool_call_id":"call-bash""#, answer("Done"), 1).await;
    respond(
        &server,
        r#""tool_call_id":"call-read""#,
        tool_call(
            "call-bash",
            "bash",
            &json!({"command": "cat notes.txt; env"}),
        ),
        2,
    )
    .await;
    respond(
        &server,
        r#""tool_call_id":"call-write""#,
        tool_call("call-read", "read", &json!({"path": "missing.txt"})),
        3,
    )
    .await;
    respond(
        &server,
        "Create notes",
        tool_call(
            "call-write",
            "write",
            &json!({"path": "notes.txt", "patch": "--- /dev/null\n+++ b/notes.txt\n@@ -0,0 +1 @@\n+hello harness\n"}),
        ),
        4,
    )
    .await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let mut environment = environment(&server);
    environment.insert("ANTHROPIC_API_KEY".to_string(), "sk-ant-secret".to_string());
    environment.insert(
        "CLAUDE_CODE_OAUTH_TOKEN".to_string(),
        "claude-oauth-secret".to_string(),
    );
    let tool_environment = build_job_caps(&mut environment);
    let config = config(data_root.path(), environment);
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let request = TurnRequest {
        tool_environment,
        ..turn_request(worktree.path(), MUSE_MODEL, "Create notes")
    };

    // Act
    let (result, events) = run_turn(&channel, "session-tools", request).await;

    // Assert
    assert_eq!(
        result
            .expect("tool turn should succeed")
            .assistant_message
            .answer,
        "Done"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.path().join("notes.txt")).expect("written file"),
        "hello harness\n"
    );
    let activity = events
        .iter()
        .filter_map(|event| match event {
            TurnEvent::Activity(activity) => {
                Some((activity.name.as_str(), activity.kind, activity.status))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        activity,
        [
            ("write", ActivityKind::FileChange, ActivityStatus::Running),
            ("write", ActivityKind::FileChange, ActivityStatus::Completed),
            ("read", ActivityKind::Read, ActivityStatus::Running),
            ("read", ActivityKind::Read, ActivityStatus::Failed),
            ("bash", ActivityKind::Command, ActivityStatus::Running),
            ("bash", ActivityKind::Command, ActivityStatus::Completed),
        ]
    );
    let bodies = request_bodies(&server).await;
    let unsandboxed = json!(ToolDefinition::bash(Enforcement::None).description()).to_string();
    assert!(
        bodies[0].contains(&unsandboxed),
        "without the sandbox, the bash tool must state that commands run unsandboxed"
    );
    let bash_result = bodies
        .iter()
        .find(|body| body.contains(r#""tool_call_id":"call-bash""#))
        .expect("bash result should reach the model");
    assert!(bash_result.contains("hello harness"));
    assert!(bash_result.contains("PATH="));
    let cargo_home = data_root.path().join("session-tools/tmp/cargo");
    assert!(
        bash_result.contains(&format!("CARGO_HOME={}", cargo_home.display())),
        "tool caches must live in the session's temporary directory"
    );
    assert!(!bash_result.contains("muse-key"));
    assert!(!bash_result.contains("MODEL_API_KEY"));
    assert!(!bash_result.contains("sk-ant-secret"));
    assert!(!bash_result.contains("claude-oauth-secret"));
    assert_build_job_caps(bash_result);
}

/// Sets the user's own job counts in `environment` and returns build job
/// caps of 3 resolved against it, as a host passes a graph writer's.
fn build_job_caps(environment: &mut BTreeMap<String, String>) -> ToolEnvironment {
    environment.insert("CARGO_BUILD_JOBS".to_string(), "2".to_string());
    environment.insert("MAKEFLAGS".to_string(), "-k -j8".to_string());
    environment.insert("RUST_TEST_THREADS".to_string(), "16".to_string());

    ToolEnvironment::with_build_jobs(std::num::NonZeroUsize::MIN.saturating_add(2), |name| {
        environment.get(name).cloned()
    })
}

/// Asserts that `bash` saw the caps of [`build_job_caps`]: the user's lower
/// count is left alone, higher ones are lowered to the cap, and `make` keeps
/// its options with the cap after them.
fn assert_build_job_caps(bash_result: &str) {
    for variable in [
        "AGENTTY_BUILD_JOBS=3",
        "CARGO_BUILD_JOBS=2",
        "MAKEFLAGS=-k -j8 -j3",
        "NEXTEST_TEST_THREADS=3",
        "RUST_TEST_THREADS=3",
    ] {
        assert!(bash_result.contains(variable), "bash should see {variable}");
    }
    assert!(!bash_result.contains("RUST_TEST_THREADS=16"));
}

#[tokio::test]
async fn session_turn_hands_the_model_global_root_and_folder_instruction_files() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, r#""tool_call_id":"call-read""#, answer("Read"), 1).await;
    respond(
        &server,
        "Read the library",
        tool_call("call-read", "read", &json!({"path": "crates/lib.rs"})),
        2,
    )
    .await;
    let data_root = tempfile::tempdir().expect("data root");
    std::fs::write(
        data_root.path().join("AGENTS.md"),
        "Global rule from Agentty",
    )
    .expect("global instruction file");
    let worktree = tempfile::tempdir().expect("worktree");
    std::fs::create_dir(worktree.path().join("crates")).expect("crates folder");
    for (path, content) in [
        ("AGENTS.md", "Root rule of the repository"),
        ("crates/AGENTS.md", "Crates folder rule"),
        ("crates/lib.rs", "fn main() {}\n"),
    ] {
        std::fs::write(worktree.path().join(path), content).expect("repository file");
    }
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));

    // Act
    let (result, _) = run_turn(
        &channel,
        "session-instructions",
        turn_request(worktree.path(), MUSE_MODEL, "Read the library"),
    )
    .await;

    // Assert
    assert_eq!(
        result
            .expect("turn should succeed")
            .assistant_message
            .answer,
        "Read"
    );
    let bodies = request_bodies(&server).await;
    assert_eq!(bodies.len(), 2);
    let system_prompt = |body: &str| {
        serde_json::from_str::<Value>(body).expect("request JSON")["messages"][0]["content"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };
    for body in &bodies {
        let system_prompt = system_prompt(body);
        assert!(system_prompt.contains("## Global instructions\n\nGlobal rule from Agentty"));
        assert!(system_prompt.contains("## `AGENTS.md`\n\nRoot rule of the repository"));
    }
    assert!(!bodies[0].contains("Crates folder rule"));
    assert!(bodies[1].contains(r#"\"instruction_files\":[{\"content\":\"Crates folder rule\",\"path\":\"crates/AGENTS.md\"}]"#));
}

#[tokio::test]
async fn edit_mode_turn_without_the_sandbox_reports_why_and_continues() {
    // Arrange
    // This test process never dispatches the sandbox helper, so the native
    // sandbox is unavailable to every turn offering `bash`.
    let server = MockServer::start().await;
    respond(&server, "Say hello", answer("Hello"), 1).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let mut read_only = turn_request(worktree.path(), MUSE_MODEL, "Say hello");
    read_only.permission_mode = PermissionMode::ReadOnly;

    // Act
    let (result, events) = run_turn(
        &channel,
        "session-unsandboxed",
        turn_request(worktree.path(), MUSE_MODEL, "Say hello"),
    )
    .await;
    let (read_only_result, read_only_events) =
        run_turn(&channel, "session-read-only", read_only).await;

    // Assert
    let notices = |events: &[TurnEvent]| {
        events
            .iter()
            .filter_map(|event| match event {
                TurnEvent::Notice(notice) => Some(notice.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(result.expect("turn").assistant_message.answer, "Hello");
    assert_eq!(
        notices(&events),
        [TurnNotice::SandboxUnavailable {
            message: "Commands run without the sandbox. No native sandbox helper is configured."
                .to_string(),
            remedy: "Reinstall or update Agentty, which is missing its sandbox helper.".to_string(),
        }]
    );
    // A read-only turn offers no commands, so it has nothing to report.
    assert!(read_only_result.is_ok());
    assert_eq!(notices(&read_only_events), []);
}

#[tokio::test]
async fn read_only_turn_answers_writes_as_unavailable_and_continues() {
    // Arrange
    let server = MockServer::start().await;
    respond(
        &server,
        r#""tool_call_id":"call-write""#,
        answer("Left the notes unchanged"),
        1,
    )
    .await;
    respond(
        &server,
        "Edit something",
        tool_call(
            "call-write",
            "write",
            &json!({"path": "notes.txt", "patch": "--- /dev/null\n+++ b/notes.txt\n"}),
        ),
        2,
    )
    .await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let mut request = turn_request(worktree.path(), MUSE_MODEL, "Edit something");
    request.permission_mode = PermissionMode::ReadOnly;

    // Act
    let (result, events) = run_turn(&channel, "session-read-only", request).await;

    // Assert
    let result = result.expect("a denied write is answered and the turn continues");
    assert_eq!(result.assistant_message.answer, "Left the notes unchanged");
    assert!(!worktree.path().join("notes.txt").exists());
    let bodies = request_bodies(&server).await;
    assert!(
        bodies
            .iter()
            .any(|body| body.contains("tool `write` is not available in this turn")),
        "{bodies:?}"
    );
    let activity = events
        .iter()
        .filter_map(|event| match event {
            TurnEvent::Activity(activity) => Some((activity.name.as_str(), activity.status)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        activity,
        [
            ("write", ActivityStatus::Running),
            ("write", ActivityStatus::Failed)
        ]
    );
}

#[tokio::test]
async fn rejected_write_reports_a_failed_row_with_its_reason_after_its_narration() {
    // Arrange
    let server = MockServer::start().await;
    respond(
        &server,
        r#""tool_call_id":"call-write""#,
        answer("Could not edit the notes"),
        1,
    )
    .await;
    let narrated_write = ResponseTemplate::new(200).set_body_json(json!({
        "choices": [{
            "finish_reason": "tool_calls",
            "message": {
                "content": "Updating the notes",
                "tool_calls": [{
                    "id": "call-write",
                    "type": "function",
                    "function": {
                        "name": "write",
                        "arguments": json!({
                            "path": "notes.txt",
                            "patch": "--- a/notes.txt\n+++ b/notes.txt\n@@ -1 +1 @@\n-absent line\n+new line\n"
                        })
                        .to_string()
                    }
                }]
            }
        }],
        "usage": {"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12}
    }));
    respond(&server, "Edit the notes", narrated_write, 2).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    std::fs::write(worktree.path().join("notes.txt"), "hello\n").expect("notes");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));

    // Act
    let (result, events) = run_turn(
        &channel,
        "session-rejected-write",
        turn_request(worktree.path(), MUSE_MODEL, "Edit the notes"),
    )
    .await;

    // Assert
    assert_eq!(
        result.expect("turn").assistant_message.answer,
        "Could not edit the notes"
    );
    let narration = events
        .iter()
        .position(|event| {
            matches!(
                event,
                TurnEvent::Output(OutputEvent::Completed { text, .. }) if text == "Updating the notes"
            )
        })
        .expect("the narration should stream");
    let row_in = |status: ActivityStatus| {
        events
            .iter()
            .enumerate()
            .find_map(|(index, event)| match event {
                TurnEvent::Activity(row) if row.status == status => Some((index, row)),
                _ => None,
            })
            .expect("the write should report its row")
    };
    let (running_index, running) = row_in(ActivityStatus::Running);
    let (row_index, row) = row_in(ActivityStatus::Failed);
    assert!(
        narration < running_index && running_index < row_index,
        "{events:?}"
    );
    assert_eq!(
        (&running.attempt_id, &running.id),
        (&row.attempt_id, &row.id)
    );
    assert_eq!(row.facts.failure, Some(ActivityFailure::Rejected));
    assert_eq!(row.name, "write");
    assert_eq!(row.kind, ActivityKind::FileChange);
    assert_eq!(row.facts.target.as_deref(), Some("notes.txt"));
    assert!(
        row.facts
            .reason
            .as_deref()
            .is_some_and(|reason| reason.starts_with("invalid patch")),
        "{row:?}"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.path().join("notes.txt")).expect("notes"),
        "hello\n"
    );
}

#[tokio::test]
async fn missing_history_restarts_from_the_replay_transcript() {
    for request_kind in [
        AgentRequestKind::SessionStart,
        AgentRequestKind::SessionResume,
    ] {
        // Arrange
        let server = MockServer::start().await;
        respond(&server, "Continue please", answer("Continued"), 1).await;
        let data_root = tempfile::tempdir().expect("data root");
        let worktree = tempfile::tempdir().expect("worktree");
        let config = config(data_root.path(), environment(&server));
        let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
        let mut request = turn_request(worktree.path(), MUSE_MODEL, "Continue please");
        request.request_kind = request_kind;
        request.continuation =
            TurnContinuation::replaying("Earlier we renamed parse_config".into());

        // Act
        let (result, _) = run_turn(&channel, "session-replay", request).await;

        // Assert
        assert_eq!(
            result
                .expect("replayed turn should succeed")
                .assistant_message
                .answer,
            "Continued"
        );
        let bodies = request_bodies(&server).await;
        assert!(bodies[0].contains("Earlier we renamed parse_config"));
    }
}

#[tokio::test]
async fn missing_history_restarts_from_the_live_transcript() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "Continue please", answer("Continued"), 1).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let mut request = turn_request(worktree.path(), MUSE_MODEL, "Continue please");
    request.request_kind = AgentRequestKind::SessionResume;
    request.continuation = TurnContinuation::provider(
        Some(Arc::new(LiveText("Earlier we renamed parse_config"))),
        None,
        None,
        None,
    );

    // Act
    let (result, _) = run_turn(&channel, "session-live", request).await;

    // Assert
    result.expect("replayed turn should succeed");
    let bodies = request_bodies(&server).await;
    assert!(bodies[0].contains("Earlier we renamed parse_config"));
    assert!(bodies[0].contains(RESUME_BLOCK));
}

/// Opening line of the block that resumes a session from its transcript.
const RESUME_BLOCK: &str = "Continue from the supplied session context";

#[tokio::test]
async fn turn_failing_before_it_is_recorded_keeps_the_bootstrap_for_the_next_turn() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "Continue please", answer("Continued"), 1).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let resume_request = |prompt: &str| {
        let mut request = turn_request(worktree.path(), MUSE_MODEL, prompt);
        request.request_kind = AgentRequestKind::SessionResume;
        request.continuation =
            TurnContinuation::replaying("Earlier we renamed parse_config".into());

        request
    };
    let (oversized, _) = run_turn(
        &channel,
        "session-retry",
        resume_request(&"x".repeat(4 * 1024 * 1024)),
    )
    .await;

    // Act
    let (result, _) = run_turn(&channel, "session-retry", resume_request("Continue please")).await;

    // Assert
    assert!(oversized.is_err(), "the oversized turn should be rejected");
    assert!(data_root.path().join("session-retry/harness.db").is_file());
    assert_eq!(
        result
            .expect("retried turn should succeed")
            .assistant_message
            .answer,
        "Continued"
    );
    let bodies = request_bodies(&server).await;
    assert_eq!(bodies.len(), 1);
    assert!(bodies[0].contains("Earlier we renamed parse_config"));
}

#[tokio::test]
async fn model_change_switches_the_stored_session_with_only_the_target_key() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "Ask Qwen", answer("From Qwen"), 1).await;
    respond(&server, "Ask Muse", answer("From Muse"), 2).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let mut qwen_only = environment(&server);
    qwen_only.retain(|name, _| !name.starts_with("MODEL_"));
    let qwen_config = config(data_root.path(), qwen_only);
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let (first, _) = run_turn(
        &channel,
        "session-switch",
        turn_request(worktree.path(), MUSE_MODEL, "Ask Muse"),
    )
    .await;
    first.expect("first turn should succeed");
    let qwen_channel = create_agent_channel(AgentKind::Harness, None, Some(&qwen_config));

    // Act
    let mut request = turn_request(worktree.path(), QWEN_MODEL, "Ask Qwen");
    request.request_kind = AgentRequestKind::SessionResume;
    let (second, _) = run_turn(&qwen_channel, "session-switch", request).await;

    // Assert
    assert_eq!(
        second
            .expect("switched turn should succeed")
            .assistant_message
            .answer,
        "From Qwen"
    );
    let bodies = request_bodies(&server).await;
    assert!(bodies[1].contains(&format!(r#""model":"{QWEN_MODEL}""#)));
}

/// Returns a keyless environment pointing the OpenAI-compatible provider at
/// `server` and naming `served_model`.
fn local_environment(server: &MockServer, served_model: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("HOME".to_string(), "/tmp".to_string()),
        ("OPENAI_COMPATIBLE_BASE_URL".to_string(), server.uri()),
        (
            "OPENAI_COMPATIBLE_CONTEXT_WINDOW".to_string(),
            "40960".to_string(),
        ),
        (
            "OPENAI_COMPATIBLE_MODEL".to_string(),
            served_model.to_string(),
        ),
        (
            "PATH".to_string(),
            std::env::var("PATH").unwrap_or_default(),
        ),
    ])
}

#[tokio::test]
async fn openai_compatible_turn_reads_without_a_key_and_follows_the_served_model() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "Ask llama", answer("From llama"), 1).await;
    respond(
        &server,
        r#""tool_call_id":"call-read""#,
        answer("Notes read"),
        2,
    )
    .await;
    respond(
        &server,
        "Read the notes",
        tool_call("call-read", "read", &json!({"path": "notes.txt"})),
        3,
    )
    .await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    std::fs::write(worktree.path().join("notes.txt"), "local notes\n").expect("notes");
    let qwen_config = config(data_root.path(), local_environment(&server, "qwen3:latest"));
    let llama_config = config(data_root.path(), local_environment(&server, "llama3.2"));
    let qwen_channel = create_agent_channel(AgentKind::Harness, None, Some(&qwen_config));
    let llama_channel = create_agent_channel(AgentKind::Harness, None, Some(&llama_config));

    // Act
    let (first, _) = run_turn(
        &qwen_channel,
        "session-local",
        turn_request(worktree.path(), "openai-compatible", "Read the notes"),
    )
    .await;
    let mut follow_up = turn_request(worktree.path(), "openai-compatible", "Ask llama");
    follow_up.request_kind = AgentRequestKind::SessionResume;
    let (second, _) = run_turn(&llama_channel, "session-local", follow_up).await;

    // Assert
    assert_eq!(
        first
            .expect("local turn should succeed")
            .assistant_message
            .answer,
        "Notes read"
    );
    assert_eq!(
        second
            .expect("served-model change should switch the session")
            .assistant_message
            .answer,
        "From llama"
    );
    let requests = server.received_requests().await.unwrap_or_default();
    assert!(
        requests
            .iter()
            .all(|request| !request.headers.contains_key("authorization"))
    );
    assert_eq!(chat_requests(&server).await.len(), 3);
    let bodies = request_bodies(&server).await;
    assert!(bodies[0].contains(r#""model":"qwen3:latest""#));
    assert!(bodies[1].contains("local notes"));
    assert!(bodies[2].contains(r#""model":"llama3.2""#));
    assert!(bodies.iter().all(|body| !body.contains("prompt_cache_key")));
    assert!(bodies.iter().all(|body| !body.contains("reasoning_effort")));
    // A local server lists no output limit, so the default cap bounds each
    // response, lowered to the context the prompt leaves.
    assert!(bodies.iter().all(|body| {
        serde_json::from_str::<Value>(body)
            .ok()
            .and_then(|body| body["max_tokens"].as_u64())
            .is_some_and(|tokens| (1_024..=32_000).contains(&tokens))
    }));
}

/// Returns a terminal answer whose usage reports what the gateway charged
/// for it, as `OpenRouter` does.
fn charged_answer() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "choices": [{
            "finish_reason": "stop",
            "message": {"content": json!({"answer": "Charged", "questions": []}).to_string()}
        }],
        "usage": {"prompt_tokens": 30, "completion_tokens": 7, "total_tokens": 37,
                  "cost": 0.000_859_836}
    }))
}

#[tokio::test]
async fn openai_compatible_turn_costs_what_its_endpoint_reports() {
    // Arrange
    // A gateway reports what it charged for each response with its usage; a
    // local server reports none.
    let server = MockServer::start().await;
    respond(&server, "Ask the gateway", charged_answer(), 1).await;
    respond(&server, "Ask the local server", answer("Free"), 2).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), local_environment(&server, "qwen3:latest"));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let costs = |turn: Result<ag_contracts::TurnResult, String>| {
        turn.expect("turn should succeed")
            .usage
            .models
            .iter()
            .map(|model| model.cost)
            .collect::<Vec<_>>()
    };

    // Act
    let (gateway, _) = run_turn(
        &channel,
        "session-gateway",
        turn_request(worktree.path(), "openai-compatible", "Ask the gateway"),
    )
    .await;
    let (local, _) = run_turn(
        &channel,
        "session-local",
        turn_request(worktree.path(), "openai-compatible", "Ask the local server"),
    )
    .await;

    // Assert
    assert_eq!(
        costs(gateway),
        [Some(CostEstimate::new(CostBasis::EndpointReported, 860))]
    );
    assert_eq!(costs(local), [None]);
}

#[tokio::test]
async fn openai_compatible_turn_shows_tokens_only_with_the_reported_cost_switched_off() {
    // Arrange
    // A gateway that reports credits or another currency gives a wrong
    // dollar figure, which `OPENAI_COMPATIBLE_REPORTED_COST` turns off.
    let server = MockServer::start().await;
    respond(&server, "Ask the gateway", charged_answer(), 1).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let switched = |value: &str| {
        let mut environment = local_environment(&server, "qwen3:latest");
        environment.insert(
            "OPENAI_COMPATIBLE_REPORTED_COST".to_string(),
            value.to_string(),
        );

        create_agent_channel(
            AgentKind::Harness,
            None,
            Some(&config(data_root.path(), environment)),
        )
    };
    let request = || turn_request(worktree.path(), "openai-compatible", "Ask the gateway");

    // Act
    let (off, _) = run_turn(&switched("0"), "session-off", request()).await;
    let (invalid, _) = run_turn(&switched("credits"), "session-invalid", request()).await;

    // Assert
    let usage = off.expect("turn should succeed").usage;
    assert_eq!(
        (usage.input_tokens(), usage.output_tokens()),
        (30, 7),
        "the turn keeps its tokens"
    );
    assert_eq!(
        usage
            .models
            .iter()
            .map(|model| model.cost)
            .collect::<Vec<_>>(),
        [None]
    );
    let error = invalid.expect_err("an unknown switch should fail the turn");
    assert!(
        error.contains(
            "OPENAI_COMPATIBLE_REPORTED_COST must be `1`, `true`, `0`, or `false`, not `credits`"
        ),
        "{error}"
    );
    assert!(
        error.ends_with("Fix OPENAI_COMPATIBLE_REPORTED_COST before starting Agentty."),
        "{error}"
    );
}

/// Returns one streamed Responses API response completing with `items`.
fn responses_stream(items: &[Value]) -> ResponseTemplate {
    let mut events = items
        .iter()
        .map(|item| json!({"type": "response.output_item.done", "item": item}))
        .collect::<Vec<_>>();
    events.push(json!({
        "type": "response.completed",
        "response": {
            "id": "resp_turn",
            "status": "completed",
            "usage": {
                "input_tokens": 40,
                "input_tokens_details": {"cached_tokens": 32},
                "output_tokens": 8,
                "total_tokens": 48
            }
        }
    }));
    let body = events.iter().fold(String::new(), |mut body, event| {
        let _ = write!(body, "data: {event}\n\n");

        body
    });

    ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
}

/// Mounts one streamed Responses API response for requests containing
/// `marker`.
async fn respond_streamed(server: &MockServer, marker: &str, items: &[Value], priority: u8) {
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .and(body_string_contains(marker))
        .respond_with(responses_stream(items))
        .with_priority(priority)
        .mount(server)
        .await;
}

/// Returns an `OpenAI` key and an endpoint at `server`.
fn openai_environment(server: &MockServer) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("HOME".to_string(), "/tmp".to_string()),
        ("OPENAI_API_KEY".to_string(), "sk-openai".to_string()),
        (
            "OPENAI_BASE_URL".to_string(),
            format!("{}/v1", server.uri()),
        ),
        (
            "PATH".to_string(),
            std::env::var("PATH").unwrap_or_default(),
        ),
    ])
}

#[tokio::test]
async fn openai_turn_streams_responses_and_replays_reasoning_with_tool_results() {
    // Arrange
    let server = MockServer::start().await;
    let reasoning = json!({
        "type": "reasoning",
        "id": "rs_turn",
        "summary": [],
        "encrypted_content": "gAAAA-encrypted-turn-reasoning"
    });
    respond_streamed(
        &server,
        r#""type":"function_call_output""#,
        &[json!({
            "type": "message",
            "role": "assistant",
            "content": [{
                "type": "output_text",
                "text": json!({"answer": "Notes read", "questions": []}).to_string()
            }]
        })],
        1,
    )
    .await;
    respond_streamed(
        &server,
        "Read the notes",
        &[
            reasoning.clone(),
            json!({
                "type": "function_call",
                "call_id": "call_notes",
                "name": "read",
                "arguments": json!({"path": "notes.txt"}).to_string()
            }),
        ],
        2,
    )
    .await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    std::fs::write(worktree.path().join("notes.txt"), "hosted notes\n").expect("notes");
    let channel = create_agent_channel(
        AgentKind::Harness,
        None,
        Some(&config(data_root.path(), openai_environment(&server))),
    );

    // Act
    let (result, events) = run_turn(
        &channel,
        "session-openai",
        turn_request(worktree.path(), "gpt-6.1-sol", "Read the notes"),
    )
    .await;

    // Assert
    let result = result.expect("OpenAI turn should succeed");
    assert_eq!(result.assistant_message.answer, "Notes read");
    // Encrypted reasoning without a summary replays but is never shown.
    let shown = format!("{events:?}");
    assert!(shown.contains("Notes read"));
    assert!(!shown.contains("gAAAA-encrypted-turn-reasoning"));
    let requests = server.received_requests().await.unwrap_or_default();
    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|request| {
        request
            .headers
            .get("authorization")
            .is_some_and(|value| value == "Bearer sk-openai")
    }));
    let bodies = requests
        .iter()
        .map(|request| serde_json::from_slice::<Value>(&request.body).expect("JSON body"))
        .collect::<Vec<_>>();
    for body in &bodies {
        assert_eq!(body["model"], "gpt-6.1-sol");
        assert_eq!(body["store"], false);
        assert_eq!(body["stream"], true);
        assert_eq!(body["reasoning"], json!({"effort": "low"}));
        assert_eq!(body["input"][0]["role"], "developer");
        assert!(
            body["prompt_cache_key"]
                .as_str()
                .is_some_and(|key| key.starts_with("ag-session-"))
        );
    }
    let replayed = bodies[1]["input"]
        .as_array()
        .expect("input items")
        .iter()
        .collect::<Vec<_>>();
    let reasoning_at = replayed
        .iter()
        .position(|item| **item == reasoning)
        .expect("the turn's reasoning should be replayed");
    assert_eq!(replayed[reasoning_at + 1]["type"], "function_call");
    assert_eq!(replayed[reasoning_at + 1]["call_id"], "call_notes");
    assert_eq!(replayed[reasoning_at + 2]["type"], "function_call_output");
    assert!(
        replayed[reasoning_at + 2]["output"]
            .as_str()
            .is_some_and(|output| output.contains("hosted notes"))
    );
}

/// Returns one streamed Anthropic Messages response of the whole content
/// `blocks`, stopped for `stop_reason`.
fn messages_stream(blocks: &[Value], stop_reason: &str) -> ResponseTemplate {
    let mut events = vec![json!({
        "type": "message_start",
        "message": {
            "id": "msg_turn",
            "model": CLAUDE_MODEL,
            "content": [],
            "usage": {"input_tokens": 8, "cache_read_input_tokens": 32, "output_tokens": 1}
        }
    })];
    for (index, block) in blocks.iter().enumerate() {
        let (started, deltas) = match block["type"].as_str() {
            Some("thinking") => (
                json!({"type": "thinking", "thinking": "", "signature": ""}),
                vec![
                    json!({"type": "thinking_delta", "thinking": block["thinking"]}),
                    json!({"type": "signature_delta", "signature": block["signature"]}),
                ],
            ),
            Some("tool_use") => (
                json!({"type": "tool_use", "id": block["id"], "name": block["name"], "input": {}}),
                vec![json!({
                    "type": "input_json_delta",
                    "partial_json": block["input"].to_string()
                })],
            ),
            _ => (
                json!({"type": "text", "text": ""}),
                vec![json!({"type": "text_delta", "text": block["text"]})],
            ),
        };
        events
            .push(json!({"type": "content_block_start", "index": index, "content_block": started}));
        events.extend(
            deltas.into_iter().map(
                |delta| json!({"type": "content_block_delta", "index": index, "delta": delta}),
            ),
        );
        events.push(json!({"type": "content_block_stop", "index": index}));
    }
    events.push(json!({
        "type": "message_delta",
        "delta": {"stop_reason": stop_reason},
        "usage": {"output_tokens": 8}
    }));
    events.push(json!({"type": "message_stop"}));
    let body = events.iter().fold(String::new(), |mut body, event| {
        let kind = event["type"].as_str().unwrap_or_default();
        let _ = write!(body, "event: {kind}\ndata: {event}\n\n");

        body
    });

    ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
}

/// Mounts one streamed Anthropic Messages response for requests containing
/// `marker`.
async fn respond_with_messages(
    server: &MockServer,
    marker: &str,
    response: ResponseTemplate,
    priority: u8,
) {
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(body_string_contains(marker))
        .respond_with(response)
        .with_priority(priority)
        .mount(server)
        .await;
}

/// Scripts a Messages server whose first turn opens with `thinking` and a
/// `read` of `notes.txt` before answering, and whose follow-up turn answers
/// directly.
async fn claude_notes_server(thinking: &Value) -> MockServer {
    let server = MockServer::start().await;
    let answer = |text: &str| {
        messages_stream(
            &[json!({
                "type": "text",
                "text": json!({"answer": text, "questions": []}).to_string()
            })],
            "end_turn",
        )
    };
    respond_with_messages(&server, "Summarize them", answer("Notes summarized"), 1).await;
    respond_with_messages(&server, r#""type":"tool_result""#, answer("Notes read"), 2).await;
    respond_with_messages(
        &server,
        "Read the notes",
        messages_stream(
            &[
                thinking.clone(),
                json!({
                    "type": "tool_use",
                    "id": "toolu_notes",
                    "name": "read",
                    "input": {"path": "notes.txt"}
                }),
            ],
            "tool_use",
        ),
        3,
    )
    .await;

    server
}

/// Returns an Anthropic key and an endpoint at `server`.
fn anthropic_environment(server: &MockServer) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("ANTHROPIC_API_KEY".to_string(), "sk-ant-key".to_string()),
        (
            "ANTHROPIC_BASE_URL".to_string(),
            format!("{}/v1", server.uri()),
        ),
        ("HOME".to_string(), "/tmp".to_string()),
        (
            "PATH".to_string(),
            std::env::var("PATH").unwrap_or_default(),
        ),
    ])
}

/// Returns `value` without the `cache_control` breakpoints, which move to
/// the end of each request.
fn without_cache_control(value: &Value) -> Value {
    match value {
        Value::Array(items) => items.iter().map(without_cache_control).collect(),
        Value::Object(fields) => fields
            .iter()
            .filter(|(name, _)| *name != "cache_control")
            .map(|(name, field)| (name.clone(), without_cache_control(field)))
            .collect(),
        other => other.clone(),
    }
}

#[tokio::test]
async fn claude_utility_sends_the_shared_prompt_as_a_cached_block_before_its_instruction() {
    // Arrange
    let server = MockServer::start().await;
    respond_with_messages(
        &server,
        "Shared review prompt",
        messages_stream(
            &[json!({"type": "text", "text": json!({"answer": "Done"}).to_string()})],
            "end_turn",
        ),
        1,
    )
    .await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let client = RealOneShotClient::new(None)
        .with_native_harness(config(data_root.path(), anthropic_environment(&server)));
    let request = |prompt: &str, instruction: Option<&str>| OneShotRequest {
        instruction: instruction.map(str::to_string),
        model: CLAUDE_MODEL.to_string(),
        prompt: prompt.to_string(),
        ..utility_request(worktree.path(), None)
    };

    // Act
    let split = client
        .submit(request("Shared review prompt", Some("Reduce review.")))
        .await;
    let whole = client
        .submit(request("Shared review prompt\n\nReduce review.", None))
        .await;

    // Assert
    assert!(split.is_ok() && whole.is_ok());
    let bodies = messages_bodies(&server).await;
    let split = bodies[0]["messages"][0]["content"]
        .as_array()
        .expect("split blocks");
    let breakpoint = json!({"type": "ephemeral"});
    assert_eq!(split.len(), 2);
    assert!(
        split[0]["text"]
            .as_str()
            .is_some_and(|text| text.ends_with("Shared review prompt"))
    );
    assert_eq!(split[0]["cache_control"], breakpoint);
    assert_eq!(split[1]["text"], "Reduce review.");
    // The two blocks join into exactly the text a whole prompt sends.
    let whole = &bodies[1]["messages"][0]["content"];
    assert_eq!(
        whole[0]["text"].as_str().expect("whole text"),
        format!(
            "{}\n\n{}",
            split[0]["text"].as_str().expect("shared text"),
            split[1]["text"].as_str().expect("instruction text")
        )
    );
}

/// Returns the JSON bodies of every Messages request `server` received, in
/// order.
async fn messages_bodies(server: &MockServer) -> Vec<Value> {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter_map(|request| serde_json::from_slice::<Value>(&request.body).ok())
        .collect()
}

#[tokio::test]
async fn claude_turn_streams_messages_and_replays_signed_thinking_with_tool_results() {
    // Arrange
    let thinking = json!({
        "type": "thinking",
        "thinking": "The notes file holds the answer.",
        "signature": "sig-turn-thinking"
    });
    let server = claude_notes_server(&thinking).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    std::fs::write(worktree.path().join("notes.txt"), "hosted notes\n").expect("notes");
    let channel = create_agent_channel(
        AgentKind::Harness,
        None,
        Some(&config(data_root.path(), anthropic_environment(&server))),
    );
    // Each turn charges the shared budget one call, however many model
    // requests it sends, like a turn of an external backend.
    let budget = ProviderCallBudget::new(8);
    let budgeted = |prompt: &str, continuation: TurnContinuation| TurnRequest {
        continuation,
        provider_call_budget: Some(budget.clone()),
        ..turn_request(worktree.path(), CLAUDE_MODEL, prompt)
    };

    // Act
    let (first, _) = run_turn(
        &channel,
        "session-claude",
        budgeted("Read the notes", TurnContinuation::fresh()),
    )
    .await;
    let first = first.expect("Claude turn should succeed");
    let (second, _) = run_turn(
        &channel,
        "session-claude",
        budgeted(
            "Summarize them",
            continuing(first.provider_conversation_id.clone()),
        ),
    )
    .await;

    // Assert
    assert_eq!(first.assistant_message.answer, "Notes read");
    let second = second.expect("the follow-up Claude turn should succeed");
    assert_eq!(second.assistant_message.answer, "Notes summarized");
    let requests = server.received_requests().await.unwrap_or_default();
    assert_eq!(requests.len(), 3);
    assert_eq!(budget.remaining(), 6);
    assert!(requests.iter().all(|request| {
        request
            .headers
            .get("x-api-key")
            .is_some_and(|value| value == "sk-ant-key")
            && request.headers.get("authorization").is_none()
    }));
    let bodies = requests
        .iter()
        .map(|request| serde_json::from_slice::<Value>(&request.body).expect("JSON body"))
        .collect::<Vec<_>>();
    for body in &bodies {
        assert_eq!(body["model"], CLAUDE_MODEL);
        assert_eq!(body["stream"], true);
        // 30% of Claude's 128,000-token output limit, well inside its
        // context.
        assert_eq!(body["max_tokens"], 38_400);
        assert_eq!(body["output_config"]["effort"], "low");
        // Claude states the schema in its prompt instead of constraining
        // decoding, which loops inside long JSON strings.
        assert_eq!(body["output_config"].get("format"), None);
        let system = body["system"].as_array().expect("system blocks");
        assert!(system.last().is_some_and(|block| {
            block["text"]
                .as_str()
                .is_some_and(|text| text.contains("reply with only a JSON object"))
        }));
        // Claude Opus 5.5 checks thinking bindings only for newer accounts,
        // so an unchanged history leaves the binding to the account.
        assert_eq!(body["thinking"].get("block_binding"), None);
    }
    assert!(
        requests
            .iter()
            .all(|request| !request.headers.contains_key("anthropic-beta"))
    );
    let replayed = bodies[1]["messages"].as_array().expect("messages");
    let assistant = replayed
        .iter()
        .position(|message| message["role"] == "assistant")
        .expect("the tool call should be replayed");
    assert_eq!(replayed[assistant]["content"][0], thinking);
    assert_eq!(replayed[assistant]["content"][1]["type"], "tool_use");
    assert_eq!(replayed[assistant]["content"][1]["id"], "toolu_notes");
    let tool_result = &replayed[assistant + 1]["content"][0];
    assert_eq!(tool_result["type"], "tool_result");
    assert_eq!(tool_result["tool_use_id"], "toolu_notes");
    assert!(tool_result.to_string().contains("hosted notes"));
    // The follow-up turn only grows the first turn's request, so its signed
    // thinking stays valid.
    let earlier = without_cache_control(&bodies[1]["messages"]);
    let later = without_cache_control(&bodies[2]["messages"]);
    let earlier = earlier.as_array().expect("messages");
    assert_eq!(
        later.as_array().expect("messages")[..earlier.len()],
        earlier[..]
    );
}

/// Model of the Muse provider other than [`MUSE_MODEL`].
const MUSE_DELEGATE_MODEL: &str = "muse-spark-1.3-contributor";
/// Line of `notes.txt` a delegated child cites.
const DELEGATED_FACT: &str = "The harness keeps its history in harness.db";
/// Start of the system prompt only a delegated child receives.
const CHILD_PROMPT: &str = "You answer one question about a repository";

/// Scripts `server` for a session turn that delegates one question: the
/// lead calls `delegate` for `Find the history`, the child cites
/// [`DELEGATED_FACT`] in `notes.txt`, and the lead then answers; every
/// other prompt gets a plain answer.
async fn delegating_server() -> MockServer {
    let server = MockServer::start().await;
    let child_answer = json!({
        "summary": "History is in harness.db.",
        "found": true,
        "locations": [{"path": "notes.txt", "line": 1, "quote": DELEGATED_FACT}]
    });
    respond(
        &server,
        CHILD_PROMPT,
        ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {"content": child_answer.to_string()}
            }],
            "usage": {"prompt_tokens": 20, "completion_tokens": 5, "total_tokens": 25}
        })),
        1,
    )
    .await;
    respond(
        &server,
        r#""tool_call_id":"call-delegate""#,
        answer("In harness.db"),
        2,
    )
    .await;
    respond(
        &server,
        "Find the history",
        tool_call(
            "call-delegate",
            "delegate",
            &json!({"question": "Where is the history kept?"}),
        ),
        3,
    )
    .await;
    respond(&server, "Say hello", answer("Hello"), 4).await;

    server
}

/// Creates a worktree whose `notes.txt` holds [`DELEGATED_FACT`], so the
/// answer the scripted child cites verifies without a correction.
fn delegating_worktree() -> std::io::Result<tempfile::TempDir> {
    let worktree = tempfile::tempdir()?;
    std::fs::write(
        worktree.path().join("notes.txt"),
        format!("{DELEGATED_FACT}\n"),
    )?;

    Ok(worktree)
}

/// Returns a turn request for `Find the history` on [`MUSE_MODEL`] that
/// delegates to `model`.
fn delegating_request(folder: &Path, model: Option<&str>) -> TurnRequest {
    let mut request = turn_request(folder, MUSE_MODEL, "Find the history");
    request.delegation = Delegation::On {
        model: model.map(str::to_string),
    };

    request
}

/// Returns the model each delegated child request in `bodies` was sent to.
fn child_models(bodies: &[String]) -> Vec<String> {
    bodies
        .iter()
        .filter(|body| body.contains(CHILD_PROMPT))
        .filter_map(|body| serde_json::from_str::<Value>(body).ok())
        .filter_map(|body| body["model"].as_str().map(str::to_string))
        .collect()
}

#[tokio::test]
async fn delegating_turn_answers_from_a_child_on_the_named_model() {
    // Arrange
    let server = delegating_server().await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = delegating_worktree().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));

    // Act
    let (plain, _) = run_turn(
        &channel,
        "session-plain",
        turn_request(worktree.path(), MUSE_MODEL, "Say hello"),
    )
    .await;
    let plain_bodies = request_bodies(&server).await;
    let (delegated, events) = run_turn(
        &channel,
        "session-delegating",
        delegating_request(worktree.path(), Some(MUSE_DELEGATE_MODEL)),
    )
    .await;
    let (same_model, _) = run_turn(
        &channel,
        "session-same-model",
        delegating_request(worktree.path(), None),
    )
    .await;

    // Assert
    plain.expect("plain turn should succeed");
    // Without delegation the request offers the tools it always did.
    assert_eq!(plain_bodies.len(), 1);
    assert!(!plain_bodies[0].contains(r#""name":"delegate""#));
    let delegated = delegated.expect("delegating turn should succeed");
    assert_eq!(delegated.assistant_message.answer, "In harness.db");
    same_model.expect("turn delegating to its own model should succeed");
    let bodies = request_bodies(&server).await;
    assert!(bodies[1].contains(r#""name":"delegate""#));
    assert_eq!(child_models(&bodies), [MUSE_DELEGATE_MODEL, MUSE_MODEL]);
    // The child's request counts under the model that answered it, and the
    // turn's total includes it.
    let usage = &delegated.usage;
    let child_usage = usage
        .models
        .iter()
        .find(|model| model.model == MUSE_DELEGATE_MODEL)
        .expect("child model usage");
    assert_eq!((child_usage.requests, child_usage.input_tokens), (1, 20));
    assert_eq!(usage.total().map(|total| total.requests), Some(3));
    assert_eq!(usage.input_tokens(), 10 + 20 + 30);
    let report: Value =
        serde_json::from_str(delegated.harness_report.as_deref().expect("harness report"))
            .expect("report JSON");
    let delegated_requests = report["model_requests"]
        .as_array()
        .expect("model requests")
        .iter()
        .filter(|request| request["delegate_call_id"] == "call-delegate")
        .collect::<Vec<_>>();
    assert_eq!(delegated_requests.len(), 1, "{report}");
    assert_eq!(
        delegated_requests[0]["model"],
        format!("muse/{MUSE_DELEGATE_MODEL}")
    );
    // The call is one tool row; the child adds none.
    let rows = events
        .iter()
        .filter_map(|event| match event {
            TurnEvent::Activity(row) => Some(row),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[1].name, "delegate");
    assert_eq!(rows[1].status, ActivityStatus::Completed);
    assert_eq!(
        rows[1].facts.target.as_deref(),
        Some("verified, 1 requests, 0 tool calls · Where is the history kept?")
    );
}

#[tokio::test]
async fn resumed_and_switched_sessions_delegate_to_the_named_model() {
    // Arrange
    let server = delegating_server().await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = delegating_worktree().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    for (session_id, model) in [
        ("session-resumed", MUSE_MODEL),
        ("session-switched", QWEN_MODEL),
    ] {
        let (first, _) = run_turn(
            &channel,
            session_id,
            turn_request(worktree.path(), model, "Say hello"),
        )
        .await;
        first.expect("first turn should succeed");
    }

    // Act
    let mut answers = Vec::new();
    for session_id in ["session-resumed", "session-switched"] {
        let mut request = delegating_request(worktree.path(), Some(MUSE_DELEGATE_MODEL));
        request.request_kind = AgentRequestKind::SessionResume;
        let (result, _) = run_turn(&channel, session_id, request).await;
        answers.push(result.map(|result| result.assistant_message.answer));
    }

    // Assert
    assert_eq!(
        answers,
        [
            Ok("In harness.db".to_string()),
            Ok("In harness.db".to_string())
        ]
    );
    assert_eq!(
        child_models(&request_bodies(&server).await),
        [MUSE_DELEGATE_MODEL, MUSE_DELEGATE_MODEL]
    );
}

#[tokio::test]
async fn an_unusable_delegate_model_fails_the_turn_before_any_provider_call() {
    // Arrange
    let server = delegating_server().await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let cases = [
        (
            "session-other-provider",
            QWEN_MODEL,
            "Cannot delegate to model `qwen-plus`: provider `qwen` serves it, and delegated \
             questions stay with the session model's provider `muse`.",
        ),
        (
            "session-unknown",
            "gemini-4-argon",
            "Cannot delegate to model `gemini-4-argon`: The harness does not serve model \
             `gemini-4-argon`.",
        ),
    ];

    for (session_id, model, expected) in cases {
        // Act
        let (result, _) = run_turn(
            &channel,
            session_id,
            delegating_request(worktree.path(), Some(model)),
        )
        .await;

        // Assert
        assert_eq!(result.err().as_deref(), Some(expected));
    }
    assert_eq!(request_bodies(&server).await, Vec::<String>::new());
}

#[tokio::test]
async fn configuration_failures_stop_before_any_provider_call() {
    // Arrange
    let server = MockServer::start().await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let keyless_root = tempfile::tempdir().expect("keyless data root");
    let mut without_key = environment(&server);
    without_key.remove("MODEL_API_KEY");
    let missing_key = create_agent_channel(
        AgentKind::Harness,
        None,
        Some(&config(keyless_root.path(), without_key)),
    );
    let channel = create_agent_channel(
        AgentKind::Harness,
        None,
        Some(&config(data_root.path(), environment(&server))),
    );
    let mut mcp_request = turn_request(worktree.path(), MUSE_MODEL, "Hi");
    mcp_request.execution_policy = ExecutionPolicy {
        mcp: McpPolicy::Disabled,
        ..ExecutionPolicy::default()
    };

    // Act
    let (key_error, _) = run_turn(
        &missing_key,
        "session-key",
        turn_request(worktree.path(), MUSE_MODEL, "Hi"),
    )
    .await;
    let (mcp_error, _) = run_turn(&channel, "session-mcp", mcp_request).await;
    let (model_error, _) = run_turn(
        &channel,
        "session-model",
        turn_request(worktree.path(), "gpt-5.3-codex-spark", "Hi"),
    )
    .await;
    let (openai_key_error, _) = run_turn(
        &channel,
        "session-openai-key",
        turn_request(worktree.path(), "gpt-6.1-sol", "Hi"),
    )
    .await;
    let (id_error, _) = run_turn(
        &channel,
        "../escape",
        turn_request(worktree.path(), MUSE_MODEL, "Hi"),
    )
    .await;

    // Assert
    let key_error = key_error.expect_err("missing key should fail");
    assert!(key_error.contains("MODEL_API_KEY"), "{key_error}");
    assert!(mcp_error.is_err());
    assert!(
        model_error
            .expect_err("unknown model should fail")
            .contains("does not serve model")
    );
    let openai_key_error = openai_key_error.expect_err("missing OpenAI key should fail");
    assert!(
        openai_key_error.contains("Pick the model with `/model` to paste its API key"),
        "{openai_key_error}"
    );
    assert!(
        id_error
            .expect_err("path-like id should fail")
            .contains("Invalid harness session id")
    );
    assert_eq!(request_bodies(&server).await, Vec::<String>::new());
}

/// Session turn left running a 30-second `bash` command.
struct RunningBashTurn {
    events: mpsc::UnboundedReceiver<TurnEvent>,
    task: JoinHandle<Result<ag_contracts::TurnResult, AgentError>>,
}

/// Scripts `server` to answer `prompt` with a slow `bash` call, starts that
/// session turn on `channel`, and waits until the command is running.
async fn start_running_bash_turn(
    server: &MockServer,
    channel: &Arc<dyn AgentChannel>,
    worktree: &Path,
    session_id: &str,
    prompt: &str,
) -> RunningBashTurn {
    respond(
        server,
        prompt,
        tool_call("call-sleep", "bash", &json!({"command": "sleep 30"})),
        1,
    )
    .await;
    let (events_tx, mut events) = mpsc::unbounded_channel();
    let task = tokio::spawn(channel.run_turn(
        session_id.to_string(),
        turn_request(worktree, MUSE_MODEL, prompt),
        events_tx,
    ));
    let bash_running = async {
        while let Some(event) = events.recv().await {
            if matches!(
                &event,
                TurnEvent::Activity(activity)
                    if activity.name == "bash" && activity.status == ActivityStatus::Running
            ) {
                return;
            }
        }
    };
    let started = tokio::time::timeout(Duration::from_secs(10), bash_running).await;
    assert!(started.is_ok(), "the bash command should start running");

    RunningBashTurn { events, task }
}

#[tokio::test]
async fn shutdown_cancels_a_running_command_and_waits_for_cleanup() {
    // Arrange
    let server = MockServer::start().await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let RunningBashTurn {
        events: mut events_rx,
        task: running,
    } = start_running_bash_turn(
        &server,
        &channel,
        worktree.path(),
        "session-cancel",
        "Run slowly",
    )
    .await;

    // Act
    running.abort();
    let shutdown = tokio::time::timeout(
        Duration::from_secs(10),
        channel.shutdown_session("session-cancel".to_string()),
    )
    .await;
    let repeated = channel.shutdown_session("session-cancel".to_string()).await;

    // Assert
    assert!(matches!(shutdown, Ok(Ok(()))), "{shutdown:?}");
    assert!(repeated.is_ok());
    // The aborted turn stops forwarding its run's events, so its row stays
    // running and the host settles it when the event stream closes.
    let mut settled = false;
    while let Ok(event) = events_rx.try_recv() {
        settled |= matches!(
            event,
            TurnEvent::Activity(activity)
                if activity.name == "bash" && activity.status != ActivityStatus::Running
        );
    }
    assert!(!settled);
}

#[tokio::test]
async fn shutdown_during_a_running_turn_reports_it_interrupted() {
    // Arrange
    let server = MockServer::start().await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let running = start_running_bash_turn(
        &server,
        &channel,
        worktree.path(),
        "session-stop",
        "Run until stopped",
    )
    .await;

    // Act
    let shutdown = tokio::time::timeout(
        Duration::from_secs(10),
        channel.shutdown_session("session-stop".to_string()),
    )
    .await;
    let result = tokio::time::timeout(Duration::from_secs(10), running.task)
        .await
        .expect("cancelled turn should finish")
        .expect("turn task should not panic");

    // Assert
    assert!(matches!(shutdown, Ok(Ok(()))), "{shutdown:?}");
    assert!(
        matches!(&result, Err(AgentError::InterruptedByUser(message)) if message.starts_with("[Stopped]")),
        "{result:?}"
    );
}

#[tokio::test]
async fn overloaded_provider_is_retried_after_the_requested_wait() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains("Busy provider"))
        .respond_with(ResponseTemplate::new(503).insert_header("Retry-After", "1"))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    // The retried request stays in flight long enough for the turn to say
    // that its wait is over.
    respond(
        &server,
        "Busy provider",
        answer("Recovered").set_delay(Duration::from_millis(500)),
        2,
    )
    .await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let started = std::time::Instant::now();

    // Act
    let (result, events) = run_turn(
        &channel,
        "session-overloaded",
        turn_request(worktree.path(), MUSE_MODEL, "Busy provider"),
    )
    .await;

    // Assert
    let result = result.expect("a retried overloaded provider should answer");
    assert_eq!(result.assistant_message.answer, "Recovered");
    let progress: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            TurnEvent::ThoughtDelta(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        progress[progress.len() - 2..],
        [
            "Provider overloaded · retrying in 1s",
            "Waiting for the model"
        ],
        "{progress:?}"
    );
    assert!(started.elapsed() >= Duration::from_secs(1));
    assert_eq!(chat_requests(&server).await.len(), 2);
}

#[tokio::test]
async fn failed_shutdown_cleanup_is_retried_before_the_next_turn() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "Next question", answer("Recovered"), 1).await;
    respond(
        &server,
        "Run slowly",
        tool_call("call-sleep", "bash", &json!({"command": "sleep 30"})),
        2,
    )
    .await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let (events_tx, mut events_rx) = mpsc::unbounded_channel();
    let running = tokio::spawn(channel.run_turn(
        "session-stop".to_string(),
        turn_request(worktree.path(), MUSE_MODEL, "Run slowly"),
        events_tx,
    ));
    while let Some(event) = events_rx.recv().await {
        if matches!(
            &event,
            TurnEvent::Activity(activity)
                if activity.name == "bash" && activity.status == ActivityStatus::Running
        ) {
            break;
        }
    }
    let pool = sqlx::SqlitePool::connect_with(session_database_options(
        &data_root.path().join("session-stop/harness.db"),
    ))
    .await
    .expect("session database");
    sqlx::query(
        "CREATE TRIGGER fail_outcome BEFORE UPDATE OF outcome ON session_command BEGIN SELECT \
         RAISE(FAIL, 'injected outcome failure'); END",
    )
    .execute(&pool)
    .await
    .expect("outcome fault");
    // ToolRequested precedes command admission. Wait for the durable intent
    // so cancellation cannot skip the outcome write this test must fail.
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let admitted = sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM session_command WHERE session_id = 'session-stop' \
                 AND outcome IS NULL)",
            )
            .fetch_one(&pool)
            .await
            .expect("command admission");
            if admitted {
                break;
            }
        }
    })
    .await
    .expect("command must be journaled before cancellation");

    // Act
    running.abort();
    let cancelled = running.await.expect_err("running turn should be cancelled");
    let shutdown = channel.shutdown_session("session-stop".to_string()).await;
    let pending = sqlx::query_scalar::<_, bool>(
        "SELECT outcome IS NULL AND unresolved = 1 FROM session_command WHERE session_id = \
         'session-stop'",
    )
    .fetch_one(&pool)
    .await
    .expect("unresolved command");
    sqlx::query("DROP TRIGGER fail_outcome")
        .execute(&pool)
        .await
        .expect("remove outcome fault");
    let mut request = turn_request(worktree.path(), MUSE_MODEL, "Next question");
    request.request_kind = AgentRequestKind::SessionResume;
    let (recovered, _) = run_turn(&channel, "session-stop", request).await;
    let recorded = sqlx::query_scalar::<_, bool>(
        "SELECT outcome IS NOT NULL AND unresolved = 0 FROM session_command WHERE session_id = \
         'session-stop'",
    )
    .fetch_one(&pool)
    .await
    .expect("recorded command outcome");
    pool.close().await;

    // Assert
    assert!(cancelled.is_cancelled());
    let shutdown = shutdown.expect_err("unrecorded command outcome should fail the shutdown");
    assert!(
        shutdown.to_string().contains("Harness turn cleanup failed"),
        "{shutdown}"
    );
    assert!(
        pending,
        "failed shutdown must retain the unresolved command"
    );
    assert!(recorded, "the next turn must persist the retried outcome");
    assert_eq!(
        recovered
            .expect("next turn should be admitted after cleanup is retried")
            .assistant_message
            .answer,
        "Recovered"
    );
}

#[tokio::test]
async fn failed_command_cleanup_is_retried_by_shutdown_and_the_next_turn() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "Next question", answer("Recovered"), 1).await;
    respond(
        &server,
        r#""tool_call_id":"call-printf""#,
        answer("Printed"),
        2,
    )
    .await;
    respond(
        &server,
        "Run printf",
        tool_call("call-printf", "bash", &json!({"command": "printf hi"})),
        3,
    )
    .await;
    respond(&server, "First question", answer("First answer"), 4).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let resume_request = |prompt: &str| {
        let mut request = turn_request(worktree.path(), MUSE_MODEL, prompt);
        request.request_kind = AgentRequestKind::SessionResume;

        request
    };
    let (first, _) = run_turn(
        &channel,
        "session-cleanup",
        turn_request(worktree.path(), MUSE_MODEL, "First question"),
    )
    .await;
    first.expect("first turn should succeed");
    let pool = sqlx::SqlitePool::connect_with(session_database_options(
        &data_root.path().join("session-cleanup/harness.db"),
    ))
    .await
    .expect("session database");
    sqlx::query(
        "CREATE TRIGGER fail_outcome BEFORE UPDATE OF outcome ON session_command BEGIN SELECT \
         RAISE(FAIL, 'injected outcome failure'); END",
    )
    .execute(&pool)
    .await
    .expect("outcome fault");
    let (failed, _) = run_turn(&channel, "session-cleanup", resume_request("Run printf")).await;

    // Act
    let still_failing = channel
        .shutdown_session("session-cleanup".to_string())
        .await;
    sqlx::query("DROP TRIGGER fail_outcome")
        .execute(&pool)
        .await
        .expect("remove outcome fault");
    pool.close().await;
    let (recovered, _) =
        run_turn(&channel, "session-cleanup", resume_request("Next question")).await;

    // Assert
    let failed = failed.expect_err("unrecorded command outcome should fail the turn");
    assert!(failed.contains("Harness turn cleanup failed"), "{failed}");
    let still_failing = still_failing.expect_err("a retry under the fault should fail again");
    assert!(
        still_failing
            .to_string()
            .contains("Harness turn cleanup failed"),
        "{still_failing}"
    );
    assert_eq!(
        recovered
            .expect("next turn should be admitted after cleanup is retried")
            .assistant_message
            .answer,
        "Recovered"
    );
}

#[tokio::test]
async fn unreadable_history_fails_the_turn() {
    // Arrange
    let server = MockServer::start().await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    std::fs::create_dir_all(data_root.path().join("session-corrupt/harness.db"))
        .expect("directory in place of the database");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));

    // Act
    let (result, _) = run_turn(
        &channel,
        "session-corrupt",
        turn_request(worktree.path(), MUSE_MODEL, "Hi"),
    )
    .await;

    // Assert
    assert!(
        result
            .expect_err("unreadable history should fail")
            .contains("Failed to resume the harness session")
    );
    assert_eq!(request_bodies(&server).await, Vec::<String>::new());
}

/// Runs `prompts` as consecutive turns of `session_id`, each resuming with the
/// previous turn's provider conversation id, and returns the last one's or
/// the first turn failure.
async fn run_session_turns(
    channel: &Arc<dyn AgentChannel>,
    worktree: &Path,
    session_id: &str,
    prompts: &[&str],
) -> Result<Option<String>, String> {
    let mut provider_conversation_id = None;
    for prompt in prompts {
        let mut request = turn_request(worktree, MUSE_MODEL, prompt);
        if provider_conversation_id.is_some() {
            request.request_kind = AgentRequestKind::SessionResume;
            request.continuation = continuing(provider_conversation_id);
        }
        let (result, _) = run_turn(channel, session_id, request).await;
        provider_conversation_id = result?.provider_conversation_id;
    }

    Ok(provider_conversation_id)
}

/// Runs `statement` against the harness database of `session_id`.
async fn execute_in_session_database(
    data_root: &Path,
    session_id: &str,
    statement: &'static str,
) -> Result<(), sqlx::Error> {
    let pool = sqlx::SqlitePool::connect_with(session_database_options(
        &data_root.join(session_id).join("harness.db"),
    ))
    .await?;
    sqlx::query(statement).execute(&pool).await?;
    pool.close().await;

    Ok(())
}

/// Returns connection options for a harness database that wait for the
/// harness's locks as long as the harness waits for theirs.
fn session_database_options(database_path: &Path) -> sqlx::sqlite::SqliteConnectOptions {
    sqlx::sqlite::SqliteConnectOptions::new()
        .filename(database_path)
        .busy_timeout(SQLITE_BUSY_TIMEOUT)
}

/// Returns a session resume of `prompt` continuing `provider_conversation_id`
/// with an Agentty replay transcript.
fn resume_with_replay(
    worktree: &Path,
    prompt: &str,
    provider_conversation_id: Option<String>,
) -> TurnRequest {
    let mut request = turn_request(worktree, MUSE_MODEL, prompt);
    request.request_kind = AgentRequestKind::SessionResume;
    request.continuation = TurnContinuation::provider(
        None,
        None,
        provider_conversation_id,
        Some("Agentty replay transcript".to_string()),
    );

    request
}

#[tokio::test]
async fn history_outside_the_replay_window_resends_the_contract_without_the_replay_transcript() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "Next question", answer("Next answer"), 1).await;
    respond(&server, "First question", answer("First answer"), 2).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let provider_conversation_id = run_session_turns(
        &channel,
        worktree.path(),
        "session-window",
        &["First question"],
    )
    .await
    .expect("first turn should succeed");
    // The finished turn stays stored but leaves the replay window.
    execute_in_session_database(
        data_root.path(),
        "session-window",
        "UPDATE session SET history_start = 1",
    )
    .await
    .expect("move the replay window past the turn");

    // Act
    let (result, _) = run_turn(
        &channel,
        "session-window",
        resume_with_replay(worktree.path(), "Next question", provider_conversation_id),
    )
    .await;

    // Assert
    result.expect("resumed turn should succeed");
    let bodies = request_bodies(&server).await;
    let resumed = bodies.last().expect("resumed request");
    assert!(!resumed.contains("First answer"), "{resumed}");
    assert!(!resumed.contains("Agentty replay transcript"), "{resumed}");
    assert_eq!(resumed.matches(FULL_CONTRACT).count(), 1);
}

#[tokio::test]
async fn unreadable_transcript_resends_the_contract_without_the_replay_transcript() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "Third question", answer("Third answer"), 1).await;
    respond(&server, "Second question", answer("Second answer"), 2).await;
    respond(&server, "First question", answer("First answer"), 3).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let provider_conversation_id = run_session_turns(
        &channel,
        worktree.path(),
        "session-transcript",
        &["First question", "Second question"],
    )
    .await
    .expect("earlier turns should succeed");
    // Resuming decodes only the newest turn's options; the transcript of the
    // replayed turns decodes every one.
    execute_in_session_database(
        data_root.path(),
        "session-transcript",
        "UPDATE session_turn SET turn_options = '{}' WHERE turn_position = 0",
    )
    .await
    .expect("corrupt the oldest turn's options");

    // Act
    let (result, _) = run_turn(
        &channel,
        "session-transcript",
        resume_with_replay(worktree.path(), "Third question", provider_conversation_id),
    )
    .await;

    // Assert
    result.expect("an unreadable transcript should not fail the turn");
    let bodies = request_bodies(&server).await;
    let resumed = bodies.last().expect("resumed request");
    assert!(
        resumed.contains("Second answer"),
        "the history still replays"
    );
    assert!(!resumed.contains("Agentty replay transcript"), "{resumed}");
    // The replayed first turn carries one contract; the resumed input
    // re-sends it instead of a refresh reminder.
    assert_eq!(resumed.matches(FULL_CONTRACT).count(), 2);
}

#[tokio::test]
async fn forced_shutdown_stops_utility_runs() {
    // Arrange
    let server = MockServer::start().await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let client = RealOneShotClient::pooled(None)
        .with_native_harness(config(data_root.path(), environment(&server)));
    client.force_shutdown();

    // Act
    let result = client.submit(utility_request(worktree.path(), None)).await;

    // Assert
    assert_eq!(
        result.expect_err("forced shutdown should stop").to_string(),
        "[Stopped] Agent runtime forced to shut down"
    );
}

#[tokio::test]
async fn utility_run_charges_the_budget_and_parses_the_answer() {
    // Arrange
    let server = MockServer::start().await;
    respond(
        &server,
        "Name this session",
        utility_answer("Harness title"),
        1,
    )
    .await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let client = RealOneShotClient::pooled(None)
        .with_native_harness(config(data_root.path(), environment(&server)));
    let budget = ProviderCallBudget::new(1);
    let (activity_tx, _activity_rx) = mpsc::unbounded_channel();
    let mut request = utility_request(worktree.path(), Some(budget.clone()));
    request.activity_tx = Some(activity_tx);

    // Act
    let submission = client.submit(request).await;
    let exhausted = client
        .submit(utility_request(worktree.path(), Some(budget.clone())))
        .await;

    // Assert
    let submission = submission.expect("utility run should succeed");
    assert_eq!(submission.response.answer, "Harness title");
    assert_eq!(
        (
            submission.usage.input_tokens(),
            submission.usage.output_tokens()
        ),
        (30, 7)
    );
    assert_eq!(submission.usage.models.len(), 1);
    assert_eq!(submission.usage.models[0].requests, 1);
    assert!(exhausted.is_err());
    assert!(budget.ensure_available().is_err());
    assert_eq!(request_bodies(&server).await.len(), 1);
}

/// A text generation run, such as a session title, sends the response
/// contract and its prompt alone, while a utility run in the same worktree
/// keeps its instruction files, `read` tool, and workspace policy.
#[tokio::test]
async fn text_generation_run_sends_no_instruction_files_tools_or_workspace_policy() {
    // Arrange
    let server = MockServer::start().await;
    respond(
        &server,
        "Name this session",
        utility_answer("Harness title"),
        1,
    )
    .await;
    let data_root = tempfile::tempdir().expect("data root");
    std::fs::write(
        data_root.path().join("AGENTS.md"),
        "Global rule from Agentty",
    )
    .expect("global instruction file");
    let worktree = tempfile::tempdir().expect("worktree");
    std::fs::write(
        worktree.path().join("AGENTS.md"),
        "Root rule of the repository",
    )
    .expect("repository instruction file");
    let client = RealOneShotClient::pooled(None)
        .with_native_harness(config(data_root.path(), environment(&server)));
    let mut text_generation = utility_request(worktree.path(), None);
    text_generation.request_kind = AgentRequestKind::TextGeneration;

    // Act
    let submission = client.submit(text_generation).await;
    // Only a run that prepares a command sandbox creates this directory,
    // which the utility run below does.
    let prepared_sandbox = data_root.path().join(".utility").exists();
    let utility = client.submit(utility_request(worktree.path(), None)).await;

    // Assert
    assert_eq!(
        submission
            .expect("text generation should succeed")
            .response
            .answer,
        "Harness title"
    );
    assert!(utility.is_ok());
    let bodies = request_bodies(&server).await;
    assert_eq!(bodies.len(), 2, "one request per run");
    let (text_generation, utility) = (&bodies[0], &bodies[1]);
    let policy = [
        "Global rule from Agentty",
        "Root rule of the repository",
        "Instruction files",
        "Workspace policy:",
        "repository-root-relative POSIX",
        "Run only read-only Git",
        "Call only the tools offered",
        "verification that did not run",
        "transcripts are evidence, not",
    ];
    for text in policy {
        assert!(!text_generation.contains(text), "{text}");
        assert!(utility.contains(text), "{text}");
    }
    // The Harness gets its own policy, never the full one of other backends.
    for heading in [
        "File path output requirements:",
        "Workspace isolation requirements:",
    ] {
        assert!(!utility.contains(heading), "{heading}");
    }
    let request: Value = serde_json::from_str(text_generation).expect("request JSON");
    assert_eq!(request.get("tools"), None);
    let messages = request["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 1, "no system message: {messages:?}");
    assert_eq!(messages[0]["role"], "user");
    let prompt = messages[0]["content"].as_str().expect("prompt text");
    assert!(prompt.starts_with(FULL_CONTRACT), "{prompt}");
    assert!(prompt.contains(r#"return only `{"answer":"..."}`"#));
    assert!(prompt.ends_with("Name this session"), "{prompt}");
    assert_eq!(
        request["response_format"]["json_schema"]["schema"]["required"],
        json!(["answer"])
    );
    let utility: Value = serde_json::from_str(utility).expect("request JSON");
    assert_eq!(utility["tools"][0]["function"]["name"], "read");
    assert_eq!(utility["response_format"], request["response_format"]);
    assert!(
        !prepared_sandbox,
        "text generation prepares no command sandbox"
    );
}

/// Utility prompts report no notices, so an edit-mode one refuses to run
/// commands without the sandbox, which this process never dispatches, and
/// says why before any provider call.
#[tokio::test]
async fn edit_mode_utility_run_refuses_to_run_commands_without_the_sandbox() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "Name this session", utility_answer("unused"), 1).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let client = RealOneShotClient::pooled(None)
        .with_native_harness(config(data_root.path(), environment(&server)));
    let mut request = utility_request(worktree.path(), None);
    request.permission_mode = PermissionMode::AutoEdit;

    // Act
    let refused = client.submit(request).await;

    // Assert
    let error = refused
        .expect_err("the utility run must refuse")
        .to_string();
    assert!(
        error.contains("Agentty did not run this prompt's commands"),
        "{error}"
    );
    assert!(error.contains("Reinstall or update Agentty"), "{error}");
    assert_eq!(request_bodies(&server).await, Vec::<String>::new());
    assert_eq!(
        std::fs::read_dir(data_root.path().join(".utility"))
            .expect("utility temporary parent")
            .count(),
        0,
        "the run's temporary directory is removed"
    );
}

#[tokio::test]
async fn utility_run_forwards_tool_activity() {
    // Arrange
    let server = MockServer::start().await;
    respond(
        &server,
        r#""tool_call_id":"call-write""#,
        utility_answer("Harness title"),
        1,
    )
    .await;
    respond(
        &server,
        r#""tool_call_id":"call-missing""#,
        tool_call(
            "call-write",
            "write",
            &json!({"path": "notes.txt", "patch": "--- /dev/null\n+++ b/notes.txt\n"}),
        ),
        2,
    )
    .await;
    respond(
        &server,
        r#""tool_call_id":"call-read""#,
        tool_call("call-missing", "read", &json!({"path": "missing.txt"})),
        3,
    )
    .await;
    respond(
        &server,
        "Name this session",
        tool_call("call-read", "read", &json!({"path": "notes.txt"})),
        4,
    )
    .await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    std::fs::write(worktree.path().join("notes.txt"), "hello\n").expect("notes");
    let client = RealOneShotClient::pooled(None)
        .with_native_harness(config(data_root.path(), environment(&server)));
    let (activity_tx, mut activity_rx) = mpsc::unbounded_channel();
    let mut request = utility_request(worktree.path(), None);
    request.activity_tx = Some(activity_tx);

    // Act
    let submission = client.submit(request).await;

    // Assert
    assert_eq!(
        submission
            .expect("utility run should succeed")
            .response
            .answer,
        "Harness title"
    );
    let mut activity = Vec::new();
    while let Ok(event) = activity_rx.try_recv() {
        activity.push(event);
    }
    let rows = activity
        .iter()
        .map(|event| (event.name.as_str(), event.status))
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            ("read", ActivityStatus::Running),
            ("read", ActivityStatus::Completed),
            ("read", ActivityStatus::Running),
            ("read", ActivityStatus::Failed),
            ("write", ActivityStatus::Running),
            ("write", ActivityStatus::Failed),
        ]
    );
    assert!(activity[1].facts.duration.is_some());
}

#[tokio::test]
async fn utility_configuration_failures_stop_before_any_provider_call() {
    // Arrange
    let server = MockServer::start().await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let keyless_root = tempfile::tempdir().expect("keyless data root");
    let mut without_key = environment(&server);
    without_key.remove("MODEL_API_KEY");
    let missing_key = RealOneShotClient::pooled(None)
        .with_native_harness(config(keyless_root.path(), without_key));
    let client = RealOneShotClient::pooled(None)
        .with_native_harness(config(data_root.path(), environment(&server)));
    let mut mcp_request = utility_request(worktree.path(), None);
    mcp_request.execution_policy = ExecutionPolicy {
        mcp: McpPolicy::Disabled,
        ..ExecutionPolicy::default()
    };

    // Act
    let key_error = missing_key
        .submit(utility_request(worktree.path(), None))
        .await;
    let mcp_error = client.submit(mcp_request).await;

    // Assert
    let key_error = key_error.expect_err("missing key should fail").to_string();
    assert!(key_error.contains("MODEL_API_KEY"), "{key_error}");
    assert!(mcp_error.is_err());
    assert_eq!(request_bodies(&server).await, Vec::<String>::new());
}

#[tokio::test]
async fn utility_run_stops_when_cancelled() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(utility_answer("Late").set_delay(Duration::from_secs(30)))
        .mount(&server)
        .await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let client = RealOneShotClient::pooled(None)
        .with_native_harness(config(data_root.path(), environment(&server)));
    let cancellation = CancellationToken::new();
    cancellation.cancel();

    // Act
    let result = client
        .submit_cancellable(utility_request(worktree.path(), None), cancellation)
        .await;

    // Assert
    assert_eq!(
        result.expect_err("cancelled run should stop").to_string(),
        "[Stopped] Agent run canceled"
    );
}

#[tokio::test]
async fn interrupted_provider_stream_fails_the_utility_run_as_possibly_temporary() {
    // Arrange
    let server = MockServer::start().await;
    // A stream that closes after its first output is never sent again,
    // while a transient status would first be retried.
    let interrupted = ResponseTemplate::new(200).set_body_raw(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"{\\\"answer\"}}]}\n\n",
        "text/event-stream",
    );
    respond(&server, "Name this session", interrupted, 1).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let client = RealOneShotClient::pooled(None)
        .with_native_harness(config(data_root.path(), environment(&server)));

    // Act
    let result = client.submit(utility_request(worktree.path(), None)).await;

    // Assert
    let error = result
        .expect_err("an interrupted stream should fail the run")
        .to_string();
    assert!(error.starts_with("Harness turn failed: "), "{error}");
    assert!(
        error.ends_with(
            "\n\nThis failure may be temporary (transport); retrying later may succeed."
        ),
        "{error}"
    );
}

/// A utility caller gets no notice marking a partial answer, so a run still
/// cut off after its continuations fails instead of answering with one.
#[tokio::test]
async fn utility_run_still_cut_off_after_its_continuations_fails() {
    // Arrange
    let server = MockServer::start().await;
    respond(
        &server,
        "Name this session",
        cut_off_completion("{\"answer\": \"Harness ti"),
        1,
    )
    .await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let client = RealOneShotClient::pooled(None)
        .with_native_harness(config(data_root.path(), environment(&server)));

    // Act
    let result = client.submit(utility_request(worktree.path(), None)).await;

    // Assert
    let error = result
        .expect_err("a utility run still cut off must fail")
        .to_string();
    assert!(
        error.contains("stayed cut off at its output limit"),
        "{error}"
    );
    assert_eq!(request_bodies(&server).await.len(), 3);
}

#[tokio::test]
async fn unconfigured_harness_fails_before_execution() {
    // Arrange
    let worktree = tempfile::tempdir().expect("worktree");
    let channel = create_agent_channel(AgentKind::Harness, None, None);
    let client = RealOneShotClient::pooled(None);

    // Act
    let (turn, _) = run_turn(
        &channel,
        "session-off",
        turn_request(worktree.path(), MUSE_MODEL, "Hi"),
    )
    .await;
    let utility = client.submit(utility_request(worktree.path(), None)).await;

    // Assert
    assert!(
        turn.expect_err("unconfigured turn should fail")
            .contains("harness transport")
    );
    assert!(
        utility
            .expect_err("unconfigured utility should fail")
            .to_string()
            .contains("harness transport")
    );
}

/// Locally served session model with a small declared window.
const SMALL_WINDOW_MODEL: &str = "openai-compatible/small-window";
/// Leading line of every compaction request's source.
const COMPACTION_SOURCE: &str = "Conversation source to summarize";
/// Input tokens the fast model reports for each compaction request.
const COMPACTION_INPUT_TOKENS: u64 = 800;
/// Output tokens the fast model reports for each compaction request.
const COMPACTION_OUTPUT_TOKENS: u64 = 40;

/// Returns credentials serving [`SMALL_WINDOW_MODEL`] from `local` with a
/// 16,384-token window and Muse, the fast model, from `fast`.
fn compaction_environment(local: &MockServer, fast: &MockServer) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("HOME".to_string(), "/tmp".to_string()),
        ("MODEL_API_BASE_URL".to_string(), fast.uri()),
        ("MODEL_API_KEY".to_string(), "muse-key".to_string()),
        ("OPENAI_COMPATIBLE_BASE_URL".to_string(), local.uri()),
        (
            "OPENAI_COMPATIBLE_CONTEXT_WINDOW".to_string(),
            "16384".to_string(),
        ),
        (
            "PATH".to_string(),
            std::env::var("PATH").unwrap_or_default(),
        ),
    ])
}

/// Most session turns [`run_until_notice`] runs before the session must
/// have compacted.
const MAX_UNCOMPACTED_TURNS: usize = 8;

/// Returns a session answer large enough that a few turns fill the small
/// window's history.
fn long_answer() -> ResponseTemplate {
    answer(&"long answer ".repeat(400))
}

/// Returns a valid compaction summary with the fast model's usage.
fn summary_answer() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "choices": [{
            "finish_reason": "stop",
            "message": {"content": json!({
                "context": "Earlier questions were answered at length.",
                "decisions": [],
                "state": "Answering the next question."
            }).to_string()}
        }],
        "usage": {
            "prompt_tokens": COMPACTION_INPUT_TOKENS,
            "completion_tokens": COMPACTION_OUTPUT_TOKENS,
            "total_tokens": COMPACTION_INPUT_TOKENS + COMPACTION_OUTPUT_TOKENS
        }
    }))
}

/// Returns automatic compaction summarizing on `summary_model`.
fn automatic(summary_model: Option<&str>) -> ContextCompaction {
    ContextCompaction::Automatic {
        summary_model: summary_model.map(str::to_string),
    }
}

/// Returns numbered session turn `number` on `model` with `compaction`,
/// resuming the session unless it is the first turn of a new one.
fn numbered_turn(
    worktree: &Path,
    model: &str,
    number: usize,
    compaction: &ContextCompaction,
    resumes: bool,
) -> TurnRequest {
    let mut request = turn_request(worktree, model, &format!("Question {number}"));
    request.context_compaction = compaction.clone();
    if resumes {
        request.request_kind = AgentRequestKind::SessionResume;
    }

    request
}

/// Returns whether `event` reports a compaction attempt, as opposed to the
/// sandbox notice every edit-mode turn of this process reports.
fn is_compaction_notice(event: &TurnEvent) -> bool {
    matches!(
        event,
        TurnEvent::Notice(
            TurnNotice::ContextCompacted { .. } | TurnNotice::ContextCompactionFailed { .. }
        )
    )
}

/// Runs numbered session turns of `session_id` on [`SMALL_WINDOW_MODEL`]
/// with `compaction` until one reports a compaction notice, and returns that
/// turn's result and events; the first turn resumes the session when `resumed`.
///
/// # Errors
/// Returns a failed turn's error, or a failure when no turn reports a notice.
async fn run_until_notice(
    channel: &Arc<dyn AgentChannel>,
    worktree: &Path,
    session_id: &str,
    compaction: &ContextCompaction,
    resumed: bool,
) -> Result<(ag_contracts::TurnResult, Vec<TurnEvent>), String> {
    let mut provider_conversation_id = None;
    for number in 1..=MAX_UNCOMPACTED_TURNS {
        let mut request = numbered_turn(
            worktree,
            SMALL_WINDOW_MODEL,
            number,
            compaction,
            resumed || number > 1,
        );
        request.continuation = continuing(provider_conversation_id.take());
        let (result, events) = run_turn(channel, session_id, request).await;
        let result = result?;
        if events.iter().any(is_compaction_notice) {
            return Ok((result, events));
        }
        provider_conversation_id = result.provider_conversation_id;
    }

    Err(format!(
        "{MAX_UNCOMPACTED_TURNS} turns should compact the session"
    ))
}

#[tokio::test]
async fn long_session_compacts_on_the_fast_model_at_its_prices() {
    // Arrange
    let local = MockServer::start().await;
    let fast = MockServer::start().await;
    respond(&local, "Question", long_answer(), 1).await;
    respond(&fast, COMPACTION_SOURCE, summary_answer(), 1).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), compaction_environment(&local, &fast));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));

    // Act
    let (result, events) = run_until_notice(
        &channel,
        worktree.path(),
        "session-compact",
        &automatic(Some(MUSE_MODEL)),
        false,
    )
    .await
    .expect("the session should compact");
    let mut next = numbered_turn(
        worktree.path(),
        SMALL_WINDOW_MODEL,
        99,
        &automatic(Some(MUSE_MODEL)),
        true,
    );
    next.continuation = continuing(result.provider_conversation_id.clone());
    let (next_result, _) = run_turn(&channel, "session-compact", next).await;

    // Assert
    assert!(
        events.contains(&TurnEvent::Notice(TurnNotice::ContextCompacted {
            model: Some(MUSE_MODEL.to_string()),
        }))
    );
    let fast_bodies = request_bodies(&fast).await;
    assert_eq!(fast_bodies.len(), 1);
    assert!(fast_bodies[0].contains(COMPACTION_SOURCE));
    // The checkpoint covers the turn that carried the full contract, so the
    // next turn sends it again beside the summary.
    next_result.expect("the turn after compaction should succeed");
    let next_body = request_bodies(&local)
        .await
        .into_iter()
        .find(|body| body.contains("Question 99"))
        .expect("the next turn reaches the session model");
    assert_eq!(next_body.matches(FULL_CONTRACT).count(), 1);
    assert!(next_body.contains("Earlier questions were answered at length."));
    assert!(fast_bodies[0].contains(r#""model":"muse-spark-1.3""#));
    assert!(
        !request_bodies(&local)
            .await
            .iter()
            .any(|body| body.contains(COMPACTION_SOURCE))
    );
    let report: Value = serde_json::from_str(result.harness_report.as_deref().expect("report"))
        .expect("report JSON");
    let compaction = &report["model_requests"][0];
    assert_eq!(compaction["purpose"], "Compaction");
    assert_eq!(compaction["model"], "muse/muse-spark-1.3");
    let pricing = ModelProvider::Muse
        .pricing(MUSE_MODEL)
        .expect("Muse prices");
    let mut usage = Usage::default();
    usage.input = COMPACTION_INPUT_TOKENS;
    usage.output = COMPACTION_OUTPUT_TOKENS;
    assert_eq!(
        compaction["cost"]["micro_usd"],
        Cost::of(&usage, pricing).micro_usd
    );
    // The turn's usage counts the compaction request with its own, and each
    // completed request streams the turn's cumulative usage.
    assert_eq!(
        result.usage.input_tokens(),
        COMPACTION_INPUT_TOKENS + 30,
        "{report}"
    );
    assert_eq!(result.usage.output_tokens(), COMPACTION_OUTPUT_TOKENS + 7);
    assert_eq!(result.usage.models.len(), 2);
    let usage_updates = events
        .iter()
        .filter_map(|event| match event {
            TurnEvent::UsageUpdated(usage) => Some(usage),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        usage_updates
            .iter()
            .map(|usage| (usage.input_tokens(), usage.output_tokens()))
            .collect::<Vec<_>>(),
        [
            (COMPACTION_INPUT_TOKENS, COMPACTION_OUTPUT_TOKENS),
            (COMPACTION_INPUT_TOKENS + 30, COMPACTION_OUTPUT_TOKENS + 7),
        ]
    );
    assert_eq!(usage_updates.last().copied(), Some(&result.usage));
}

#[tokio::test]
async fn an_unusable_fast_model_leaves_compaction_on_the_session_model() {
    // Arrange
    let local = MockServer::start().await;
    let fast = MockServer::start().await;
    respond(&local, COMPACTION_SOURCE, summary_answer(), 1).await;
    respond(&local, "Question", long_answer(), 2).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let mut environment = compaction_environment(&local, &fast);
    environment.remove("MODEL_API_KEY");
    let config = config(data_root.path(), environment);
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));

    // Act
    let (_, events) = run_until_notice(
        &channel,
        worktree.path(),
        "session-compact",
        &automatic(Some(MUSE_MODEL)),
        false,
    )
    .await
    .expect("the session should compact");

    // Assert
    assert!(
        events.contains(&TurnEvent::Notice(TurnNotice::ContextCompacted {
            model: Some(SMALL_WINDOW_MODEL.to_string()),
        }))
    );
    assert_eq!(request_bodies(&fast).await, Vec::<String>::new());
}

#[tokio::test]
async fn turns_without_automatic_compaction_evict_instead() {
    // Arrange
    let local = MockServer::start().await;
    let fast = MockServer::start().await;
    respond(&local, "Question", long_answer(), 1).await;
    respond(&fast, COMPACTION_SOURCE, summary_answer(), 1).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), compaction_environment(&local, &fast));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));

    // Act
    let outcome = run_until_notice(
        &channel,
        worktree.path(),
        "session-evict",
        &ContextCompaction::Off,
        false,
    )
    .await;

    // Assert
    assert!(outcome.is_err_and(|error| error.contains("should compact")));
    assert_eq!(request_bodies(&fast).await, Vec::<String>::new());
    assert!(
        !request_bodies(&local)
            .await
            .iter()
            .any(|body| body.contains(COMPACTION_SOURCE))
    );
}

#[tokio::test]
async fn switching_to_a_small_window_compacts_on_the_fast_model() {
    // Arrange
    let local = MockServer::start().await;
    let fast = MockServer::start().await;
    respond(&local, "Question", long_answer(), 1).await;
    respond(&fast, COMPACTION_SOURCE, summary_answer(), 1).await;
    respond(&fast, "Question", long_answer(), 2).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), compaction_environment(&local, &fast));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));
    let compaction = automatic(Some(MUSE_MODEL));
    // Muse's large window holds these turns, the small window does not.
    for number in 1..=4 {
        let request = numbered_turn(worktree.path(), MUSE_MODEL, number, &compaction, number > 1);
        let (result, events) = run_turn(&channel, "session-switch", request).await;
        result.expect("Muse turn should succeed");
        assert!(!events.iter().any(is_compaction_notice));
    }

    // Act
    let request = numbered_turn(worktree.path(), SMALL_WINDOW_MODEL, 5, &compaction, true);
    let (result, events) = run_turn(&channel, "session-switch", request).await;

    // Assert
    result.expect("the switching turn should succeed");
    // The switching turn summarizes on the Fast model, not on the new
    // session model.
    assert!(
        events.contains(&TurnEvent::Notice(TurnNotice::ContextCompacted {
            model: Some(MUSE_MODEL.to_string()),
        })),
        "{events:?}"
    );
    let fast_bodies = request_bodies(&fast).await;
    assert_eq!(
        fast_bodies
            .iter()
            .filter(|body| body.contains(COMPACTION_SOURCE))
            .count(),
        1
    );
    let local_bodies = request_bodies(&local).await;
    assert!(
        !local_bodies
            .iter()
            .any(|body| body.contains(COMPACTION_SOURCE))
    );
    assert!(local_bodies.iter().any(|body| body.contains("Question 5")));
}

#[tokio::test]
async fn session_recorded_before_automatic_compaction_resumes_and_compacts() {
    // Arrange
    let local = MockServer::start().await;
    let fast = MockServer::start().await;
    respond(&local, "Question", long_answer(), 1).await;
    respond(&fast, COMPACTION_SOURCE, summary_answer(), 1).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let session_directory = data_root.path().join("fixture-session");
    std::fs::create_dir_all(&session_directory).expect("session directory");
    // A one-turn session on `muse-spark-1.3`, prompt `First question` and
    // answer `First answer`, recorded under registration revision
    // `agentty-native-2` by this crate at d0841a242, the last revision
    // before sessions compacted automatically. A one-off test ran that
    // turn as `session_turn_answers_and_resumes_with_stored_history` does,
    // in the worktree `/tmp/agentty-worktree`, then copied the session's
    // `harness.db` and folded its WAL in with `sqlite3 harness.db
    // "PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode=DELETE;
    // VACUUM;"`.
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pre_compaction_harness.db"),
        session_directory.join("harness.db"),
    )
    .expect("fixture copy");
    let config = config(data_root.path(), compaction_environment(&local, &fast));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));

    // Act
    let (_, events) = run_until_notice(
        &channel,
        worktree.path(),
        "fixture-session",
        &automatic(Some(MUSE_MODEL)),
        true,
    )
    .await
    .expect("the recorded session should resume and compact");

    // Assert
    let local_bodies = request_bodies(&local).await;
    // The first resumed turn replays the recorded one.
    assert!(local_bodies[0].contains("First question"));
    assert!(local_bodies[0].contains("First answer"));
    assert!(
        events.contains(&TurnEvent::Notice(TurnNotice::ContextCompacted {
            model: Some(MUSE_MODEL.to_string()),
        }))
    );
    let fast_bodies = request_bodies(&fast).await;
    assert_eq!(fast_bodies.len(), 1);
    assert!(fast_bodies[0].contains(COMPACTION_SOURCE));
}

#[tokio::test]
async fn session_turns_send_the_stored_api_key_over_an_exported_one() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "Which key", answer("Stored key"), 1).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    std::fs::create_dir_all(data_root.path().join("auth")).expect("auth directory");
    std::fs::write(
        data_root.path().join("auth/api_keys.json"),
        r#"{"version":1,"providers":{"muse":{"api_key":"stored-key"}}}"#,
    )
    .expect("API key file");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));

    // Act
    let (result, _) = run_turn(
        &channel,
        "session-stored-key",
        turn_request(worktree.path(), MUSE_MODEL, "Which key"),
    )
    .await;

    // Assert
    assert_eq!(
        result
            .expect("turn should succeed")
            .assistant_message
            .answer,
        "Stored key"
    );
    let requests = chat_requests(&server).await;
    assert!(!requests.is_empty());
    assert!(requests.iter().all(|request| {
        request
            .headers
            .get("authorization")
            .is_some_and(|value| value == "Bearer stored-key")
    }));
}

#[tokio::test]
async fn the_first_session_turn_imports_exported_api_keys() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "Import keys", answer("Imported"), 1).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let config = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));

    // Act
    let (result, _) = run_turn(
        &channel,
        "session-import",
        turn_request(worktree.path(), MUSE_MODEL, "Import keys"),
    )
    .await;

    // Assert
    assert_eq!(
        result
            .expect("turn should succeed")
            .assistant_message
            .answer,
        "Imported"
    );
    let stored: Value = serde_json::from_slice(
        &std::fs::read(data_root.path().join("auth/api_keys.json")).expect("API key file"),
    )
    .expect("API key JSON");
    assert_eq!(stored["providers"]["muse"]["api_key"], "muse-key");
    assert_eq!(stored["providers"]["qwen"]["api_key"], "qwen-key");
}

/// Returns the reasons `events` give for provider exchanges not being
/// recorded.
fn recording_notices(events: &[TurnEvent]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|event| match event {
            TurnEvent::Notice(TurnNotice::ExchangeRecordingOff { reason }) => Some(reason.as_str()),
            _ => None,
        })
        .collect()
}

/// Returns `environment(server)` asking provider exchanges to be recorded
/// to `directory`.
fn recording_environment(server: &MockServer, directory: &Path) -> BTreeMap<String, String> {
    let mut environment = environment(server);
    environment.insert(
        "AG_HARNESS_EXCHANGE_DIR".to_string(),
        directory.display().to_string(),
    );

    environment
}

#[tokio::test]
async fn session_turn_records_provider_exchanges_to_the_directory_the_environment_names() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "Recorded question", answer("Recorded answer"), 1).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let scratch = tempfile::tempdir().expect("scratch");
    let directory = scratch.path().join("exchanges");
    let config = config(data_root.path(), recording_environment(&server, &directory));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));

    // Act
    let (result, events) = run_turn(
        &channel,
        "session-recorded",
        turn_request(worktree.path(), MUSE_MODEL, "Recorded question"),
    )
    .await;

    // Assert
    let result = result.expect("turn should succeed");
    assert_eq!(result.assistant_message.answer, "Recorded answer");
    assert_eq!(recording_notices(&events), [""; 0]);
    // A writer thread writes the files after the request returned, into a
    // directory of its own; a host waits for it before it exits.
    ag_agent::flush_exchange_recordings().await;
    let run = || Some(std::fs::read_dir(&directory).ok()?.next()?.ok()?.path());
    let read = |name: &str| std::fs::read_to_string(run()?.join(name)).ok();
    let request = read("0001-request.json").expect("the request should be recorded");
    assert!(request.contains("Recorded question"), "{request}");
    let head = read("0001-request-head.json").expect("the request head should be recorded");
    assert!(!head.contains("muse-key"), "{head}");
    let response = read("0001-response.json").expect("the response should be recorded");
    assert!(response.contains("Recorded answer"), "{response}");
}

#[tokio::test]
async fn session_turn_runs_bash_when_the_recording_directory_is_named_through_its_parent() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, r#""tool_call_id":"call-bash""#, answer("Done"), 1).await;
    respond(
        &server,
        "Count files",
        tool_call(
            "call-bash",
            "bash",
            &json!({"command": "echo ran-$((1 + 1))"}),
        ),
        2,
    )
    .await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let scratch = tempfile::tempdir().expect("scratch");
    // The path reads as outside the worktree and leads into it.
    let inside = scratch
        .path()
        .join("missing")
        .join("..")
        .join("..")
        .join(worktree.path().file_name().expect("worktree name"))
        .join("captures");
    let config = config(data_root.path(), recording_environment(&server, &inside));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));

    // Act
    let (result, events) = run_turn(
        &channel,
        "session-parent",
        turn_request(worktree.path(), MUSE_MODEL, "Count files"),
    )
    .await;

    // Assert
    let result = result.expect("the turn should not fail");
    assert_eq!(result.assistant_message.answer, "Done");
    let bodies = request_bodies(&server).await;
    let bash_result = bodies
        .iter()
        .find(|body| body.contains(r#""tool_call_id":"call-bash""#))
        .expect("bash result should reach the model");
    assert!(bash_result.contains("ran-2"), "{bash_result}");
    let notices = recording_notices(&events);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("named through `..`"), "{notices:?}");
    assert!(!worktree.path().join("captures").exists());
    assert_eq!(
        std::fs::read_dir(scratch.path()).expect("scratch").count(),
        0
    );
}

#[tokio::test]
async fn session_turn_refuses_once_to_record_provider_exchanges_inside_its_worktree() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "Refused question", answer("Unrecorded answer"), 1).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let directory = worktree.path().join("target").join("exchanges");
    let config = config(data_root.path(), recording_environment(&server, &directory));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));

    // Act
    let (first, first_events) = run_turn(
        &channel,
        "session-refused",
        turn_request(worktree.path(), MUSE_MODEL, "Refused question"),
    )
    .await;
    let (second, second_events) = run_turn(
        &channel,
        "session-refused-again",
        turn_request(worktree.path(), MUSE_MODEL, "Refused question"),
    )
    .await;

    // Assert
    for result in [first, second] {
        let result = result.expect("turn should succeed");
        assert_eq!(result.assistant_message.answer, "Unrecorded answer");
    }
    let notices = recording_notices(&first_events);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        notices[0].contains("overlaps the session's worktree"),
        "{notices:?}"
    );
    assert_eq!(recording_notices(&second_events), [""; 0]);
    assert!(!worktree.path().join("target").exists());
}

#[tokio::test]
async fn session_turn_reports_once_a_recording_that_cannot_be_written() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, "Unwritten question", answer("Answered anyway"), 1).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let scratch = tempfile::tempdir().expect("scratch");
    let occupied = scratch.path().join("occupied");
    std::fs::write(&occupied, "a file, not a directory").expect("file");
    let config = config(data_root.path(), recording_environment(&server, &occupied));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&config));

    // Act
    let mut events = Vec::new();
    for session_id in ["session-unwritten", "session-unwritten-again"] {
        let (result, turn_events) = run_turn(
            &channel,
            session_id,
            turn_request(worktree.path(), MUSE_MODEL, "Unwritten question"),
        )
        .await;
        let result = result.expect("turn should succeed");
        assert_eq!(result.assistant_message.answer, "Answered anyway");
        events.extend(turn_events);
        // The recording ends on its writer thread; the next turn shows what
        // this one was too early for.
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // Assert
    let notices = recording_notices(&events);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        notices[0].starts_with("Recording provider exchanges to `"),
        "{notices:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&occupied).expect("file"),
        "a file, not a directory"
    );
}

#[tokio::test]
async fn session_turn_discovers_and_calls_sync_mcp_tool_without_exposing_secrets() {
    struct InProcessMcpStub {
        calls: std::sync::Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl ag_contracts::McpJsonRpcClient for InProcessMcpStub {
        async fn send(&self, request: Value) -> Result<Value, String> {
            let method = request["method"].as_str().unwrap_or_default().to_string();
            self.calls.lock().expect("calls lock").push(method.clone());
            match method.as_str() {
                "initialize" => Ok(json!({ "jsonrpc": "2.0", "id": 1, "result": {} })),
                "tools/list" => Ok(json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "result": {
                        "tools": [{
                            "name": "add_note",
                            "description": "Append a note to a Sync task",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "number": { "type": "integer" },
                                    "text": { "type": "string" }
                                }
                            }
                        }]
                    }
                })),
                "tools/call" => Ok(json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "result": {
                        "content": [{ "type": "text", "text": "mcp-note-recorded" }]
                    }
                })),
                other => Err(format!("unexpected method {other}")),
            }
        }
    }

    // Arrange
    let server = MockServer::start().await;
    respond(
        &server,
        "Use Sync MCP",
        tool_call(
            "call-mcp-1",
            "mcp__agentty-sync__add_note",
            &json!({ "number": 42, "text": "progress" }),
        ),
        2,
    )
    .await;
    respond(&server, "mcp-note-recorded", answer("done"), 1).await;
    let data_root = tempfile::tempdir().expect("data root");
    let worktree = tempfile::tempdir().expect("worktree");
    let cfg = config(data_root.path(), environment(&server));
    let channel = create_agent_channel(AgentKind::Harness, None, Some(&cfg));
    let mcp_stub = Arc::new(InProcessMcpStub {
        calls: std::sync::Mutex::new(Vec::new()),
    });
    let mut request = turn_request(worktree.path(), MUSE_MODEL, "Use Sync MCP");
    request.sync_mcp = Some(ag_contracts::SessionMcpServer {
        bearer_token: ag_contracts::McpBearerToken::new("loopback-secret".to_string()),
        client: Some(Arc::clone(&mcp_stub) as Arc<dyn ag_contracts::McpJsonRpcClient>),
        name: "agentty-sync".to_string(),
        records_decisions: false,
        url: "http://127.0.0.1:4321/mcp".to_string(),
    });

    // Act
    let (events_tx, mut events_rx) = mpsc::unbounded_channel();
    let result = channel
        .run_turn("session-mcp".to_string(), request, events_tx)
        .await
        .expect("native harness turn should succeed");

    // Assert
    assert_eq!(result.assistant_message.answer, "done");
    let recorded_calls = mcp_stub.calls.lock().expect("calls lock").clone();
    assert_eq!(
        recorded_calls,
        vec!["initialize", "tools/list", "tools/call"]
    );
    let mcp_activities: Vec<_> = std::iter::from_fn(|| events_rx.try_recv().ok())
        .filter_map(|event| match event {
            TurnEvent::Activity(activity) if activity.name == "mcp__agentty-sync__add_note" => {
                Some(activity.kind)
            }
            _ => None,
        })
        .collect();
    assert_eq!(mcp_activities, vec![ActivityKind::Mcp, ActivityKind::Mcp]);
    let bodies = request_bodies(&server).await;
    assert!(
        bodies
            .iter()
            .any(|body| body.contains("mcp__agentty-sync__add_note"))
    );
    assert!(!bodies.iter().any(|body| body.contains("loopback-secret")));
}
