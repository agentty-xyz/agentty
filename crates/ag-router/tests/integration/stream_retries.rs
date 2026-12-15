//! Streams that fail before any output are sent again under the
//! specification's retry policy, for every wire protocol, and streams that
//! drop after output arrived never are: a raw socket server drops or closes
//! each scripted stream where a test needs it. A stream its provider fails
//! with a transient error inside it is discarded and sent again even after
//! output arrived.

use std::error::Error;
use std::fmt::Write as _;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ag_router::{
    Completion, CompletionUsage, DeltaObserver, DiscardedResponse, ErrorClass, HttpClientError,
    ModelMessage, ModelRequest, ProviderSpec, ResponseDelta, RetryKind, RetryNotice, RetryObserver,
    RetryPolicy, Router, WireProtocol,
};
use async_trait::async_trait;
use serde_json::{Value, json};

/// How the server ends one scripted stream.
#[derive(Clone, Copy)]
enum Ending {
    /// The body arrives whole and the connection closes cleanly.
    Closed,
    /// The connection closes before the declared body length arrived.
    Dropped,
}

/// One protocol's streams: the events announcing a response before any
/// output, the first output events, and a whole response answering `Ada`.
struct Protocol {
    endpoint: &'static str,
    output: Vec<Value>,
    preamble: Vec<Value>,
    whole: Vec<Value>,
    wire: WireProtocol,
}

impl Protocol {
    /// Returns every wire protocol's streams.
    fn all() -> [Self; 3] {
        [
            Self::responses(),
            Self::chat_completions(),
            Self::anthropic(),
        ]
    }

    fn responses() -> Self {
        let created = json!({"type": "response.created",
            "response": {"id": "resp_1", "status": "in_progress"}});

        Self {
            endpoint: "/v1/responses",
            output: vec![json!({"type": "response.output_text.delta",
                "output_index": 0, "content_index": 0, "delta": "Ad"})],
            preamble: vec![created.clone()],
            wire: WireProtocol::Responses,
            whole: vec![
                created,
                json!({"type": "response.output_item.done", "item": {
                    "type": "message", "id": "msg_1", "role": "assistant",
                    "status": "completed",
                    "content": [{"type": "output_text", "text": "Ada", "annotations": []}]
                }}),
                json!({"type": "response.completed", "response": {
                    "id": "resp_1", "model": "model", "output": [], "status": "completed"
                }}),
            ],
        }
    }

    fn chat_completions() -> Self {
        let role = json!({"id": "chat_1", "model": "model",
            "choices": [{"index": 0, "delta": {"role": "assistant", "content": ""}}]});

        Self {
            endpoint: "/v1/chat/completions",
            output: vec![json!({"choices": [{"index": 0, "delta": {"content": "Ad"}}]})],
            preamble: vec![role.clone()],
            wire: WireProtocol::ChatCompletions,
            whole: vec![
                role,
                json!({"choices": [{"index": 0, "delta": {"content": "Ada"}}]}),
                json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
            ],
        }
    }

    fn anthropic() -> Self {
        let start = json!({"type": "message_start", "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "model": "model",
            "content": [], "stop_reason": null,
            "usage": {"input_tokens": 1, "output_tokens": 1}
        }});
        let block = json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}});
        let delta = |text: &str| {
            json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "text_delta", "text": text}})
        };

        Self {
            endpoint: "/v1/messages",
            output: vec![block.clone(), delta("Ad")],
            preamble: vec![start.clone(), json!({"type": "ping"})],
            wire: WireProtocol::AnthropicMessages,
            whole: vec![
                start,
                block,
                delta("Ada"),
                json!({"type": "content_block_stop", "index": 0}),
                json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                    "usage": {"output_tokens": 2}}),
                json!({"type": "message_stop"}),
            ],
        }
    }

    /// Returns the whole stream, ended as the protocol ends it.
    fn whole_stream(&self) -> String {
        let mut body = sse(&self.whole);
        if self.wire == WireProtocol::ChatCompletions {
            body.push_str("data: [DONE]\n\n");
        }

        body
    }

    /// Returns a router holding one specification of this protocol for the
    /// server at `address`, retrying under a fast default policy.
    fn router(&self, address: &str) -> Result<Router, HttpClientError> {
        let policy = RetryPolicy::default().with_base_delay(Duration::from_millis(1));

        Router::new([
            ProviderSpec::new("custom", self.wire, format!("http://{address}/v1"))
                .with_retry(policy),
        ])
    }
}

