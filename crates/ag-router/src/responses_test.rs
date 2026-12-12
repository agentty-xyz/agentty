//! Responses API event-stream parsing, bounds, and reasoning replay tests.

use std::sync::Arc;
use std::time::Duration;

use reqwest::header::HeaderMap;
use serde_json::json;

use super::{EventStream, ResponsesBackend, replayed_reasoning};
use crate::http::test_support::{is_stalled, stream_events};
use crate::http::{HttpTransport, RetryCount, SUCCESS_BODY_LIMIT_BYTES, TransportError};
use crate::model::{ModelMessage, ModelRequest};
use crate::provider_spec::{ProviderSpec, WireProtocol};
use crate::reasoning::{ReasoningView, reasoning_view};
use crate::stream::ResponseDelta;
use crate::tool::ToolCall;

#[test]
fn sends_a_call_identifier_over_the_limit_within_it_in_its_call_and_result() {
    // Arrange
    let long = "x".repeat(100);
    let call = |id: &str| {
        ToolCall::from_json(id.to_string(), "read", "{}", None).expect("the call should decode")
    };
    let result = |id: &str| ModelMessage::ToolResult {
        call_id: id.to_string(),
        content: "ok".to_string(),
        name: "read".to_string(),
    };
    let messages = vec![
        ModelMessage::AssistantToolCalls(vec![call(&long), call("read:0")]),
        result(&long),
        result("read:0"),
    ];
    let request = ModelRequest::text_chat("openai/gpt", messages, Vec::new());

    // Act
    let input = serde_json::to_value(ResponsesBackend::input(&request))
        .expect("the input should serialize");
    let again = serde_json::to_value(ResponsesBackend::input(&request))
        .expect("the input should serialize");

    // Assert
    let ids: Vec<&str> = input
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["call_id"].as_str())
        .collect();
    assert_eq!(ids.len(), 4);
    assert!(ids[0].len() <= 64, "{ids:?}");
    assert_eq!(ids[0], ids[2]);
    assert_eq!(ids[1], "read:0");
    assert_eq!(ids[3], "read:0");
    assert_eq!(input, again);
}

#[test]
fn sends_a_header_safe_cache_key_as_the_session_id_where_the_spec_asks() {
    // Arrange
    let http = Arc::new(
        HttpTransport::with_builder(reqwest::Client::builder(), Duration::from_secs(1))
            .expect("HTTP client builds"),
    );
    let base_url = "https://api.example.com/v1";
    let plan =
        ProviderSpec::new("plan", WireProtocol::Responses, base_url).with_session_id_header();
    let api = ProviderSpec::new("api", WireProtocol::Responses, base_url);
    let cases = [
        (&plan, Some("ag-session-1"), Some("ag-session-1")),
        // A key that cannot be a header value still travels in the body.
        (&plan, Some("session\nkey"), None),
        (&plan, None, None),
        (&api, Some("ag-session-1"), None),
    ];

    for (spec, key, expected) in cases {
        let backend = ResponsesBackend::new(
            spec,
            "gpt-6-luna".to_string(),
            HeaderMap::new(),
            Arc::clone(&http),
            None,
            None,
        );

        // Act
        let headers = backend.request_headers(key);

        // Assert
        let session_id = headers
            .get("session-id")
            .and_then(|value| value.to_str().ok());
        // A failure prints no key, which code scanning reads as a secret.
        let sent_as_expected = session_id == expected;
        assert!(sent_as_expected);
    }
}

#[test]
fn reads_events_split_across_chunks_and_lines() {
    // Arrange
    let mut events = EventStream::default();
    let item =
        json!({"type": "response.output_item.done", "item": {"type": "reasoning", "id": "rs_1"}});
    let stream = format!(
        ": keep-alive\r\nevent: response.output_item.done\r\ndata: {item}\r\n\r\ndata: \
         {{\"type\":\"response.completed\",\r\ndata: \
         \"response\":{{\"status\":\"completed\"}}}}\r\n\r\n"
    );
    let (head, tail) = stream.split_at(stream.len() / 2);

    // Act
    let partial = events
        .push(head.as_bytes())
        .expect("first half should read");
    let response = events
        .push(tail.as_bytes())
        .expect("second half should read")
        .expect("the terminal event should end the stream");

    // Assert
    assert!(partial.is_none());
    assert_eq!(response.status.as_deref(), Some("completed"));
    assert_eq!(
        response.output,
        Some(vec![json!({"type": "reasoning", "id": "rs_1"})])
    );
}

#[test]
fn finishes_with_an_unterminated_last_event() {
    // Arrange
    let mut events = EventStream::default();
    events
        .push(b"data: [DONE]\n\ndata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}")
        .expect("events should read");

    // Act
    let response = events
        .finish()
        .expect("the buffered terminal event should end the stream");

    // Assert
    assert_eq!(response.status.as_deref(), Some("completed"));
    assert_eq!(response.output, None);
}

#[test]
fn finishes_with_a_terminal_event_missing_its_blank_line() {
    // Arrange
    let mut events = EventStream::default();
    events
        .push(b"data: {\"type\":\"response.failed\"}\n")
        .expect("events should read");

    // Act
    let response = events
        .finish()
        .expect("the pending event should be dispatched");

    // Assert
    assert_eq!(response.status, None);
}

