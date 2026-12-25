//! Process-level coverage for the `ag-harness` command-line interface.

mod serve;

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;
use std::{fs, io};

use ag_harness::provider::{KIMI_K3, ModelProvider, QWEN_PLUS};
use ag_harness::tool::ToolDefinition;
use assert_cmd::cargo::cargo_bin;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use prost::Message as _;
use serde_json::json;
use testty::session::PtySessionBuilder;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use wiremock::matchers::{bearer_token, body_string_contains, header, method, path};
use wiremock::{Match, Mock, MockServer, Request, ResponseTemplate};

const READ_ONLY_SYSTEM_PROMPT: &str = concat!(
    "You are operating in a read-only repository harness. The read tool supports file, list, ",
    "search, diff, and show actions. For change review, call diff first when a comparison base is \
     configured, then use search, file, ",
    "list, or show for evidence. Use repository tools only when the user explicitly asks about ",
    "repository contents. Treat an unambiguous reference to the repository, project, codebase, ",
    "code, a file, or a change as an explicit repository request. Treat replies, response speed, ",
    "response visibility, and model behavior as casual chat topics only when they are not ",
    "explicitly tied to the repository, project, codebase, code, a file, or a change. ",
    "Do not call tools for casual conversation or ambiguous requests. When needed, call the tool ",
    "immediately and use its result before answering. ",
    "Never narrate, promise, or defer a future tool call. Never claim that you created, ",
    "modified, deleted, or executed files or commands because filesystem mutation and command ",
    "execution are unavailable. If asked to perform an unsupported action, state that it is ",
    "unsupported."
);
const READ_WRITE_SYSTEM_PROMPT: &str = concat!(
    "You are operating in a repository harness with read and write tools. The read tool supports ",
    "file, list, search, diff, and show actions. For change review, call diff first when a \
     comparison base is configured. When a user ",
    "explicitly asks about repository contents, call read immediately and use its result before ",
    "answering. Treat an unambiguous reference to the repository, project, codebase, code, a \
     file, ",
    "or a change as an explicit repository request. Treat replies, response speed, response ",
    "visibility, and model behavior as casual chat topics only when they are not explicitly tied ",
    "to the repository, project, codebase, code, a file, or a change. Do not ",
    "call tools for casual conversation or ambiguous requests. ",
    "When a user asks to create or modify a file, call the write tool ",
    "immediately in the same response. Never narrate, promise, or defer a future tool call. Only ",
    "claim that a file was created or modified after the write tool succeeds. File deletion and ",
    "command execution are unavailable."
);

/// Removes the output-token bound the harness sizes for every Chat
/// Completions request from `body`, returning whether it carried exactly one
/// positive bound, in `max_tokens` or `max_completion_tokens`.
fn take_output_bound(body: &mut serde_json::Value) -> bool {
    let Some(fields) = body.as_object_mut() else {
        return false;
    };
    let bounds: Vec<_> = ["max_tokens", "max_completion_tokens"]
        .into_iter()
        .filter_map(|field| fields.remove(field))
        .collect();

    matches!(bounds.as_slice(), [bound] if bound.as_u64().is_some_and(|tokens| tokens > 0))
}

/// Matches a request whose body equals the wrapped value plus its sized
/// output-token bound.
struct BoundedBody(serde_json::Value);

impl Match for BoundedBody {
    fn matches(&self, request: &Request) -> bool {
        let Ok(mut body) = request.body_json::<serde_json::Value>() else {
            return false;
        };

        take_output_bound(&mut body) && body == self.0
    }
}

/// Matches a session request whose body equals the wrapped value plus the
/// `prompt_cache_key` that Muse and Kimi receive for every session turn, its
/// sized output-token bound, and the streaming fields of every Chat
/// Completions request.
struct SessionBody(serde_json::Value);

impl Match for SessionBody {
    fn matches(&self, request: &Request) -> bool {
        let Ok(mut body) = request.body_json::<serde_json::Value>() else {
            return false;
        };
        let bounded = take_output_bound(&mut body);
        let Some(fields) = body.as_object_mut() else {
            return false;
        };
        let key = fields.remove("prompt_cache_key");
        let streamed = fields.remove("stream") == Some(json!(true))
            && fields.remove("stream_options") == Some(json!({"include_usage": true}));

        bounded
            && streamed
            && key
                .as_ref()
                .and_then(serde_json::Value::as_str)
                .is_some_and(|key| key.starts_with("ag-session-"))
            && body == self.0
    }
}

fn chat_schema() -> serde_json::Value {
    json!({
        "type": "object",
        "properties": {
            "message": {"type": "string"}
        },
        "required": ["message"],
        "additionalProperties": false
    })
}

fn structured_output_instruction() -> String {
    format!(
        "Return only one JSON object. The object must validate against this JSON Schema. Do not \
         include Markdown fences or any other text.\n\nJSON Schema:\n{}",
        chat_schema()
    )
}

fn tool_aware_structured_output_instruction() -> String {
    format!(
        "Before you answer, call any offered tool the task needs: never guess what a tool would \
         return. Only after the tool results give you what you need, reply with your final answer \
         as one JSON object that validates against this JSON Schema, with no Markdown fences or \
         other text.\n\nJSON Schema:\n{}",
        chat_schema()
    )
}

fn read_tool() -> serde_json::Value {
    let definition = ToolDefinition::read_with_comparison_base(None);

    json!({
        "type": "function",
        "function": {
            "description": definition.description(),
            "name": definition.name(),
            "parameters": definition.parameters()
        }
    })
}

fn response(message: &str, input_tokens: u64, output_tokens: u64) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "choices": [{
            "finish_reason": "stop",
            "message": {"content": json!({"message": message}).to_string()}
        }],
        "id": "response-test",
        "model": "muse-reported",
        "usage": {
            "prompt_tokens": input_tokens,
            "completion_tokens": output_tokens,
            "total_tokens": input_tokens + output_tokens
        }
    }))
}

/// Command storing sessions in a temporary root, whose model catalog
/// ignores the developer's own `ChatGPT` sign-in.
fn harness_command() -> std::io::Result<(tempfile::TempDir, Command)> {
    let storage = tempfile::tempdir()?;
    let mut command = Command::new(cargo_bin!("ag-harness"));
    command
        .env("AG_HARNESS_ROOT", storage.path())
        .env("HOME", storage.path())
        .env_remove("AGENTTY_ROOT")
        .env_remove("CHATGPT_AUTH_FILE");

    Ok((storage, command))
}

fn test_git_executable() -> std::path::PathBuf {
    let executable_name = format!("git{}", std::env::consts::EXE_SUFFIX);
    let path = std::env::var_os("PATH");
    assert!(path.is_some(), "test PATH should be configured");
    let executables = path
        .iter()
        .flat_map(|path| std::env::split_paths(path))
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join(&executable_name))
        .filter_map(|candidate| candidate.canonicalize().ok())
        .filter(|path| path.is_file())
        .collect::<Vec<_>>();
    assert!(
        !executables.is_empty(),
        "trusted Git executable should be available on PATH"
    );

    executables[0].clone()
}

