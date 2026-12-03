//! Public retry contract of built-in clients: each retry a provider's
//! `RetryPolicy` sends streams as a `Retrying` event before the run
//! completes, cancelling a run during a retry's wait stops it, and a
//! response its provider failed while streaming is discarded before its
//! request is sent again.

use std::error::Error;
use std::fmt::Write as _;
use std::future::poll_fn;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use ag_harness::event::Item;
use ag_harness::model::ModelClient;
use ag_harness::provider::{Jitter, ProviderSpec, RetryPolicy, WireProtocol};
use ag_harness::{
    ErrorKind, EventStream, Harness, OutputMode, OutputSchema, RunEvent, RunEventKind, RunOutcome,
    RunOutput, RunRequest,
};
use futures_core::Stream;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::time::timeout;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::context_budget_fixture::unbounded_context_budget;

/// Bounds waits that would hang if a run never resolved.
const HANG: Duration = Duration::from_secs(30);

/// Returns a harness whose model is served at `base_url` under `retry`.
fn harness(base_url: String, retry: RetryPolicy) -> Result<Harness, Box<dyn Error>> {
    let spec = ProviderSpec::new("gateway", WireProtocol::ChatCompletions, base_url)
        .for_model("gateway-model")
        .with_retry(retry);

    Ok(Harness::builder()
        .model(Arc::new(ModelClient::from_spec(spec)?))
        .context_budget(unbounded_context_budget())
        .build()?)
}

fn request() -> Result<RunRequest, Box<dyn Error>> {
    Ok(
        RunRequest::new("Find the name").output(OutputSchema::new(json!({
            "type": "object",
            "properties": {"name": {"type": "string"}},
            "required": ["name"]
        }))?),
    )
}

/// Waits for the next event through the `Stream` implementation.
async fn next_event(stream: &mut EventStream) -> Option<RunEvent> {
    poll_fn(|context| Pin::new(&mut *stream).poll_next(context)).await
}

async fn drain(mut stream: EventStream) -> Vec<RunEvent> {
    let mut events = Vec::new();
    while let Some(event) = next_event(&mut stream).await {
        events.push(event);
    }

    events
}

/// Returns the `(attempt, kind, after)` of each `Retrying` event.
fn retries(events: &[RunEvent]) -> Vec<(u32, ErrorKind, Duration)> {
    events
        .iter()
        .filter_map(|event| match &event.kind {
            RunEventKind::Retrying {
                after,
                attempt,
                kind,
                ..
            } => Some((*attempt, *kind, *after)),
            _ => None,
        })
        .collect()
}

/// Returns the failure kind of a settled outcome.
fn failure(outcome: RunOutcome) -> Option<ErrorKind> {
    outcome.result.err().map(|error| error.kind())
}

#[tokio::test]
async fn streams_each_retry_before_the_run_completes() -> Result<(), Box<dyn Error>> {
    // Arrange
    let server = MockServer::start().await;
    for status in [429, 529] {
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(status))
            .up_to_n_times(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{"finish_reason": "stop", "message": {"content": "{\"name\":\"Ada\"}"}}]
        })))
        .mount(&server)
        .await;
    let retry = RetryPolicy::default()
        .with_base_delay(Duration::from_millis(1))
        .with_jitter(Jitter::None);
    let harness = harness(format!("{}/v1", server.uri()), retry)?;

    // Act
    let (stream, handle) = harness.run(request()?).into_parts();
    let (events, outcome) = timeout(HANG, async {
        tokio::join!(drain(stream), handle.outcome())
    })
    .await?;

    // Assert
    assert!(outcome.result.is_ok(), "{:?}", outcome.result);
    // A rate limit and an overload back off on separate budgets, so each
    // waits its first backoff.
    assert_eq!(
        retries(&events),
        [
            (1, ErrorKind::RateLimited, Duration::from_millis(1)),
            (2, ErrorKind::Overloaded, Duration::from_millis(1)),
        ]
    );
    let last_retrying = events
        .iter()
        .rposition(|event| matches!(event.kind, RunEventKind::Retrying { .. }))
        .ok_or("a retry is streamed")?;
    let requested = events
        .iter()
        .position(|event| matches!(event.kind, RunEventKind::ModelRequestCompleted { .. }))
        .ok_or("the request completes")?;
    assert!(
        last_retrying < requested,
        "every retry precedes the request's completion"
    );
    assert!(matches!(
        events.last().map(|event| &event.kind),
        Some(RunEventKind::Completed(summary)) if summary.error.is_none()
    ));

    Ok(())
}

