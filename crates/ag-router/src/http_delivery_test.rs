//! Tests of how a request's delivery is measured for every wire protocol:
//! its attempts, the waits between them, and the time until the attempt
//! that answered started its streamed output, on a clock that advances at
//! each reading by ever longer steps, so a measured time tells which
//! readings it lies between, and retries that never sleep.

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

/// Unit of the fixture clock, whose reading `n` of a request, counted from
/// zero, is `n * n` units: a first attempt, read when it is sent and when
/// its output starts, measures one unit, and a later attempt more.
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

/// Returns the time of the next reading on this thread: the square of its
/// position, in [`TICK`]s.
fn ticking() -> Instant {
    let readings = READINGS.replace(READINGS.get() + 1);

    *EPOCH + TICK * readings * readings
}

/// Returns the time between readings `sent` and `started` of one request:
/// what an attempt sent at the one measures when its output starts at the
/// other.
fn between(sent: u32, started: u32) -> Duration {
    TICK * (started * started - sent * sent)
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

/// Returns a whole streamed response in `wire`'s events that announces and
/// ends a response without any output.
fn empty_answer(wire: WireProtocol) -> Reply {
    match wire {
        WireProtocol::AnthropicMessages => Reply::stream(
            &[
                json!({"type": "message_start", "message": {
                    "id": "msg_1", "type": "message", "role": "assistant", "model": "model",
                    "content": [], "stop_reason": null,
                    "usage": {"input_tokens": 1, "output_tokens": 0}
                }}),
                json!({"type": "ping"}),
                json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                    "usage": {"output_tokens": 0}}),
                json!({"type": "message_stop"}),
            ],
            false,
        ),
        WireProtocol::ChatCompletions => Reply::stream(
            &[
                json!({"id": "chat_1", "model": "model",
                    "choices": [{"index": 0, "delta": {"role": "assistant", "content": ""}}]}),
                json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
            ],
            true,
        ),
        WireProtocol::Responses => Reply::stream(
            &[
                json!({"type": "response.created",
                    "response": {"id": "resp_1", "status": "in_progress"}}),
                json!({"type": "response.in_progress",
                    "response": {"id": "resp_1", "status": "in_progress"}}),
                json!({"type": "response.completed", "response": {
                    "id": "resp_1", "model": "model", "output": [], "status": "completed"
                }}),
            ],
            false,
        ),
    }
}

/// Sends a text request over `wire` to the server at `address`, retried
/// under `policy`, through the backend of that protocol, on a clock read
/// from its first reading.
async fn generate(
    wire: WireProtocol,
    address: &str,
    policy: RetryPolicy,
) -> Result<GeneratedResponse, ModelError> {
    READINGS.set(0);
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

/// Returns the delivery in the metadata of the response to an answered
/// request, also when that response was unusable.
fn answered(generated: Result<GeneratedResponse, ModelError>) -> Delivery {
    let generated = generated.expect("the request should be answered");
    let (GeneratedResponse::Failed { metadata, .. }
    | GeneratedResponse::Output { metadata, .. }
    | GeneratedResponse::ToolCall { metadata, .. }
    | GeneratedResponse::ToolCalls { metadata, .. }
    | GeneratedResponse::Truncated { metadata, .. }) = &generated;

    delivery(metadata)
}

/// Returns the attempts and the wait between them a failed request reports.
fn failed(
    generated: Result<GeneratedResponse, ModelError>,
) -> (ModelError, Option<u32>, Option<Duration>) {
    let error = generated.err().expect("the request should fail");
    let (attempts, retry_wait) = (error.attempts(), error.retry_wait());

    (error, attempts, retry_wait)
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

        // Assert: the clock was read when the request was sent and once
        // more, when its output started.
        assert_eq!(
            answered(generated),
            (Some(1), Some(Duration::ZERO), Some(between(0, 1))),
            "{wire:?}"
        );
        assert_eq!(READINGS.get(), 2, "{wire:?}");
    }
}