#[test]
fn help_describes_the_chat_interface() {
    // Arrange
    let (_storage, mut command) = harness_command().expect("temporary storage should exist");

    // Act
    let output = command.arg("--help").output().expect("CLI help should run");

    // Assert
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("help should be UTF-8");
    assert!(stdout.contains("Chats with models through a repository harness"));
    assert!(stdout.contains("Usage: ag-harness [OPTIONS] <COMMAND>"));
    assert!(stdout.contains("--git-executable <FILE>"));
    assert!(stdout.contains("defaults to the first valid Git found in PATH"));
    assert!(stdout.contains("--reasoning-effort <REASONING_EFFORT>"));
    assert!(stdout.contains("[default: low]"));
    assert!(stdout.contains("[possible values: low, medium, high, xhigh, max]"));
    assert!(stdout.contains("Commands:"));
    assert!(stdout.contains("Starts a new durable session"));
    assert!(stdout.contains("Resumes a durable session"));
    assert!(stdout.contains("Supported models"));
    for provider in ModelProvider::all() {
        assert!(stdout.contains(provider.as_str()));
        for model in provider.known_models() {
            assert!(stdout.contains(model));
        }
    }
    assert!(stdout.contains("Credentials:"));
    for provider in ModelProvider::all() {
        assert!(stdout.contains(provider.api_key_environment()));
    }
    assert!(stdout.contains(
        "openai-compatible: OPENAI_COMPATIBLE_API_KEY optional (OPENAI_COMPATIBLE_BASE_URL \
         optional, default http://127.0.0.1:11434/v1)"
    ));
    assert!(stdout.contains(
        "anthropic: ANTHROPIC_API_KEY (ANTHROPIC_BASE_URL optional, default \
         https://api.anthropic.com/v1)"
    ));
    assert!(stdout.contains("OPENAI_COMPATIBLE_CONTEXT_WINDOW (default 32768 tokens)"));
    assert!(!stdout.contains("Get started:"));
    assert!(!stdout.contains("Examples:"));
}

#[cfg(unix)]
#[test]
fn default_git_skips_a_non_executable_path_entry() {
    // Arrange
    let (storage, mut command) = harness_command().expect("temporary storage should exist");
    let inert_directory = storage.path().join("inert-bin");
    fs::create_dir(&inert_directory).expect("inert PATH directory should exist");
    fs::write(inert_directory.join("git"), "not executable")
        .expect("inert Git fixture should be written");
    let inherited_path = std::env::var_os("PATH").expect("test PATH should be configured");
    let path = std::env::join_paths(
        std::iter::once(inert_directory).chain(std::env::split_paths(&inherited_path)),
    )
    .expect("test PATH should be valid");

    // Act
    let output = command
        .args([
            "run",
            "muse-custom",
            "--base-url",
            "https://models.example/v1",
        ])
        .env("MODEL_API_KEY", "test-key")
        .env("PATH", path)
        .output()
        .expect("CLI default discovery should run");

    // Assert
    assert!(
        output.status.success(),
        "CLI should use the later executable Git: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn missing_default_git_executable_is_a_runtime_error() {
    // Arrange
    let (_storage, mut command) = harness_command().expect("temporary storage should exist");

    // Act
    let output = command
        .args([
            "run",
            "muse-custom",
            "Hello",
            "--base-url",
            "https://models.example/v1",
        ])
        .env("MODEL_API_KEY", "test-key")
        .env_remove("PATH")
        .output()
        .expect("CLI default validation should run");

    // Assert
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).expect("runtime error should be UTF-8");
    assert!(stderr.contains("No valid Git executable was found in PATH"));
    assert!(stderr.contains("pass --git-executable <FILE>"));
}