#[test]
fn reports_streams_that_close_early_or_carry_invalid_events() {
    // Arrange
    let mut invalid = EventStream::default();
    let mut closed = EventStream::default();

    // Act
    let invalid = invalid.push(b"data: {not json}\n\n");
    let closed = closed.finish();

    // Assert
    assert!(matches!(invalid, Err(TransportError::InvalidResponse(_))));
    assert!(matches!(closed, Err(TransportError::Transport(_))));
}

#[test]
fn stops_output_text_that_repeats_itself_but_not_reasoning() {
    // Arrange
    let filler = r"\n.\n".repeat(1_000);
    let event = |kind: &str| format!("data: {}\n\n", json!({"type": kind, "delta": filler}));
    let mut events = EventStream::default();

    // Act
    let thought = events.push(event("response.reasoning_summary_text.delta").as_bytes());
    let answered = events.push(event("response.output_text.delta").as_bytes());

    // Assert
    assert!(matches!(thought, Ok(None)));
    assert!(matches!(answered, Err(TransportError::RepetitiveOutput)));
}

#[test]
fn bounds_one_event_and_one_line() {
    // Arrange
    let oversized = vec![b'x'; SUCCESS_BODY_LIMIT_BYTES + 1];
    let mut data = format!("data: {}\n", "x".repeat(SUCCESS_BODY_LIMIT_BYTES)).into_bytes();
    data.extend_from_slice(b"data: x\n");

    // Act
    let line = EventStream::default().push(&oversized);
    let event = EventStream::default().push(&data);

    // Assert
    assert!(matches!(line, Err(TransportError::ResponseBodyTooLarge)));
    assert!(matches!(event, Err(TransportError::ResponseBodyTooLarge)));
}

#[test]
fn bounds_the_completed_items_kept_across_events() {
    // Arrange
    let mut events = EventStream::default();
    let text = "x".repeat(SUCCESS_BODY_LIMIT_BYTES / 3);
    let item = json!({
        "type": "response.output_item.done",
        "item": {"type": "message", "content": [{"type": "output_text", "text": text}]}
    });
    let event = format!("data: {item}\n\n");

    // Act
    let kept = (0..3)
        .map(|_| events.push(event.as_bytes()))
        .collect::<Vec<_>>();

    // Assert
    assert!(matches!(kept[0], Ok(None)));
    assert!(matches!(kept[1], Ok(None)));
    assert!(matches!(kept[2], Err(TransportError::ResponseBodyTooLarge)));
}

#[test]
fn keeps_deltas_numbering_calls_and_separating_summary_parts_when_observed() {
    // Arrange
    let events = [
        json!({"type": "response.reasoning_summary_part.added", "summary_index": 0}),
        json!({"type": "response.reasoning_summary_text.delta", "delta": "First."}),
        json!({"type": "response.reasoning_summary_part.added", "summary_index": 1}),
        json!({"type": "response.reasoning_summary_text.delta", "delta": "Second."}),
        json!({"type": "response.output_item.added", "item": {"type": "message"}}),
        json!({"type": "response.function_call_arguments.delta", "delta": "{}"}),
        json!({"type": "response.output_text.delta", "delta": ""}),
    ];
    let stream = events.iter().fold(String::new(), |stream, event| {
        format!("{stream}data: {event}\n\n")
    });
    let mut observed = EventStream::new(true);
    let mut unobserved = EventStream::new(false);

    // Act
    observed
        .push(stream.as_bytes())
        .expect("the events should read");
    unobserved
        .push(stream.as_bytes())
        .expect("the events should read");

    // Assert
    let reasoning = |text: &str| ResponseDelta::Reasoning(text.to_string());
    assert_eq!(
        observed.deltas,
        [
            reasoning("First."),
            reasoning("\n\n"),
            reasoning("Second."),
            // A call without an output index is numbered on its first delta.
            ResponseDelta::ToolArguments {
                arguments: "{}".to_string(),
                index: 0,
            },
        ]
    );
    assert_eq!(unobserved.deltas, []);
}

#[test]
fn replays_only_nonempty_arrays_of_reasoning_items() {
    // Arrange
    let reasoning = json!([{"type": "reasoning", "id": "rs_1", "encrypted_content": "gAAAA"}]);
    let mixed = json!([{"type": "reasoning"}, {"type": "message"}]);

    // Act / Assert
    assert_eq!(replayed_reasoning(Some(&reasoning.to_string())).len(), 1);
    assert!(replayed_reasoning(Some("[]")).is_empty());
    assert!(replayed_reasoning(Some(&mixed.to_string())).is_empty());
    assert!(replayed_reasoning(Some("plain reasoning text")).is_empty());
    assert!(replayed_reasoning(None).is_empty());
}

