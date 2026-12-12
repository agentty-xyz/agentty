//! Chat Completions chunk stream accumulation tests.

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use crate::chat_completion::{ChatCompletionBackend, ChunkStream};
use crate::http::test_support::{is_stalled, stream_events};
use crate::http::{HttpTransport, RetryCount, SUCCESS_BODY_LIMIT_BYTES, TransportError};
use crate::provider_spec::{ProviderSpec, WireProtocol};
use crate::stream::{EventReader as _, ResponseDelta};

#[tokio::test]
async fn a_stream_of_only_empty_deltas_fails_once_its_progress_timeout_passes() {
    // Arrange
    let progress_timeout = Duration::from_millis(300);
    let spec = ProviderSpec::new("custom", WireProtocol::ChatCompletions, "http://localhost");
    let http = HttpTransport::streaming(progress_timeout * 20, progress_timeout)
        .expect("HTTP client builds");
    let backend = ChatCompletionBackend::new(
        &spec,
        "model".to_string(),
        reqwest::header::HeaderMap::new(),
        Arc::new(http),
        None,
        None,
    );
    let empty = json!({"id": "c1", "choices": [{"index": 0, "finish_reason": null,
        "delta": {"role": "assistant", "content": ""}}]});
    // Empty deltas arrive well within the progress timeout, for twice its
    // length.
    let frames = vec![format!("data: {empty}\n\n"); 12];
    let (mut response, server) = stream_events(&backend.http, frames, progress_timeout / 6).await;

    // Act
    let result = backend
        .read(
            &mut response,
            &mut ChunkStream::new(false),
            &mut RetryCount::default(),
        )
        .await;
    drop(response);
    server.await.expect("stream server should finish");

    // Assert
    let error = result.expect_err("a stream of only empty deltas must fail");
    assert!(is_stalled(&error), "expected a stall, got {error}");
}

#[test]
fn every_chunk_but_one_of_only_empty_or_role_only_choices_makes_progress() {
    // Arrange
    let cases = [
        (json!({"id": "c1"}), false),
        (json!({"choices": [], "usage": null}), false),
        (json!({"choices": null}), false),
        (json!({"choices": [null]}), false),
        (
            json!({"choices": [{"index": 0, "delta": null, "logprobs": null}]}),
            false,
        ),
        (
            json!({"choices": [{"index": 0, "delta": {"role": "assistant", "content": null}}]}),
            false,
        ),
        (
            json!({"choices": [{"index": 0, "delta": {"content": "a"}}]}),
            true,
        ),
        (
            json!({"choices": [{"index": 0, "finish_reason": "stop"}]}),
            true,
        ),
        (json!({"choices": [], "usage": {"prompt_tokens": 1}}), true),
        (json!({"error": {"message": "overloaded"}}), true),
        // Reasoning under a field or in a shape this reader does not know
        // still makes progress.
        (
            json!({"choices": [{"index": 0, "delta": {"reasoning_details": [{"text": "a"}]}}]}),
            true,
        ),
        (
            json!({"choices": [{"index": 0, "delta": {"reasoning": {"text": "a"}}}]}),
            true,
        ),
        (json!({"choices": [{"index": 0, "delta": "a"}]}), true),
        (
            json!({"choices": [{"index": 0, "seq": 1, "flag": true}]}),
            true,
        ),
        (json!({"choices": [7]}), true),
        (json!({"choices": "a"}), true),
    ];

    for (chunk, progresses) in cases {
        let mut chunks = ChunkStream::new(false);

        // Act
        // A chunk of a shape the reader cannot decode still counts.
        let _ = chunks.push(format!("data: {chunk}\n\n").as_bytes());

        // Assert
        assert_eq!(chunks.progress > 0, progresses, "{chunk}");
    }
}

