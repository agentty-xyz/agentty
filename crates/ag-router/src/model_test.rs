//! Model request, reasoning-effort, and error-classification unit tests.

use std::io;
use std::time::Duration;

use serde_json::json;

use crate::model::{
    CompletionMetadata, CompletionUsage, Delivery, DiscardedResponse, ErrorClass, JsonSchemaFormat,
    ModelError, ModelErrorType, ModelMessage, ModelRequest, ReasoningEffort,
    ensure_unique_tool_call_ids,
};
use crate::schema::{OutputSchema, OutputValidationError};
use crate::tool::{ToolCall, ToolDefinition};

fn format() -> JsonSchemaFormat {
    JsonSchemaFormat::new(
        "answer",
        OutputSchema::new(json!({"type":"object"})).expect("valid schema"),
    )
    .expect("valid name")
}

#[test]
fn requires_bounded_response_format_name() {
    // Arrange
    let schema = OutputSchema::new(json!({"type":"object"})).expect("valid schema");

    // Act / Assert
    assert!(matches!(
        JsonSchemaFormat::new("  ", schema.clone()),
        Err(ModelError::InvalidResponseFormatName)
    ));
    assert!(matches!(
        JsonSchemaFormat::new("x".repeat(129), schema),
        Err(ModelError::InvalidResponseFormatName)
    ));
    assert_eq!(format().name(), "answer");
}

#[test]
fn chat_request_exposes_required_schema_messages_and_tools() {
    // Arrange
    let tool = ToolDefinition::new("lookup", "Lookup", json!({"type":"object"}));

    // Act
    let mut request = ModelRequest::chat(
        "muse/muse-spark-1.3",
        vec![ModelMessage::User("hello".to_string())],
        vec![tool],
        format(),
    );
    request.options.reasoning_effort = Some(ReasoningEffort::High);

    // Assert
    assert_eq!(request.messages().len(), 1);
    assert_eq!(request.tools()[0].name(), "lookup");
    assert!(request.schema().is_some_and(OutputSchema::has_object_root));
    assert_eq!(
        request.model_reasoning_effort(),
        Some(ReasoningEffort::High)
    );
}

#[test]
fn text_chat_request_has_no_schema() {
    // Arrange
    let messages = vec![ModelMessage::User("hello".to_string())];

    // Act
    let request = ModelRequest::text_chat("openai/gpt-5.5", messages, Vec::new());

    // Assert
    assert!(request.schema().is_none());
    assert!(request.response_format.is_none());
    assert_eq!(request.messages().len(), 1);
}

#[test]
fn rejects_duplicate_function_call_ids() {
    // Arrange
    let call =
        ToolCall::from_json("same".to_string(), "lookup", "{}", None).expect("valid function call");

    // Act
    let result = ensure_unique_tool_call_ids(&[call.clone(), call]);

    // Assert
    assert!(matches!(result, Err(ModelError::DuplicateToolCallId { id }) if id == "same"));
}

#[test]
fn classifies_provider_independent_errors() {
    // Arrange
    let cases = [
        (ModelError::InvalidModelId, ErrorClass::Request),
        (ModelError::InvalidResponse, ErrorClass::InvalidResponse),
        (
            ModelError::ResponseBodyTooLarge,
            ErrorClass::ResponseTooLarge,
        ),
        (
            ModelError::UnsupportedImageInput {
                reason: "unsupported".to_string(),
            },
            ErrorClass::UnsupportedInput,
        ),
        (
            ModelError::UnsupportedOutputSchema {
                reason: "unsupported".to_string(),
            },
            ErrorClass::UnsupportedOutput,
        ),
        (
            ModelError::InvalidJson {
                reason: "invalid".to_string(),
            },
            ErrorClass::InvalidOutput,
        ),
        (ModelError::InvalidToolCallId, ErrorClass::InvalidToolCall),
    ];

    // Act / Assert
    for (error, expected) in cases {
        assert_eq!(error.error_class(), expected);
        assert_eq!(error.http_status(), None);
    }
}

