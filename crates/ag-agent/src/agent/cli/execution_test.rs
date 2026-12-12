//! Agent CLI subprocess execution unit tests covering output capture,
//! failures, timeouts, tracing, and process-group cleanup.

use std::ffi::OsString;
use std::io;
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::task::{Context, Poll};
use std::time::Duration;

use ag_contracts::{AgentRequestKind, ReasoningLevel};
use ag_protocol::TurnPromptAttachment;
use ag_session::AgentKind;
use ag_telemetry::{KeyValue, Span, TraceContextExt as _};
use opentelemetry::global;
use opentelemetry::trace::Status;
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
use rustix::process::{self, Pid, WaitId, WaitIdOptions};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::io::{AsyncRead, ReadBuf};

use crate::agent::backend::{AgentBackendError, BuildCommandRequest, MockAgentBackend};
use crate::agent::cli::execution::{
    CliExecutionError, CliExecutionObserver, CliExitStatus, CliStdoutPayload, ProcessGroupGuard,
    capture_stderr, capture_stdout, decode_lossy, execute_cli_command, finish_cli_execution,
    require_pipe,
};
use crate::telemetry::TRACER_PROVIDER_LOCK;

/// Observer used by callers that only need the collected raw output.
pub(crate) struct CollectingCliObserver;

impl CliExecutionObserver for CollectingCliObserver {
    fn pid_updated(&self, _child_pid: Option<u32>) {}

    fn stdout_line(&self, _line: &str, _payload: &CliStdoutPayload) {}
}

/// Observer that records all streaming callbacks for assertions.
struct RecordingObserver {
    lines: Mutex<Vec<String>>,
    payloads: Mutex<Vec<RecordedPayload>>,
    pid_updates: Mutex<Vec<Option<u32>>>,
}

/// Exact and trimmed JSON views delivered with one stdout line.
type RecordedPayload = (Option<Value>, Option<Value>);

impl RecordingObserver {
    /// Creates an empty callback recorder.
    fn new() -> Self {
        Self {
            lines: Mutex::new(Vec::new()),
            payloads: Mutex::new(Vec::new()),
            pid_updates: Mutex::new(Vec::new()),
        }
    }
}

impl CliExecutionObserver for RecordingObserver {
    fn pid_updated(&self, child_pid: Option<u32>) {
        self.pid_updates
            .lock()
            .expect("PID update lock should be available")
            .push(child_pid);
    }

    fn stdout_line(&self, line: &str, payload: &CliStdoutPayload) {
        self.lines
            .lock()
            .expect("line lock should be available")
            .push(line.to_string());
        self.payloads
            .lock()
            .expect("payload lock should be available")
            .push((payload.exact().cloned(), payload.trimmed().cloned()));
    }
}

/// Async reader that deterministically fails every read.
struct FailingReader;

impl AsyncRead for FailingReader {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        _context: &mut Context<'_>,
        _buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Poll::Ready(Err(io::Error::other("read failed")))
    }
}

/// Builds one borrowed command request for executor tests.
fn build_request<'a>(
    attachments: &'a [TurnPromptAttachment],
    folder: &'a Path,
    prompt: &'a str,
    request_kind: &'a AgentRequestKind,
) -> BuildCommandRequest<'a> {
    BuildCommandRequest {
        execution_policy: &INHERITED_POLICY,
        attachments,
        folder,
        main_checkout_root: None,
        model: "test-model",
        permission_mode: ag_contracts::PermissionMode::AutoEdit,
        agent_profile_prompt: None,
        agent_profile_update: &ag_contracts::AgentDefinitionPromptUpdate::Unchanged,
        prompt,
        reasoning_level: ReasoningLevel::default(),
        request_kind,
        session_turn_kind: Some(ag_protocol::SessionTurnKind::Chat),
        speed_mode: ag_contracts::SpeedMode::default(),
        sync_mcp_config_path: None,
        sync_mcp_name: None,
        tool_environment: &NO_TOOL_ENVIRONMENT,
        replay_transcript: None,
    }
}

/// Tool environment of executor test requests, which add no variables.
static NO_TOOL_ENVIRONMENT: std::sync::LazyLock<ag_contracts::ToolEnvironment> =
    std::sync::LazyLock::new(ag_contracts::ToolEnvironment::default);

/// Builds a shell command for deterministic subprocess output.
fn shell_command(script: &str) -> Command {
    let mut command = Command::new("sh");
    command.arg("-c").arg(script);

    command
}