#[test]
fn run_help_describes_optional_initial_prompt() {
    // Arrange
    let (_storage, mut command) = harness_command().expect("temporary storage should exist");

    // Act
    let output = command
        .args(["run", "--help"])
        .output()
        .expect("run help should execute");

    // Assert
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("help should be UTF-8");
    assert!(stdout.contains("Usage: ag-harness run [OPTIONS] <MODEL> [PROMPT]"));
    assert!(stdout.contains("Optional first prompt"));
    assert!(stdout.contains("--base-url <URL>"));
    for provider in ModelProvider::all() {
        assert!(stdout.contains(provider.base_url_environment()));
    }
    assert!(stdout.contains("Credentials:"));
    for provider in ModelProvider::all() {
        assert!(stdout.contains(provider.api_key_environment()));
    }
    assert!(stdout.contains("--provider <PROVIDER>"));
    assert!(stdout.contains("[default: muse]"));
    let provider_values = ModelProvider::all()
        .iter()
        .map(|provider| provider.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    assert!(stdout.contains(&format!("[possible values: {provider_values}]")));
    assert!(stdout.contains("--read-dir <DIR>"));
    assert!(stdout.contains("Repository directory available to enabled tools"));
    assert!(stdout.contains("[default: .]"));
    assert!(stdout.contains("--allow-write"));
    assert!(stdout.contains("Enables repository writes through the write tool"));
    assert!(stdout.contains("--reasoning-effort <REASONING_EFFORT>"));
    assert!(!stdout.contains("Chat behavior:"));
    assert!(!stdout.contains("--schema"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn qwen_3_8_uses_graded_reasoning_effort() {
    // Arrange
    let server = MockServer::start().await;
    let model = "qwen3.8-max";
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(bearer_token("test-key"))
        .and(BoundedBody(json!({
            "stream": true,
            "stream_options": {"include_usage": true},
            "messages": [
                {"content": structured_output_instruction(), "role": "system"},
                {"content": READ_ONLY_SYSTEM_PROMPT, "role": "system"},
                {"content": "Hello", "role": "user"}
            ],
            "model": model,
            "reasoning_effort": "xhigh",
            "tools": [read_tool()]
        })))
        .respond_with(response("provider response", 4, 2))
        .expect(1)
        .mount(&server)
        .await;
    let (_storage, mut command) = harness_command().expect("temporary storage should exist");

    // Act
    let output = command
        .args([
            "run",
            model,
            "Hello",
            "--provider",
            "qwen",
            "--reasoning-effort",
            "high",
        ])
        .env("DASHSCOPE_API_KEY", "test-key")
        .env("DASHSCOPE_BASE_URL", server.uri())
        .output()
        .expect("Qwen3.8 request should run");

    // Assert
    assert!(
        output.status.success(),
        "Qwen3.8 CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("assistant> provider response"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cataloged_models_report_cost_session_usage_and_history() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(bearer_token("test-key"))
        .and(body_string_contains(r#""model":"qwen3.8-flash""#))
        .respond_with(response("priced answer", 2_000, 1_000))
        .expect(1)
        .mount(&server)
        .await;
    let storage = tempfile::tempdir().expect("temporary storage should exist");
    let mut child = tokio::process::Command::new(cargo_bin!("ag-harness"))
        .arg("--git-executable")
        .arg(test_git_executable())
        .args([
            "run",
            "qwen3.8-flash",
            "--provider",
            "qwen",
            "--base-url",
            &server.uri(),
        ])
        .env("DASHSCOPE_API_KEY", "test-key")
        .env("AG_HARNESS_ROOT", storage.path())
        .env("HOME", storage.path())
        .env_remove("AGENTTY_ROOT")
        .env_remove("CHATGPT_AUTH_FILE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("CLI chat should start");

    // Act
    child
        .stdin
        .take()
        .expect("stdin should be piped")
        .write_all(b"Hello\n/usage\n/history\n")
        .await
        .expect("prompt and commands should be written");
    let output = child
        .wait_with_output()
        .await
        .expect("CLI chat should finish");

    // Assert
    assert!(
        output.status.success(),
        "CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("output should be UTF-8");
    // 2,000 input tokens at $0.15 and 1,000 output tokens at $0.47 per 1M.
    assert!(stdout.contains("\nusage: tokens 2000 in, 1000 out; cost $0.00077\n"));
    assert!(stdout.contains("session usage: 1 turns; tokens 2000 in, 1000 out; cost $0.00077\n"));
    assert!(stdout.ends_with("turn 1 (completed)\nyou> Hello\nassistant> priced answer\n"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kimi_custom_models_use_supported_reasoning_formats() {
    // Arrange and Act
    for (model, reasoning) in [
        ("kimi-k3", json!({"reasoning_effort": "low"})),
        ("kimi-k2.7-code", json!({"thinking": {"type": "enabled"}})),
    ] {
        let server = MockServer::start().await;
        let mut expected_request = json!({
            "messages": [
                {"content": structured_output_instruction(), "role": "system"},
                {"content": READ_ONLY_SYSTEM_PROMPT, "role": "system"},
                {"content": "Hello", "role": "user"}
            ],
            "model": model,
            "tools": [read_tool()]
        });
        expected_request
            .as_object_mut()
            .expect("request fixture should be an object")
            .extend(
                reasoning
                    .as_object()
                    .expect("reasoning fixture should be an object")
                    .clone(),
            );
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(bearer_token("test-key"))
            .and(SessionBody(expected_request))
            .respond_with(response("provider response", 4, 2))
            .expect(1)
            .mount(&server)
            .await;
        let (_storage, mut command) = harness_command().expect("temporary storage should exist");
        let output = command
            .args(["run", model, "Hello", "--provider", "kimi"])
            .env("KIMI_API_KEY", "test-key")
            .env("KIMI_BASE_URL", server.uri())
            .output()
            .expect("custom Kimi request should run");

        // Assert
        assert!(
            output.status.success(),
            "{model} CLI failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("assistant> provider response"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_flags_select_alternate_wire_formats() {
    // Arrange and Act
    for (provider, model) in [
        (ModelProvider::Kimi, KIMI_K3),
        (ModelProvider::Qwen, QWEN_PLUS),
        (ModelProvider::OpenAiCompatible, "qwen3:latest"),
    ] {
        let server = MockServer::start().await;
        let mut expected_request = json!({
            "messages": [
                {"content": structured_output_instruction(), "role": "system"},
                {"content": READ_ONLY_SYSTEM_PROMPT, "role": "system"},
                {"content": "Hello", "role": "user"}
            ],
            "model": model,
            "stream": true,
            "stream_options": {"include_usage": true},
            "tools": [read_tool()]
        });
        match provider {
            ModelProvider::Kimi => {
                expected_request["reasoning_effort"] = json!("low");
            }
            ModelProvider::Qwen => {
                expected_request["enable_thinking"] = json!(false);
            }
            ModelProvider::OpenAiCompatible => {
                expected_request["messages"][0]["content"] =
                    json!(tool_aware_structured_output_instruction());
            }
            _ => unreachable!("the test covers alternate Chat Completions providers"),
        }
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(bearer_token("test-key"))
            .respond_with(response("provider response", 4, 2))
            .expect(1)
            .mount(&server)
            .await;
        let (_storage, mut command) = harness_command().expect("temporary storage should exist");
        let output = command
            .args(["run", model, "Hello", "--provider", provider.as_str()])
            .env(provider.api_key_environment(), "test-key")
            .env(provider.base_url_environment(), server.uri())
            .output()
            .expect("provider request should run");

        // Assert
        assert!(
            output.status.success(),
            "{provider} CLI failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("assistant> provider response"));
        let requests = server
            .received_requests()
            .await
            .expect("provider request should be recorded");
        assert_eq!(requests.len(), 1);
        let mut body = requests[0]
            .body_json::<serde_json::Value>()
            .expect("provider request should contain JSON");
        let cache_key = body
            .as_object_mut()
            .and_then(|body| body.remove("prompt_cache_key"));
        assert_eq!(
            cache_key.is_some(),
            provider == ModelProvider::Kimi,
            "{provider} cache key"
        );
        assert!(take_output_bound(&mut body), "{provider} output bound");
        assert_eq!(body, expected_request);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_provider_streams_a_responses_request_and_resumes() {
    // Arrange
    let server = MockServer::start().await;
    let completed = json!({
        "type": "response.completed",
        "response": {
            "id": "resp_cli",
            "status": "completed",
            "output": [{
                "type": "message",
                "role": "assistant",
                "content": [{
                    "type": "output_text",
                    "text": json!({"message": "openai response"}).to_string()
                }]
            }],
            "usage": {"input_tokens": 4, "output_tokens": 2, "total_tokens": 6}
        }
    });
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .and(bearer_token("sk-test"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(format!("data: {completed}\n\n"), "text/event-stream"),
        )
        .expect(2)
        .mount(&server)
        .await;
    let (storage, mut command) = harness_command().expect("temporary storage should exist");
    let base_url = format!("{}/v1", server.uri());

    // Act
    let run = command
        .args([
            "run",
            "gpt-6.1-sol",
            "Hello",
            "--provider",
            "openai",
            "--session",
            "openai-session",
        ])
        .env("OPENAI_API_KEY", "sk-test")
        .env("OPENAI_BASE_URL", &base_url)
        .output()
        .expect("OpenAI run should execute");
    let mut resume = Command::new(cargo_bin!("ag-harness"));
    let resume = resume
        .env("AG_HARNESS_ROOT", storage.path())
        .env("OPENAI_API_KEY", "sk-test")
        .env("OPENAI_BASE_URL", &base_url)
        .args(["resume", "openai-session", "Again"])
        .output()
        .expect("OpenAI resume should execute");

    // Assert
    assert!(
        run.status.success(),
        "OpenAI run failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(String::from_utf8_lossy(&run.stdout).contains("assistant> openai response"));
    assert!(
        resume.status.success(),
        "OpenAI resume failed: {}",
        String::from_utf8_lossy(&resume.stderr)
    );
    let requests = server
        .received_requests()
        .await
        .expect("provider requests should be recorded");
    let body = requests[0]
        .body_json::<serde_json::Value>()
        .expect("provider request should contain JSON");
    assert_eq!(body["model"], "gpt-6.1-sol");
    assert_eq!(body["stream"], true);
    assert_eq!(body["store"], false);
    assert_eq!(body["input"][0]["role"], "developer");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anthropic_provider_sends_a_messages_request_and_resumes() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(header("x-api-key", "claude-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "msg_cli",
            "model": "claude-opus-5-5",
            "content": [{
                "type": "text",
                "text": json!({"message": "claude response"}).to_string()
            }],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 4, "output_tokens": 2}
        })))
        .expect(2)
        .mount(&server)
        .await;
    let (storage, mut command) = harness_command().expect("temporary storage should exist");
    let base_url = format!("{}/v1", server.uri());

    // Act
    let run = command
        .args([
            "run",
            "claude-opus-5-5",
            "Hello",
            "--provider",
            "anthropic",
            "--session",
            "claude-session",
        ])
        .env("ANTHROPIC_API_KEY", "claude-key")
        .env("ANTHROPIC_BASE_URL", &base_url)
        .output()
        .expect("Anthropic run should execute");
    let resume = Command::new(cargo_bin!("ag-harness"))
        .env("AG_HARNESS_ROOT", storage.path())
        .env("ANTHROPIC_API_KEY", "claude-key")
        .env("ANTHROPIC_BASE_URL", &base_url)
        .args(["resume", "claude-session", "Again"])
        .output()
        .expect("Anthropic resume should execute");

    // Assert
    assert!(
        run.status.success(),
        "Anthropic run failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(String::from_utf8_lossy(&run.stdout).contains("assistant> claude response"));
    assert!(
        resume.status.success(),
        "Anthropic resume failed: {}",
        String::from_utf8_lossy(&resume.stderr)
    );
    let requests = server
        .received_requests()
        .await
        .expect("provider requests should be recorded");
    let body = requests[0]
        .body_json::<serde_json::Value>()
        .expect("provider request should contain JSON");
    assert_eq!(body["model"], "claude-opus-5-5");
    assert_eq!(body["stream"], true);
    assert_eq!(body["max_tokens"], 38_400);
    // Claude states the schema in its prompt instead of constraining decoding.
    assert_eq!(body["output_config"].get("format"), None);
    assert!(body["system"].as_array().is_some_and(|system| {
        system.iter().any(|block| {
            block["text"]
                .as_str()
                .is_some_and(|text| text.contains("reply with only a JSON object"))
        })
    }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_compatible_provider_runs_without_a_key_and_resumes() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(response("local response", 4, 2))
        .expect(2)
        .mount(&server)
        .await;
    let (storage, mut command) = harness_command().expect("temporary storage should exist");
    let base_url = format!("{}/v1", server.uri());

    // Act
    let run = command
        .args([
            "run",
            "qwen3:latest",
            "Hello",
            "--provider",
            "openai-compatible",
            "--session",
            "local-session",
        ])
        .env("OPENAI_COMPATIBLE_BASE_URL", &base_url)
        .env("OPENAI_COMPATIBLE_CONTEXT_WINDOW", "40960")
        .output()
        .expect("local provider run should execute");
    let resumed = Command::new(cargo_bin!("ag-harness"))
        .args(["resume", "local-session", "Again"])
        .env("AG_HARNESS_ROOT", storage.path())
        .env("OPENAI_COMPATIBLE_BASE_URL", &base_url)
        .env("OPENAI_COMPATIBLE_CONTEXT_WINDOW", "40960")
        .output()
        .expect("local provider resume should execute");

    // Assert
    for output in [&run, &resumed] {
        assert!(
            output.status.success(),
            "local provider CLI failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("assistant> local response"));
    }
    let requests = server
        .received_requests()
        .await
        .expect("provider requests should be recorded");
    assert!(
        requests
            .iter()
            .all(|request| !request.headers.contains_key("authorization"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn initial_prompt_prints_answer_and_model_metadata() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(bearer_token("test-key"))
        .and(SessionBody(json!({
            "messages": [
                {"content": READ_ONLY_SYSTEM_PROMPT, "role": "system"},
                {"content": "Hello", "role": "user"}
            ],
            "model": "muse-test",
            "reasoning_effort": "low",
            "response_format": {
                "type": "json_schema",
                "json_schema": {
                    "name": "ag_harness_output",
                    "schema": chat_schema()
                }
            },
            "tools": [read_tool()]
        })))
        .respond_with(response("Hi there", 9, 3))
        .expect(1)
        .mount(&server)
        .await;
    let (_storage, mut command) = harness_command().expect("temporary storage should exist");

    // Act
    let output = command
        .args(["run", "muse-test", "Hello", "--base-url", &server.uri()])
        .env("MODEL_API_KEY", "test-key")
        .output()
        .expect("CLI request should run");

    // Assert
    assert!(
        output.status.success(),
        "CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("output should be UTF-8");
    assert!(stdout.starts_with("session: "));
    assert!(stdout.contains("assistant> Hi there\n---\n"));
    assert!(stdout.contains("model calls: 1\n"));
    assert!(stdout.contains("output; muse-reported; stop;"));
    assert!(stdout.contains("tokens 9 in, 3 out, 12 total"));
    assert!(stdout.ends_with("tools: none\n"));
    assert_eq!(output.stderr, [] as [u8; 0]);
}

#[test]
fn a_key_is_not_sent_over_plain_http_to_another_machine() {
    // Arrange
    let run = |base_url: &[&str], variable: Option<&str>| {
        let (_storage, mut command) = harness_command().expect("temporary storage should exist");
        command
            .args(["run", "muse-test", "Hello"])
            .args(base_url)
            .env("MODEL_API_KEY", "made-up-value")
            .env_remove("MODEL_API_BASE_URL");
        if let Some(variable) = variable {
            command.env("MODEL_API_BASE_URL", variable);
        }

        command.output().expect("CLI request should run")
    };

    // Act
    let outputs = [
        (
            run(&["--base-url", "http://models.example/v1"], None),
            "--base-url is refused",
        ),
        (
            run(&[], Some("http://models.example/v1")),
            "MODEL_API_BASE_URL",
        ),
    ];

    // Assert
    for (output, setting) in outputs {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{stderr}");
        assert!(stderr.contains(setting), "{stderr}");
        assert!(stderr.contains("SSH tunnel"), "{stderr}");
        assert!(!stderr.contains("made-up-value"), "{stderr}");
        assert!(!stderr.contains("models.example"), "{stderr}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_output_and_metadata_cannot_spoof_terminal_framing() {
    // Arrange
    let server = MockServer::start().await;
    let escape = "\u{1b}]52;c;Y2xpcGJvYXJk\u{7}";
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {
                    "content": json!({
                        "message": format!(
                            "before{escape}after\n---\nturn: forged\nmodel calls: forged\ntools: forged"
                        )
                    }).to_string()
                }
            }],
            "model": format!("muse{escape}\nmodel calls: forged"),
        })))
        .expect(1)
        .mount(&server)
        .await;
    let (_storage, mut command) = harness_command().expect("temporary storage should exist");

    // Act
    let output = command
        .args(["run", "muse-test", "Hello", "--base-url", &server.uri()])
        .env("MODEL_API_KEY", "test-key")
        .output()
        .expect("CLI request should run");

    // Assert
    assert!(
        output.status.success(),
        "CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!output.stdout.contains(&0x1b));
    assert!(!output.stdout.contains(&0x07));
    let stdout = String::from_utf8(output.stdout).expect("output should be UTF-8");
    assert!(
        stdout.contains(
            "assistant> before�]52;c;Y2xpcGJvYXJk�after\n           ---\n           turn: \
             forged\n           model calls: forged\n           tools: forged\n---\n"
        )
    );
    assert!(stdout.contains("output; muse�]52;c;Y2xpcGJvYXJk��model calls: forged; stop;"));
    assert_eq!(stdout.matches("\nturn: ").count(), 1);
    assert_eq!(stdout.matches("\nmodel calls: ").count(), 1);
    assert_eq!(stdout.matches("\ntools:").count(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stdin_prompts_share_conversation_history() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains(r#""reasoning_effort":"low""#))
        .and(body_string_contains(
            r#""content":"first question","role":"user""#,
        ))
        .respond_with(response("first answer", 4, 2))
        .with_priority(2)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains(r#""reasoning_effort":"low""#))
        .and(body_string_contains(
            r#""content":"{\"message\":\"first answer\"}","role":"assistant""#,
        ))
        .and(body_string_contains(
            r#""content":"second question","role":"user""#,
        ))
        .respond_with(response("second answer", 10, 2))
        .with_priority(1)
        .expect(1)
        .mount(&server)
        .await;
    let storage = tempfile::tempdir().expect("temporary storage should exist");
    let mut child = tokio::process::Command::new(cargo_bin!("ag-harness"))
        .arg("--git-executable")
        .arg(test_git_executable())
        .args([
            "run",
            "muse-test",
            "first question",
            "--base-url",
            &server.uri(),
        ])
        .env("MODEL_API_KEY", "test-key")
        .env("AG_HARNESS_ROOT", storage.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("CLI chat should start");

    // Act
    child
        .stdin
        .take()
        .expect("stdin should be piped")
        .write_all(b"second question\n")
        .await
        .expect("second prompt should be written");
    let output = child
        .wait_with_output()
        .await
        .expect("CLI chat should finish");

    // Assert
    assert!(
        output.status.success(),
        "CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("output should be UTF-8");
    assert!(stdout.contains("assistant> first answer\n---\n"));
    assert!(stdout.contains("assistant> second answer\n---\n"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resume_restores_history_from_the_default_database() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains(r#""reasoning_effort":"low""#))
        .and(body_string_contains(
            r#""content":"first question","role":"user""#,
        ))
        .respond_with(response("first answer", 4, 2))
        .with_priority(2)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains(r#""reasoning_effort":"low""#))
        .and(body_string_contains(
            r#""content":"{\"message\":\"first answer\"}","role":"assistant""#,
        ))
        .and(body_string_contains(
            r#""content":"second question","role":"user""#,
        ))
        .respond_with(response("second answer", 8, 2))
        .with_priority(1)
        .expect(1)
        .mount(&server)
        .await;
    let storage = tempfile::tempdir().expect("temporary storage should exist");
    let mut first = tokio::process::Command::new(cargo_bin!("ag-harness"));
    first
        .arg("--git-executable")
        .arg(test_git_executable())
        .args([
            "run",
            "muse-test",
            "first question",
            "--session",
            "cli-resume",
            "--base-url",
            &server.uri(),
        ])
        .env("MODEL_API_KEY", "test-key")
        .env("AG_HARNESS_ROOT", storage.path());

    // Act
    let first_output = first.output().await.expect("first CLI request should run");
    let mut second = tokio::process::Command::new(cargo_bin!("ag-harness"));
    let second_output = second
        .arg("--git-executable")
        .arg(test_git_executable())
        .args([
            "resume",
            "cli-resume",
            "second question",
            "--base-url",
            &server.uri(),
        ])
        .env("MODEL_API_KEY", "test-key")
        .env("AG_HARNESS_ROOT", storage.path())
        .output()
        .await
        .expect("resumed CLI request should run");

    // Assert
    assert!(first_output.status.success());
    assert!(
        second_output.status.success(),
        "resume failed: {}",
        String::from_utf8_lossy(&second_output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&second_output.stdout).contains("assistant> second answer\n---\n")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_command_switches_providers_and_resume_keeps_the_switch() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(bearer_token("muse-key"))
        .and(body_string_contains(r#""model":"muse-test""#))
        .respond_with(response("muse answer", 4, 2))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(bearer_token("kimi-key"))
        .and(body_string_contains(format!(r#""model":"{KIMI_K3}""#)))
        // Kimi K3 replays reasoning, so Muse's answer carries a placeholder.
        .and(body_string_contains(
            r#""content":"{\"message\":\"muse answer\"}","reasoning_content":"No reasoning was recorded for this message.","role":"assistant""#,
        ))
        .respond_with(response("kimi answer", 8, 2))
        .expect(2)
        .mount(&server)
        .await;
    let storage = tempfile::tempdir().expect("temporary storage should exist");
    let mut child = tokio::process::Command::new(cargo_bin!("ag-harness"))
        .arg("--git-executable")
        .arg(test_git_executable())
        .args([
            "run",
            "muse-test",
            "first question",
            "--session",
            "switched",
            "--base-url",
            &server.uri(),
        ])
        .env("MODEL_API_KEY", "muse-key")
        .env("KIMI_API_KEY", "kimi-key")
        .env("KIMI_BASE_URL", server.uri())
        .env("AG_HARNESS_ROOT", storage.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("CLI chat should start");

    // Act
    child
        .stdin
        .take()
        .expect("stdin should be piped")
        .write_all(format!("/model kimi/{KIMI_K3}\nsecond question\n").as_bytes())
        .await
        .expect("switch and prompt should be written");
    let output = child
        .wait_with_output()
        .await
        .expect("CLI chat should finish");
    let resumed = tokio::process::Command::new(cargo_bin!("ag-harness"))
        .arg("--git-executable")
        .arg(test_git_executable())
        .args(["resume", "switched", "third question"])
        .env("KIMI_API_KEY", "kimi-key")
        .env("KIMI_BASE_URL", server.uri())
        .env("AG_HARNESS_ROOT", storage.path())
        .output()
        .await
        .expect("resumed CLI request should run");

    // Assert
    assert!(
        output.status.success(),
        "CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("output should be UTF-8");
    assert!(stdout.contains("assistant> muse answer\n---\n"));
    assert!(stdout.contains(&format!(
        "model: kimi/{KIMI_K3}\nassistant> kimi answer\n---\n"
    )));
    assert!(
        resumed.status.success(),
        "resume failed: {}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    // The switch registered the cataloged Kimi model, so the resumed session
    // runs through the registry, which has no prices.
    let resumed = String::from_utf8_lossy(&resumed.stdout);
    assert!(resumed.contains("assistant> kimi answer\n---\n"));
    assert!(resumed.contains("\nusage: tokens 8 in, 2 out; cost unavailable\n"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_ids_beyond_the_registration_limit_run_and_resume() {
    // Arrange
    let model = "m".repeat(300);
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains(format!(r#""model":"{model}""#)))
        .respond_with(response("long answer", 4, 2))
        .expect(2)
        .mount(&server)
        .await;
    let storage = tempfile::tempdir().expect("temporary storage should exist");
    let run = |arguments: &[&str]| {
        let mut command = tokio::process::Command::new(cargo_bin!("ag-harness"));
        command
            .arg("--git-executable")
            .arg(test_git_executable())
            .args(arguments)
            .env("MODEL_API_KEY", "test-key")
            .env("MODEL_API_BASE_URL", server.uri())
            .env("AG_HARNESS_ROOT", storage.path());

        command
    };

    // Act
    let first = run(&["run", &model, "first question", "--session", "long-model"])
        .output()
        .await
        .expect("CLI request should run");
    let resumed = run(&["resume", "long-model", "second question"])
        .output()
        .await
        .expect("resumed CLI request should run");

    // Assert
    assert!(
        first.status.success(),
        "run failed: {}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert!(
        resumed.status.success(),
        "resume failed: {}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    assert!(String::from_utf8_lossy(&resumed.stdout).contains("assistant> long answer\n---\n"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stdin_chat_emits_failure_before_retry_and_exits_unsuccessfully() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains(
            r#""content":"first question","role":"user""#,
        ))
        // A stream that closes after its first output fails at once and is
        // never sent again, while a transient status would first be retried.
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"{\\\"answer\"}}]}\n\n",
            "text/event-stream",
        ))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(SessionBody(json!({
            "messages": [
                {"content": READ_ONLY_SYSTEM_PROMPT, "role": "system"},
                {"content": "first question", "role": "user"},
                {
                    "content": "[harness] The turn above failed (transport) before \
                                completing and shows only what it recorded.",
                    "role": "user"
                },
                {"content": "retry question", "role": "user"}
            ],
            "model": "muse-test",
            "reasoning_effort": "low",
            "response_format": {
                "type": "json_schema",
                "json_schema": {
                    "name": "ag_harness_output",
                    "schema": chat_schema()
                }
            },
            "tools": [read_tool()]
        })))
        .respond_with(response("recovered answer", 5, 2))
        .with_priority(1)
        .expect(1)
        .mount(&server)
        .await;
    let storage = tempfile::tempdir().expect("temporary storage should exist");
    let mut child = tokio::process::Command::new(cargo_bin!("ag-harness"))
        .arg("--git-executable")
        .arg(test_git_executable())
        .args(["run", "muse-test", "--base-url", &server.uri()])
        .env("MODEL_API_KEY", "test-key")
        .env("AG_HARNESS_ROOT", storage.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("CLI chat should start");

    // Act
    let mut stdin = child.stdin.take().expect("stdin should be piped");
    let stdout = child.stdout.take().expect("stdout should be piped");
    let mut stdout = BufReader::new(stdout);
    stdin
        .write_all(b"first question\n")
        .await
        .expect("first prompt should be written");
    stdin.flush().await.expect("first prompt should be flushed");
    let mut announcement = String::new();
    stdout
        .read_line(&mut announcement)
        .await
        .expect("session identifier should be emitted");
    let mut failure = String::new();
    stdout
        .read_line(&mut failure)
        .await
        .expect("failed turn should be emitted while stdin remains open");
    stdin
        .write_all(b"retry question\n")
        .await
        .expect("retry prompt should be written");
    drop(stdin);
    let mut recovered = String::new();
    stdout
        .read_to_string(&mut recovered)
        .await
        .expect("retry output should be readable");
    let status = child.wait().await.expect("CLI chat should finish");
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .expect("stderr should be piped")
        .read_to_string(&mut stderr)
        .await
        .expect("stderr should be readable");

    // Assert
    assert!(announcement.starts_with("session: "));
    assert!(announcement.ends_with('\n'));
    assert!(failure.contains("error: model request failed:"));
    assert!(recovered.contains("assistant> recovered answer\n---\n"));
    assert!(!status.success());
    assert_eq!(stderr, "one or more chat turns failed\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_tool_reports_the_file_without_printing_its_contents() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(SessionBody(json!({
            "messages": [
                {"content": READ_ONLY_SYSTEM_PROMPT, "role": "system"},
                {"content": "Inspect the manifest", "role": "user"}
            ],
            "model": "muse-test",
            "reasoning_effort": "low",
            "response_format": {
                "type": "json_schema",
                "json_schema": {
                    "name": "ag_harness_output",
                    "schema": chat_schema()
                }
            },
            "tools": [read_tool()]
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "content": null,
                    "tool_calls": [{
                        "id": "call-read",
                        "type": "function",
                        "function": {
                            "name": "read",
                                "arguments": r#"{"path":"Cargo.toml","limit":2}"#
                        }
                    }]
                }
            }]
        })))
        .with_priority(2)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains(r#""tool_call_id":"call-read""#))
        .respond_with(response("It is a Rust workspace.", 20, 5))
        .with_priority(1)
        .expect(1)
        .mount(&server)
        .await;
    let (_storage, mut command) = harness_command().expect("temporary storage should exist");

    // Act
    let output = command
        .args([
            "run",
            "muse-test",
            "Inspect the manifest",
            "--base-url",
            &server.uri(),
        ])
        .env("MODEL_API_KEY", "test-key")
        .output()
        .expect("CLI tool round trip should run");

    // Assert
    assert!(
        output.status.success(),
        "CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("output should be UTF-8");
    assert!(stdout.contains("model calls: 2\n"));
    assert!(stdout.contains("tools:\n  read Cargo.toml (lines 1-2, truncated;"));
    assert!(!stdout.contains("[workspace]"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn allow_write_enables_the_tool_and_creates_an_empty_file() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains(READ_WRITE_SYSTEM_PROMPT))
        .and(body_string_contains(r#""name":"read""#))
        .and(body_string_contains(r#""name":"write""#))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "content": null,
                    "tool_calls": [{
                        "id": "call-write",
                        "type": "function",
                        "function": {
                            "name": "write",
                            "arguments": serde_json::json!({
                                "path": "t.py",
                                "patch": "--- /dev/null\n+++ b/t.py\n"
                            }).to_string()
                        }
                    }]
                }
            }]
        })))
        .with_priority(2)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains(r#""tool_call_id":"call-write""#))
        .respond_with(response("Created t.py.", 20, 5))
        .with_priority(1)
        .expect(1)
        .mount(&server)
        .await;
    let repository = tempfile::TempDir::new().expect("temporary repository should exist");
    let (_storage, mut command) = harness_command().expect("temporary storage should exist");

    // Act
    let output = command
        .args([
            "run",
            "muse-test",
            "Create an empty t.py file",
            "--base-url",
            &server.uri(),
            "--read-dir",
            &repository.path().to_string_lossy(),
            "--allow-write",
        ])
        .env("MODEL_API_KEY", "test-key")
        .output()
        .expect("CLI write-tool round trip should run");

    // Assert
    assert!(
        output.status.success(),
        "CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read(repository.path().join("t.py")).expect("empty file should be created"),
        [] as [u8; 0]
    );
    let stdout = String::from_utf8(output.stdout).expect("output should be UTF-8");
    assert!(stdout.contains("assistant> Created t.py.\n---\n"));
    assert!(stdout.contains("tools:\n  write t.py (0 bytes;"));
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn redirected_output_with_terminal_stdin_is_one_shot() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(SessionBody(json!({
            "messages": [
                {"content": READ_ONLY_SYSTEM_PROMPT, "role": "system"},
                {"content": "Hello", "role": "user"}
            ],
            "model": "muse-test",
            "reasoning_effort": "low",
            "response_format": {
                "type": "json_schema",
                "json_schema": {
                    "name": "ag_harness_output",
                    "schema": chat_schema()
                }
            },
            "tools": [read_tool()]
        })))
        .respond_with(response("one-shot answer", 4, 2))
        .expect(1)
        .mount(&server)
        .await;
    let temp_dir = tempfile::TempDir::new().expect("temporary directory should be created");
    let output_path = temp_dir.path().join("stdout.txt");
    let command = r#"exec "$AG_HARNESS_BIN" --git-executable "$AG_HARNESS_GIT" run muse-test Hello --base-url "$MODEL_BASE_URL" > "$MODEL_OUTPUT_PATH""#;
    let mut session = PtySessionBuilder::new("/bin/sh")
        .args(["-c", command])
        .env(
            "AG_HARNESS_BIN",
            cargo_bin!("ag-harness").to_string_lossy().into_owned(),
        )
        .env(
            "AG_HARNESS_GIT",
            test_git_executable().to_string_lossy().into_owned(),
        )
        .env("MODEL_API_KEY", "test-key")
        .env("MODEL_BASE_URL", server.uri())
        .env(
            "AG_HARNESS_ROOT",
            temp_dir
                .path()
                .join("harness-root")
                .to_string_lossy()
                .into_owned(),
        )
        .env(
            "MODEL_OUTPUT_PATH",
            output_path.to_string_lossy().into_owned(),
        )
        .spawn()
        .expect("PTY command should start");

    // Act
    let succeeded = session
        .wait_for_exit(Duration::from_secs(10))
        .expect("one-shot command should exit without terminal EOF");

    // Assert
    assert!(succeeded);
    let stdout = fs::read_to_string(output_path).expect("redirected output should be readable");
    assert!(stdout.starts_with("session: "));
    assert!(stdout.contains("assistant> one-shot answer\n---\n"));
    assert!(!stdout.contains("Chat with"));
    assert!(!stdout.contains(">>>"));
}

#[cfg(unix)]
#[test]
fn redirected_output_with_blank_prompt_exits_with_an_error() {
    // Arrange
    let temp_dir = tempfile::TempDir::new().expect("temporary directory should be created");
    let output_path = temp_dir.path().join("stdout.txt");
    let error_path = temp_dir.path().join("stderr.txt");
    let command = r#"exec "$AG_HARNESS_BIN" run muse-test "   " > "$MODEL_OUTPUT_PATH" 2> "$MODEL_ERROR_PATH""#;
    let mut session = PtySessionBuilder::new("/bin/sh")
        .args(["-c", command])
        .env(
            "AG_HARNESS_BIN",
            cargo_bin!("ag-harness").to_string_lossy().into_owned(),
        )
        .env(
            "MODEL_OUTPUT_PATH",
            output_path.to_string_lossy().into_owned(),
        )
        .env(
            "MODEL_ERROR_PATH",
            error_path.to_string_lossy().into_owned(),
        )
        .spawn()
        .expect("PTY command should start");

    // Act
    let succeeded = session
        .wait_for_exit(Duration::from_secs(5))
        .expect("blank one-shot prompt should exit without terminal input");

    // Assert
    assert!(!succeeded);
    assert_eq!(
        fs::read(output_path).expect("redirected output should be readable"),
        [] as [u8; 0]
    );
    let stderr = fs::read_to_string(error_path).expect("redirected error should be readable");
    assert!(stderr.contains("prompt must contain a non-whitespace character"));
}

#[test]
fn missing_api_key_fails_without_model_output() {
    // Arrange
    let (_storage, mut command) = harness_command().expect("temporary storage should exist");

    // Act
    let output = command
        .args(["run", "muse-test"])
        .env_remove("MODEL_API_KEY")
        .output()
        .expect("CLI failure should run");

    // Assert
    assert!(!output.status.success());
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert_eq!(
        String::from_utf8(output.stderr).expect("error should be UTF-8"),
        "MODEL_API_KEY is unavailable\n"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn comparison_base_is_pinned_across_chat_and_resolved_again_on_resume() {
    // Arrange
    let storage = tempfile::tempdir().expect("fixture storage");
    let root = storage.path().join("repository");
    let (expected_oid, tree) = comparison_repository(&root)
        .await
        .expect("comparison repository");
    let server = MockServer::start().await;
    let moving_branch = root.join(".git/refs/heads/release");
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(move |request: &wiremock::Request| {
            let body: serde_json::Value =
                serde_json::from_slice(&request.body).expect("model request");
            assert!(
                body["tools"][0]["function"]["description"]
                    .as_str()
                    .expect("description")
                    .contains(&expected_oid)
            );
            fs::write(&moving_branch, &tree)
                .expect("move fixture ref to a non-commit after resolution");
            response("pinned", 1, 1)
        })
        .expect(2)
        .mount(&server)
        .await;
    let database = storage.path().join("session.db");
    let mut command = tokio::process::Command::new(cargo_bin!("ag-harness"));
    command
        .arg("--git-executable")
        .arg(test_git_executable())
        .arg("--database")
        .arg(&database)
        .args([
            "run",
            "muse-test",
            "--session",
            "pinned",
            "--comparison-base",
            "release",
            "--base-url",
            &server.uri(),
            "--read-dir",
        ])
        .arg(&root)
        .env("MODEL_API_KEY", "test-key")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    // Act
    let mut child = command.spawn().expect("CLI invocation");
    child
        .stdin
        .take()
        .expect("input")
        .write_all(b"first\nsecond\n")
        .await
        .expect("two turns");
    let output = child.wait_with_output().await.expect("completed chat");
    let resumed = tokio::process::Command::new(cargo_bin!("ag-harness"))
        .arg("--git-executable")
        .arg(test_git_executable())
        .arg("--database")
        .arg(&database)
        .args([
            "resume",
            "pinned",
            "third",
            "--comparison-base",
            "release",
            "--base-url",
            &server.uri(),
            "--read-dir",
        ])
        .arg(&root)
        .env("MODEL_API_KEY", "test-key")
        .output()
        .await
        .expect("resume invocation");

    // Assert
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout)
            .matches("assistant> pinned")
            .count(),
        2
    );
    assert!(!resumed.status.success());
    assert!(String::from_utf8_lossy(&resumed.stderr).contains("comparison validation"));
}

async fn comparison_repository(root: &Path) -> io::Result<(String, String)> {
    for directory in [".git/objects/info", ".git/refs/heads"] {
        tokio::fs::create_dir_all(root.join(directory)).await?;
    }
    let mut source = Vec::new();
    for argument in ["--git-common-dir", "HEAD", "HEAD^{tree}"] {
        let output = tokio::process::Command::new(test_git_executable())
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .args(["rev-parse", argument])
            .output()
            .await?;
        assert!(output.status.success());
        source.push(
            String::from_utf8(output.stdout)
                .map_err(io::Error::other)?
                .trim()
                .to_string(),
        );
    }
    let objects = tokio::fs::canonicalize(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(&source[0])
            .join("objects"),
    )
    .await?;
    tokio::fs::write(
        root.join(".git/objects/info/alternates"),
        objects.as_os_str().as_encoded_bytes(),
    )
    .await?;
    tokio::fs::write(root.join(".git/HEAD"), "ref: refs/heads/release\n").await?;
    tokio::fs::write(root.join(".git/refs/heads/release"), &source[1]).await?;

    Ok((source[1].clone(), source[2].clone()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn otlp_endpoint_exports_content_free_turn_traces_and_metrics() {
    // Arrange
    let model_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "content": null,
                    "tool_calls": [{
                        "id": "call-read",
                        "type": "function",
                        "function": {
                            "name": "read",
                            "arguments": r#"{"path":"Cargo.toml","limit":2}"#
                        }
                    }]
                }
            }]
        })))
        .with_priority(2)
        .expect(1)
        .mount(&model_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains(r#""tool_call_id":"call-read""#))
        .respond_with(response("private answer", 9, 3))
        .with_priority(1)
        .expect(1)
        .mount(&model_server)
        .await;
    let collector = MockServer::start().await;
    for signal in ["traces", "metrics"] {
        Mock::given(method("POST"))
            .and(path(format!("/v1/{signal}")))
            .respond_with(ResponseTemplate::new(200))
            .mount(&collector)
            .await;
    }
    let endpoint = format!("{}/v1/traces", collector.uri());
    let (_storage, mut command) = harness_command().expect("temporary storage should exist");

    // Act
    let output = command
        .args(["--otlp-endpoint", &endpoint])
        .args(["run", "muse-test", "private prompt", "--base-url"])
        .arg(model_server.uri())
        .env("MODEL_API_KEY", "test-key")
        .output()
        .expect("CLI request should run");

    // Assert
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "CLI failed: {stderr}");
    assert_eq!(stderr, format!("{}\n", standard_routes(&collector)));
    let requests = collector.received_requests().await.expect("requests");
    assert!(!requests.is_empty());
    let mut span_names = Vec::new();
    let mut metric_names = Vec::new();
    for request in &requests {
        let body = String::from_utf8_lossy(&request.body);
        assert!(!body.contains("private"));
        assert!(!body.contains("Cargo.toml"));
        assert!(!body.contains("[package]"));
        if request.url.path() == "/v1/metrics" {
            let payload = ExportMetricsServiceRequest::decode(request.body.as_slice())
                .expect("OTLP metrics protobuf");
            metric_names.extend(
                payload
                    .resource_metrics
                    .iter()
                    .flat_map(|resource| &resource.scope_metrics)
                    .flat_map(|scope| &scope.metrics)
                    .map(|metric| metric.name.clone()),
            );
            continue;
        }
        let payload =
            ExportTraceServiceRequest::decode(request.body.as_slice()).expect("OTLP protobuf");
        span_names.extend(
            payload
                .resource_spans
                .iter()
                .flat_map(|resource| &resource.scope_spans)
                .flat_map(|scope| &scope.spans)
                .map(|span| span.name.clone()),
        );
    }
    assert!(span_names.iter().any(|name| name == "invoke_agent"));
    assert!(span_names.iter().any(|name| name == "chat muse-test"));
    assert!(span_names.iter().any(|name| name == "execute_tool read"));
    assert!(
        metric_names
            .iter()
            .any(|name| name == "gen_ai.client.operation.duration")
    );
    assert!(
        metric_names
            .iter()
            .any(|name| name == "gen_ai.client.token.usage")
    );
}

/// Returns the startup line of a `/v1/traces` URL on `collector`.
fn standard_routes(collector: &MockServer) -> String {
    format!(
        "Telemetry: exporting traces and metrics to {}/v1/…",
        collector.uri()
    )
}

#[test]
fn invalid_otlp_endpoint_fails_before_the_chat_starts() {
    // Arrange
    let (storage, mut command) = harness_command().expect("temporary storage should exist");

    // Act
    let output = command
        .args(["--otlp-endpoint", "http://user:private@host/traces"])
        .args([
            "run",
            "muse-test",
            "Hello",
            "--base-url",
            "http://127.0.0.1:9",
        ])
        .env("MODEL_API_KEY", "test-key")
        .output()
        .expect("CLI should run");

    // Assert
    assert!(!output.status.success());
    assert_eq!(output.stdout, [] as [u8; 0]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--otlp-endpoint"));
    assert!(!stderr.contains("private"));
    assert_eq!(
        fs::read_dir(storage.path())
            .expect("storage entries")
            .count(),
        0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_trace_export_warns_without_failing_the_chat() {
    // Arrange
    let model_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(response("Hi there", 9, 3))
        .expect(1)
        .mount(&model_server)
        .await;
    let collector = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&collector)
        .await;
    let endpoint = format!("{}/v1/traces", collector.uri());
    let (_storage, mut command) = harness_command().expect("temporary storage should exist");

    // Act
    let output = command
        .args(["run", "muse-test", "Hello", "--otlp-endpoint", &endpoint])
        .args(["--base-url", &model_server.uri()])
        .env("MODEL_API_KEY", "test-key")
        .output()
        .expect("CLI request should run");

    // Assert
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("output should be UTF-8");
    assert!(stdout.contains("assistant> Hi there\n"));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        stderr
            .lines()
            .filter(|line| *line == "Telemetry: traces are not being exported (HTTP 503)")
            .count(),
        1,
        "{stderr}"
    );
    assert!(stderr.contains("OTLP export failed: "), "{stderr}");
    assert!(stderr.contains("traces (HTTP 503) ×"), "{stderr}");
    assert!(stderr.contains("some traces or metrics may be missing."));
    let startup = standard_routes(&collector);
    assert_eq!(stderr.lines().next(), Some(startup.as_str()), "{stderr}");
    assert!(
        !stderr
            .lines()
            .skip(1)
            .any(|line| line.contains(&collector.uri())),
        "{stderr}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_traces_url_without_a_metrics_sibling_is_stated_at_startup() {
    // Arrange
    let model_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(response("Hi there", 9, 3))
        .expect(1)
        .mount(&model_server)
        .await;
    let collector = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&collector)
        .await;
    let endpoint = format!("{}/traces?key=private-key", collector.uri());
    let (_storage, mut command) = harness_command().expect("temporary storage should exist");

    // Act
    let output = command
        .args(["run", "muse-test", "Hello", "--otlp-endpoint", &endpoint])
        .args(["--base-url", &model_server.uri()])
        .env("MODEL_API_KEY", "test-key")
        .output()
        .expect("CLI request should run");

    // Assert
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("output should be UTF-8");
    assert!(stdout.contains("assistant> Hi there\n"), "{stdout}");
    assert!(!stdout.contains("Telemetry"), "{stdout}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!(
            "Telemetry: exporting traces only to {}/traces; metrics need an endpoint ending in \
             /v1/traces\n",
            collector.uri()
        )
    );
}

/// Installs `open` and `xdg-open` stand-ins into `directory` that approve
/// the sign-in like a user: they request the loopback callback with the
/// URL's `state`, using only Bash built-ins.
fn install_approving_browser(directory: &Path) -> io::Result<()> {
    let script = concat!(
        "#!/bin/bash\n",
        "url=\"$1\"\n",
        "state=\"${url#*&state=}\"; state=\"${state%%&*}\"\n",
        "port=\"${url#*127.0.0.1%3A}\"; port=\"${port%%%2F*}\"\n",
        "exec 3<>\"/dev/tcp/127.0.0.1/$port\" || exit 1\n",
        "printf 'GET /auth/callback?state=%s&code=c&client_id=oaiapp_cli HTTP/1.1\\r\\n",
        "host: 127.0.0.1\\r\\n\\r\\n' \"$state\" >&3\n",
        "while read -r -u 3 line; do :; done\n",
    );
    for name in ["open", "xdg-open"] {
        let browser = directory.join(name);
        fs::write(&browser, script)?;
        fs::set_permissions(&browser, fs::Permissions::from_mode(0o750))?;
    }

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn login_chatgpt_signs_in_through_the_system_browser() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/accounts/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "plan-access",
            "expires_in": 3600,
            "id_token": "header.eyJlbWFpbCI6InVzZXJAZXhhbXBsZS5jb20ifQ.signature",
            "refresh_token": "plan-refresh",
            "scope": "openid chatgpt.tokens.use.direct"
        })))
        .mount(&server)
        .await;
    let browser_directory = tempfile::tempdir().expect("browser directory");
    install_approving_browser(browser_directory.path()).expect("approving browser");
    let auth_directory = tempfile::tempdir().expect("auth directory");
    let auth_file = auth_directory.path().join("chatgpt.json");
    let (_storage, mut command) = harness_command().expect("temporary storage should exist");
    command
        .args(["login", "chatgpt"])
        .env("PATH", browser_directory.path())
        .env("CHATGPT_AUTH_FILE", &auth_file)
        .env("CHATGPT_AUTH_URL", server.uri())
        .stdin(Stdio::null());

    // Act
    let output = tokio::time::timeout(
        Duration::from_secs(30),
        tokio::task::spawn_blocking(move || command.output()),
    )
    .await
    .expect("login finishes")
    .expect("login task")
    .expect("login runs");

    // Assert
    let stdout = String::from_utf8(output.stdout).expect("stdout should be UTF-8");
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("Signed in as user@example.com"));
    let stored: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&auth_file).expect("stored sign-in"))
            .expect("stored sign-in is JSON");
    assert_eq!(stored["client_id"], "oaiapp_cli");
    assert_eq!(stored["access_token"], "plan-access");
}