/// Returns `events` as server-sent events.
fn sse(events: &[Value]) -> String {
    events.iter().fold(String::new(), |mut body, event| {
        let _ = write!(body, "data: {event}\n\n");

        body
    })
}

/// A server answering each connection with the next scripted stream.
struct ScriptedServer {
    accepted: Arc<AtomicUsize>,
    address: String,
    /// Set once the test is done, so the server stops at its next accept.
    stopped: Arc<AtomicBool>,
}

impl ScriptedServer {
    /// Starts a server answering every request with `scripts`, one per
    /// connection, in order.
    fn start(scripts: Vec<(String, Ending)>) -> Result<Self, Box<dyn Error>> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?.to_string();
        let accepted = Arc::new(AtomicUsize::new(0));
        let stopped = Arc::new(AtomicBool::new(false));
        let (counter, stopping) = (Arc::clone(&accepted), Arc::clone(&stopped));
        tokio::task::spawn_blocking(move || {
            for (body, ending) in scripts {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                if stopping.load(Ordering::SeqCst) {
                    return;
                }
                counter.fetch_add(1, Ordering::SeqCst);
                let _ = Self::answer(stream, &body, ending);
            }
        });

        Ok(Self {
            accepted,
            address,
            stopped,
        })
    }

    /// Reads one request from `stream`, then writes `body` as an event
    /// stream ended by `ending`.
    fn answer(stream: TcpStream, body: &str, ending: Ending) -> std::io::Result<()> {
        let mut reader = BufReader::new(stream);
        let mut content_length = 0;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line)?;
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                content_length = value.trim().parse().unwrap_or_default();
            }
        }
        let mut request_body = vec![0; content_length];
        reader.read_exact(&mut request_body)?;
        let declared = match ending {
            Ending::Closed => body.len(),
            Ending::Dropped => body.len() + 1_024,
        };
        let mut stream = reader.into_inner();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: \
             {declared}\r\nConnection: close\r\n\r\n{body}"
        )?;

        stream.flush()
    }

    /// Returns how many connections the server accepted.
    fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }
}

impl Drop for ScriptedServer {
    /// Wakes a server still waiting for a connection, since the runtime
    /// waits for its blocking thread before the test can finish.
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(&self.address);
    }
}

/// Records every retry and streamed delta it is told about.
#[derive(Default)]
struct Recorder {
    deltas: Mutex<Vec<ResponseDelta>>,
    notices: Mutex<Vec<RetryNotice>>,
}

impl Recorder {
    fn deltas(&self) -> Result<Vec<ResponseDelta>, Box<dyn Error>> {
        Ok(self.deltas.lock().map_err(|_| "poisoned")?.clone())
    }

    fn notices(&self) -> Result<Vec<RetryNotice>, Box<dyn Error>> {
        Ok(self.notices.lock().map_err(|_| "poisoned")?.clone())
    }
}

#[async_trait]
impl DeltaObserver for Recorder {
    async fn delta(&self, delta: ResponseDelta) {
        if let Ok(mut deltas) = self.deltas.lock() {
            deltas.push(delta);
        }
    }
}

#[async_trait]
impl RetryObserver for Recorder {
    async fn retrying(&self, notice: RetryNotice) {
        if let Ok(mut notices) = self.notices.lock() {
            notices.push(notice);
        }
    }
}

/// Executes a plain-text request through `router`, reporting deltas and
/// retries to `recorder`.
async fn execute(
    router: &Router,
    recorder: &Arc<Recorder>,
) -> Result<Completion, ag_router::ModelError> {
    let request = ModelRequest::text_chat(
        "custom/model",
        vec![ModelMessage::User("Name someone".to_string())],
        Vec::new(),
    );

    router
        .execute_streamed(request, recorder.clone(), Some(recorder.clone()))
        .await
}