#[tokio::test]
async fn claude_stdout_operations_are_children_of_the_attempt_and_preserve_raw_output() {
    // Arrange
    let _provider_guard = TRACER_PROVIDER_LOCK.lock().await;
    let exporter = InMemorySpanExporter::default();
    global::set_tracer_provider(
        SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build(),
    );
    let folder = tempdir().expect("temporary folder");
    let request_kind = AgentRequestKind::UtilityPrompt;
    let raw = concat!(
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"call-1","name":"Bash","input":{"command":"cargo test private command"}}]}}"#,
        "\n",
        r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"call-1","content":"private result"}]}}"#,
        "\n",
        r#"{"type":"message","role":"assistant","content":[{"type":"text","text":"private explanation"},{"type":"tool_use","id":"call-2","name":"Read","input":{"file_path":"private path"}}]}"#,
        "\n",
        r#"{"type":"message","role":"user","content":[{"type":"tool_result","tool_use_id":"call-2","content":"private result"}]}"#,
        "\n"
    );
    let mut backend = MockAgentBackend::new();
    backend
        .expect_build_command()
        .once()
        .returning(move |_| Ok(shell_command(&format!("cat <<'EVENTS'\n{raw}EVENTS\n"))));

    // Act
    let output = Span::root("test.cli", Vec::new())
        .scope(execute_cli_command(
            &backend,
            AgentKind::Claude,
            build_request(&[], folder.path(), "prompt", &request_kind),
            &CollectingCliObserver,
            None,
            None,
        ))
        .await
        .expect("execution");

    // Assert
    assert_eq!(output.stdout, raw);
    let spans = exporter.get_finished_spans().expect("spans");
    let attempt = spans
        .iter()
        .find(|span| span.name == "agent.attempt")
        .expect("attempt");
    let tools = spans
        .iter()
        .filter(|span| span.name == "agent.tool")
        .collect::<Vec<_>>();
    assert_eq!(tools.len(), 2);
    for tool in tools {
        assert_eq!(tool.parent_span_id, attempt.span_context.span_id());
        assert!(
            tool.attributes
                .contains(&KeyValue::new("agentty.timing.source", "lifecycle"))
        );
        assert!(
            tool.attributes
                .contains(&KeyValue::new("agentty.outcome", "completed"))
        );
    }
    assert!(!format!("{spans:?}").contains("private"));
}

#[tokio::test]
async fn cli_attempt_spans_classify_unsuccessful_exits_without_changing_raw_output() {
    // Arrange
    let _provider_guard = TRACER_PROVIDER_LOCK.lock().await;
    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .build();
    global::set_tracer_provider(provider);
    let folder = tempdir().expect("temporary folder");
    let request_kind = AgentRequestKind::UtilityPrompt;
    for (script, status, outcome) in [
        ("printf output; exit 0", CliExitStatus::Success, "completed"),
        (
            "printf output; exit 7",
            CliExitStatus::NonZero(Some(7)),
            "failed",
        ),
        (
            "printf output; kill -TERM $$",
            CliExitStatus::Signaled(15),
            "failed",
        ),
    ] {
        exporter.reset();
        let mut backend = MockAgentBackend::new();
        backend
            .expect_build_command()
            .once()
            .returning(move |_| Ok(shell_command(script)));

        // Act
        let root = Span::root("test.cli.execution", Vec::new());
        let trace_id = root.context().span().span_context().trace_id();
        let output = root
            .scope(execute_cli_command(
                &backend,
                AgentKind::Codex,
                build_request(&[], folder.path(), "prompt", &request_kind),
                &CollectingCliObserver,
                None,
                None,
            ))
            .await
            .expect("raw execution result");

        // Assert
        assert_eq!(output.exit_status, status);
        assert_eq!(output.stdout, "output");
        let spans = exporter.get_finished_spans().expect("finished spans");
        let attempt = spans
            .iter()
            .find(|span| span.name == "agent.attempt" && span.span_context.trace_id() == trace_id)
            .expect("attempt");
        assert!(
            attempt
                .attributes
                .contains(&KeyValue::new("agentty.outcome", outcome))
        );
        assert_eq!(
            matches!(attempt.status, Status::Error { .. }),
            outcome == "failed"
        );
    }
}

