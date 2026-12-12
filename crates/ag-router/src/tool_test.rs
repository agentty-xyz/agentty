//! Tool definition, function-call validation, and replay unit tests.

use serde_json::json;

use crate::model::ModelError;
use crate::tool::{
    ReasoningDetails, ThoughtSignature, ToolCall, ToolDefinition, is_valid_function_name,
};

#[test]
fn generic_tool_definition_exposes_wire_fields() {
    // Arrange
    let parameters = json!({"type":"object"});

    // Act
    let definition = ToolDefinition::new("lookup", "Look up an ID", parameters.clone());

    // Assert
    assert_eq!(definition.name(), "lookup");
    assert_eq!(definition.description(), "Look up an ID");
    assert_eq!(definition.parameters(), &parameters);
}

#[test]
fn parses_and_replays_generic_function_call() {
    // Arrange
    let arguments = r#"{"id":7}"#;

    // Act
    let call = ToolCall::from_json(
        "call-1".to_string(),
        "lookup",
        arguments,
        Some("private thought".to_string()),
    )
    .expect("valid call");

    // Assert
    assert_eq!(call.id(), "call-1");
    assert_eq!(call.name(), "lookup");
    assert_eq!(call.arguments(), Some(&json!({"id":7})));
    assert_eq!(call.malformed_reason(), None);
    assert_eq!(call.arguments_json(), arguments);
    assert_eq!(call.wire_arguments(), arguments);
    assert_eq!(call.reasoning_content(), Some("private thought"));
    assert!(!format!("{call:?}").contains("private thought"));
}

#[test]
fn rejects_invalid_function_calls_before_returning_them() {
    // Arrange
    let oversized = "x".repeat(crate::schema::RESPONSE_CONTENT_LIMIT_BYTES + 1);

    // Act / Assert
    assert!(matches!(
        ToolCall::from_json(" ".to_string(), "lookup", "{}", None),
        Err(ModelError::InvalidToolCallId)
    ));
    assert!(matches!(
        ToolCall::from_json("x".repeat(1025), "lookup", "{}", None),
        Err(ModelError::InvalidToolCallId)
    ));
    assert!(matches!(
        ToolCall::from_json("id".to_string(), "lookup", &oversized, None),
        Err(ModelError::ResponseContentTooLarge)
    ));
    assert!(matches!(
        ToolCall::from_json("id".to_string(), "lookup", "{}", Some(oversized)),
        Err(ModelError::ResponseContentTooLarge)
    ));
}

#[test]
fn keeps_valid_function_names_and_replaces_characters_providers_cannot_replay() {
    // Arrange
    let longest = "n".repeat(64);
    let valid = ["delete", "read_file", "str-replace", "A9", longest.as_str()];
    let too_long = "n".repeat(65);
    let replaced = [
        ("files.delete", "files_delete"),
        ("two words", "two_words"),
        ("naïve", "na_ve"),
        (too_long.as_str(), longest.as_str()),
    ];

    // Act
    let kept = valid.map(|name| ToolCall::from_json("id".to_string(), name, "{}", None));
    let sanitized =
        replaced.map(|(name, _)| ToolCall::from_json("id".to_string(), name, "{}", None));
    let empty = ToolCall::from_json("id".to_string(), "", "{}", None);

    // Assert
    for (name, call) in valid.iter().zip(kept) {
        assert_eq!(call.expect("valid name").name(), *name);
    }
    for ((_, expected), call) in replaced.iter().zip(sanitized) {
        let name = call.expect("replayable name").name().to_string();
        assert_eq!(name, *expected);
        assert!(is_valid_function_name(&name));
    }
    assert!(matches!(
        empty,
        Err(ModelError::UnsupportedToolName { name }) if name.is_empty()
    ));
}

#[test]
fn keeps_malformed_arguments_verbatim_and_wraps_them_on_the_wire() {
    // Arrange
    let cases = [
        (r#"{"path src/": "a.rs""#, "EOF while parsing"),
        ("[]", "function arguments must be a JSON object"),
    ];

    for (raw, reason) in cases {
        // Act
        let call =
            ToolCall::from_json("id".to_string(), "lookup", raw, None).expect("malformed call");

        // Assert
        assert_eq!(call.arguments(), None);
        assert!(
            call.malformed_reason()
                .is_some_and(|actual| actual.contains(reason))
        );
        assert_eq!(call.arguments_json(), raw);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&call.wire_arguments()).expect("wire JSON"),
            json!({"malformed_arguments": raw})
        );
    }
}

#[test]
fn keeps_bounded_assistant_text_and_drops_blank_text() {
    // Arrange
    let call = || ToolCall::from_json("id".to_string(), "lookup", "{}", None).expect("valid call");
    let oversized = "x".repeat(crate::schema::RESPONSE_CONTENT_LIMIT_BYTES + 1);

    // Act
    let noted = call()
        .with_assistant_text(Some("a.rs defines alpha_one".to_string()))
        .expect("bounded text");
    let blank = call()
        .with_assistant_text(Some(" \n".to_string()))
        .expect("blank text");
    let error = call().with_assistant_text(Some(oversized));

    // Assert
    assert_eq!(noted.assistant_text(), Some("a.rs defines alpha_one"));
    assert!(!format!("{noted:?}").contains("alpha_one"));
    assert_eq!(blank.assistant_text(), None);
    assert_eq!(call().assistant_text(), None);
    assert!(matches!(error, Err(ModelError::ResponseContentTooLarge)));
}

