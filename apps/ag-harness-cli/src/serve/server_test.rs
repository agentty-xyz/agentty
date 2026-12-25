//! Server unit tests: malformed input, request dispatch and error mapping,
//! concurrent runs, cancellation, shutdown, and the end of input, against a
//! scripted OpenAI-compatible provider.

use std::fmt::Write as _;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, UNIX_EPOCH};
use std::{env, io};

use ag_harness::catalog::ModelId;
use ag_harness::event::RunEvent;
use ag_harness::model::ReasoningEffort;
use ag_harness::provider::{GPT_6_LUNA, MUSE_SPARK_1_3, ModelProvider};
use ag_harness::{Repository, ToolSet};
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt as _, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, BufReader,
    DuplexStream, Lines,
};
use tokio::task::{JoinHandle, LocalSet};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{Settings, event_line, serve};
use crate::serve::client_request::{INVALID_ANSWER, INVALID_TOOL_RESULT};
use crate::serve::protocol::{
    INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND, NOT_INITIALIZED, PARSE_ERROR,
    PROTOCOL_VERSION, SERVER_ERROR,
};

/// Longest wait for a message the server should write, so a regression
/// fails with its assertion instead of hanging on a delayed provider.
const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// An `initialize` notification line, which initializes the server without
/// an answer.
const INITIALIZE: &str = "{\"jsonrpc\":\"2.0\",\"method\":\"initialize\"}\n";

type Environment = Box<dyn FnMut(&str) -> Result<String, env::VarError> + Send>;

/// Environment configuring only the OpenAI-compatible provider at
/// `base_url`, plus `extra` variables.
fn environment(base_url: &str, extra: &[(&'static str, &'static str)]) -> Environment {
    let base_url = base_url.to_string();
    let extra = extra.to_vec();

    Box::new(move |name| match name {
        "OPENAI_COMPATIBLE_BASE_URL" => Ok(base_url.clone()),
        "OPENAI_COMPATIBLE_CONTEXT_WINDOW" => Ok("40960".to_string()),
        _ => extra
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_string())
            .ok_or(env::VarError::NotPresent),
    })
}

fn message_schema() -> Value {
    json!({
        "type": "object",
        "properties": {"message": {"type": "string"}},
        "required": ["message"],
        "additionalProperties": false
    })
}

fn local_model() -> Value {
    json!({"id": "openai-compatible/local"})
}

fn answer(message: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "choices": [{
            "finish_reason": "stop",
            "message": {"content": json!({"message": message}).to_string()}
        }],
        "usage": {"prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7}
    }))
}

/// Starts a provider that answers every request with `response`.
async fn provider(response: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(response)
        .mount(&server)
        .await;

    server
}

/// Starts a provider that answers prompts containing `Wait` only after the
/// test ends, and every other prompt with `response` at once.
async fn waiting_provider(response: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains("Wait"))
        .respond_with(answer("late").set_delay(Duration::from_secs(600)))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(response)
        .mount(&server)
        .await;

    server
}

fn request(id: i64, method: &str, params: Value) -> Value {
    let mut request = json!({"jsonrpc": "2.0", "id": id, "method": method});
    request["params"] = params;

    request
}

fn error_kind(response: &Value) -> &Value {
    &response["error"]["data"]["kind"]
}

fn is_completed(message: &Value) -> bool {
    message["method"] == "run/event" && message["params"]["event"]["kind"]["type"] == "completed"
}

/// Settings offering `tools`, or none, whose approvals time out after
/// `approval_timeout`.
fn settings(tools: Option<(Repository, ToolSet, Duration)>) -> Settings {
    let (tools, approval_timeout) = match tools {
        Some((repository, tools, timeout)) => (Some((repository, tools)), timeout),
        None => (None, READ_TIMEOUT),
    };

    Settings {
        approval_timeout,
        reasoning_effort: ReasoningEffort::Low,
        tools,
    }
}

/// Serves `input` after an `initialize` notification, which is not
/// answered, and returns every written message.
async fn exchange(input: &str, environment: Environment) -> (Vec<Value>, io::Result<()>) {
    exchange_uninitialized(&format!("{INITIALIZE}{input}"), environment, settings(None)).await
}

/// Serves `input` as is to the end and returns every written message.
async fn exchange_uninitialized(
    input: &str,
    environment: Environment,
    settings: Settings,
) -> (Vec<Value>, io::Result<()>) {
    let mut output = Vec::new();
    let served = serve(input.as_bytes(), &mut output, environment, settings).await;
    let messages = String::from_utf8(output)
        .expect("output should be UTF-8")
        .lines()
        .map(|line| serde_json::from_str(line).expect("each output line should be JSON"))
        .collect();

    (messages, served)
}

fn lines(messages: &[Value]) -> String {
    messages.iter().fold(String::new(), |mut lines, message| {
        let _ = writeln!(lines, "{message}");

        lines
    })
}

/// A client driving a server task through in-memory pipes. The server runs
/// as a local task, since an open `Session` is not `Sync`; tests using it
/// run inside a [`LocalSet`].
struct Client {
    input: Option<DuplexStream>,
    /// Messages read while waiting for another one.
    pending: Vec<Value>,
    output: Lines<BufReader<DuplexStream>>,
    server: JoinHandle<io::Result<()>>,
}

impl Client {
    fn start(environment: Environment) -> Self {
        Self::start_with(environment, settings(None))
    }

    /// Starts a server whose input begins with an `initialize`
    /// notification.
    fn start_with(environment: Environment, settings: Settings) -> Self {
        let (input, server_input) = tokio::io::duplex(1 << 16);
        let (server_output, output) = tokio::io::duplex(1 << 20);
        let server = tokio::task::spawn_local(serve(
            BufReader::new(INITIALIZE.as_bytes().chain(server_input)),
            server_output,
            environment,
            settings,
        ));

        Self {
            input: Some(input),
            pending: Vec::new(),
            output: BufReader::new(output).lines(),
            server,
        }
    }

    async fn send(&mut self, message: &Value) {
        self.send_raw(&format!("{message}\n")).await;
    }

    /// Writes `text` as is, which may end mid-line.
    async fn send_raw(&mut self, text: &str) {
        let input = self.input.as_mut().expect("input should be open");
        input
            .write_all(text.as_bytes())
            .await
            .expect("server should read input");
    }