#[tokio::test]
async fn test_execute_cli_command_returns_command_build_failure() {
    // Arrange
    let folder = tempdir().expect("temporary folder should be created");
    let request_kind = AgentRequestKind::UtilityPrompt;
    let mut backend = MockAgentBackend::new();
    backend.expect_build_command().returning(|_| {
        Err(AgentBackendError::CommandBuild(
            "command unavailable".to_string(),
        ))
    });

    // Act
    let error = execute_cli_command(
        &backend,
        AgentKind::Codex,
        build_request(&[], folder.path(), "prompt", &request_kind),
        &CollectingCliObserver,
        None,
        None,
    )
    .await
    .expect_err("command construction should fail");

    // Assert
    assert!(matches!(
        error,
        CliExecutionError::CommandBuild(AgentBackendError::CommandBuild(message))
            if message == "command unavailable"
    ));
}

#[tokio::test]
async fn test_execute_cli_command_returns_stdin_build_failure() {
    // Arrange
    let folder = tempdir().expect("temporary folder should be created");
    let request_kind = AgentRequestKind::UtilityPrompt;
    let attachments = vec![TurnPromptAttachment {
        local_image_path: PathBuf::from(OsString::from_vec(b"/tmp/image-\xff.png".to_vec())),
        placeholder: "[Image #1]".to_string(),
    }];
    let mut backend = MockAgentBackend::new();
    backend
        .expect_build_command()
        .returning(|_| Ok(shell_command("exit 0")));

    // Act
    let error = execute_cli_command(
        &backend,
        AgentKind::Claude,
        build_request(
            &attachments,
            folder.path(),
            "Review [Image #1]",
            &request_kind,
        ),
        &CollectingCliObserver,
        None,
        None,
    )
    .await
    .expect_err("stdin rendering should fail");

    // Assert
    assert!(matches!(error, CliExecutionError::StdinBuild(_)));
}

#[tokio::test]
async fn test_execute_cli_command_returns_spawn_failure() {
    // Arrange
    let folder = tempdir().expect("temporary folder should be created");
    let request_kind = AgentRequestKind::UtilityPrompt;
    let mut backend = MockAgentBackend::new();
    backend
        .expect_build_command()
        .returning(|_| Ok(Command::new("/no-such-binary-agentty-cli-execution-test")));

    // Act
    let error = execute_cli_command(
        &backend,
        AgentKind::Codex,
        build_request(&[], folder.path(), "prompt", &request_kind),
        &CollectingCliObserver,
        None,
        None,
    )
    .await
    .expect_err("process spawning should fail");

    // Assert
    assert!(matches!(error, CliExecutionError::Spawn(_)));
}

#[tokio::test]
async fn test_execute_cli_command_collects_output_and_streams_lines() {
    // Arrange
    let folder = tempdir().expect("temporary folder should be created");
    let request_kind = AgentRequestKind::UtilityPrompt;
    let mut backend = MockAgentBackend::new();
    backend.expect_build_command().returning(|_| {
        Ok(shell_command(
            "printf 'first\\nsecond'; printf 'warning' >&2",
        ))
    });
    let observer = RecordingObserver::new();

    // Act
    let output = execute_cli_command(
        &backend,
        AgentKind::Codex,
        build_request(&[], folder.path(), "prompt", &request_kind),
        &observer,
        None,
        None,
    )
    .await
    .expect("process should complete");

    // Assert
    assert_eq!(output.exit_status, CliExitStatus::Success);
    assert_eq!(output.stdout, "first\nsecond");
    assert_eq!(output.stderr, "warning");
    assert_eq!(
        *observer
            .lines
            .lock()
            .expect("line lock should be available"),
        vec!["first".to_string(), "second".to_string()]
    );
    let pid_updates = observer
        .pid_updates
        .lock()
        .expect("PID update lock should be available");
    assert!(pid_updates.first().is_some_and(Option::is_some));
    assert_eq!(pid_updates.last(), Some(&None));
}