#[test]
fn reasoning_efforts_have_stable_wire_names() {
    // Arrange
    let cases = [
        (ReasoningEffort::Low, "low"),
        (ReasoningEffort::Medium, "medium"),
        (ReasoningEffort::High, "high"),
        (ReasoningEffort::XHigh, "xhigh"),
        (ReasoningEffort::Max, "max"),
    ];

    // Act / Assert
    for (effort, name) in cases {
        assert_eq!(effort.as_str(), name);
    }
}

#[test]
fn maps_output_validation_failures_to_model_errors() {
    // Arrange
    let failures = [
        OutputValidationError::InvalidJson("syntax".into()),
        OutputValidationError::SchemaViolation {
            path: "/name".into(),
            reason: "type".into(),
        },
        OutputValidationError::TooLarge,
    ];

    // Act
    let errors = failures.map(ModelError::from);

    // Assert
    assert!(matches!(&errors[0], ModelError::InvalidJson { reason } if reason == "syntax"));
    assert!(matches!(
        &errors[1],
        ModelError::SchemaViolation { path, reason } if path == "/name" && reason == "type"
    ));
    assert!(matches!(&errors[2], ModelError::ResponseContentTooLarge));
}

#[test]
fn preserves_request_sources_with_and_without_response_metadata() {
    // Arrange
    let request = ModelError::request(io::Error::other("offline"));
    let wrapped = ModelError::InvalidResponse.with_metadata(CompletionMetadata::new("stop"));

    // Act
    let request_source = request.into_source();
    let wrapped_source = wrapped.into_source();
    let plain_source = ModelError::InvalidResponse.into_source();

    // Assert
    assert!(ModelError::InvalidResponse.metadata().is_none());
    assert_eq!(request_source.to_string(), "offline");
    assert_eq!(
        wrapped_source.to_string(),
        "model returned no response content"
    );
    assert_eq!(
        plain_source.to_string(),
        "model returned no response content"
    );
}

#[test]
fn a_failure_keeps_its_delivery_only_where_a_request_was_sent() {
    // Arrange
    let delivery = Delivery {
        attempts: 3,
        retry_wait: Duration::from_millis(2_250),
        time_to_first_output: None,
    };
    let classified = || {
        ModelError::classified_request(
            ModelErrorType::Transport,
            None,
            Box::new(io::Error::other("offline")),
        )
    };

    // Act
    let unsent = classified();
    let sent = classified().with_delivery(delivery);
    let charged = classified()
        .with_metadata(CompletionMetadata::new("error"))
        .with_delivery(delivery);
    let foreign = ModelError::request(io::Error::other("offline")).with_delivery(delivery);
    let undecoded = ModelError::InvalidResponse.with_delivery(delivery);

    // Assert
    assert_eq!((unsent.attempts(), unsent.retry_wait()), (None, None));
    for error in [&sent, &charged] {
        assert_eq!(error.attempts(), Some(3));
        assert_eq!(error.retry_wait(), Some(Duration::from_millis(2_250)));
    }
    assert!(sent.metadata().is_none());
    assert_eq!(charged.root_cause().attempts(), Some(3));
    assert_eq!(
        charged.metadata().and_then(CompletionMetadata::attempts),
        Some(3)
    );
    for error in [&foreign, &undecoded] {
        assert_eq!((error.attempts(), error.retry_wait()), (None, None));
    }
}