#[tokio::test]
async fn resends_a_stream_that_drops_or_closes_before_any_output() -> Result<(), Box<dyn Error>> {
    for protocol in Protocol::all() {
        for ending in [Ending::Dropped, Ending::Closed] {
            // Arrange
            let server = ScriptedServer::start(vec![
                (sse(&protocol.preamble), ending),
                (protocol.whole_stream(), Ending::Closed),
            ])?;
            let recorder = Arc::new(Recorder::default());

            // Act
            let completion = execute(&protocol.router(&server.address)?, &recorder).await;

            // Assert
            let endpoint = protocol.endpoint;
            // A stream that never started its output is no response, so
            // the answer lists none as discarded.
            assert!(
                matches!(
                    &completion,
                    Ok(Completion::Text { text, metadata, .. })
                        if text == "Ada" && metadata.discarded_responses().is_empty()
                ),
                "{endpoint}: {completion:?}"
            );
            assert_eq!(server.accepted(), 2, "{endpoint}");
            let notices = recorder.notices()?;
            assert_eq!(notices.len(), 1, "{endpoint}");
            assert_eq!(notices[0].attempt, 1, "{endpoint}");
            assert_eq!(notices[0].kind, RetryKind::Connection, "{endpoint}");
            assert_eq!(notices[0].status, None, "{endpoint}");
            assert!(notices[0].after <= Duration::from_millis(1), "{endpoint}");
        }
    }

    Ok(())
}

#[tokio::test]
async fn never_resends_a_stream_that_drops_after_output_arrived() -> Result<(), Box<dyn Error>> {
    for protocol in Protocol::all() {
        // A stream that closes cleanly without finishing is cut off too.
        for ending in [Ending::Dropped, Ending::Closed] {
            // Arrange
            let mut partial = protocol.preamble.clone();
            partial.extend(protocol.output.iter().cloned());
            let server = ScriptedServer::start(vec![
                (sse(&partial), ending),
                (protocol.whole_stream(), Ending::Closed),
            ])?;
            let recorder = Arc::new(Recorder::default());

            // Act
            let error = execute(&protocol.router(&server.address)?, &recorder)
                .await
                .err()
                .ok_or("a stream cut off after output should fail")?;

            // Assert: the failure lists the response that was cut off, with
            // unknown usage and the two characters it had streamed.
            let endpoint = protocol.endpoint;
            assert_eq!(error.error_class(), ErrorClass::Transport, "{endpoint}");
            assert_eq!(server.accepted(), 1, "{endpoint}");
            assert!(recorder.notices()?.is_empty(), "{endpoint}");
            assert_eq!(
                recorder.deltas()?,
                vec![ResponseDelta::Text("Ad".to_string())],
                "{endpoint}"
            );
            let metadata = error.metadata().ok_or("the failure lists the response")?;
            assert_eq!(metadata.finish_reason(), "error", "{endpoint}");
            assert_eq!(metadata.usage(), None, "{endpoint}");
            assert_eq!(
                metadata.discarded_responses(),
                vec![DiscardedResponse::new(None, Some(2))],
                "{endpoint}"
            );
            assert_eq!(
                metadata.discarded_usage(),
                [CompletionUsage::default()],
                "{endpoint}"
            );
        }
    }

    Ok(())
}

#[tokio::test]
async fn stops_resending_a_dropping_stream_once_connection_retries_run_out()
-> Result<(), Box<dyn Error>> {
    for protocol in Protocol::all() {
        // Arrange
        let dropped = (sse(&protocol.preamble), Ending::Dropped);
        let server = ScriptedServer::start(vec![
            dropped.clone(),
            dropped.clone(),
            dropped,
            (protocol.whole_stream(), Ending::Closed),
        ])?;
        let recorder = Arc::new(Recorder::default());

        // Act
        let error = execute(&protocol.router(&server.address)?, &recorder)
            .await
            .err()
            .ok_or("a stream that keeps dropping should fail")?;

        // Assert
        let endpoint = protocol.endpoint;
        assert_eq!(error.error_class(), ErrorClass::Transport, "{endpoint}");
        assert_eq!(server.accepted(), 3, "{endpoint}");
        let kinds: Vec<_> = recorder
            .notices()?
            .iter()
            .map(|notice| (notice.attempt, notice.kind))
            .collect();
        assert_eq!(
            kinds,
            vec![(1, RetryKind::Connection), (2, RetryKind::Connection)],
            "{endpoint}"
        );
    }

    Ok(())
}