    async fn read(&mut self) -> Option<Value> {
        let line = tokio::time::timeout(READ_TIMEOUT, self.output.next_line())
            .await
            .expect("server should write within the read timeout")
            .expect("output should be readable")?;

        Some(serde_json::from_str(&line).expect("output lines should be JSON"))
    }

    /// Returns the first message `matches` accepts, keeping the others.
    async fn wait(&mut self, matches: impl Fn(&Value) -> bool) -> Value {
        if let Some(index) = self.pending.iter().position(&matches) {
            return self.pending.remove(index);
        }
        loop {
            let message = self.read().await.expect("server should answer");
            if matches(&message) {
                return message;
            }
            self.pending.push(message);
        }
    }

    async fn call(&mut self, id: i64, method: &str, params: Value) -> Value {
        self.send(&request(id, method, params)).await;

        self.wait(|message| message["id"] == id).await
    }

    /// Waits for the completed event of `run`.
    async fn completed(&mut self, run: &Value) -> Value {
        self.wait(|message| is_completed(message) && message["params"]["event"]["run"] == *run)
            .await
    }

    /// Closes the input and returns the remaining messages and the
    /// server's result.
    async fn finish(mut self) -> (Vec<Value>, io::Result<()>) {
        self.input = None;
        let mut messages = std::mem::take(&mut self.pending);
        while let Some(message) = self.read().await {
            messages.push(message);
        }

        (
            messages,
            tokio::time::timeout(READ_TIMEOUT, self.server)
                .await
                .expect("server should stop within the read timeout")
                .expect("server task should not panic"),
        )
    }
}

/// Output that accepts `writes` writes, then rejects every later one.
struct ClosedOutput {
    writes: usize,
}

impl AsyncWrite for ClosedOutput {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _context: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.writes == 0 {
            return Poll::Ready(Err(io::Error::from(io::ErrorKind::BrokenPipe)));
        }
        self.writes -= 1;