#[tokio::test]
async fn test_parent_exit_terminates_descendants_before_draining_output() {
    for (status, expected_status) in [
        (0, CliExitStatus::Success),
        (7, CliExitStatus::NonZero(Some(7))),
    ] {
        // Arrange: the background child inherits both output pipes and outlives
        // the non-exec parent unless the executor terminates its process group.
        let folder = tempdir().expect("temporary folder should be created");
        let request_kind = AgentRequestKind::UtilityPrompt;
        let mut backend = MockAgentBackend::new();
        backend.expect_build_command().once().returning(move |_| {
            Ok(shell_command(&format!(
                "sleep 60 & printf 'first\\nlast'; printf 'warning' >&2; exit {status}"
            )))
        });
        let observer = RecordingObserver::new();

        // Act: no execution deadline; the outer timeout only bounds this test.
        let output = tokio::time::timeout(
            Duration::from_secs(5),
            execute_cli_command(
                &backend,
                AgentKind::Codex,
                build_request(&[], folder.path(), "prompt", &request_kind),
                &observer,
                None,
                None,
            ),
        )
        .await
        .expect("parent exit must release descendant-held pipes promptly")
        .expect("process output should be collected");

        // Assert: preserve parent status and buffered output, including a final
        // stdout line without a newline, despite terminating its descendants.
        assert_eq!(output.exit_status, expected_status);
        assert_eq!(output.stdout, "first\nlast");
        assert_eq!(output.stderr, "warning");
        assert_eq!(
            *observer
                .lines
                .lock()
                .expect("line lock should be available"),
            ["first", "last"]
        );
        assert_eq!(
            observer
                .pid_updates
                .lock()
                .expect("PID lock should be available")
                .last(),
            Some(&None)
        );
    }
}

#[tokio::test]
async fn test_execute_cli_command_disables_optional_git_locks_for_tools() {
    // Arrange
    let folder = tempdir().expect("temporary folder should be created");
    let request_kind = AgentRequestKind::UtilityPrompt;
    let mut backend = MockAgentBackend::new();
    backend.expect_build_command().once().returning(|_| {
        let mut command = shell_command("sh -c 'printf %s \"$GIT_OPTIONAL_LOCKS\"'");
        command.env("GIT_OPTIONAL_LOCKS", "1");

        Ok(command)
    });

    // Act
    let output = execute_cli_command(
        &backend,
        AgentKind::Codex,
        build_request(&[], folder.path(), "prompt", &request_kind),
        &CollectingCliObserver,
        None,
        None,
    )
    .await
    .expect("process should complete");

    // Assert
    assert_eq!(output.exit_status, CliExitStatus::Success);
    assert_eq!(output.stdout, "0");
}

#[tokio::test]
async fn test_execute_cli_command_classifies_non_zero_exit() {
    // Arrange
    let folder = tempdir().expect("temporary folder should be created");
    let request_kind = AgentRequestKind::UtilityPrompt;
    let mut backend = MockAgentBackend::new();
    backend
        .expect_build_command()
        .returning(|_| Ok(shell_command("exit 7")));

    // Act
    let output = execute_cli_command(
        &backend,
        AgentKind::Codex,
        build_request(&[], folder.path(), "prompt", &request_kind),
        &CollectingCliObserver,
        None,
        None,
    )
    .await
    .expect("non-zero termination should still return raw output");

    // Assert
    assert_eq!(output.exit_status, CliExitStatus::NonZero(Some(7)));
}

#[tokio::test]
async fn test_execute_cli_command_classifies_signal_termination() {
    // Arrange
    let folder = tempdir().expect("temporary folder should be created");
    let request_kind = AgentRequestKind::UtilityPrompt;
    let mut backend = MockAgentBackend::new();
    backend
        .expect_build_command()
        .returning(|_| Ok(shell_command("kill -9 $$")));

    // Act
    let output = execute_cli_command(
        &backend,
        AgentKind::Codex,
        build_request(&[], folder.path(), "prompt", &request_kind),
        &CollectingCliObserver,
        None,
        None,
    )
    .await
    .expect("signal termination should still return raw output");

    // Assert
    assert_eq!(output.exit_status, CliExitStatus::Signaled(9));
}

#[tokio::test]
async fn test_execute_cli_command_enforces_timeout() {
    // Arrange
    let folder = tempdir().expect("temporary folder should be created");
    let request_kind = AgentRequestKind::UtilityPrompt;
    let mut backend = MockAgentBackend::new();
    backend
        .expect_build_command()
        .returning(|_| Ok(shell_command("while :; do :; done")));

    // Act
    let error = execute_cli_command(
        &backend,
        AgentKind::Codex,
        build_request(&[], folder.path(), "prompt", &request_kind),
        &CollectingCliObserver,
        Some(Duration::from_millis(20)),
        None,
    )
    .await
    .expect_err("process should time out");

    // Assert
    assert!(matches!(error, CliExecutionError::Timeout(_)));
}