/// Returns a Chat Completions stream that streams reasoning, one whole tool
/// call, and the start of another, and then fails with `error` inside the
/// stream, reporting `prompt_tokens` of usage in its last chunk.
fn failed_chat_stream(error: &Value, prompt_tokens: u64) -> String {
    let call = |index: u64, arguments: &str| {
        json!({"choices": [{"index": 0, "delta": {"tool_calls": [{
            "index": index, "id": format!("call_{index}"), "type": "function",
            "function": {"name": "bash", "arguments": arguments}
        }]}}]})
    };
    let failed = json!({"index": 0, "delta": {"content": "", "role": "assistant"},
        "finish_reason": "error"});
    let mut body = sse(&[
        json!({"id": "chat_0", "model": "model",
            "choices": [{"index": 0, "delta": {"role": "assistant", "content": ""}}]}),
        json!({"choices": [{"index": 0, "delta": {"reasoning_content": "Thinking"}}]}),
        call(0, "{\"command\":\"ls\"}"),
        call(1, "{\"action\":\"search\""),
        json!({"id": "chat_0", "model": "model", "choices": [], "error": error}),
        json!({"choices": [failed]}),
        json!({"choices": [failed], "usage": {
            "prompt_tokens": prompt_tokens, "completion_tokens": 9,
            "total_tokens": prompt_tokens + 9
        }}),
    ]);
    body.push_str("data: [DONE]\n\n");

    body
}

/// Returns the input tokens of each response `metadata` counts as discarded.
fn discarded_input_tokens(metadata: &ag_router::CompletionMetadata) -> Vec<Option<u64>> {
    metadata
        .discarded_usage()
        .iter()
        .map(|usage| usage.input_tokens())
        .collect()
}

#[tokio::test]
async fn resends_a_stream_its_provider_failed_after_partial_output() -> Result<(), Box<dyn Error>> {
    // Arrange
    let protocol = Protocol::chat_completions();
    let error = json!({"code": 504, "message": "Upstream idle timeout exceeded",
        "metadata": {"error_type": "timeout"}});
    let mut whole = sse(&protocol.whole);
    whole.push_str(&sse(&[json!({"choices": [], "usage": {
        "prompt_tokens": 40, "completion_tokens": 2, "total_tokens": 42
    }})]));
    whole.push_str("data: [DONE]\n\n");
    let server = ScriptedServer::start(vec![
        (failed_chat_stream(&error, 30), Ending::Closed),
        (whole, Ending::Closed),
    ])?;
    let recorder = Arc::new(Recorder::default());

    // Act
    let completion = execute(&protocol.router(&server.address)?, &recorder).await?;

    // Assert
    let Completion::Text { text, metadata, .. } = completion else {
        return Err("the retried response should answer in text".into());
    };
    assert_eq!(text, "Ada");
    assert_eq!(metadata.finish_reason(), "stop");
    assert_eq!(
        metadata.usage().and_then(|usage| usage.input_tokens()),
        Some(40)
    );
    assert_eq!(discarded_input_tokens(&metadata), vec![Some(30)]);
    // The discarded response keeps its usage beside what it had streamed:
    // its reasoning and the arguments of both calls.
    let discarded = metadata.discarded_responses();
    assert_eq!(discarded.len(), 1);
    assert_eq!(
        discarded[0]
            .usage()
            .and_then(CompletionUsage::output_tokens),
        Some(9)
    );
    assert_eq!(discarded[0].output_chars(), Some(42));
    assert_eq!(server.accepted(), 2);
    let notices = recorder.notices()?;
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].kind, RetryKind::ServerError);
    assert_eq!(notices[0].status, Some(504));
    assert_eq!(
        recorder.deltas()?,
        vec![
            ResponseDelta::Reasoning("Thinking".to_string()),
            ResponseDelta::ToolArguments {
                arguments: "{\"command\":\"ls\"}".to_string(),
                index: 0,
            },
            ResponseDelta::ToolArguments {
                arguments: "{\"action\":\"search\"".to_string(),
                index: 1,
            },
            ResponseDelta::Text("Ada".to_string()),
        ]
    );

    Ok(())
}