#[test]
fn metadata_records_a_delivery_and_reads_none_where_it_was_not_measured() {
    // Arrange
    let retried = CompletionMetadata::new("stop").with_delivery(
        3,
        Duration::from_millis(1_500),
        Some(Duration::from_millis(250)),
    );
    let unstreamed = CompletionMetadata::new("stop").with_delivery(1, Duration::ZERO, None);
    let recorded_before = json!({
        "finish_reason": "stop",
        "response_id": null,
        "response_model": null,
        "system_fingerprint": null,
        "usage": null
    });

    // Act
    let encoded = serde_json::to_value(&retried).expect("metadata encodes");
    let decoded: CompletionMetadata =
        serde_json::from_value(encoded.clone()).expect("metadata decodes");
    let unmeasured: CompletionMetadata =
        serde_json::from_value(recorded_before.clone()).expect("earlier metadata decodes");

    // Assert
    for measured in [&retried, &decoded] {
        assert_eq!(measured.attempts(), Some(3));
        assert_eq!(measured.retry_wait(), Some(Duration::from_millis(1_500)));
        assert_eq!(
            measured.time_to_first_output(),
            Some(Duration::from_millis(250))
        );
    }
    assert_eq!(decoded, retried);
    assert_ne!(retried, unstreamed);
    assert_eq!(
        encoded["delivery"],
        json!({
            "attempts": 3,
            "retry_wait": {"secs": 1, "nanos": 500_000_000},
            "time_to_first_output": {"secs": 0, "nanos": 250_000_000}
        })
    );
    assert_eq!(unstreamed.attempts(), Some(1));
    assert_eq!(unstreamed.retry_wait(), Some(Duration::ZERO));
    assert_eq!(unstreamed.time_to_first_output(), None);
    assert_eq!(unmeasured, CompletionMetadata::new("stop"));
    assert_eq!(unmeasured.attempts(), None);
    assert_eq!(unmeasured.retry_wait(), None);
    assert_eq!(unmeasured.time_to_first_output(), None);
    assert_eq!(
        serde_json::to_value(&unmeasured).expect("metadata encodes"),
        recorded_before
    );
}

#[test]
fn metadata_lists_discarded_responses_with_unknown_usage_as_unknown() {
    // Arrange: one response cut off without usage after 120 characters,
    // and one its provider failed after reporting usage.
    let reported = CompletionUsage::default()
        .with_input_tokens(Some(30))
        .with_output_tokens(Some(4));
    let cut_off = DiscardedResponse::new(None, Some(120));
    let failed = DiscardedResponse::new(Some(reported), Some(0));
    let metadata = CompletionMetadata::new("stop").with_discarded_responses(vec![cut_off, failed]);
    let recorded_before = json!({
        "discarded_usage": [
            {"cache_hit": null, "cache_miss": null, "input": 30, "output": 4,
             "reasoning": null, "total": null}
        ],
        "finish_reason": "stop",
        "response_id": null,
        "response_model": null,
        "system_fingerprint": null,
        "usage": null
    });

    // Act
    let encoded = serde_json::to_value(&metadata).expect("metadata encodes");
    let decoded: CompletionMetadata =
        serde_json::from_value(encoded.clone()).expect("metadata decodes");
    let earlier: CompletionMetadata =
        serde_json::from_value(recorded_before.clone()).expect("earlier metadata decodes");
    let uncounted = CompletionMetadata::new("stop")
        .with_discarded_responses(vec![DiscardedResponse::new(Some(reported), None)]);
    let replaced = metadata.clone().with_discarded_usage(vec![reported]);

    // Assert: the response without usage has an entry without counts, and
    // reads back as unknown.
    assert_eq!(decoded, metadata);
    assert_eq!(metadata.discarded_responses(), vec![cut_off, failed]);
    assert_eq!(cut_off.usage(), None);
    assert_eq!(cut_off.output_chars(), Some(120));
    assert_eq!(
        metadata.discarded_usage(),
        [CompletionUsage::default(), reported]
    );
    assert_eq!(encoded["discarded_output_chars"], json!([120, 0]));
    assert_eq!(encoded["discarded_usage"][0]["input"], json!(null));
    assert_eq!(encoded["discarded_usage"][1]["input"], 30);
    // Metadata recorded before the characters were counted keeps its
    // usage, and writing it back adds nothing.
    assert_eq!(
        earlier.discarded_responses(),
        vec![DiscardedResponse::new(Some(reported), None)]
    );
    assert_eq!(earlier, uncounted);
    assert_eq!(earlier, replaced);
    assert_eq!(
        serde_json::to_value(&earlier).expect("metadata encodes"),
        recorded_before
    );
    assert_eq!(
        metadata.with_discarded_responses(Vec::new()),
        CompletionMetadata::new("stop")
    );
}