        Poll::Ready(Ok(buffer.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[tokio::test]
async fn malformed_lines_are_answered_without_stopping_the_server() {
    // Arrange
    let input = concat!(
        "not json\n",
        "\n",
        "[1]\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"session/usage\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"session/delete\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"run/cancel\",\"params\":{}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"session/usage\",\"params\":{\"session\":\"s\"\
         }}\n",
    );

    // Act
    let (messages, served) = exchange(input, environment("http://127.0.0.1:9", &[])).await;

    // Assert
    assert!(served.is_ok());
    let codes: Vec<&Value> = messages
        .iter()
        .map(|message| &message["error"]["code"])
        .collect();
    assert_eq!(
        codes,
        [
            &json!(PARSE_ERROR),
            &json!(INVALID_REQUEST),
            &json!(METHOD_NOT_FOUND),
            &json!(INVALID_PARAMS),
            &json!(SERVER_ERROR),
        ]
    );
    assert_eq!(messages[0]["id"], Value::Null);
    assert_eq!(messages[3]["id"], json!(2));
    assert_eq!(error_kind(&messages[4]), &json!("not_found"));
    assert_eq!(messages[4]["error"]["data"]["retryable"], json!(false));
}

#[tokio::test]
async fn initialize_reports_the_protocol_and_unlocks_every_method() {
    // Arrange
    let repository = tempfile::tempdir().expect("temporary repository should exist");
    let tools = (
        crate::repository_or_default(repository.path().to_path_buf(), None)
            .expect("repository should open"),
        ToolSet::empty().with_read().with_write(),
        READ_TIMEOUT,
    );
    let input = lines(&[
        request(1, "run/cancel", json!({"run": "r"})),
        request(2, "initialize", json!({})),
        request(3, "initialize", json!({"client": "a later version"})),
        request(4, "run/cancel", json!({"run": "r"})),
    ]);

    // Act
    let (messages, served) = exchange_uninitialized(
        &input,
        environment("http://127.0.0.1:9", &[]),
        settings(Some(tools)),
    )
    .await;
    let (stopped, stopped_served) = exchange_uninitialized(
        &lines(&[request(1, "shutdown", json!({}))]),
        environment("http://127.0.0.1:9", &[]),
        settings(None),
    )
    .await;

    // Assert
    assert!(served.is_ok() && stopped_served.is_ok());
    assert_eq!(messages[0]["id"], json!(1));
    assert_eq!(messages[0]["error"]["code"], json!(NOT_INITIALIZED));
    assert_eq!(
        messages[0]["error"]["message"],
        json!("the server is not initialized; send `initialize` first")
    );
    assert_eq!(
        messages[1]["result"],
        json!({
            "features": {"tools": ["read", "write"]},
            "protocol_version": PROTOCOL_VERSION,
            "server_version": env!("CARGO_PKG_VERSION")
        })
    );
    assert_eq!(messages[2]["result"], messages[1]["result"]);
    assert_eq!(error_kind(&messages[3]), &json!("not_found"));
    assert_eq!(stopped, [json!({"jsonrpc": "2.0", "id": 1, "result": {}})]);
}

#[tokio::test]
async fn initialize_reports_no_tools_without_a_repository() {
    // Arrange
    let input = lines(&[request(1, "initialize", json!({}))]);

    // Act
    let (messages, served) = exchange_uninitialized(
        &input,
        environment("http://127.0.0.1:9", &[]),
        settings(None),
    )
    .await;

    // Assert
    assert!(served.is_ok());
    assert_eq!(messages[0]["result"]["features"], json!({"tools": []}));
}

#[tokio::test]
async fn sessions_report_transcripts_and_usage() {
    LocalSet::new()
        .run_until(async {
            // Arrange
            let provider = provider(answer("hello")).await;
            let mut client = Client::start(environment(&provider.uri(), &[]));
            let schema = json!({"type": "json", "schema": message_schema()});

            // Act
            let created = client
                .call(
                    1,
                    "session/create",
                    json!({
                        "session": "first",
                        "model": local_model(),
                        "output": schema,
                        "system_prompt": "Be brief."
                    }),
                )
                .await;
            let generated = client
                .call(
                    2,
                    "session/create",
                    json!({"model": local_model(), "output": schema}),
                )
                .await;
            let duplicate = client
                .call(
                    3,
                    "session/create",
                    json!({"session": "first", "model": local_model(), "output": schema}),
                )
                .await;
            let first_run = client
                .call(
                    4,
                    "run/start",
                    json!({
                        "session": "first",
                        "input": "Hello",
                        "instructions": "Answer in one word.",
                        "output": schema,
                        "generation": {"max_output_tokens": 64},
                        "limits": {"max_model_requests": 2, "max_wall_time_ms": 60_000}
                    }),
                )
                .await;
            let second_session = generated["result"]["session"].clone();
            let second_run = client
                .call(
                    5,
                    "run/start",
                    json!({"session": second_session, "input": "Hi"}),
                )
                .await;
            let first_completed = client.completed(&first_run["result"]["run"]).await;
            let second_completed = client.completed(&second_run["result"]["run"]).await;
            let transcript = client
                .call(
                    6,
                    "session/transcript",
                    json!({"session": "first", "range": {"type": "last", "count": 1}}),
                )
                .await;
            let usage = client
                .call(7, "session/usage", json!({"session": "first"}))
                .await;
            client.send(&request(8, "shutdown", json!({}))).await;
            let (rest, served) = client.finish().await;

            // Assert
            assert_eq!(created["result"], json!({"session": "first"}));
            assert_eq!(second_session.as_str().map(str::len), Some(32));
            assert_eq!(error_kind(&duplicate), &json!("conflict"));
            for completed in [&first_completed, &second_completed] {
                assert_eq!(completed["params"]["event"]["kind"]["error"], Value::Null);
            }
            assert_eq!(first_completed["params"]["session"], json!("first"));
            assert_eq!(
                first_completed["params"]["event"]["kind"]["usage"]["input"],
                json!(5)
            );
            assert_eq!(
                first_completed["params"]["event"]["kind"]["cost"],
                Value::Null
            );
            let turns = transcript["result"]["turns"]
                .as_array()
                .expect("transcript should list turns");
            assert_eq!(turns.len(), 1);
            assert_eq!(turns[0]["instructions"], json!("Answer in one word."));
            assert_eq!(usage["result"]["turns"], json!(1));
            assert_eq!(usage["result"]["usage"]["input"], json!(5));
            assert!(served.is_ok());
            assert_eq!(rest.last().map(|message| &message["id"]), Some(&json!(8)));
        })
        .await;
}

#[tokio::test]
async fn run_events_follow_the_run_start_response_in_order() {
    LocalSet::new()
        .run_until(async {
            // Arrange
            let provider = provider(answer("ordered")).await;
            let mut client = Client::start(environment(&provider.uri(), &[]));
            let output = json!({"type": "json", "schema": message_schema()});
            client
                .call(
                    1,
                    "session/create",
                    json!({"session": "s", "model": local_model(), "output": output}),
                )
                .await;

            // Act
            client
                .send(&request(
                    2,
                    "run/start",
                    json!({"session": "s", "input": "Hi"}),
                ))
                .await;
            let mut messages = Vec::new();
            while !messages.last().is_some_and(is_completed) {
                messages.push(client.read().await.expect("server should write the run"));
            }
            let (_, served) = client.finish().await;

            // Assert
            assert_eq!(messages[0]["id"], json!(2));
            let run = &messages[0]["result"]["run"];
            let events: Vec<&Value> = messages[1..]
                .iter()
                .map(|message| &message["params"]["event"])
                .collect();
            assert!(events.iter().all(|event| event["run"] == *run));
            let sequence: Vec<u64> = events
                .iter()
                .filter_map(|event| event["seq"].as_u64())
                .collect();
            assert_eq!(sequence, (0..events.len() as u64).collect::<Vec<_>>());
            assert_eq!(events[0]["kind"]["type"], json!("started"));
            assert!(events.iter().any(|event| event["kind"]["item"]["output"]
                == json!({"type": "json", "value": {"message": "ordered"}})));
            assert!(served.is_ok());
        })
        .await;
}

#[tokio::test]
async fn cancel_and_end_of_input_stop_runs_in_flight() {
    LocalSet::new()
        .run_until(async {
            // Arrange
            let provider = provider(answer("late").set_delay(Duration::from_secs(600))).await;
            let mut client = Client::start(environment(&provider.uri(), &[]));
            let output = json!({"type": "json", "schema": message_schema()});
            client
                .call(
                    1,
                    "session/create",
                    json!({"session": "s", "model": local_model(), "output": output}),
                )
                .await;

            // Act
            let cancelled_run = client
                .call(2, "run/start", json!({"session": "s", "input": "Wait"}))
                .await;
            let run = cancelled_run["result"]["run"].clone();
            let cancel = client.call(3, "run/cancel", json!({"run": run})).await;
            let cancelled = client.completed(&run).await;
            let unknown = client
                .call(4, "run/cancel", json!({"run": "missing"}))
                .await;
            let open_run = client
                .call(
                    5,
                    "run/start",
                    json!({"session": "s", "input": "Wait again"}),
                )
                .await;
            let cancel_finished = client.call(6, "run/cancel", json!({"run": run})).await;
            let (rest, served) = client.finish().await;

            // Assert
            assert_eq!(cancel["result"], json!({}));
            assert_eq!(
                cancelled["params"]["event"]["kind"]["error"]["kind"],
                json!("cancelled")
            );
            assert_eq!(error_kind(&unknown), &json!("not_found"));
            assert_eq!(cancel_finished["result"], json!({}));
            let stopped = rest
                .iter()
                .find(|message| is_completed(message))
                .expect("the end of input should complete the open run");
            assert_eq!(stopped["params"]["event"]["run"], open_run["result"]["run"]);
            assert_eq!(
                stopped["params"]["event"]["kind"]["error"]["kind"],
                json!("cancelled")
            );
            assert!(served.is_ok());
        })
        .await;
}

#[tokio::test]
async fn client_notifications_are_executed_without_answers() {
    LocalSet::new()
        .run_until(async {
            // Arrange
            let provider = waiting_provider(answer("unused")).await;
            let mut client = Client::start(environment(&provider.uri(), &[]));
            let output = json!({"type": "json", "schema": message_schema()});
            client
                .call(
                    1,
                    "session/create",
                    json!({"session": "s", "model": local_model(), "output": output}),
                )
                .await;
            let started = client
                .call(2, "run/start", json!({"session": "s", "input": "Wait"}))
                .await;
            let run = started["result"]["run"].clone();

            // Act
            client
                .send(&json!({"jsonrpc": "2.0", "method": "session/delete"}))
                .await;
            client
                .send(&json!({"jsonrpc": "2.0", "method": "run/cancel", "params": {"run": run}}))
                .await;
            let cancelled = client.completed(&run).await;
            client
                .send(&json!({"jsonrpc": "2.0", "method": "shutdown"}))
                .await;
            let (rest, served) = client.finish().await;

            // Assert
            assert_eq!(
                cancelled["params"]["event"]["kind"]["error"]["kind"],
                json!("cancelled")
            );
            assert!(
                rest.iter().all(|message| message.get("id").is_none()),
                "notifications should get no answer: {rest:?}"
            );
            assert!(served.is_ok());
        })
        .await;
}

#[tokio::test]
async fn a_second_run_on_a_busy_session_completes_as_busy() {
    LocalSet::new()
        .run_until(async {
            // Arrange
            let provider = waiting_provider(answer("unused")).await;
            let mut client = Client::start(environment(&provider.uri(), &[]));
            let output = json!({"type": "json", "schema": message_schema()});
            client
                .call(
                    1,
                    "session/create",
                    json!({"session": "s", "model": local_model(), "output": output}),
                )
                .await;
            let waiting = client
                .call(2, "run/start", json!({"session": "s", "input": "Wait"}))
                .await;
            client
                .wait(|message| {
                    message["params"]["event"]["run"] == waiting["result"]["run"]
                        && message["params"]["event"]["kind"]["type"] == "started"
                })
                .await;

            // Act
            let second = client
                .call(3, "run/start", json!({"session": "s", "input": "Hello"}))
                .await;
            let second_completed = client.completed(&second["result"]["run"]).await;
            let (_, served) = client.finish().await;

            // Assert
            assert_eq!(
                second_completed["params"]["event"]["kind"]["error"]["kind"],
                json!("busy")
            );
            assert_eq!(
                second_completed["params"]["event"]["kind"]["error"]["retryable"],
                json!(true)
            );
            assert!(served.is_ok());
        })
        .await;
}

#[tokio::test]
async fn a_request_split_by_run_events_is_answered_whole() {
    LocalSet::new()
        .run_until(async {
            // Arrange
            let provider = waiting_provider(answer("unused")).await;
            let mut client = Client::start(environment(&provider.uri(), &[]));
            let output = json!({"type": "json", "schema": message_schema()});
            client
                .call(
                    1,
                    "session/create",
                    json!({"session": "s", "model": local_model(), "output": output}),
                )
                .await;
            let started = client
                .call(
                    2,
                    "run/start",
                    json!({"session": "s", "input": "Wait", "limits": {"max_wall_time_ms": 200}}),
                )
                .await;
            let run = started["result"]["run"].clone();
            client
                .wait(|message| {
                    message["params"]["event"]["run"] == run
                        && message["params"]["event"]["kind"]["type"] == "started"
                })
                .await;

            // Act
            client
                .send_raw("{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":")
                .await;
            let completed = client.completed(&run).await;
            client
                .send_raw("\"session/usage\",\"params\":{\"session\":\"s\"}}\n")
                .await;
            let usage = client.wait(|message| message["id"] == 3).await;
            let (_, served) = client.finish().await;

            // Assert
            assert_eq!(
                completed["params"]["event"]["kind"]["error"]["kind"],
                json!("budget_exhausted")
            );
            assert_eq!(usage["result"]["turns"], json!(1));
            assert!(served.is_ok());
        })
        .await;
}

#[tokio::test]
async fn shutdown_answers_after_the_last_event_of_every_run() {
    LocalSet::new()
        .run_until(async {
            // Arrange
            let provider = provider(answer("late").set_delay(Duration::from_secs(600))).await;
            let mut client = Client::start(environment(&provider.uri(), &[]));
            let output = json!({"type": "json", "schema": message_schema()});
            client
                .call(
                    1,
                    "session/create",
                    json!({"session": "s", "model": local_model(), "output": output}),
                )
                .await;
            client
                .call(2, "run/start", json!({"session": "s", "input": "Wait"}))
                .await;

            // Act
            client.send(&request(3, "shutdown", json!({}))).await;
            let shutdown = client.wait(|message| message["id"] == 3).await;
            let pending = std::mem::take(&mut client.pending);
            let (rest, served) = client.finish().await;

            // Assert
            assert_eq!(shutdown["result"], json!({}));
            assert!(pending.iter().any(is_completed));
            assert_eq!(rest, Vec::<Value>::new());
            assert!(served.is_ok());
        })
        .await;
}

#[tokio::test]
async fn model_and_output_failures_map_to_classified_errors() {
    // Arrange
    let output = json!({"type": "json", "schema": message_schema()});
    let create = |id, model: Value| {
        request(
            id,
            "session/create",
            json!({"model": model, "output": output}),
        )
    };
    let input = lines(&[
        create(1, json!({"role": "smart"})),
        create(2, json!({"id": "unknown-model"})),
        create(3, json!({"id": "muse/muse-custom"})),
        request(
            4,
            "session/create",
            json!({"model": local_model(), "output": {"type": "json", "schema": {"type": 5}}}),
        ),
        request(
            5,
            "session/resume",
            json!({"session": "missing", "model": local_model()}),
        ),
        request(6, "run/start", json!({"session": "missing", "input": "Hi"})),
        request(7, "session/transcript", json!({"session": "missing"})),
        request(8, "session/resume", json!({"session": "missing"})),
    ]);

    // Act
    let (messages, served) = exchange(&input, environment("http://127.0.0.1:9", &[])).await;

    // Assert
    assert!(served.is_ok());
    let kinds: Vec<&Value> = messages.iter().map(error_kind).collect();
    assert_eq!(
        kinds,
        [
            &json!("config"),
            &json!("config"),
            &json!("config"),
            &json!("config"),
            &json!("not_found"),
            &json!("not_found"),
            &json!("not_found"),
            &json!("not_found"),
        ]
    );
    assert!(
        messages[1]["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("unknown-model"))
    );
}

#[tokio::test]
async fn catalog_roles_and_identifiers_select_configured_models() {
    // Arrange
    let output = json!({"type": "json", "schema": message_schema()});
    let cataloged = ModelId::cataloged(ModelProvider::OpenAi, GPT_6_LUNA);
    let unprofiled = ModelId::cataloged(ModelProvider::Muse, MUSE_SPARK_1_3);
    let input = lines(&[
        request(
            1,
            "session/create",
            json!({"model": {"role": "smart"}, "output": output}),
        ),
        request(
            2,
            "session/create",
            json!({"model": {"id": cataloged.as_str()}, "output": output}),
        ),
        // Muse catalog entries declare no profile, so the CLI's applies.
        request(
            3,
            "session/create",
            json!({"model": {"id": unprofiled.as_str()}, "output": output}),
        ),
    ]);
    let broken = Box::new(|name: &str| match name {
        "OPENAI_API_KEY" => Err(env::VarError::NotUnicode("\u{fffd}".into())),
        _ => Err(env::VarError::NotPresent),
    });

    // Act
    let (configured, configured_served) = exchange(
        &input,
        environment(
            "http://127.0.0.1:9",
            &[
                ("OPENAI_API_KEY", "test-key"),
                ("MODEL_API_KEY", "test-key"),
            ],
        ),
    )
    .await;
    let (failed, failed_served) = exchange(
        &lines(&[request(
            1,
            "session/create",
            json!({"model": {"role": "smart"}, "output": output}),
        )]),
        broken,
    )
    .await;

    // Assert
    assert!(configured_served.is_ok() && failed_served.is_ok());
    assert!(configured[0]["result"]["session"].is_string());
    assert!(configured[1]["result"]["session"].is_string());
    assert!(
        configured[2]["result"]["session"].is_string(),
        "{}",
        configured[2]
    );
    assert_eq!(error_kind(&failed[0]), &json!("config"));
}

#[tokio::test]
async fn a_refused_base_url_is_answered_with_the_variable_to_change() {
    // Arrange
    let input = lines(&[request(
        1,
        "session/create",
        json!({
            "model": {"id": "openai-compatible/custom"},
            "output": {"type": "json", "schema": message_schema()},
        }),
    )]);
    let environment = environment(
        "http://127.0.0.1:9",
        &[
            ("KIMI_API_KEY", "made-up-value"),
            ("KIMI_BASE_URL", "http://models.example/v1"),
        ],
    );

    // Act
    let (answers, served) = exchange(&input, environment).await;

    // Assert
    assert!(served.is_ok());
    assert_eq!(error_kind(&answers[0]), &json!("config"));
    let message = answers[0]["error"]["message"]
        .as_str()
        .expect("an error message");
    assert!(message.contains("KIMI_BASE_URL"), "{message}");
    assert_eq!(message.matches("SSH tunnel").count(), 1, "{message}");
    assert!(!message.contains("made-up-value"), "{message}");
    assert!(!message.contains("models.example"), "{message}");
}

#[tokio::test]
async fn chatgpt_models_read_the_sign_in_under_agentty_root() {
    // Arrange
    let root = tempfile::tempdir().expect("data root should exist");
    let auth_file = root.path().join("auth/chatgpt.json");
    std::fs::create_dir_all(auth_file.parent().expect("auth directory"))
        .expect("auth directory should be created");
    let credentials = json!({
        "access_token": "access",
        "client_id": "client",
        "email": null,
        "expires_at": u64::MAX,
        "ext_agent_host_id": "host",
        "id_token": "id",
        "refresh_token": "refresh",
        "scopes": []
    });
    std::fs::write(&auth_file, credentials.to_string()).expect("credential file should be written");
    let root_value = root.path().to_string_lossy().into_owned();
    let signed_in: Environment = Box::new(move |name| match name {
        "AGENTTY_ROOT" => Ok(root_value.clone()),
        _ => Err(env::VarError::NotPresent),
    });
    let output = json!({"type": "json", "schema": message_schema()});
    let create = |id, model: Value| {
        request(
            id,
            "session/create",
            json!({"model": model, "output": output}),
        )
    };
    let input = lines(&[
        create(1, json!({"role": "smart"})),
        create(2, json!({"id": "chatgpt/gpt-custom"})),
    ]);

    // Act
    let (configured, configured_served) = exchange(&input, signed_in).await;
    let (unlocated, unlocated_served) =
        exchange(&input, environment("http://127.0.0.1:9", &[])).await;

    // Assert
    assert!(configured_served.is_ok() && unlocated_served.is_ok());
    assert!(
        configured[0]["result"]["session"].is_string(),
        "{:?}",
        configured[0]
    );
    assert!(
        configured[1]["result"]["session"].is_string(),
        "{:?}",
        configured[1]
    );
    assert_eq!(error_kind(&unlocated[1]), &json!("config"));
    assert!(
        unlocated[1]["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("AGENTTY_ROOT")),
        "{:?}",
        unlocated[1]
    );
}

#[tokio::test]
async fn sqlite_sessions_resume_in_a_later_server() {
    // Arrange
    let storage = tempfile::tempdir().expect("temporary storage should exist");
    let store = json!({"type": "sqlite", "path": storage.path().join("serve.db")});
    let output = json!({"type": "json", "schema": message_schema()});
    let create = lines(&[request(
        1,
        "session/create",
        json!({"session": "kept", "model": local_model(), "output": output, "store": store}),
    )]);
    let resume = |id| {
        request(
            id,
            "session/resume",
            json!({"session": "kept", "model": local_model(), "store": store}),
        )
    };
    let resume_stored = |session: &str| {
        request(
            1,
            "session/resume",
            json!({"session": session, "store": store}),
        )
    };

    // Act
    let (created, created_served) = exchange(&create, environment("http://127.0.0.1:9", &[])).await;
    let (resumed, resumed_served) = exchange(
        &lines(&[resume(1), resume(2)]),
        environment("http://127.0.0.1:9", &[]),
    )
    .await;
    let (stored, stored_served) = exchange(
        &lines(&[resume_stored("kept")]),
        environment("http://127.0.0.1:9", &[]),
    )
    .await;
    let (missing, missing_served) = exchange(
        &lines(&[resume_stored("missing")]),
        environment("http://127.0.0.1:9", &[]),
    )
    .await;

    // Assert
    assert!(created_served.is_ok() && resumed_served.is_ok());
    assert!(stored_served.is_ok() && missing_served.is_ok());
    assert_eq!(created[0]["result"], json!({"session": "kept"}));
    assert_eq!(resumed[0]["result"], json!({"session": "kept"}));
    assert_eq!(error_kind(&resumed[1]), &json!("conflict"));
    assert_eq!(stored[0]["result"], json!({"session": "kept"}));
    assert_eq!(error_kind(&missing[0]), &json!("not_found"));
}

#[tokio::test]
async fn a_failed_write_stops_the_server_with_its_error() {
    // Arrange
    let input = "not json\n";

    // Act
    let served = serve(
        input.as_bytes(),
        ClosedOutput { writes: 0 },
        environment("http://127.0.0.1:9", &[]),
        settings(None),
    )
    .await;

    // Assert
    assert_eq!(
        served.map_err(|error| error.kind()),
        Err(io::ErrorKind::BrokenPipe)
    );
}

#[tokio::test]
async fn a_failed_event_write_still_stops_every_run() {
    // Arrange
    let provider = waiting_provider(answer("unused")).await;
    let output = json!({"type": "json", "schema": message_schema()});
    let requests = lines(&[
        request(
            1,
            "session/create",
            json!({"session": "s", "model": local_model(), "output": output}),
        ),
        request(2, "run/start", json!({"session": "s", "input": "Wait"})),
    ]);
    let input = format!("{INITIALIZE}{requests}");

    // Act
    let served = tokio::time::timeout(
        READ_TIMEOUT,
        serve(
            input.as_bytes(),
            ClosedOutput { writes: 2 },
            environment(&provider.uri(), &[]),
            settings(None),
        ),
    )
    .await
    .expect("a failed write should not leave a run hanging");

    // Assert
    assert_eq!(
        served.map_err(|error| error.kind()),
        Err(io::ErrorKind::BrokenPipe)
    );
}

#[test]
fn an_event_time_before_the_epoch_is_sent_as_the_epoch() {
    // Arrange
    let mut event: RunEvent = serde_json::from_value(json!({
        "at": 1_700_000_000_000_u64,
        "kind": {
            "type": "completed",
            "cost": null,
            "error": null,
            "usage": {
                "input": 1, "output": 1, "cache_read": 0, "cache_write": null,
                "reasoning": 0, "unreported_requests": 0
            }
        },
        "run": "run-1",
        "seq": 3
    }))
    .expect("completed event should decode");
    let on_time = event_line("s".to_string(), event.clone());
    event.at = UNIX_EPOCH - Duration::from_secs(1);

    // Act
    let early = event_line("s".to_string(), event);

    // Assert
    let on_time: Value = serde_json::from_str(&on_time).expect("event line should be JSON");
    let early: Value = serde_json::from_str(&early).expect("event line should be JSON");
    assert_eq!(
        on_time["params"]["event"]["at"],
        json!(1_700_000_000_000_u64)
    );
    assert_eq!(early["params"]["event"]["at"], json!(0));
    assert_eq!(early["params"]["event"]["kind"]["type"], json!("completed"));
    assert_eq!(early["params"]["event"]["seq"], json!(3));
}

/// Starts a provider that answers prompts containing `Write` with a `write`
/// call creating `a.txt`, and every request carrying that call's result,
/// including later turns that replay it, with `done`.
async fn writing_provider() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains("call-write"))
        .respond_with(answer("done"))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains("Write"))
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
                            "arguments": json!({
                                "path": "a.txt",
                                "patch": "--- /dev/null\n+++ b/a.txt\n"
                            }).to_string()
                        }
                    }]
                }
            }]
        })))
        .with_priority(2)
        .mount(&server)
        .await;

    server
}

