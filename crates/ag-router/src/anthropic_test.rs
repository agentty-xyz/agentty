//! Anthropic Messages response decoding, usage mapping, and thinking replay
//! tests.

use serde_json::{Value, json};

use super::{AnthropicBackend, MessagesResponse, reasoning_view, replayed_turn};
use crate::call_id::{CallIdRule, SentCallIds};
use crate::model::{GeneratedResponse, ModelError, ModelMessage, ModelRequest};
use crate::provider_spec::{ProviderSpec, WireProtocol};
use crate::stream::default_transport;
use crate::tool::ToolCall;

/// Decodes `response` through a backend with the default policy, reading a
/// `structured_output` call as the answer when `output_tool` holds.
fn decode(response: &Value, output_tool: bool) -> GeneratedResponse {
    let spec = ProviderSpec::new(
        "custom",
        WireProtocol::AnthropicMessages,
        "https://example.test/v1",
    );
    let backend = AnthropicBackend::new(
        &spec,
        "claude".to_string(),
        reqwest::header::HeaderMap::new(),
        default_transport().expect("HTTP client builds"),
        None,
        None,
    );
    let response = serde_json::from_value::<MessagesResponse>(response.clone())
        .expect("the response should decode");

    backend.decode(&response, output_tool)
}

/// Returns the error of a failed response.
fn failure(response: GeneratedResponse) -> ModelError {
    match response {
        GeneratedResponse::Failed { error, .. } => Some(error),
        GeneratedResponse::Output { .. }
        | GeneratedResponse::ToolCall { .. }
        | GeneratedResponse::ToolCalls { .. }
        | GeneratedResponse::Truncated { .. } => None,
    }
    .expect("the response should fail")
}

/// Returns the finish reason, text, reasoning, and calls of a truncated
/// response.
fn truncated(response: GeneratedResponse) -> (String, String, Option<String>, Vec<ToolCall>) {
    match response {
        GeneratedResponse::Truncated {
            calls,
            metadata,
            reasoning_content,
            text,
        } => Some((
            metadata.finish_reason().to_string(),
            text,
            reasoning_content,
            calls,
        )),
        GeneratedResponse::Failed { .. }
        | GeneratedResponse::Output { .. }
        | GeneratedResponse::ToolCall { .. }
        | GeneratedResponse::ToolCalls { .. } => None,
    }
    .expect("the response should be truncated")
}

/// Returns a call to `read` with `arguments` under `id`.
fn call(id: &str, arguments: &str) -> ToolCall {
    ToolCall::from_json(id.to_string(), "read", arguments, None).expect("the call should decode")
}

/// Returns the identifiers of a request that holds no call.
fn unmapped() -> SentCallIds {
    SentCallIds::new(&[], CallIdRule::Anthropic)
}

/// Returns the result of the call under `call_id`.
fn result(call_id: &str) -> ModelMessage {
    ModelMessage::ToolResult {
        call_id: call_id.to_string(),
        content: "ok".to_string(),
        name: "read".to_string(),
    }
}

/// Returns the `tool_use` identifiers and the `tool_result` identifiers the
/// messages of `messages` send, each in order.
fn sent_call_ids(messages: Vec<ModelMessage>) -> (Vec<String>, Vec<String>) {
    let request = ModelRequest::text_chat("anthropic/claude", messages, Vec::new());
    let (_, payload, _) = AnthropicBackend::messages(&request, true);
    let blocks: Vec<Value> = payload
        .iter()
        .flat_map(|message| message.content.iter().cloned())
        .collect();
    let field = |kind: &str, field: &str| -> Vec<String> {
        blocks
            .iter()
            .filter(|block| block["type"] == kind)
            .map(|block| block[field].as_str().unwrap_or_default().to_string())
            .collect()
    };

    (field("tool_use", "id"), field("tool_result", "tool_use_id"))
}

#[test]
fn sends_foreign_call_identifiers_in_a_form_the_api_accepts() {
    // Arrange
    let messages = vec![
        ModelMessage::AssistantToolCall(call("read:0", "{}")),
        result("read:0"),
        ModelMessage::AssistantToolCalls(vec![call("read:0-2", "{}"), call("toolu_1", "{}")]),
        result("read:0-2"),
        result("toolu_1"),
    ];

    // Act
    let (calls, results) = sent_call_ids(messages.clone());
    let again = sent_call_ids(messages);

    // Assert
    assert_eq!(calls, results);
    assert_eq!(calls[2], "toolu_1");
    assert_ne!(calls[0], calls[1]);
    assert!(
        calls.iter().all(|id| {
            !id.is_empty()
                && id
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || "_-".contains(character))
        }),
        "{calls:?}"
    );
    assert_eq!(again, (calls, results));
}