#[test]
fn reads_a_trailing_chunk_and_keeps_only_the_first_choice() {
    // Arrange
    let mut chunks = ChunkStream::new(false);
    let other = json!({"choices": [{"index": 1, "delta": {"content": "other"}}]});
    let bare = json!({"choices": [{"index": 0, "finish_reason": null}]});
    let call = json!({"choices": [{"index": 0, "delta": {"content": "a",
        "tool_calls": [{"index": 4, "function": {"arguments": "{}"}}]}}]});
    let finished = json!({"choices": [{"index": 0, "finish_reason": "tool_calls"}]});
    let stream = format!("data: {other}\n\ndata: {bare}\n\ndata: {call}\n\ndata: {finished}");

    // Act
    let done = chunks.push(stream.as_bytes()).expect("chunks should read");
    chunks.close().expect("the trailing chunk should read");
    let completion = chunks.finish().expect("the trailing chunk should finish");

    // Assert
    assert!(!done);
    assert_eq!(completion.content.as_deref(), Some("a"));
    assert_eq!(completion.metadata.finish_reason(), "tool_calls");
    assert_eq!(completion.tool_calls.len(), 1);
    assert_eq!(completion.tool_calls[0].kind, "function");
    assert_eq!(completion.tool_calls[0].id, "");
    assert_eq!(
        completion.tool_calls[0].function,
        json!({"arguments": "{}"})
    );
}

#[test]
fn keeps_deltas_only_when_observed() {
    // Arrange
    let chunk = b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"a\"}}]}\n\n";
    let mut observed = ChunkStream::new(true);
    let mut unobserved = ChunkStream::new(false);

    // Act
    observed.push(chunk).expect("the chunk should read");
    unobserved.push(chunk).expect("the chunk should read");

    // Assert
    assert_eq!(observed.deltas, [ResponseDelta::Text("a".to_string())]);
    assert_eq!(unobserved.deltas, []);
}

/// Returns a chunk of the first choice carrying `calls` fragments.
fn calls(calls: &[serde_json::Value]) -> String {
    let chunk = json!({"choices": [{"index": 0, "delta": {"tool_calls": calls}}]});

    format!("data: {chunk}\n\n")
}

#[test]
fn accumulates_interleaved_calls_in_the_order_they_start() {
    // Arrange
    let mut chunks = ChunkStream::new(true);
    let start = |index: u64, id: &str| json!({"index": index, "id": id, "type": "function", "function": {"name": "read"}});
    let fragment =
        |index: u64, arguments: &str| json!({"index": index, "function": {"arguments": arguments}});
    let finished = json!({"choices": [{"index": 0, "finish_reason": "tool_calls"}]});

    // Act
    for chunk in [
        calls(&[start(1, "call_b"), start(0, "call_a")]),
        calls(&[fragment(1, "{\"b\":"), fragment(0, "{\"a\":")]),
        calls(&[fragment(1, "2}"), fragment(0, "1}")]),
        format!("data: {finished}\n\n"),
    ] {
        chunks
            .push(chunk.as_bytes())
            .expect("the chunk should read");
    }
    let deltas = std::mem::take(&mut chunks.deltas);
    let completion = chunks.finish().expect("the choice finished");

    // Assert
    let ids: Vec<_> = completion
        .tool_calls
        .iter()
        .map(|call| call.id.as_str())
        .collect();
    assert_eq!(ids, ["call_b", "call_a"]);
    assert_eq!(
        completion.tool_calls[0].function,
        json!({"arguments": "{\"b\":2}", "name": "read"})
    );
    let arguments = |index: usize, arguments: &str| ResponseDelta::ToolArguments {
        arguments: arguments.to_string(),
        index,
    };
    assert_eq!(
        deltas,
        [
            arguments(0, "{\"b\":"),
            arguments(1, "{\"a\":"),
            arguments(0, "2}"),
            arguments(1, "1}"),
        ]
    );
}

#[test]
fn starts_a_new_call_for_another_id_at_a_used_index() {
    // Arrange
    let mut chunks = ChunkStream::new(false);
    let call = |id: &str, arguments: &str| {
        json!({"index": 0, "id": id, "type": "function",
               "function": {"name": "read", "arguments": arguments}})
    };
    let finished = json!({"choices": [{"index": 0, "finish_reason": "tool_calls"}]});

    // Act
    chunks
        .push(calls(&[call("call_a", "{\"a\":1}")]).as_bytes())
        .expect("the first call should read");
    chunks
        .push(calls(&[call("call_a", "")]).as_bytes())
        .expect("a repeated id should read");
    chunks
        .push(calls(&[call("call_b", "{\"b\":2}")]).as_bytes())
        .expect("the second call should read");
    chunks
        .push(format!("data: {finished}\n\n").as_bytes())
        .expect("the finish should read");
    let completion = chunks.finish().expect("the choice finished");

    // Assert
    let calls: Vec<_> = completion
        .tool_calls
        .iter()
        .map(|call| (call.id.as_str(), call.function["arguments"].clone()))
        .collect();
    assert_eq!(
        calls,
        [
            ("call_a", json!("{\"a\":1}")),
            ("call_b", json!("{\"b\":2}"))
        ]
    );
}