/// Starts a client of a server whose runs may read and write a new
/// temporary repository, which is returned, and whose approvals time out
/// after `approval_timeout`; a session `s` is open.
async fn writing_client(
    provider: &MockServer,
    approval_timeout: Duration,
) -> (Client, tempfile::TempDir) {
    let repository = tempfile::tempdir().expect("temporary repository should exist");
    let tools = (
        crate::repository_or_default(repository.path().to_path_buf(), None)
            .expect("repository should open"),
        ToolSet::empty().with_read().with_write(),
        approval_timeout,
    );
    let mut client = Client::start_with(environment(&provider.uri(), &[]), settings(Some(tools)));
    let output = json!({"type": "json", "schema": message_schema()});
    client
        .call(
            1,
            "session/create",
            json!({"session": "s", "model": local_model(), "output": output}),
        )
        .await;

    (client, repository)
}

fn is_approval_request(message: &Value) -> bool {
    message["method"] == "approval/decide"
}

/// Answers server request `id` with the decision `decision`.
fn approval_answer(id: &Value, decision: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": {"decision": decision}})
}

#[tokio::test]
async fn an_approved_write_runs_after_its_event_and_the_clients_answer() {
    LocalSet::new()
        .run_until(async {
            // Arrange
            let provider = writing_provider().await;
            let (mut client, repository) = writing_client(&provider, READ_TIMEOUT).await;

            // Act
            client
                .send(&request(
                    2,
                    "run/start",
                    json!({"session": "s", "input": "Write a.txt"}),
                ))
                .await;
            let mut messages = Vec::new();
            while !messages.last().is_some_and(is_approval_request) {
                messages.push(client.read().await.expect("server should ask"));
            }
            let asked = messages.last().cloned().expect("approval request");
            client.send(&approval_answer(&asked["id"], "allow")).await;
            let run = messages[0]["result"]["run"].clone();
            let completed = client.completed(&run).await;
            let (_, served) = client.finish().await;

            // Assert
            assert_eq!(asked["id"], json!("approval-0"));
            assert_eq!(asked["params"]["session"], json!("s"));
            assert_eq!(asked["params"]["request"]["tool"], json!("write"));
            assert_eq!(asked["params"]["request"]["run"], run);
            let event = &messages[messages.len() - 2]["params"]["event"]["kind"];
            assert_eq!(event["type"], json!("approval_requested"));
            assert_eq!(event["request"], asked["params"]["request"]);
            assert_eq!(completed["params"]["event"]["kind"]["error"], Value::Null);
            assert!(repository.path().join("a.txt").is_file());
            assert!(served.is_ok());
        })
        .await;
}