#[tokio::test]
async fn streams_connection_retries_before_the_failed_completion() -> Result<(), Box<dyn Error>> {
    // Arrange
    // Holding the listener stops concurrent tests' servers from taking its
    // port; it closes each connection before answering.
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let closing = listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((connection, _)) = listener.accept().await {
            drop(connection);
        }
    });
    let retry = RetryPolicy::default()
        .with_base_delay(Duration::from_millis(1))
        .with_jitter(Jitter::None);
    let harness = harness(format!("http://{closing}/v1"), retry)?;

    // Act
    let (stream, handle) = harness.run(request()?).into_parts();
    let (events, outcome) = timeout(HANG, async {
        tokio::join!(drain(stream), handle.outcome())
    })
    .await?;

    // Assert
    assert_eq!(failure(outcome), Some(ErrorKind::Transport));
    assert_eq!(
        retries(&events),
        [
            (1, ErrorKind::Transport, Duration::from_millis(1)),
            (2, ErrorKind::Transport, Duration::from_millis(1)),
        ]
    );
    assert!(matches!(
        events.last().map(|event| &event.kind),
        Some(RunEventKind::Completed(summary))
            if summary.error.as_ref().map(|error| error.kind) == Some(ErrorKind::Transport)
    ));

    Ok(())
}

#[tokio::test]
async fn cancelling_during_a_retry_wait_stops_the_run() -> Result<(), Box<dyn Error>> {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(429))
        .mount(&server)
        .await;
    let retry = RetryPolicy::default()
        .with_base_delay(Duration::from_hours(1))
        .with_max_backoff(Duration::from_hours(1))
        .with_max_rate_limit_backoff_wait(Duration::from_hours(1))
        .with_max_rate_limit_wait(Duration::from_hours(1))
        .with_jitter(Jitter::None);
    let harness = harness(format!("{}/v1", server.uri()), retry)?;
    let (mut stream, handle) = harness.run(request()?).into_parts();
    let cancel = handle.cancel_token();
    let outcome = tokio::spawn(handle.outcome());

    // Act
    let retrying = timeout(HANG, async {
        while let Some(event) = next_event(&mut stream).await {
            if matches!(event.kind, RunEventKind::Retrying { .. }) {
                return Some(event);
            }
        }

        None
    })
    .await?
    .ok_or("the run streams its retry")?;
    cancel.cancel();
    let outcome = timeout(HANG, outcome).await??;

    // Assert
    assert_eq!(
        retries(&[retrying]),
        [(1, ErrorKind::RateLimited, Duration::from_hours(1))]
    );
    assert_eq!(failure(outcome), Some(ErrorKind::Cancelled));
    let requests = server.received_requests().await.ok_or("recording on")?;
    assert_eq!(requests.len(), 1, "a cancelled retry must not be sent");

    Ok(())
}

/// Mounts the next streamed answer of `server`: `chunks` and `[DONE]`, sent
/// once.
async fn mount_stream(server: &MockServer, chunks: &[Value]) {
    let mut body = String::new();
    for chunk in chunks {
        let _ = write!(body, "data: {chunk}\n\n");
    }
    body.push_str("data: [DONE]\n\n");
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
        .up_to_n_times(1)
        .mount(server)
        .await;
}

/// Returns one streamed chunk carrying `delta`.
fn chunk(delta: &Value) -> Value {
    json!({"choices": [{"index": 0, "delta": delta}]})
}

/// Returns the chunk finishing a response for `finish_reason` and reporting
/// `prompt_tokens` of usage.
fn finished(finish_reason: &str, prompt_tokens: u64) -> Value {
    json!({
        "choices": [{"index": 0, "delta": {}, "finish_reason": finish_reason}],
        "usage": {"prompt_tokens": prompt_tokens, "completion_tokens": 5,
            "total_tokens": prompt_tokens + 5}
    })
}

/// Returns the chunk streaming a whole or partial `lookup` call `id`.
fn call(id: &str, arguments: &str) -> Value {
    chunk(
        &json!({"tool_calls": [{"index": 0, "id": id, "type": "function",
        "function": {"name": "lookup", "arguments": arguments}}]}),
    )
}