#[test]
fn stops_reading_at_done() {
    // Arrange
    let mut chunks = ChunkStream::new(false);

    // Act
    let done = chunks.push(b"data: [DONE]\n\ndata: {not json}\n\n");

    // Assert
    assert!(matches!(done, Ok(true)));
}

#[test]
fn closes_a_stream_that_ends_between_events_without_done() {
    // Arrange
    let mut chunks = ChunkStream::new(false);
    let finished = json!({"choices": [{"index": 0, "delta": {"content": "a"},
        "finish_reason": "stop"}]});
    chunks
        .push(format!("data: {finished}\n\n").as_bytes())
        .expect("the chunk should read");

    // Act
    chunks.close().expect("nothing is left to read");
    let completion = chunks.finish().expect("the choice finished");

    // Assert
    assert_eq!(completion.content.as_deref(), Some("a"));
}

#[test]
fn rejects_invalid_chunks() {
    // Arrange
    let mut chunks = ChunkStream::new(false);

    // Act
    let invalid = chunks.push(b"data: {not json}\n\n");

    // Assert
    assert!(matches!(invalid, Err(TransportError::InvalidResponse(_))));
}

#[test]
fn stops_final_output_arguments_that_repeat_themselves_but_not_other_calls() {
    // Arrange
    let filler = r"\n.\n".repeat(1_000);
    let call = |name: &str| {
        let fragment = json!({"index": 0, "id": name, "type": "function",
            "function": {"name": name, "arguments": filler}});
        calls(&[fragment])
    };
    let mut other = ChunkStream::new(false).with_output_tool(true);
    let mut answer = ChunkStream::new(false).with_output_tool(true);
    let mut unforced = ChunkStream::new(false);

    // Act
    let called = other.push(call("read").as_bytes());
    let answered = answer.push(call("final_output").as_bytes());
    let unforced_call = unforced.push(call("final_output").as_bytes());

    // Assert
    assert!(matches!(called, Ok(false)));
    assert!(matches!(answered, Err(TransportError::RepetitiveOutput)));
    assert!(matches!(unforced_call, Ok(false)));
}

#[test]
fn holds_an_answer_beside_other_calls_out_of_the_reported_deltas() {
    // Arrange
    let call = |index: u64, name: &str, arguments: &str| {
        json!({"index": index, "id": name, "type": "function",
               "function": {"name": name, "arguments": arguments}})
    };
    let mut beside = ChunkStream::new(true).with_output_tool(true);
    let mut alone = ChunkStream::new(true).with_output_tool(true);
    let mut unobserved = ChunkStream::new(false).with_output_tool(true);

    // Act
    beside
        .push(
            calls(&[
                call(0, "final_output", "{\"name\":\"Ada\"}"),
                call(1, "read", "{\"a\":1}"),
                call(2, "grep", "{\"b\":2}"),
            ])
            .as_bytes(),
        )
        .expect("the calls should read");
    beside.release_answer();
    alone
        .push(calls(&[call(0, "final_output", "{\"name\":\"Ada\"}")]).as_bytes())
        .expect("the answer should read");
    let before_release = alone.deltas.clone();
    alone.release_answer();
    unobserved
        .push(calls(&[call(0, "final_output", "{\"name\":\"Ada\"}")]).as_bytes())
        .expect("the answer should read");
    unobserved.release_answer();

    // Assert
    // Positions skip the dropped answer, matching the decoded calls.
    let arguments = |index: usize, arguments: &str| ResponseDelta::ToolArguments {
        arguments: arguments.to_string(),
        index,
    };
    assert_eq!(
        beside.deltas,
        [arguments(0, "{\"a\":1}"), arguments(1, "{\"b\":2}")]
    );
    assert_eq!(before_release, []);
    assert_eq!(
        alone.deltas,
        [ResponseDelta::Text("{\"name\":\"Ada\"}".to_string())]
    );
    assert_eq!(unobserved.deltas, []);
}