#[tokio::test]
async fn a_stream_without_output_reports_no_first_output() {
    for wire in [
        WireProtocol::AnthropicMessages,
        WireProtocol::ChatCompletions,
        WireProtocol::Responses,
    ] {
        // Arrange
        let (address, server) = serve(vec![empty_answer(wire)]);

        // Act
        let generated = generate(wire, &address, RetryPolicy::default()).await;
        finish(server);

        // Assert: the events announcing and ending a response start none.
        assert_eq!(
            answered(generated),
            (Some(1), Some(Duration::ZERO), None),
            "{wire:?}"
        );
        assert_eq!(READINGS.get(), 1, "{wire:?}");
    }
}

#[tokio::test]
async fn a_response_discarded_after_its_output_started_leaves_the_measure_to_the_next() {
    // Arrange: a stream its provider fails after a content block started,
    // then a whole answer.
    let wire = WireProtocol::AnthropicMessages;
    let overloaded = Reply::stream(
        &[
            json!({"type": "message_start", "message": {
                "id": "msg_0", "type": "message", "role": "assistant", "model": "model",
                "content": [], "stop_reason": null,
                "usage": {"input_tokens": 1, "output_tokens": 1}
            }}),
            json!({"type": "content_block_start", "index": 0,
                "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "text_delta", "text": "Ad"}}),
            json!({"type": "error",
                "error": {"type": "overloaded_error", "message": "Overloaded"}}),
        ],
        false,
    );
    let (address, server) = serve(vec![overloaded, answer(wire)]);

    // Act
    let generated = generate(wire, &address, RetryPolicy::default()).await;
    finish(server);

    // Assert: the discarded response's output started at the second
    // reading; the answer's is measured from the third to the fourth.
    assert_eq!(
        answered(generated),
        (Some(2), Some(FIRST_BACKOFF), Some(between(2, 3)))
    );
    assert_eq!(READINGS.get(), 4);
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
            (Some(2), Some(FIRST_BACKOFF), Some(between(1, 2))),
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
        (
            Some(3),
            Some(reset_wait + FIRST_BACKOFF),
            Some(between(2, 3))
        )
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
async fn a_request_that_fails_reports_its_attempts_and_gains_no_response_metadata() {
    // Arrange: a provider that fails each stream after reporting its usage,
    // one that never answers, and one that rejects the request.
    let failing_stream = || {
        Reply::stream(
            &[
                json!({"choices": [], "usage": {"prompt_tokens": 7, "completion_tokens": 0,
                    "total_tokens": 7}}),
                json!({"choices": [], "error": {"code": 504, "message": "Timed out"}}),
            ],
            true,
        )
    };
    let (failing, failing_server) = serve(vec![failing_stream(), failing_stream()]);
    let (silent, silent_server) = serve(vec![Reply::Dropped, Reply::Dropped, Reply::Dropped]);
    let rejection = Reply::json(400, "", &json!({"error": {"message": "Bad request"}}));
    let (rejecting, rejecting_server) = serve(vec![rejection]);
    let wire = WireProtocol::ChatCompletions;

    // Act
    let charged = generate(wire, &failing, RetryPolicy::default().with_max_attempts(2)).await;
    let unanswered = generate(wire, &silent, RetryPolicy::default()).await;
    let rejected = generate(wire, &rejecting, RetryPolicy::default()).await;
    finish(failing_server);
    finish(silent_server);
    finish(rejecting_server);

    // Assert: the failed response a request was charged for carries the
    // figures in its metadata too; a failure without a response has none,
    // so it is not read as a response that reported no usage.
    let (charged, attempts, retry_wait) = failed(charged);
    assert_eq!((attempts, retry_wait), (Some(2), Some(FIRST_BACKOFF)));
    assert_eq!(
        charged.metadata().map(delivery),
        Some((Some(2), Some(FIRST_BACKOFF), None))
    );
    let (unanswered, attempts, retry_wait) = failed(unanswered);
    assert_eq!((attempts, retry_wait), (Some(3), Some(FIRST_BACKOFF * 2)));
    assert!(unanswered.metadata().is_none(), "{unanswered:?}");
    let (rejected, attempts, retry_wait) = failed(rejected);
    assert_eq!((attempts, retry_wait), (Some(1), Some(Duration::ZERO)));
    assert_eq!(rejected.http_status(), Some(400));
    assert!(rejected.metadata().is_none(), "{rejected:?}");
}