#[tokio::test]
async fn invalid_and_error_answers_deny_the_write() {
    LocalSet::new()
        .run_until(async {
            // Arrange
            let provider = writing_provider().await;
            let (mut client, repository) = writing_client(&provider, READ_TIMEOUT).await;
            let output = json!({"type": "json", "schema": message_schema()});
            client
                .call(
                    2,
                    "session/create",
                    json!({"session": "t", "model": local_model(), "output": output}),
                )
                .await;

            // Act
            let invalid_run = client
                .call(
                    3,
                    "run/start",
                    json!({"session": "s", "input": "Write a.txt"}),
                )
                .await["result"]["run"]
                .clone();
            let asked = client.wait(is_approval_request).await;
            client.send(&approval_answer(&asked["id"], "maybe")).await;
            let invalid = client
                .wait(|message| message["error"]["code"] == INVALID_PARAMS)
                .await;
            let invalid_completed = client.completed(&invalid_run).await;
            let error_run = client
                .call(
                    4,
                    "run/start",
                    json!({"session": "t", "input": "Write a.txt"}),
                )
                .await["result"]["run"]
                .clone();
            let asked_again = client.wait(is_approval_request).await;
            client
                .send(&json!({
                    "jsonrpc": "2.0",
                    "id": asked_again["id"],
                    "error": {"code": 1, "message": "the user said no"}
                }))
                .await;
            let error_completed = client.completed(&error_run).await;
            let (_, served) = client.finish().await;

            // Assert
            assert_eq!(invalid["id"], Value::Null);
            assert!(
                invalid["error"]["message"]
                    .as_str()
                    .is_some_and(|message| message
                        .starts_with("invalid answer to server request \"approval-0\": ")),
                "{invalid}"
            );
            for completed in [&invalid_completed, &error_completed] {
                assert_eq!(completed["params"]["event"]["kind"]["error"], Value::Null);
            }
            assert!(!repository.path().join("a.txt").exists());
            let bodies: Vec<String> = provider
                .received_requests()
                .await
                .unwrap_or_default()
                .iter()
                .map(|request| String::from_utf8_lossy(&request.body).into_owned())
                .collect();
            for feedback in [INVALID_ANSWER, "the user said no"] {
                assert!(
                    bodies.iter().any(|body| body.contains(feedback)),
                    "the model receives the denial `{feedback}`"
                );
            }
            assert!(served.is_ok());
        })
        .await;
}