#[test]
fn stops_answer_text_that_repeats_itself_but_not_reasoning() {
    // Arrange
    let filler = r"\n.\n".repeat(1_000);
    let reasoning = json!({"choices": [{"index": 0, "delta": {"reasoning_content": filler}}]});
    let content = json!({"choices": [{"index": 0, "delta": {"content": filler}}]});
    let mut chunks = ChunkStream::new(false);

    // Act
    let thought = chunks.push(format!("data: {reasoning}\n\n").as_bytes());
    let answered = chunks.push(format!("data: {content}\n\n").as_bytes());

    // Assert
    assert!(matches!(thought, Ok(false)));
    assert!(matches!(answered, Err(TransportError::RepetitiveOutput)));
}

#[test]
fn bounds_the_accumulated_content() {
    // Arrange
    // Answer text overflows only last: the size check runs before the
    // repetition guard, which would otherwise scan half the limit byte by
    // byte.
    let half = "x".repeat(SUCCESS_BODY_LIMIT_BYTES / 2 + 1);
    let content = json!({"choices": [{"index": 0, "delta": {"content": half}}]});
    let reasoning = json!({"choices": [{"index": 0, "delta": {"reasoning_content": half}}]});
    let call = json!({"choices": [{"index": 0,
        "delta": {"tool_calls": [{"index": 0, "function": {"arguments": half}}]}}]});
    let mut oversized_text = ChunkStream::new(false);
    let mut oversized_thought = ChunkStream::new(false);
    let mut oversized_call = ChunkStream::new(false);

    // Act
    let first = oversized_text.push(format!("data: {reasoning}\n\n").as_bytes());
    let oversized_text = oversized_text.push(format!("data: {content}\n\n").as_bytes());
    oversized_thought
        .push(format!("data: {call}\n\n").as_bytes())
        .expect("half the limit should read");
    let oversized_thought = oversized_thought.push(format!("data: {reasoning}\n\n").as_bytes());
    oversized_call
        .push(format!("data: {reasoning}\n\n").as_bytes())
        .expect("half the limit should read");
    let oversized_call = oversized_call.push(format!("data: {call}\n\n").as_bytes());

    // Assert
    assert!(matches!(first, Ok(false)));
    assert!(matches!(
        oversized_text,
        Err(TransportError::ResponseBodyTooLarge)
    ));
    assert!(matches!(
        oversized_thought,
        Err(TransportError::ResponseBodyTooLarge)
    ));
    assert!(matches!(
        oversized_call,
        Err(TransportError::ResponseBodyTooLarge)
    ));
}

#[test]
fn reports_nothing_read_after_the_provider_reported_a_failure() {
    // Arrange
    let mut chunks = ChunkStream::new(true).with_output_tool(true);
    let answer = json!({"choices": [{"index": 0, "delta": {"tool_calls": [{
        "index": 0, "id": "call_0", "type": "function",
        "function": {"name": "final_output", "arguments": "{\"name\":"}
    }]}}]});
    let failed = json!({"choices": [], "error": {"code": 504, "message": "Timed out"}});
    let late = json!({"choices": [{"index": 0, "delta": {"content": "late"}}]});
    let stream = format!("data: {answer}\n\ndata: {failed}\n\ndata: {late}\n\n");

    // Act
    chunks.push(stream.as_bytes()).expect("chunks should read");
    chunks.release_answer();
    let failure = chunks.take_failure(&[]);

    // Assert
    assert_eq!(chunks.deltas, []);
    assert!(matches!(
        failure,
        Some(TransportError::StreamFailed {
            status: Some(reqwest::StatusCode::GATEWAY_TIMEOUT),
            usage: None,
            ..
        })
    ));
}