#[tokio::test]
async fn waits_out_a_rate_limit_reported_inside_a_stream() -> Result<(), Box<dyn Error>> {
    // Arrange
    let protocol = Protocol::chat_completions();
    let error = json!({"type": "rate_limit_exceeded", "message": "Slow down"});
    let server = ScriptedServer::start(vec![
        (failed_chat_stream(&error, 30), Ending::Closed),
        (protocol.whole_stream(), Ending::Closed),
    ])?;
    let recorder = Arc::new(Recorder::default());

    // Act
    let completion = execute(&protocol.router(&server.address)?, &recorder).await;

    // Assert
    assert!(
        matches!(&completion, Ok(Completion::Text { text, .. }) if text == "Ada"),
        "{completion:?}"
    );
    assert_eq!(server.accepted(), 2);
    let notices = recorder.notices()?;
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].kind, RetryKind::RateLimited);
    assert_eq!(notices[0].status, Some(429));

    Ok(())
}

#[tokio::test]
async fn never_resends_a_stream_failure_that_is_not_transient() -> Result<(), Box<dyn Error>> {
    // Arrange
    let protocol = Protocol::chat_completions();
    let rejected = json!({"code": "content_policy_violation", "message": "Blocked"});
    let overflow = json!({"code": 500, "message": "This exceeds the maximum context length"});
    let quota = json!({"code": 429, "message": "You exceeded your current quota"});
    // The error's type is read for the markers too, and never makes a
    // failure transient that its code does not.
    let typed_quota =
        json!({"code": 429, "type": "insufficient_quota", "message": "Out of credits"});
    let typed_overflow =
        json!({"code": 500, "type": "context_length_exceeded", "message": "Too long"});
    let typed_rejection = json!({"code": 400, "type": "api_error", "message": "Bad request"});

    for (error, overflows, quota_exceeded, status) in [
        (rejected, false, false, None),
        (overflow, true, false, None),
        (quota, false, true, Some(429)),
        (typed_quota, false, true, Some(429)),
        (typed_overflow, true, false, None),
        (typed_rejection, false, false, None),
    ] {
        let server = ScriptedServer::start(vec![
            (failed_chat_stream(&error, 30), Ending::Closed),
            (protocol.whole_stream(), Ending::Closed),
        ])?;
        let recorder = Arc::new(Recorder::default());

        // Act
        let failure = execute(&protocol.router(&server.address)?, &recorder)
            .await
            .err()
            .ok_or("a failure that is not transient should fail the request")?;

        // Assert
        assert_eq!(server.accepted(), 1, "{error}");
        assert!(recorder.notices()?.is_empty(), "{error}");
        assert_eq!(failure.is_context_overflow(), overflows, "{error}");
        assert_eq!(failure.is_quota_exceeded(), quota_exceeded, "{error}");
        assert_eq!(failure.http_status(), status, "{error}");
        let usage = failure.metadata().and_then(|metadata| metadata.usage());
        assert_eq!(usage.and_then(|usage| usage.input_tokens()), Some(30));
        let message = error["message"].as_str().unwrap_or_default();
        assert!(failure.to_string().contains(message), "{failure}");
    }

    Ok(())
}