#[tokio::test]
async fn an_unanswered_write_times_out_and_the_session_runs_again() {
    LocalSet::new()
        .run_until(async {
            // Arrange
            let provider = writing_provider().await;
            let (mut client, repository) =
                writing_client(&provider, Duration::from_millis(50)).await;
            let started = client
                .call(
                    2,
                    "run/start",
                    json!({"session": "s", "input": "Write a.txt"}),
                )
                .await;
            let run = started["result"]["run"].clone();

            // Act
            // The timeout may expire before the request is written, so the
            // late answer names the first request identifier directly.
            let timed_out = client.completed(&run).await;
            client
                .send(&approval_answer(&json!("approval-0"), "allow"))
                .await;
            let next = client
                .call(3, "run/start", json!({"session": "s", "input": "Hi"}))
                .await;
            let next_completed = client.completed(&next["result"]["run"]).await;
            let (rest, served) = client.finish().await;

            // Assert
            assert_eq!(
                timed_out["params"]["event"]["kind"]["error"]["kind"],
                json!("approval_timeout")
            );
            assert!(!repository.path().join("a.txt").exists());
            assert_eq!(
                next_completed["params"]["event"]["kind"]["error"],
                Value::Null
            );
            assert!(
                !rest.iter().any(|message| message.get("error").is_some()),
                "a late answer is dropped without a reply: {rest:?}"
            );
            assert!(served.is_ok());
        })
        .await;
}