#[test]
fn reasoning_view_reads_summaries_of_exactly_the_replayed_items() {
    // Arrange
    let summarized = json!([
        {"type": "reasoning", "encrypted_content": "gAAAA", "summary": [
            {"type": "summary_text", "text": "Check a.txt."},
            {"type": "summary_text", "text": "  "}
        ]},
        {"type": "reasoning", "summary": [{"type": "summary_text", "text": "Then b.txt."}]}
    ])
    .to_string();
    let encrypted =
        json!([{"type": "reasoning", "encrypted_content": "gAAAA", "summary": []}]).to_string();
    let mixed = json!([{"type": "reasoning"}, {"type": "message"}]).to_string();

    // Act / Assert
    assert_eq!(
        reasoning_view(&summarized),
        ReasoningView::Summary("Check a.txt.\n\nThen b.txt.".to_string())
    );
    assert_eq!(reasoning_view(&encrypted), ReasoningView::Opaque);
    assert_eq!(reasoning_view(&mixed), ReasoningView::Text(&mixed));
    assert_eq!(reasoning_view("[]"), ReasoningView::Text("[]"));
    assert_eq!(reasoning_view("plain"), ReasoningView::Text("plain"));
}

/// Progress timeout of the streams the progress tests read.
const PROGRESS_TIMEOUT: Duration = Duration::from_millis(300);

/// Returns a backend reading streams through a transport that fails one
/// after [`PROGRESS_TIMEOUT`] without progress, and only after far longer
/// silence.
fn streaming_backend(spec: &ProviderSpec) -> ResponsesBackend<'_> {
    let http = HttpTransport::streaming(PROGRESS_TIMEOUT * 20, PROGRESS_TIMEOUT)
        .expect("HTTP client builds");

    ResponsesBackend::new(
        spec,
        "gpt-6-luna".to_string(),
        HeaderMap::new(),
        Arc::new(http),
        None,
        None,
    )
}

#[tokio::test]
async fn a_stream_of_only_keepalives_fails_once_its_progress_timeout_passes() {
    let spec = ProviderSpec::new("api", WireProtocol::Responses, "http://localhost");
    let keepalives = [
        ": ping\n\n".to_string(),
        format!("data: {}\n\n", json!({"type": "keepalive"})),
        format!("data: {}\n\n", json!({"type": "ping"})),
        format!(
            "data: {}\n\n",
            json!({"type": "response.output_text.delta", "delta": ""})
        ),
    ];
    for keepalive in keepalives {
        // Arrange
        let backend = streaming_backend(&spec);
        // Keepalives arrive well within the timeout, for twice its length.
        let frames = vec![keepalive.clone(); 12];
        let (mut response, server) =
            stream_events(&backend.http, frames, PROGRESS_TIMEOUT / 6).await;

        // Act
        let result = backend
            .read(
                &mut response,
                &mut EventStream::default(),
                &mut RetryCount::default(),
            )
            .await;
        drop(response);
        server.await.expect("stream server should finish");

        // Assert
        let error = result.err().expect("a stream of only keepalives must fail");
        assert!(
            is_stalled(&error),
            "{keepalive:?}: expected a stall, got {error}"
        );
    }
}

#[tokio::test]
async fn a_stream_whose_deltas_keep_coming_within_its_progress_timeout_is_read_to_its_end() {
    // Arrange
    let spec = ProviderSpec::new("api", WireProtocol::Responses, "http://localhost");
    let backend = streaming_backend(&spec);
    let delta = json!({"type": "response.output_text.delta", "delta": "a"});
    let completed = json!({"type": "response.completed", "response": {"status": "completed"}});
    // Deltas arrive within the progress timeout, for twice its length.
    let frames = std::iter::repeat_n(format!("data: {delta}\n\n"), 6)
        .chain([format!("data: {completed}\n\n")])
        .collect();
    let (mut response, server) = stream_events(&backend.http, frames, PROGRESS_TIMEOUT / 3).await;

    // Act
    let result = backend
        .read(
            &mut response,
            &mut EventStream::default(),
            &mut RetryCount::default(),
        )
        .await;
    drop(response);
    server.await.expect("stream server should finish");

    // Assert
    assert!(result.is_ok(), "a stream making progress must complete");
}

#[test]
fn every_event_but_a_keepalive_or_an_empty_decoded_delta_makes_progress() {
    // Arrange
    let cases = [
        (json!({"type": "ping"}), false),
        (json!({"type": "keepalive"}), false),
        (
            json!({"type": "response.output_text.delta", "delta": ""}),
            false,
        ),
        (
            json!({"type": "response.function_call_arguments.delta"}),
            false,
        ),
        (
            json!({"type": "response.output_text.delta", "delta": "a"}),
            true,
        ),
        (json!({"type": "response.in_progress"}), true),
        // A delta this reader does not decode makes progress whatever its
        // payload, even one it reads as no text.
        (
            json!({"type": "response.audio.delta", "delta": {"bytes": "AAAA"}}),
            true,
        ),
        (json!({"type": "response.future.delta"}), true),
    ];

    for (event, progresses) in cases {
        let mut events = EventStream::default();

        // Act
        events
            .push(format!("data: {event}\n\n").as_bytes())
            .expect("the event should read");

        // Assert
        assert_eq!(events.progress > 0, progresses, "{event}");
    }
}