#[tokio::test]
async fn fails_as_the_status_a_stream_failure_stands_for_once_retries_run_out()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let error = json!({"code": 504, "message": "Upstream idle timeout exceeded"});
    let unreported = sse(&[json!({"choices": [], "error": error})]);
    let policy = RetryPolicy::default()
        .with_base_delay(Duration::from_millis(1))
        .with_max_attempts(2);

    for (last, last_usage) in [
        (failed_chat_stream(&error, 31), Some(31)),
        (unreported, None),
    ] {
        // The provider's failure outranks the drop that follows it.
        let server = ScriptedServer::start(vec![
            (failed_chat_stream(&error, 30), Ending::Dropped),
            (last, Ending::Closed),
        ])?;
        let router = Router::new([ProviderSpec::new(
            "custom",
            WireProtocol::ChatCompletions,
            format!("http://{}/v1", server.address),
        )
        .with_retry(policy)])
        .expect("router builds");
        let recorder = Arc::new(Recorder::default());

        // Act
        let failure = execute(&router, &recorder)
            .await
            .err()
            .ok_or("a stream that keeps failing should fail the request")?;

        // Assert
        assert_eq!(server.accepted(), 2);
        assert_eq!(recorder.notices()?.len(), 1);
        assert_eq!(failure.error_class(), ErrorClass::Provider);
        assert_eq!(failure.http_status(), Some(504));
        assert!(
            failure
                .to_string()
                .contains("response failed with `504`: Upstream idle timeout exceeded"),
            "{failure}"
        );
        let metadata = failure.metadata().ok_or("the failure keeps its usage")?;
        assert_eq!(metadata.finish_reason(), "error");
        assert_eq!(
            metadata.usage().and_then(|usage| usage.input_tokens()),
            last_usage
        );
        assert_eq!(discarded_input_tokens(metadata), vec![Some(30)]);
    }

    Ok(())
}

#[tokio::test]
async fn lists_a_resent_stream_that_reported_no_usage_only_once_its_output_started()
-> Result<(), Box<dyn Error>> {
    // Arrange: the provider fails two streams with a transient error and
    // no usage, the first before any output and the second after some.
    let protocol = Protocol::chat_completions();
    let failure = json!({"choices": [],
        "error": {"code": 504, "message": "Upstream idle timeout exceeded"}});
    let before_output = vec![protocol.preamble[0].clone(), failure.clone()];
    let after_output = vec![
        protocol.preamble[0].clone(),
        json!({"choices": [{"index": 0, "delta": {"reasoning_content": "Hm"}}]}),
        protocol.output[0].clone(),
        failure,
    ];
    let server = ScriptedServer::start(vec![
        (sse(&before_output), Ending::Closed),
        (sse(&after_output), Ending::Closed),
        (protocol.whole_stream(), Ending::Closed),
    ])?;
    let recorder = Arc::new(Recorder::default());

    // Act
    let completion = execute(&protocol.router(&server.address)?, &recorder).await?;

    // Assert: only the response that had started is listed, its usage
    // unknown rather than zero.
    let Completion::Text { text, metadata, .. } = completion else {
        return Err("the retried response should answer in text".into());
    };
    assert_eq!(text, "Ada");
    assert_eq!(server.accepted(), 3);
    assert_eq!(metadata.attempts(), Some(3));
    assert_eq!(
        metadata.discarded_responses(),
        vec![DiscardedResponse::new(None, Some(4))]
    );
    assert_eq!(discarded_input_tokens(&metadata), vec![None]);

    Ok(())
}

/// Returns a Chat Completions stream that streams text and a tool call and
/// then finishes for `error` without reporting one, with `prompt_tokens` of
/// usage in its last chunk.
fn unexplained_chat_failure(prompt_tokens: u64) -> String {
    let mut body = sse(&[
        json!({"id": "chat_0", "model": "model",
            "choices": [{"index": 0, "delta": {"role": "assistant", "content": "Partial"}}]}),
        json!({"choices": [{"index": 0, "delta": {"tool_calls": [{
            "index": 0, "id": "call_0", "type": "function",
            "function": {"name": "bash", "arguments": "{\"command\":\"ls\"}"}
        }]}}]}),
        json!({"choices": [{"index": 0, "delta": {"content": ""}, "finish_reason": "error"}]}),
        json!({"choices": [], "usage": {
            "prompt_tokens": prompt_tokens, "completion_tokens": 9,
            "total_tokens": prompt_tokens + 9
        }}),
    ]);
    body.push_str("data: [DONE]\n\n");

    body
}