#[test]
fn fails_a_stream_that_finishes_for_an_error_it_does_not_report() {
    // Arrange
    let mut chunks = ChunkStream::new(true).with_output_tool(true);
    let text = json!({"choices": [{"index": 0, "delta": {"content": "Partial"}}]});
    let answer = json!({"choices": [{"index": 0, "delta": {"tool_calls": [{
        "index": 0, "id": "call_0", "type": "function",
        "function": {"name": "final_output", "arguments": "{\"name\":"}
    }]}}]});
    let failed = json!({"choices": [{"index": 0, "delta": {"content": "late"},
        "finish_reason": "error"}],
        "usage": {"prompt_tokens": 30, "completion_tokens": 9}});
    let stream = format!("data: {text}\n\ndata: {answer}\n\ndata: {failed}\n\ndata: [DONE]\n\n");

    // Act
    let done = chunks.push(stream.as_bytes()).expect("chunks should read");
    chunks.release_answer();
    let failed = chunks.failed();
    let failure = chunks.take_failure(&[]);

    // Assert
    assert!(done);
    assert!(failed);
    assert_eq!(chunks.deltas, [ResponseDelta::Text("Partial".to_string())]);
    assert!(
        matches!(
            &failure,
            Some(TransportError::StreamFailed {
                code: Some(code),
                kind: None,
                message: Some(message),
                status: Some(reqwest::StatusCode::INTERNAL_SERVER_ERROR),
                usage: Some(usage),
            }) if code == "error"
                && message == "the provider ended the response with an error and gave no detail"
                && usage.input_tokens() == Some(30)
        ),
        "{failure:?}"
    );
}

#[test]
fn keeps_the_error_a_stream_reports_beside_its_error_finish() {
    // Arrange
    let finished = json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "error"}]});
    let reported = json!({"choices": [],
        "error": {"code": "content_policy_violation", "message": "Blocked"}});
    let stopped = json!({"choices": [{"index": 0, "delta": {"content": "a"},
        "finish_reason": "stop"}]});
    let mut explained = ChunkStream::new(false);
    let mut whole = ChunkStream::new(false);

    // Act
    explained
        .push(format!("data: {finished}\n\ndata: {reported}\n\n").as_bytes())
        .expect("chunks should read");
    whole
        .push(format!("data: {stopped}\n\n").as_bytes())
        .expect("chunks should read");
    let explained = explained.take_failure(&[]);
    let unfailed = whole.take_failure(&[]);

    // Assert
    assert!(
        matches!(
            &explained,
            Some(TransportError::StreamFailed { code: Some(code), status: None, .. })
                if code == "content_policy_violation"
        ),
        "{explained:?}"
    );
    assert!(unfailed.is_none());
    assert!(whole.finish().is_ok());
}

#[test]
fn reads_the_cost_and_own_key_billing_from_the_last_usage_a_stream_reports() {
    // Arrange
    // A later usage replaces an earlier one whole, so its cost is judged by
    // its own `is_byok`.
    let finished = json!({"choices": [{"index": 0, "delta": {"content": "a"},
                                       "finish_reason": "stop"}]});
    let charged = json!({"prompt_tokens": 9, "completion_tokens": 4, "cost": 0.000_86});
    let own_key = json!({"prompt_tokens": 9, "completion_tokens": 4, "cost": 0.000_043,
                         "is_byok": true});
    let on_the_choice = json!({"choices": [{"index": 0, "delta": {"content": "a"},
                                            "finish_reason": "stop", "usage": own_key}]});
    let event = |event: &serde_json::Value| format!("data: {event}\n\n");
    let usage = |usage: &serde_json::Value| event(&json!({"choices": [], "usage": usage}));
    let streams = [
        (
            [usage(&charged), event(&finished), usage(&own_key)].concat(),
            None,
        ),
        (
            [usage(&own_key), event(&finished), usage(&charged)].concat(),
            Some(860),
        ),
        (event(&on_the_choice), None),
    ];

    for (stream, cost_micro_usd) in streams {
        let mut chunks = ChunkStream::new(false).with_reported_cost(true);

        // Act
        chunks.push(stream.as_bytes()).expect("chunks should read");
        let completion = chunks.finish().expect("the stream should finish");

        // Assert
        let usage = completion.metadata.usage().expect("usage");
        assert_eq!(usage.input_tokens(), Some(9));
        assert_eq!(usage.cost_micro_usd(), cost_micro_usd, "{stream}");
    }
}