#[test]
fn a_failure_carries_its_discarded_responses_beside_its_own_metadata() {
    // Arrange
    let cut_off = DiscardedResponse::new(None, Some(9));
    let usage = CompletionUsage::default().with_input_tokens(Some(7));
    let answered = CompletionMetadata::new("error").with_usage(Some(usage));

    // Act
    let unanswered = ModelError::RepetitiveOutput.with_discarded(vec![cut_off]);
    let with_response = ModelError::InvalidResponse
        .with_metadata(answered)
        .with_discarded(vec![cut_off]);
    let without_any = ModelError::RepetitiveOutput.with_discarded(Vec::new());

    // Assert: a failure without a response gains metadata for its
    // discarded responses alone, and keeps its class.
    let metadata = unanswered.metadata().expect("discarded responses");
    assert_eq!(metadata.finish_reason(), "error");
    assert_eq!(metadata.usage(), None);
    assert_eq!(metadata.discarded_responses(), vec![cut_off]);
    assert!(matches!(
        unanswered.root_cause(),
        ModelError::RepetitiveOutput
    ));
    let metadata = with_response.metadata().expect("response metadata");
    assert_eq!(metadata.usage(), Some(&usage));
    assert_eq!(metadata.discarded_responses(), vec![cut_off]);
    assert!(without_any.metadata().is_none());
}

#[test]
fn shared_response_errors_preserve_their_messages() {
    // Arrange
    let cases = [
        (
            ModelError::Request(Box::new(io::Error::other("offline"))),
            "model request failed: offline",
        ),
        (
            ModelError::InvalidResponse,
            "model returned no response content",
        ),
        (
            ModelError::IncompleteResponse {
                reason: "length".into(),
                tail: None,
            },
            "model response is incomplete: length",
        ),
        (
            ModelError::IncompleteResponse {
                reason: "length".into(),
                tail: Some("...again and \"again\"\n".into()),
            },
            "model response is incomplete: length; it ended with \"...again and \\\"again\\\"\\n\"",
        ),
        (
            ModelError::ResponseBodyTooLarge,
            "model response body exceeds the size limit",
        ),
        (
            ModelError::UnsupportedOutputSchema {
                reason: "schema".into(),
            },
            "provider cannot satisfy this output schema: schema",
        ),
        (
            ModelError::UnsupportedImageInput {
                reason: "image".into(),
            },
            "model does not support image input: image",
        ),
        (
            ModelError::ResponseContentTooLarge,
            "model response content exceeds the size limit",
        ),
        (
            ModelError::InvalidJson {
                reason: "syntax".into(),
            },
            "model returned invalid JSON: syntax",
        ),
        (
            ModelError::SchemaViolation {
                path: "/name".into(),
                reason: "type".into(),
            },
            "model output violates the schema at /name: type",
        ),
        (ModelError::MissingToolCall, "model returned no tool call"),
        (
            ModelError::InvalidToolCallId,
            "model returned a blank or oversized tool call identifier",
        ),
        (
            ModelError::DuplicateToolCallId {
                id: "call-1".into(),
            },
            "model returned duplicate tool call identifier: call-1",
        ),
        (
            ModelError::TerminalResponseWithToolCalls,
            "model terminal response contained tool calls",
        ),
        (
            ModelError::UnsupportedToolType {
                kind: "custom".into(),
            },
            "model requested unsupported tool type: custom",
        ),
        (
            ModelError::UnsupportedToolName {
                name: "unknown".into(),
            },
            "model requested unsupported tool: unknown",
        ),
        (
            ModelError::InvalidToolArguments {
                reason: "arguments".into(),
            },
            "model returned invalid tool arguments: arguments",
        ),
    ];

    // Act / Assert
    for (error, expected) in cases {
        assert_eq!(error.to_string(), expected);
    }
}