#[test]
fn keeps_a_bounded_thought_signature_for_its_origin_only() {
    // Arrange
    let call = || ToolCall::from_json("id".to_string(), "lookup", "{}", None).expect("valid call");
    let origin = "0a1b2c";
    let signature =
        |value: String| ThoughtSignature::new("gemini", "gemini-3-flash", origin, value);
    let oversized = "x".repeat(crate::schema::RESPONSE_CONTENT_LIMIT_BYTES + 1);

    // Act
    let signed = call()
        .with_thought_signature(Some(signature("sig-secret".to_string())))
        .expect("bounded signature");
    let empty = call()
        .with_thought_signature(Some(signature(String::new())))
        .expect("empty signature");
    let error = call().with_thought_signature(Some(signature(oversized)));

    // Assert
    let kept = signed.thought_signature().expect("signature kept");
    assert_eq!(kept.provider(), "gemini");
    assert_eq!(kept.model(), "gemini-3-flash");
    assert_eq!(kept.origin(), origin);
    assert_eq!(kept.value(), "sig-secret");
    assert_eq!(
        signed.thought_signature_for("gemini", "gemini-3-flash", origin),
        Some("sig-secret")
    );
    assert_eq!(
        signed.thought_signature_for("other", "gemini-3-flash", origin),
        None
    );
    assert_eq!(
        signed.thought_signature_for("gemini", "gemini-3-pro", origin),
        None
    );
    assert_eq!(
        signed.thought_signature_for("gemini", "gemini-3-flash", "3d4e5f"),
        None
    );
    assert!(!format!("{signed:?}").contains("sig-secret"));
    assert!(format!("{signed:?}").contains("gemini-3-flash"));
    assert_eq!(empty.thought_signature(), None);
    assert_eq!(
        call().thought_signature_for("gemini", "gemini-3-flash", origin),
        None
    );
    assert!(matches!(error, Err(ModelError::ResponseContentTooLarge)));
}

#[test]
fn keeps_bounded_reasoning_details_for_their_origin_only() {
    // Arrange
    let call = || ToolCall::from_json("id".to_string(), "lookup", "{}", None).expect("valid call");
    let origin = "0a1b2c";
    let details = |value: serde_json::Value| {
        ReasoningDetails::new("openrouter", "google/gemini-3-flash", origin, value)
    };
    let value = json!([{"type": "reasoning.encrypted", "data": "enc-secret"}]);
    let oversized = json!(["x".repeat(crate::schema::RESPONSE_CONTENT_LIMIT_BYTES)]);

    // Act
    let detailed = call()
        .with_reasoning_details(Some(details(value.clone())))
        .expect("bounded details");
    let empty = call()
        .with_reasoning_details(Some(details(json!([]))))
        .expect("empty details");
    let object = call()
        .with_reasoning_details(Some(details(json!({"type": "reasoning.text"}))))
        .expect("details that are not an array");
    let error = call().with_reasoning_details(Some(details(oversized)));

    // Assert
    let kept = detailed.reasoning_details().expect("details kept");
    assert_eq!(kept.provider(), "openrouter");
    assert_eq!(kept.model(), "google/gemini-3-flash");
    assert_eq!(kept.origin(), origin);
    assert_eq!(kept.value(), &value);
    assert_eq!(
        detailed.reasoning_details_for("openrouter", "google/gemini-3-flash", origin),
        Some(&value)
    );
    assert_eq!(
        detailed.reasoning_details_for("other", "google/gemini-3-flash", origin),
        None
    );
    assert_eq!(
        detailed.reasoning_details_for("openrouter", "google/gemini-3-pro", origin),
        None
    );
    assert_eq!(
        detailed.reasoning_details_for("openrouter", "google/gemini-3-flash", "3d4e5f"),
        None
    );
    assert_eq!(kept.json_bytes(), value.to_string().len());
    assert!(!format!("{detailed:?}").contains("enc-secret"));
    assert!(format!("{detailed:?}").contains("google/gemini-3-flash"));
    assert_eq!(empty.reasoning_details(), None);
    assert_eq!(object.reasoning_details(), None);
    assert!(matches!(error, Err(ModelError::ResponseContentTooLarge)));
}

#[test]
fn reasoning_details_debug_shows_entry_types_and_redacts_their_content() {
    // Arrange
    let array = ReasoningDetails::new(
        "openrouter",
        "google/gemini-3-flash",
        "0a1b2c",
        json!([
            {"type": "reasoning.text", "text": "text-secret", "signature": "sig-secret"},
            {"type": "reasoning.summary", "summary": "summary-secret"},
            {"type": "reasoning.encrypted", "data": "data-secret"},
            {"data": "untyped-secret"}
        ]),
    );
    let object = ReasoningDetails::new("openrouter", "model", "0a1b2c", json!({"type": "x"}));

    // Act
    let shown = format!("{array:?}");
    let shown_object = format!("{object:?}");

    // Assert
    assert_eq!(
        shown,
        format!(
            "ReasoningDetails {{ entries: 4, json_bytes: {}, model: \"google/gemini-3-flash\", \
             origin: \"0a1b2c\", provider: \"openrouter\", types: [Some(\"reasoning.text\"), \
             Some(\"reasoning.summary\"), Some(\"reasoning.encrypted\"), None], .. }}",
            array.json_bytes()
        )
    );
    assert!(!shown.contains("secret"));
    assert!(shown_object.contains("entries: 0"));
    assert!(shown_object.contains("types: []"));
}