/// Runs a text turn whose first response streams reasoning, text, and the
/// start of a call and then fails inside the stream with a `504` error,
/// whose retried response calls a tool, and whose last response answers.
/// Returns the run's events, its outcome, and the body of each request.
async fn run_failed_while_streaming()
-> Result<(Vec<RunEvent>, RunOutcome, Vec<String>), Box<dyn Error>> {
    let server = MockServer::start().await;
    let failed = [
        chunk(&json!({"reasoning_content": "Partial thought"})),
        chunk(&json!({"content": "Half an"})),
        call("call_discarded", "{\"q\":"),
        json!({"choices": [], "error": {"code": 504, "message": "Upstream idle timeout exceeded"}}),
        finished("error", 30),
    ];
    mount_stream(&server, &failed).await;
    mount_stream(
        &server,
        &[
            call("call_kept", "{\"q\":\"a\"}"),
            finished("tool_calls", 40),
        ],
    )
    .await;
    mount_stream(
        &server,
        &[chunk(&json!({"content": "Ada"})), finished("stop", 50)],
    )
    .await;
    let retry = RetryPolicy::default()
        .with_base_delay(Duration::from_millis(1))
        .with_jitter(Jitter::None);
    let harness = harness(format!("{}/v1", server.uri()), retry)?;
    let request = RunRequest::new("Who?").output(OutputMode::Text);
    let (stream, handle) = harness.run(request).into_parts();
    let (events, outcome) = timeout(HANG, async {
        tokio::join!(drain(stream), handle.outcome())
    })
    .await?;
    let requests = server.received_requests().await.ok_or("recording on")?;
    let bodies = requests
        .iter()
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .collect();

    Ok((events, outcome, bodies))
}

#[tokio::test]
async fn discards_the_items_of_a_response_its_provider_failed_while_streaming()
-> Result<(), Box<dyn Error>> {
    // Arrange / Act
    let (events, outcome, _) = run_failed_while_streaming().await?;

    // Assert
    let output = RunOutput::Text("Ada".to_string());
    assert_eq!(outcome.result.as_ref().ok(), Some(&output));
    assert_eq!(
        retries(&events),
        [(1, ErrorKind::Overloaded, Duration::from_millis(1))]
    );
    // Only the retried response's call ran.
    let requested: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.kind {
            RunEventKind::ToolCallRequested { call_id, .. } => Some(call_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(requested, ["call_kept"]);
    // The discarded response's text items close before the retry is
    // reported, and the retried response opens its own items.
    let retrying = events
        .iter()
        .position(|event| matches!(event.kind, RunEventKind::Retrying { .. }))
        .ok_or("the retry is streamed")?;
    let closed: Vec<_> = events[..retrying]
        .iter()
        .filter_map(|event| match &event.kind {
            RunEventKind::ItemCompleted { id, item, .. } => Some((id.get(), item.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        closed,
        [
            (
                0,
                Item::Reasoning {
                    text: "Partial thought".to_string()
                }
            ),
            (
                1,
                Item::Message {
                    text: "Half an".to_string()
                }
            ),
        ]
    );
    let reopened: Vec<_> = events[retrying..]
        .iter()
        .filter_map(|event| match &event.kind {
            RunEventKind::ItemStarted { id, .. } => Some(id.get()),
            _ => None,
        })
        .collect();
    assert!(
        reopened.iter().all(|id| *id > 2),
        "the retried response reused a discarded item: {reopened:?}"
    );

    Ok(())
}

#[tokio::test]
async fn keeps_the_usage_but_not_the_content_of_a_response_that_failed_while_streaming()
-> Result<(), Box<dyn Error>> {
    // Arrange / Act
    let (events, outcome, requests) = run_failed_while_streaming().await?;

    // Assert
    // The failed response's usage is charged with the request that was
    // sent again.
    let usage: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.kind {
            RunEventKind::ModelRequestCompleted { usage, .. } => Some(usage.input),
            _ => None,
        })
        .collect();
    assert_eq!(usage, [70, 50]);
    assert_eq!(outcome.usage.input, 120);
    assert_eq!(outcome.usage.unreported_requests, 0);
    // History holds only the retried response: the request is sent again
    // unchanged, and the request after it replays the kept call alone.
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0], requests[1]);
    let replayed = &requests[2];
    assert!(replayed.contains("call_kept"), "{replayed}");
    assert!(!replayed.contains("call_discarded"), "{replayed}");
    assert!(!replayed.contains("Half an"), "{replayed}");
    assert!(!replayed.contains("Partial thought"), "{replayed}");

    Ok(())
}
