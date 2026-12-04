//! Tests of how a request's delivery is measured for every wire protocol:
//! its attempts, the waits between them, and the time until the attempt
//! that answered started its streamed output, on a clock that advances one
//! step at each reading and retries that never sleep.

use std::cell::Cell;
use std::fmt::Write as _;
use std::io::Write as _;
use std::net::TcpListener;
use std::sync::{Arc, LazyLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use reqwest::header::HeaderMap;
use serde_json::{Value, json};

use super::test_support::read_request;
use super::{HttpTransport, RetryClock};
use crate::anthropic::AnthropicBackend;
use crate::chat_completion::ChatCompletionBackend;
use crate::model::{self, GeneratedResponse, ModelError};
use crate::provider_spec::{ProviderSpec, WireProtocol};
use crate::responses::ResponsesBackend;
use crate::retry::RetryPolicy;

/// Step the fixture clock advances at each reading, so an attempt read once
/// when it is sent and once when its output starts measures one step.
const TICK: Duration = Duration::from_millis(250);

/// The default policy's first backoff, one second, spread by its equal
/// jitter at the fixture's midpoint sample.
const FIRST_BACKOFF: Duration = Duration::from_millis(750);

/// A request's attempts, the wait between them, and the time to the first
/// output of the attempt that answered.
type Delivery = (Option<u32>, Option<Duration>, Option<Duration>);

static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

thread_local! {
    /// Readings of the fixture clock on this test's thread so far.
    static READINGS: Cell<u32> = const { Cell::new(0) };
}

/// Returns a time one [`TICK`] past the previous reading on this thread.
fn ticking() -> Instant {
    let readings = READINGS.replace(READINGS.get() + 1);

    *EPOCH + TICK * readings
}

/// Returns a transport that measures on the ticking clock, samples jitter
/// at its midpoint, and never sleeps before a retry.
fn transport() -> Arc<HttpTransport> {
    Arc::new(HttpTransport {
        clock: RetryClock {
            instant: ticking,
            jitter: || 0.5,
            now: || SystemTime::UNIX_EPOCH,
            sleep: |_| tokio::time::sleep(Duration::ZERO),
        },
        ..HttpTransport::new(Duration::from_secs(30))
    })
}

/// How the scripted server answers one connection.
enum Reply {
    /// Closes the connection without a response.
    Dropped,
    /// Writes a whole HTTP response, then closes the connection.
    Sent(String),
}

impl Reply {
    /// Returns a `200` streaming `events` as server-sent events, with
    /// `[DONE]` after them when `done` holds.
    fn stream(events: &[Value], done: bool) -> Self {
        let mut response = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: \
                            close\r\n\r\n"
            .to_string();
        for event in events {
            let _ = write!(response, "data: {event}\n\n");
        }
        if done {
            response.push_str("data: [DONE]\n\n");
        }

        Self::Sent(response)
    }

    /// Returns a response of `status` with `header` lines and a JSON `body`.
    fn json(status: u16, header: &str, body: &Value) -> Self {
        let body = body.to_string();

        Self::Sent(format!(
            "HTTP/1.1 {status} Status\r\nContent-Type: \
             application/json\r\n{header}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ))
    }
}

/// Serves one connection per reply, in order, and returns the server's
/// address with the thread serving it.
fn serve(replies: Vec<Reply>) -> (String, JoinHandle<std::io::Result<()>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener should bind");
    let address = listener
        .local_addr()
        .expect("listener should have an address")
        .to_string();
    let server = std::thread::spawn(move || {
        for reply in replies {
            let (mut stream, _) = listener.accept()?;
            read_request(&mut stream)?;
            if let Reply::Sent(response) = reply {
                stream.write_all(response.as_bytes())?;
            }
        }

        Ok(())
    });

    (address, server)
}

/// Returns a whole streamed response answering `Ada` in `wire`'s events.
fn answer(wire: WireProtocol) -> Reply {
    match wire {
        WireProtocol::AnthropicMessages => Reply::stream(
            &[
                json!({"type": "message_start", "message": {
                    "id": "msg_1", "type": "message", "role": "assistant", "model": "model",
                    "content": [], "stop_reason": null,
                    "usage": {"input_tokens": 1, "output_tokens": 1}
                }}),
                json!({"type": "content_block_start", "index": 0,
                    "content_block": {"type": "text", "text": ""}}),
                json!({"type": "content_block_delta", "index": 0,
                    "delta": {"type": "text_delta", "text": "Ada"}}),
                json!({"type": "content_block_stop", "index": 0}),
                json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                    "usage": {"output_tokens": 2}}),
                json!({"type": "message_stop"}),
            ],
            false,
        ),
        WireProtocol::ChatCompletions => Reply::stream(
            &[
                json!({"id": "chat_1", "model": "model",
                    "choices": [{"index": 0, "delta": {"role": "assistant", "content": ""}}]}),
                json!({"choices": [{"index": 0, "delta": {"content": "Ada"}}]}),
                json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
            ],
            true,
        ),
        WireProtocol::Responses => Reply::stream(
            &[
                json!({"type": "response.created",
                    "response": {"id": "resp_1", "status": "in_progress"}}),
                json!({"type": "response.output_item.done", "item": {
                    "type": "message", "id": "msg_1", "role": "assistant",
                    "status": "completed",
                    "content": [{"type": "output_text", "text": "Ada", "annotations": []}]
                }}),
                json!({"type": "response.completed", "response": {
                    "id": "resp_1", "model": "model", "output": [], "status": "completed"
                }}),
            ],
            false,
        ),
    }
}

/// Sends a text request over `wire` to the server at `address`, retried
/// under `policy`, through the backend of that protocol.
async fn generate(
    wire: WireProtocol,
    address: &str,
    policy: RetryPolicy,
) -> Result<GeneratedResponse, ModelError> {
    let spec = ProviderSpec::new("custom", wire, format!("http://{address}/v1")).with_retry(policy);
    let request = model::ModelRequest::text_chat(
        "custom/model",
        vec![model::ModelMessage::User("Name someone".to_string())],
        Vec::new(),
    );
    let (model, headers) = ("model".to_string(), HeaderMap::new());

    match wire {
        WireProtocol::AnthropicMessages => {
            AnthropicBackend::new(&spec, model, headers, transport(), None, None)
                .generate(&request)
                .await
        }
        WireProtocol::ChatCompletions => {
            ChatCompletionBackend::new(&spec, model, headers, transport(), None, None)
                .generate(&request)
                .await
        }
        WireProtocol::Responses => {
            ResponsesBackend::new(&spec, model, headers, transport(), None, None)
                .generate(&request)
                .await
        }
    }
}

/// Returns the delivery `metadata` records.
fn delivery(metadata: &model::CompletionMetadata) -> Delivery {
    (
        metadata.attempts(),
        metadata.retry_wait(),
        metadata.time_to_first_output(),
    )
}

/// Returns the delivery in the metadata of an answered request.
fn answered(generated: Result<GeneratedResponse, ModelError>) -> Delivery {
    let generated = generated.expect("the request should be answered");
    let (GeneratedResponse::Failed { metadata, .. }
    | GeneratedResponse::Output { metadata, .. }
    | GeneratedResponse::ToolCall { metadata, .. }
    | GeneratedResponse::ToolCalls { metadata, .. }
    | GeneratedResponse::Truncated { metadata, .. }) = &generated;

    delivery(metadata)
}

/// Waits for `server` to have answered every scripted connection.
fn finish(server: JoinHandle<std::io::Result<()>>) {
    server
        .join()
        .expect("server should not panic")
        .expect("server should answer every connection");
}

#[tokio::test]
async fn a_first_attempt_measures_the_start_of_its_output_and_no_retry() {
    for wire in [
        WireProtocol::AnthropicMessages,
        WireProtocol::ChatCompletions,
        WireProtocol::Responses,
    ] {
        // Arrange
        let (address, server) = serve(vec![answer(wire)]);

        // Act
        let generated = generate(wire, &address, RetryPolicy::default()).await;
        finish(server);

        // Assert
        assert_eq!(
            answered(generated),
            (Some(1), Some(Duration::ZERO), Some(TICK)),
            "{wire:?}"
        );
    }
}

#[tokio::test]
async fn a_request_sent_again_after_a_connection_failure_counts_both_attempts() {
    for wire in [WireProtocol::ChatCompletions, WireProtocol::Responses] {
        // Arrange
        let (address, server) = serve(vec![Reply::Dropped, answer(wire)]);

        // Act
        let generated = generate(wire, &address, RetryPolicy::default()).await;
        finish(server);

        // Assert: the first output is measured from the second attempt.
        assert_eq!(
            answered(generated),
            (Some(2), Some(FIRST_BACKOFF), Some(TICK)),
            "{wire:?}"
        );
    }
}

#[tokio::test]
async fn a_rate_limit_waited_out_counts_its_attempt_and_its_wait() {
    // Arrange
    let wire = WireProtocol::AnthropicMessages;
    let limited = Reply::json(429, "Retry-After: 2\r\n", &json!({"type": "error"}));
    let (address, server) = serve(vec![limited, Reply::Dropped, answer(wire)]);

    // Act
    let generated = generate(wire, &address, RetryPolicy::default()).await;
    finish(server);

    // Assert: the reset the limit reported plus its jittered margin, then
    // the backoff of the connection retry.
    let reset_wait = Duration::from_secs(2) + FIRST_BACKOFF;
    assert_eq!(
        answered(generated),
        (Some(3), Some(reset_wait + FIRST_BACKOFF), Some(TICK))
    );
}

#[tokio::test]
async fn a_response_that_does_not_stream_reports_no_first_output() {
    // Arrange
    let whole = Reply::json(
        200,
        "",
        &json!({"id": "chat_1", "model": "model", "choices": [{"index": 0,
            "message": {"role": "assistant", "content": "Ada"}, "finish_reason": "stop"}]}),
    );
    let (address, server) = serve(vec![whole]);

    // Act
    let generated = generate(
        WireProtocol::ChatCompletions,
        &address,
        RetryPolicy::default(),
    )
    .await;
    finish(server);

    // Assert
    assert_eq!(answered(generated), (Some(1), Some(Duration::ZERO), None));
}

#[tokio::test]
async fn a_failure_records_its_delivery_only_beside_a_response_it_was_charged_for() {
    // Arrange: a provider that fails each stream after reporting its usage,
    // and one that never answers.
    let failed = || {
        Reply::stream(
            &[
                json!({"choices": [], "usage": {"prompt_tokens": 7, "completion_tokens": 0,
                    "total_tokens": 7}}),
                json!({"choices": [], "error": {"code": 504, "message": "Timed out"}}),
            ],
            true,
        )
    };
    let (failing, failing_server) = serve(vec![failed(), failed()]);
    let (silent, silent_server) = serve(vec![Reply::Dropped, Reply::Dropped, Reply::Dropped]);
    let wire = WireProtocol::ChatCompletions;

    // Act
    let charged = generate(wire, &failing, RetryPolicy::default().with_max_attempts(2)).await;
    let unanswered = generate(wire, &silent, RetryPolicy::default()).await;
    finish(failing_server);
    finish(silent_server);

    // Assert
    let charged = charged.err().expect("a stream that keeps failing fails");
    assert_eq!(
        charged.metadata().map(delivery),
        Some((Some(2), Some(FIRST_BACKOFF), None))
    );
    let unanswered = unanswered.err().expect("a silent provider fails");
    assert!(unanswered.metadata().is_none(), "{unanswered:?}");
}