#[tokio::test]
async fn test_finish_cli_execution_aborts_stdin_writer_after_execution_error() {
    // Arrange
    let stdin_write_task = tokio::spawn(std::future::pending());
    let execution_result = Err(CliExecutionError::StdoutRead(io::Error::other(
        "read failed",
    )));

    // Act
    let error = tokio::time::timeout(
        Duration::from_secs(1),
        finish_cli_execution(Some(stdin_write_task), execution_result),
    )
    .await
    .expect("stdin writer cleanup should not hang")
    .expect_err("execution failure should be preserved");

    // Assert
    assert!(matches!(error, CliExecutionError::StdoutRead(_)));
}

#[test]
fn test_require_pipe_returns_unavailable_error() {
    // Arrange / Act
    let error = require_pipe::<u8>(None, "stdout").expect_err("pipe should be required");

    // Assert
    assert!(matches!(
        error,
        CliExecutionError::PipeUnavailable("stdout")
    ));
}

#[tokio::test]
async fn test_capture_stdout_returns_read_error() {
    // Arrange
    let observer = CollectingCliObserver;

    // Act
    let error = capture_stdout(
        tokio::io::BufReader::new(FailingReader),
        &observer,
        AgentKind::Claude,
        None,
    )
    .await
    .expect_err("stdout read should fail");

    // Assert
    assert!(matches!(error, CliExecutionError::StdoutRead(_)));
}

#[tokio::test]
async fn test_capture_stderr_returns_read_error() {
    // Arrange / Act
    let error = capture_stderr(FailingReader)
        .await
        .expect_err("stderr read should fail");

    // Assert
    assert!(matches!(error, CliExecutionError::StderrRead(_)));
}

#[test]
fn stdout_payload_matches_each_consumer_framing() {
    // Arrange
    let lines = [
        "",
        "   ",
        "plain diagnostic text",
        "{not json",
        r#"{"type":"result","result":"done"}"#,
        " \t{\"type\":\"result\"}\t\r\n",
        "[1, 2]",
        "\u{a0}{\"type\":\"result\"}",
        "{\"type\":\"result\"}\u{2028}",
        "\u{c}{\"type\":\"result\"}",
    ];

    for line in lines {
        // Act
        let payload = CliStdoutPayload::parse(line);

        // Assert
        // Activity and trace observers parse the exact line; stream parsers
        // parse it after Unicode whitespace trimming.
        assert_eq!(
            payload.exact(),
            serde_json::from_str::<Value>(line).ok().as_ref(),
            "exact framing for {line:?}"
        );
        assert_eq!(
            payload.trimmed(),
            serde_json::from_str::<Value>(line.trim()).ok().as_ref(),
            "trimmed framing for {line:?}"
        );
    }
}

#[tokio::test]
async fn capture_stdout_traces_only_valid_utf8_lines_and_reports_lossy_payloads() {
    // Arrange
    let _provider_guard = TRACER_PROVIDER_LOCK.lock().await;
    let exporter = InMemorySpanExporter::default();
    global::set_tracer_provider(
        SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build(),
    );
    let stream = |value: &[u8]| {
        [
            &br#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"call","name":"Bash","input":{"command":""#[..],
            value,
            b"\"}}]}}\r\nplain text\n",
            br#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"call","content":""#,
            value,
            b"\"}]}}",
        ]
        .concat()
    };

    for (value, expected_tools) in [(&b"ok"[..], 1), (&b"\xff"[..], 0)] {
        exporter.reset();
        let raw = stream(value);
        let observer = RecordingObserver::new();

        // Act
        let output = Span::root("test.cli.capture", Vec::new())
            .scope(capture_stdout(
                tokio::io::BufReader::new(&raw[..]),
                &observer,
                AgentKind::Claude,
                None,
            ))
            .await
            .expect("stdout capture");

        // Assert
        let decoded = String::from_utf8_lossy(&raw);
        assert_eq!(output, decoded);
        let lines = decoded.lines().collect::<Vec<_>>();
        assert_eq!(
            *observer
                .lines
                .lock()
                .expect("line lock should be available"),
            lines
        );
        let expected_payloads = lines
            .iter()
            .map(|line| {
                (
                    serde_json::from_str::<Value>(line).ok(),
                    serde_json::from_str::<Value>(line.trim()).ok(),
                )
            })
            .collect::<Vec<_>>();
        let payloads = observer
            .payloads
            .lock()
            .expect("payload lock should be available");
        assert_eq!(*payloads, expected_payloads);
        assert_eq!(
            payloads[0]
                .0
                .as_ref()
                .and_then(|payload| payload.pointer("/message/content/0/input/command").cloned()),
            Some(json!(String::from_utf8_lossy(value)))
        );
        assert_eq!(payloads[1], (None, None));
        let tools = exporter
            .get_finished_spans()
            .expect("spans")
            .into_iter()
            .filter(|span| span.name == "agent.tool")
            .count();
        assert_eq!(tools, expected_tools, "traced tools for {value:?}");
    }
}