#[test]
fn reads_streamed_reasoning_from_either_field_once() {
    // Arrange
    let delta = |delta: serde_json::Value| {
        let chunk = json!({"choices": [{"index": 0, "delta": delta}]});

        format!("data: {chunk}\n\n")
    };
    let stream = [
        delta(json!({"reasoning": "Need "})),
        delta(json!({"reasoning": "a ", "reasoning_content": "a "})),
        delta(json!({"reasoning": "ignored", "reasoning_content": "and "})),
        delta(json!({"reasoning": "b", "reasoning_content": ""})),
        delta(json!({"reasoning": "", "reasoning_content": null})),
        delta(json!({"reasoning_content": "."})),
    ]
    .concat();
    let mut chunks = ChunkStream::new(true);

    // Act
    let read = chunks.push(stream.as_bytes());

    // Assert
    assert!(matches!(read, Ok(false)));
    assert_eq!(chunks.reasoning_content.as_deref(), Some("Need a and b."));
    assert_eq!(chunks.content_bytes, "Need a and b.".len());
    let deltas = chunks.deltas;
    assert_eq!(
        deltas,
        ["Need ", "a ", "and ", "b", "."].map(|text| ResponseDelta::Reasoning(text.to_string()))
    );
}

#[test]
fn reads_a_stream_whose_reasoning_is_not_text() {
    // Arrange
    let delta = |delta: serde_json::Value| {
        let chunk = json!({"choices": [{"index": 0, "delta": delta}]});

        format!("data: {chunk}\n\n")
    };
    let stream = [
        delta(json!({"reasoning": {"text": "hidden"}, "content": "a"})),
        delta(json!({"reasoning": null, "content": "b"})),
        delta(json!({"reasoning": ["hidden"], "reasoning_content": "plan"})),
    ]
    .concat();
    let mut chunks = ChunkStream::new(true);

    // Act
    let read = chunks.push(stream.as_bytes());

    // Assert
    assert!(matches!(read, Ok(false)));
    assert_eq!(chunks.content.as_deref(), Some("ab"));
    assert_eq!(chunks.reasoning_content.as_deref(), Some("plan"));
}

#[test]
fn accumulates_streamed_reasoning_details_as_openrouter_does() {
    // Arrange
    let delta = |details: serde_json::Value| {
        let chunk = json!({"choices": [{"index": 0, "delta": {"reasoning_details": details}}]});

        format!("data: {chunk}\n\n")
    };
    let text = |text: &str, signature: Option<&str>| {
        json!({"type": "reasoning.text", "text": text, "signature": signature,
            "id": null, "format": "unknown", "index": 0})
    };
    let summary =
        |summary: &str| json!({"type": "reasoning.summary", "summary": summary, "index": 0});
    let encrypted = |data: &str| json!({"type": "reasoning.encrypted", "data": data, "id": "r1"});
    let stream = [
        delta(json!([text("Need ", None), text("a", None)])),
        // A later fragment fills what the first lacked, and its signature
        // closes the block.
        delta(
            json!([{"type": "reasoning.text", "text": " plan.", "signature": "sig-1",
            "id": "rt-1", "index": 0}]),
        ),
        delta(json!([text("Next", None)])),
        delta(json!([summary("Look "), summary("up.")])),
        delta(json!([encrypted("enc-a"), encrypted("enc-b")])),
        delta(json!(["opaque", text("Last", None)])),
        delta(json!({"type": "reasoning.text"})),
    ]
    .concat();
    let mut chunks = ChunkStream::new(false);

    // Act
    let read = chunks.push(stream.as_bytes());

    // Assert
    assert!(matches!(read, Ok(false)));
    assert_eq!(
        chunks.reasoning_details,
        [
            json!({"type": "reasoning.text", "text": "Need a plan.", "signature": "sig-1",
                "id": "rt-1", "format": "unknown", "index": 0}),
            text("Next", None),
            json!({"type": "reasoning.summary", "summary": "Look up.", "index": 0}),
            encrypted("enc-a"),
            encrypted("enc-b"),
            json!("opaque"),
            text("Last", None),
        ]
    );
    assert!(chunks.content_bytes > 0);
}