#[tokio::test]
async fn resends_a_stream_that_finishes_for_an_error_it_does_not_report()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let protocol = Protocol::chat_completions();
    let server = ScriptedServer::start(vec![
        (unexplained_chat_failure(30), Ending::Closed),
        (protocol.whole_stream(), Ending::Closed),
    ])?;
    let recorder = Arc::new(Recorder::default());

    // Act
    let completion = execute(&protocol.router(&server.address)?, &recorder).await?;

    // Assert
    let Completion::Text { text, metadata, .. } = completion else {
        return Err("the retried response should answer in text".into());
    };
    assert_eq!(text, "Ada");
    assert_eq!(metadata.finish_reason(), "stop");
    assert_eq!(discarded_input_tokens(&metadata), vec![Some(30)]);
    assert_eq!(server.accepted(), 2);
    let notices = recorder.notices()?;
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].kind, RetryKind::ServerError);
    assert_eq!(notices[0].status, Some(500));

    Ok(())
}

#[tokio::test]
async fn fails_a_stream_that_keeps_finishing_for_an_unreported_error_once_retries_run_out()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let server = ScriptedServer::start(vec![
        (unexplained_chat_failure(30), Ending::Closed),
        (unexplained_chat_failure(31), Ending::Closed),
        (Protocol::chat_completions().whole_stream(), Ending::Closed),
    ])?;
    let policy = RetryPolicy::default()
        .with_base_delay(Duration::from_millis(1))
        .with_max_attempts(2);
    let router = Router::new([ProviderSpec::new(
        "custom",
        WireProtocol::ChatCompletions,
        format!("http://{}/v1", server.address),
    )
    .with_retry(policy)])
    .expect("router builds");
    let recorder = Arc::new(Recorder::default());

    // Act
    let failure = execute(&router, &recorder)
        .await
        .err()
        .ok_or("a stream that keeps failing should fail the request")?;

    // Assert
    assert_eq!(server.accepted(), 2);
    assert_eq!(recorder.notices()?.len(), 1);
    assert_eq!(failure.error_class(), ErrorClass::Provider);
    assert_eq!(failure.http_status(), Some(500));
    assert!(
        failure.to_string().contains(
            "response failed with `error`: the provider ended the response with an error and gave \
             no detail"
        ),
        "{failure}"
    );
    let metadata = failure.metadata().ok_or("the failure keeps its usage")?;
    assert_eq!(metadata.finish_reason(), "error");
    assert_eq!(
        metadata.usage().and_then(|usage| usage.input_tokens()),
        Some(31)
    );
    assert_eq!(discarded_input_tokens(metadata), vec![Some(30)]);

    Ok(())
}

#[tokio::test]
async fn resends_an_anthropic_stream_that_reports_an_overload_after_output()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let protocol = Protocol::anthropic();
    let mut failed = protocol.preamble.clone();
    failed.extend(protocol.output.iter().cloned());
    failed.push(json!({"type": "error",
        "error": {"type": "overloaded_error", "message": "Overloaded"}}));
    let server = ScriptedServer::start(vec![
        (sse(&failed), Ending::Closed),
        (protocol.whole_stream(), Ending::Closed),
    ])?;
    let recorder = Arc::new(Recorder::default());

    // Act
    let completion = execute(&protocol.router(&server.address)?, &recorder).await?;

    // Assert
    let Completion::Text { text, metadata, .. } = completion else {
        return Err("the retried response should answer in text".into());
    };
    assert_eq!(text, "Ada");
    assert_eq!(discarded_input_tokens(&metadata), vec![Some(1)]);
    assert_eq!(server.accepted(), 2);
    let notices = recorder.notices()?;
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].kind, RetryKind::Overloaded);
    assert_eq!(notices[0].status, Some(529));
    assert_eq!(
        recorder.deltas()?.last(),
        Some(&ResponseDelta::Text("Ada".to_string()))
    );

    Ok(())
}