#[test]
fn decode_lossy_reuses_valid_utf8_and_replaces_invalid_bytes() {
    // Arrange
    let cases: [&[u8]; 3] = [b"", "plain \u{e9}\n".as_bytes(), b"bad \xff byte"];

    for bytes in cases {
        // Act
        let decoded = decode_lossy(bytes.to_vec());

        // Assert
        assert_eq!(decoded, String::from_utf8_lossy(bytes));
    }
}

#[tokio::test]
async fn cleanup_without_process_group_ownership_does_not_signal_the_host() {
    // Arrange
    let mut guard = ProcessGroupGuard(None);
    let host = std::process::id();

    // Act
    guard.wait_for_exit().await.expect("no leader to wait for");
    drop(guard);

    // Assert: reaching this point proves no signal was sent to the host group.
    assert_eq!(std::process::id(), host);
}

#[tokio::test]
async fn group_cleanup_retains_the_exited_leader_until_reaping() {
    // Arrange
    let mut child = tokio::process::Command::from(shell_command("exit 7"))
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .expect("spawn leader");
    let leader = Pid::from_raw(i32::try_from(child.id().expect("child PID")).expect("valid PID"))
        .expect("nonzero PID");
    let mut guard = ProcessGroupGuard(Some(leader));

    // Act
    tokio::time::timeout(Duration::from_secs(5), guard.wait_for_exit())
        .await
        .expect("leader exits promptly")
        .expect("observe exit");
    drop(guard);
    let retained = process::waitid(
        WaitId::Pid(leader),
        WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG,
    )
    .expect("leader still belongs to this executor");
    let status = child.wait().await.expect("reap leader");

    // Assert
    assert!(retained.is_some(), "cleanup must leave the leader unreaped");
    assert_eq!(status.code(), Some(7));
}

#[tokio::test]
async fn canceling_exit_observation_still_terminates_the_owned_group() {
    // Arrange
    let mut child = tokio::process::Command::from(shell_command("while :; do :; done"))
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .expect("spawn leader");
    let leader = Pid::from_raw(i32::try_from(child.id().expect("child PID")).expect("valid PID"))
        .expect("nonzero PID");
    let mut guard = ProcessGroupGuard(Some(leader));

    // Act
    let observation = tokio::time::timeout(Duration::from_millis(20), guard.wait_for_exit()).await;
    drop(guard);
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("cleanup terminates the leader")
        .expect("reap leader");

    // Assert
    assert!(observation.is_err());
    assert!(!status.success());
}

#[tokio::test]
async fn lost_leader_ownership_disarms_group_cleanup() {
    // Arrange
    let mut child = tokio::process::Command::from(shell_command("exit 0"))
        .process_group(0)
        .spawn()
        .expect("spawn leader");
    let leader = Pid::from_raw(i32::try_from(child.id().expect("child PID")).expect("valid PID"))
        .expect("nonzero PID");
    let mut guard = ProcessGroupGuard(Some(leader));
    child.wait().await.expect("simulate another waiter reaping");

    // Act
    let error = guard
        .wait_for_exit()
        .await
        .expect_err("leader was already reaped");

    // Assert
    assert_eq!(
        error.raw_os_error(),
        Some(rustix::io::Errno::CHILD.raw_os_error())
    );
    assert!(
        guard.0.is_none(),
        "never signal a reusable process group ID"
    );
}

const INHERITED_POLICY: ag_contracts::ExecutionPolicy = ag_contracts::ExecutionPolicy {
    max_concurrent_subagents: None,
    mcp: ag_contracts::McpPolicy::Inherit,
    tools: ag_contracts::ToolPolicy::Inherit,
};