/// Starts a provider that answers prompts containing `Search` with a
/// `search_docs` call, and every request carrying that call's result with
/// `done`.
async fn searching_provider() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains("call-search"))
        .respond_with(answer("done"))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains("Search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "content": null,
                    "tool_calls": [{
                        "id": "call-search",
                        "type": "function",
                        "function": {
                            "name": "search_docs",
                            "arguments": json!({"query": "limits"}).to_string()
                        }
                    }]
                }
            }]
        })))
        .with_priority(2)
        .mount(&server)
        .await;

    server
}

/// The client tool `name`, taking a `query` string.
fn client_tool(name: &str) -> Value {
    json!({
        "name": name,
        "description": "Searches the docs.",
        "parameters": {
            "type": "object",
            "properties": {"query": {"type": "string"}},
            "required": ["query"]
        }
    })
}

fn is_tool_call(message: &Value) -> bool {
    message["method"] == "tool/call"
}

/// Returns the bodies of every request `provider` received.
async fn provider_bodies(provider: &MockServer) -> Vec<String> {
    provider
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .collect()
}

#[tokio::test]
async fn a_client_tool_call_follows_its_event_and_the_answer_is_its_result() {
    LocalSet::new()
        .run_until(async {
            // Arrange
            let provider = searching_provider().await;
            let mut client = Client::start(environment(&provider.uri(), &[]));
            let output = json!({"type": "json", "schema": message_schema()});
            client
                .call(
                    1,
                    "session/create",
                    json!({
                        "session": "s",
                        "model": local_model(),
                        "output": output,
                        "tools": [client_tool("search_docs")]
                    }),
                )
                .await;

            // Act
            client
                .send(&request(
                    2,
                    "run/start",
                    json!({"session": "s", "input": "Search the docs"}),
                ))
                .await;
            let mut messages = Vec::new();
            while !messages.last().is_some_and(is_tool_call) {
                messages.push(client.read().await.expect("server should ask"));
            }
            let asked = messages.last().cloned().expect("tool call request");
            client
                .send(&json!({
                    "jsonrpc": "2.0",
                    "id": asked["id"],
                    "result": {"content": "max_wall_time_ms bounds a run"}
                }))
                .await;
            let run = messages[0]["result"]["run"].clone();
            let completed = client.completed(&run).await;
            let (_, served) = client.finish().await;

            // Assert
            assert_eq!(asked["id"], json!("tool-0"));
            assert_eq!(asked["params"]["session"], json!("s"));
            assert_eq!(
                asked["params"]["call"],
                json!({
                    "arguments": {"query": "limits"},
                    "call_id": "call-search",
                    "run": run,
                    "tool": "search_docs"
                })
            );
            let event = &messages[messages.len() - 2]["params"]["event"]["kind"];
            assert_eq!(event["type"], json!("tool_call_requested"));
            assert_eq!(event["call_id"], json!("call-search"));
            assert_eq!(completed["params"]["event"]["kind"]["error"], Value::Null);
            let bodies = provider_bodies(&provider).await;
            assert!(
                bodies[0].contains("Searches the docs."),
                "the model is offered the client tool"
            );
            assert!(
                bodies
                    .iter()
                    .any(|body| body.contains("max_wall_time_ms bounds a run")),
                "the model receives the client's result"
            );
            assert!(served.is_ok());
        })
        .await;
}