#[test]
fn places_a_mapped_call_where_its_marker_stands_among_thinking_blocks() {
    // Arrange
    let first_thinking = json!({"type": "thinking", "thinking": "a", "signature": "one"});
    let second_thinking = json!({"type": "thinking", "thinking": "b", "signature": "two"});
    let record = json!([
        first_thinking,
        {"type": "tool_use", "id": "read:0"},
        second_thinking,
        {"type": "tool_use", "id": "read:1"}
    ])
    .to_string();
    let calls = [call("read:0-2", "{}"), call("read:1", "{}")];
    let ids = SentCallIds::new(
        &[ModelMessage::AssistantToolCalls(calls.to_vec())],
        CallIdRule::Anthropic,
    );

    // Act
    let blocks = replayed_turn(Some(&record), None, &calls, &ids);

    // Assert
    assert_eq!(
        blocks,
        [
            first_thinking,
            json!({"type": "tool_use", "id": ids.sent("read:0-2"), "name": "read", "input": {}}),
            second_thinking,
            json!({"type": "tool_use", "id": ids.sent("read:1"), "name": "read", "input": {}}),
        ]
    );
    assert_ne!(ids.sent("read:1"), "read:1");
}

#[test]
fn reads_only_thinking_records_as_anthropic_reasoning() {
    // Arrange
    let markers_only = json!([{"type": "text"}, {"type": "tool_use", "id": "toolu_1"}]).to_string();
    let foreign = json!([{"type": "thinking", "thinking": "a"}, {"type": "reasoning"}]).to_string();

    // Act
    let views = [
        reasoning_view(&markers_only),
        reasoning_view(&foreign),
        reasoning_view("plain text"),
        reasoning_view(r#"[{"thinking": "untyped"}]"#),
    ];

    // Assert
    assert_eq!(views, [None, None, None, None]);
}

#[test]
fn replays_text_before_calls_without_a_thinking_record() {
    // Arrange
    let calls = [call("toolu_1", r#"{"path":"a.txt"}"#)];

    // Act
    let blocks = replayed_turn(Some("cleared"), Some("Reading."), &calls, &unmapped());

    // Assert
    assert_eq!(
        blocks,
        [
            json!({"type": "text", "text": "Reading."}),
            json!({"type": "tool_use", "id": "toolu_1", "name": "read", "input": {"path": "a.txt"}}),
        ]
    );
}

#[test]
fn replays_unplaced_text_and_calls_after_the_recorded_blocks() {
    // Arrange
    let record = json!([
        {"type": "thinking", "thinking": "", "signature": "sig"},
        {"type": "tool_use", "id": "toolu_1"}
    ])
    .to_string();
    let calls = [call("toolu_1", "{}"), call("toolu_2", "not json")];

    // Act
    let blocks = replayed_turn(Some(&record), Some("Late text."), &calls, &unmapped());

    // Assert
    assert_eq!(
        blocks,
        [
            json!({"type": "thinking", "thinking": "", "signature": "sig"}),
            json!({"type": "tool_use", "id": "toolu_1", "name": "read", "input": {}}),
            json!({"type": "text", "text": "Late text."}),
            json!({
                "type": "tool_use",
                "id": "toolu_2",
                "name": "read",
                "input": {"malformed_arguments": "not json"}
            }),
        ]
    );
}

#[test]
fn replays_calls_the_caller_renamed_where_their_markers_stand() {
    // Arrange
    let first_thinking = json!({"type": "thinking", "thinking": "a", "signature": "one"});
    let second_thinking = json!({"type": "thinking", "thinking": "b", "signature": "two"});
    let third_thinking = json!({"type": "thinking", "thinking": "c", "signature": "three"});
    let record = json!([
        first_thinking,
        {"type": "tool_use", "id": "read:0"},
        second_thinking,
        {"type": "tool_use", "id": "read:1"},
        third_thinking,
        {"type": "tool_use", "id": "read:2"},
        {"type": "text"}
    ])
    .to_string();
    let calls = [
        call("read:0-2", "{}"),
        call("read:1", "{}"),
        call("read:2-2", "{}"),
    ];

    // Act
    let blocks = replayed_turn(Some(&record), Some("Done."), &calls, &unmapped());

    // Assert
    assert_eq!(
        blocks,
        [
            first_thinking,
            json!({"type": "tool_use", "id": "read:0-2", "name": "read", "input": {}}),
            second_thinking,
            json!({"type": "tool_use", "id": "read:1", "name": "read", "input": {}}),
            third_thinking,
            json!({"type": "tool_use", "id": "read:2-2", "name": "read", "input": {}}),
            json!({"type": "text", "text": "Done."}),
        ]
    );
}

#[test]
fn leaves_the_place_of_a_missing_call_to_no_call_another_marker_names() {
    // Arrange
    let thinking = json!({"type": "thinking", "thinking": "a", "signature": "one"});
    let record = json!([
        {"type": "tool_use", "id": "toolu_gone"},
        thinking,
        {"type": "tool_use", "id": "toolu_1"}
    ])
    .to_string();
    let calls = [call("toolu_1", "{}")];

    // Act
    let blocks = replayed_turn(Some(&record), None, &calls, &unmapped());

    // Assert
    assert_eq!(
        blocks,
        [
            thinking,
            json!({"type": "tool_use", "id": "toolu_1", "name": "read", "input": {}}),
        ]
    );
}

#[test]
fn leaves_out_blank_recorded_text() {
    // Arrange
    let record = json!([
        {"type": "redacted_thinking", "data": "opaque"},
        {"type": "text"}
    ])
    .to_string();

    // Act
    let blocks = replayed_turn(Some(&record), Some("  "), &[], &unmapped());

    // Assert
    assert_eq!(
        blocks,
        [json!({"type": "redacted_thinking", "data": "opaque"})]
    );
}

#[test]
fn rejects_unsupported_calls_blank_answers_and_calls_beside_a_forced_answer() {
    // Arrange
    let server_call = json!({
        "content": [{"type": "server_tool_use", "id": "srvtoolu_1", "name": "web_search"}],
        "stop_reason": "end_turn"
    });
    let blank = json!({"content": [{"type": "text", "text": " "}], "stop_reason": "end_turn"});
    let mixed = json!({
        "content": [
            {"type": "tool_use", "id": "toolu_1", "name": "read", "input": {}},
            {"type": "tool_use", "id": "toolu_2", "name": "structured_output", "input": {}}
        ],
        "stop_reason": "tool_use"
    });

    // Act
    let errors = [
        failure(decode(&server_call, false)),
        failure(decode(&blank, false)),
        failure(decode(&mixed, true)),
    ];

    // Assert
    assert!(matches!(
        &errors[0],
        ModelError::UnsupportedToolType { kind } if kind == "server_tool_use"
    ));
    assert!(matches!(errors[1], ModelError::InvalidResponse));
    assert!(matches!(
        errors[2],
        ModelError::TerminalResponseWithToolCalls
    ));
}

#[test]
fn rejects_malformed_and_duplicate_calls() {
    // Arrange
    let malformed = json!({
        "content": [{"type": "tool_use", "name": "read", "input": {}}],
        "stop_reason": "tool_use"
    });
    let duplicate = json!({
        "content": [
            {"type": "tool_use", "id": "toolu_1", "name": "read", "input": {}},
            {"type": "tool_use", "id": "toolu_1", "name": "read", "input": {}}
        ],
        "stop_reason": "tool_use"
    });

    // Act
    let malformed = failure(decode(&malformed, false));
    let duplicate = failure(decode(&duplicate, false));

    // Assert
    assert!(matches!(malformed, ModelError::InvalidToolArguments { .. }));
    assert!(matches!(duplicate, ModelError::DuplicateToolCallId { .. }));
}

#[test]
fn reports_an_unexplained_refusal_as_incomplete() {
    // Arrange
    let refused = json!({"content": null, "stop_reason": "refusal", "stop_details": null});

    // Act
    let refused = failure(decode(&refused, false));

    // Assert
    assert!(matches!(
        refused,
        ModelError::IncompleteResponse { reason, tail: None } if reason == "refusal"
    ));
}

#[test]
fn keeps_what_a_response_cut_short_or_paused_generated() {
    // Arrange
    let stopped = |content: Value, reason: &str| json!({"content": content, "stop_reason": reason});
    let text = stopped(
        json!([
            {"type": "thinking", "thinking": "plan", "signature": "sig"},
            {"type": "text", "text": "loop loop"}
        ]),
        "max_tokens",
    );
    let thinking = stopped(
        json!([{"type": "thinking", "thinking": "think think", "signature": ""}]),
        "max_tokens",
    );
    let paused = stopped(json!([]), "pause_turn");

    // Act
    let text = truncated(decode(&text, false));
    let thinking = truncated(decode(&thinking, false));
    let paused = truncated(decode(&paused, false));

    // Assert
    let record = json!([
        {"type": "thinking", "thinking": "plan", "signature": "sig"},
        {"type": "text"}
    ])
    .to_string();
    assert_eq!(
        text,
        (
            "max_tokens".to_string(),
            "loop loop".to_string(),
            Some(record),
            Vec::new()
        )
    );
    assert_eq!(
        thinking,
        ("max_tokens".to_string(), String::new(), None, Vec::new())
    );
    assert_eq!(
        paused,
        ("pause_turn".to_string(), String::new(), None, Vec::new())
    );
}

#[test]
fn empties_the_input_of_the_call_a_response_was_cut_short_in() {
    // Arrange
    let response = json!({
        "content": [
            {"type": "text", "text": "Writing."},
            {"type": "tool_use", "id": "call_1", "name": "read", "input": {"path": "a"}},
            {"type": "tool_use", "id": "call_2", "name": "write", "input": "{\"content\":\"aaa"}
        ],
        "stop_reason": "max_tokens"
    });

    // Act
    let (_, text, _, calls) = truncated(decode(&response, false));

    // Assert
    assert_eq!(text, "Writing.");
    let arguments: Vec<_> = calls
        .iter()
        .map(|call| format!("{}: {}", call.id(), call.arguments_json()))
        .collect();
    assert_eq!(arguments, ["call_1: {\"path\":\"a\"}", "call_2: {}"]);
    assert_eq!(calls[0].assistant_text(), Some("Writing."));
}

#[test]
fn keeps_the_partial_json_of_a_forced_answer_cut_short() {
    // Arrange
    let response = json!({
        "content": [
            {"type": "tool_use", "id": "out", "name": "structured_output", "input": "{\"answer\":\"Ad"}
        ],
        "stop_reason": "max_tokens"
    });

    // Act
    let (_, text, _, calls) = truncated(decode(&response, true));

    // Assert
    assert_eq!(text, "{\"answer\":\"Ad");
    assert_eq!(calls, Vec::new());
}

#[test]
fn fails_a_truncated_response_with_an_unsupported_or_invalid_call() {
    // Arrange
    let unsupported = json!({
        "content": [{"type": "server_tool_use", "id": "srv", "name": "web_search"}],
        "stop_reason": "pause_turn"
    });
    let unnamed = json!({
        "content": [{"type": "tool_use", "id": "call_1", "input": {}}],
        "stop_reason": "max_tokens"
    });

    // Act
    let unsupported = failure(decode(&unsupported, false));
    let unnamed = failure(decode(&unnamed, false));

    // Assert
    assert!(matches!(
        unsupported,
        ModelError::UnsupportedToolType { .. }
    ));
    assert!(matches!(unnamed, ModelError::InvalidToolArguments { .. }));
}

#[test]
fn ignores_unknown_blocks_and_leaves_input_and_total_unknown_without_uncached_input() {
    // Arrange
    let response = json!({
        "content": [{"type": "fallback"}, {"type": "text", "text": "Ada"}],
        "stop_reason": "end_turn",
        "usage": {"cache_read_input_tokens": 7, "output_tokens": 3}
    });

    // Act
    let metadata = match decode(&response, false) {
        GeneratedResponse::Output { metadata, .. } => Some(metadata),
        GeneratedResponse::Failed { .. }
        | GeneratedResponse::ToolCall { .. }
        | GeneratedResponse::ToolCalls { .. }
        | GeneratedResponse::Truncated { .. } => None,
    };

    // Assert
    let usage = metadata
        .and_then(|metadata| metadata.usage().copied())
        .expect("usage should be kept");
    assert_eq!(usage.cache_hit_tokens(), Some(7));
    assert_eq!(usage.cache_write_tokens(), None);
    assert_eq!(usage.input_tokens(), None);
    assert_eq!(usage.total_tokens(), None);
}