#[tokio::test]
async fn invalid_and_error_tool_answers_reject_the_call() {
    LocalSet::new()
        .run_until(async {
            // Arrange
            let provider = searching_provider().await;
            let mut client = Client::start(environment(&provider.uri(), &[]));
            let output = json!({"type": "json", "schema": message_schema()});
            for (id, session) in [(1, "s"), (2, "t")] {
                client
                    .call(
                        id,
                        "session/create",
                        json!({
                            "session": session,
                            "model": local_model(),
                            "output": output,
                            "tools": [client_tool("search_docs")]
                        }),
                    )
                    .await;
            }

            // Act
            let invalid_run = client
                .call(
                    3,
                    "run/start",
                    json!({"session": "s", "input": "Search the docs"}),
                )
                .await["result"]["run"]
                .clone();
            let asked = client.wait(is_tool_call).await;
            client
                .send(&json!({"jsonrpc": "2.0", "id": asked["id"], "result": {"text": "x"}}))
                .await;
            let invalid = client
                .wait(|message| message["error"]["code"] == INVALID_PARAMS)
                .await;
            let invalid_completed = client.completed(&invalid_run).await;
            let error_run = client
                .call(
                    4,
                    "run/start",
                    json!({"session": "t", "input": "Search the docs"}),
                )
                .await["result"]["run"]
                .clone();
            let asked_again = client.wait(is_tool_call).await;
            client
                .send(&json!({
                    "jsonrpc": "2.0",
                    "id": asked_again["id"],
                    "error": {"code": 1, "message": "the index is offline"}
                }))
                .await;
            let error_completed = client.completed(&error_run).await;
            let (_, served) = client.finish().await;

            // Assert
            assert_eq!(invalid["id"], Value::Null);
            assert!(
                invalid["error"]["message"]
                    .as_str()
                    .is_some_and(|message| message
                        .starts_with("invalid answer to server request \"tool-0\": ")),
                "{invalid}"
            );
            for completed in [&invalid_completed, &error_completed] {
                assert_eq!(completed["params"]["event"]["kind"]["error"], Value::Null);
            }
            let bodies = provider_bodies(&provider).await;
            for feedback in [INVALID_TOOL_RESULT, "the index is offline"] {
                assert!(
                    bodies.iter().any(|body| body.contains(feedback)),
                    "the model receives the rejection `{feedback}`"
                );
            }
            assert!(served.is_ok());
        })
        .await;
}

#[tokio::test]
async fn run_tools_replace_the_sessions_and_unusable_tools_are_config_errors() {
    LocalSet::new()
        .run_until(async {
            // Arrange
            let provider = searching_provider().await;
            let repository = tempfile::tempdir().expect("temporary repository should exist");
            let tools = (
                crate::repository_or_default(repository.path().to_path_buf(), None)
                    .expect("repository should open"),
                ToolSet::empty().with_read(),
                READ_TIMEOUT,
            );
            let mut client =
                Client::start_with(environment(&provider.uri(), &[]), settings(Some(tools)));
            let output = json!({"type": "json", "schema": message_schema()});
            let create = |id, session: &str, tools: Value| {
                request(
                    id,
                    "session/create",
                    json!({"session": session, "model": local_model(), "output": output, "tools": tools}),
                )
            };
            let created = create(1, "s", json!([client_tool("lookup")]));
            client.send(&created).await;
            client.wait(|reply| reply["id"] == 1).await;

            // Act
            let unusable = [
                create(2, "a", json!([client_tool("search docs")])),
                create(3, "b", json!([client_tool("read")])),
                create(4, "c", json!([client_tool("lookup"), client_tool("lookup")])),
                request(
                    5,
                    "run/start",
                    json!({"session": "s", "input": "Hi", "tools": [{
                        "name": "lookup", "description": "", "parameters": {"type": "array"}
                    }]}),
                ),
                request(
                    7,
                    "session/resume",
                    json!({
                        "session": "missing",
                        "model": local_model(),
                        "tools": [client_tool("bash")]
                    }),
                ),
            ];
            let mut errors = Vec::new();
            for message in &unusable {
                let id = message["id"].clone();
                client.send(message).await;
                errors.push(client.wait(|reply| reply["id"] == id).await);
            }
            let replaced = client
                .call(
                    6,
                    "run/start",
                    json!({"session": "s", "input": "Search the docs", "tools": [client_tool("search_docs")]}),
                )
                .await;
            let asked = client.wait(is_tool_call).await;
            client
                .send(&json!({"jsonrpc": "2.0", "id": asked["id"], "result": {"content": "found"}}))
                .await;
            let replaced_completed = client.completed(&replaced["result"]["run"]).await;
            let (_, served) = client.finish().await;

            // Assert
            for error in &errors {
                assert_eq!(error_kind(error), &json!("config"), "{error}");
            }
            assert_eq!(
                replaced_completed["params"]["event"]["kind"]["error"],
                Value::Null
            );
            let bodies = provider_bodies(&provider).await;
            let offered = &bodies[0];
            assert!(offered.contains("\"search_docs\""), "the run's tool is offered");
            assert!(offered.contains("\"read\""), "the server's tool stays offered");
            assert!(!offered.contains("\"lookup\""), "the session's tool is replaced");
            assert!(served.is_ok());
        })
        .await;
}

#[tokio::test]
async fn a_cancelled_run_stops_waiting_for_its_tool_call() {
    LocalSet::new()
        .run_until(async {
            // Arrange
            let provider = searching_provider().await;
            let mut client = Client::start(environment(&provider.uri(), &[]));
            let output = json!({"type": "json", "schema": message_schema()});
            client
                .call(
                    1,
                    "session/create",
                    json!({
                        "session": "s",
                        "model": local_model(),
                        "output": output,
                        "tools": [client_tool("search_docs")]
                    }),
                )
                .await;
            let started = client
                .call(
                    2,
                    "run/start",
                    json!({"session": "s", "input": "Search the docs"}),
                )
                .await;
            let run = started["result"]["run"].clone();
            let asked = client.wait(is_tool_call).await;

            // Act
            client.call(3, "run/cancel", json!({"run": run})).await;
            let cancelled = client.completed(&run).await;
            client
                .send(&json!({"jsonrpc": "2.0", "id": asked["id"], "result": {"content": "late"}}))
                .await;
            let (rest, served) = client.finish().await;

            // Assert
            assert_eq!(
                cancelled["params"]["event"]["kind"]["error"]["kind"],
                json!("cancelled")
            );
            assert!(
                !rest.iter().any(|message| message.get("error").is_some()),
                "a late answer is dropped without a reply: {rest:?}"
            );
            assert!(served.is_ok());
        })
        .await;
}
