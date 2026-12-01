//! Output schema safety-profile validation and structured-output parsing
//! tests.

use std::io::Write as _;

use serde_json::{Value, json};

use super::{
    ContentSizeWriter, DIAGNOSTIC_LIMIT_CHARS, OutputSchema, OutputSchemaError,
    OutputValidationError, RESPONSE_CONTENT_LIMIT_BYTES, SCHEMA_LIMIT_BYTES, bounded_diagnostic,
    strip_reasoning,
};

fn object_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "name": { "type": "string" }
        },
        "required": ["name"],
        "additionalProperties": false
    })
}

#[test]
fn constructs_valid_schema() {
    // Arrange
    let value = object_schema();

    // Act
    let schema = OutputSchema::new(value.clone()).expect("schema should be valid");

    // Assert
    assert_eq!(schema.value(), &value);
    assert!(schema.has_object_root());
    assert_eq!(schema, schema.clone());
    assert!(format!("{schema:?}").starts_with("OutputSchema"));
}

#[test]
fn identifies_object_root_in_type_array() {
    // Arrange
    let value = json!({ "type": ["object", "null"] });

    // Act
    let schema = OutputSchema::new(value).expect("schema should be valid");

    // Assert
    assert!(schema.has_object_root());
}

#[test]
fn identifies_schemas_without_explicit_object_root() {
    // Arrange
    let values = [
        json!({ "type": "array" }),
        json!({ "type": ["array", "null"] }),
        json!({ "$ref": "#/$defs/result", "$defs": { "result": { "type": "object" } } }),
    ];

    // Act
    let schemas = values.map(|value| OutputSchema::new(value).expect("schema should be valid"));

    // Assert
    assert!(schemas.iter().all(|schema| !schema.has_object_root()));
}

#[test]
fn rejects_oversized_schema() {
    // Arrange
    let value = json!({ "description": "x".repeat(SCHEMA_LIMIT_BYTES) });

    // Act
    let error = OutputSchema::new(value).expect_err("oversized schema should fail");

    // Assert
    assert_eq!(error, OutputSchemaError::TooLarge);
    assert_eq!(error.to_string(), "output schema exceeds the size limit");
    assert_eq!(error.clone(), error);
}

#[test]
fn rejects_invalid_schema() {
    // Arrange
    let value = json!({ "type": "not-a-json-type" });

    // Act
    let error = OutputSchema::new(value).expect_err("invalid schema should fail");

    // Assert
    assert!(matches!(error, OutputSchemaError::Invalid { .. }));
    assert!(error.to_string().starts_with("invalid output schema:"));
}

#[test]
fn accepts_linear_regex_pattern() {
    // Arrange
    let value = json!({
        "type": "string",
        "pattern": "^(a+)+$"
    });

    // Act
    let schema = OutputSchema::new(value).expect("linear regex should compile");

    // Assert
    assert!(schema.parse_and_validate(r#""aaaa""#).is_ok());
}

#[test]
fn rejects_backtracking_regex_pattern() {
    // Arrange
    let value = json!({
        "type": "string",
        "pattern": "(?=unsafe-lookaround)"
    });

    // Act
    let error = OutputSchema::new(value).expect_err("lookaround should be rejected");

    // Assert
    assert!(matches!(
        error,
        OutputSchemaError::Invalid { reason } if reason.contains("regex")
    ));
}

#[test]
fn rejects_regex_exceeding_compiled_size_limit() {
    // Arrange
    let value = json!({
        "type": "string",
        "pattern": "a{100000}"
    });

    // Act
    let error = OutputSchema::new(value).expect_err("oversized regex should be rejected");

    // Assert
    assert!(matches!(error, OutputSchemaError::Invalid { .. }));
}

#[test]
fn rejects_nested_external_reference() {
    // Arrange
    let value = json!({
        "allOf": [
            { "$ref": "https://example.com/schema.json" }
        ]
    });

    // Act
    let error = OutputSchema::new(value).expect_err("external reference should fail");

    // Assert
    assert_eq!(error, OutputSchemaError::ExternalReference);
    assert_eq!(
        error.to_string(),
        "output schema contains an external reference"
    );
}

#[test]
fn rejects_external_dynamic_reference() {
    // Arrange
    let value = json!({
        "$dynamicRef": "https://example.com/schema.json"
    });

    // Act
    let error = OutputSchema::new(value).expect_err("external dynamic reference should fail");

    // Assert
    assert_eq!(error, OutputSchemaError::ExternalReference);
}

#[test]
fn accepts_external_reference_as_literal_instance_data() {
    // Arrange
    let literal = json!({ "$ref": "https://example.com/value" });
    let value = json!({ "const": literal });

    // Act
    let schema = OutputSchema::new(value).expect("literal reference should be valid");
    let output = schema
        .parse_and_validate(r#"{"$ref":"https://example.com/value"}"#)
        .expect("matching literal should validate");

    // Assert
    assert_eq!(output, literal);
}

#[test]
fn rejects_missing_local_reference_as_invalid() {
    // Arrange
    let value = json!({ "$ref": "#/$defs/missing" });

    // Act
    let error = OutputSchema::new(value).expect_err("missing reference should fail");

    // Assert
    assert!(matches!(error, OutputSchemaError::Invalid { .. }));
}

#[test]
fn accepts_nested_local_reference() {
    // Arrange
    let value = json!({
        "$defs": {
            "name": { "type": "string" }
        },
        "type": "object",
        "properties": {
            "name": { "$ref": "#/$defs/name" }
        }
    });

    // Act
    let schema = OutputSchema::new(value).expect("schema should be valid");

    // Assert
    assert!(schema.has_object_root());
}

#[test]
fn validates_root_local_reference() {
    // Arrange
    let value = json!({
        "$defs": {
            "result": {
                "type": "object",
                "required": ["name"],
                "properties": {
                    "name": { "type": "string" }
                }
            }
        },
        "$ref": "#/$defs/result"
    });

    // Act
    let schema = OutputSchema::new(value).expect("schema should be valid");
    let output = schema
        .parse_and_validate(r#"{"name":"Ada"}"#)
        .expect("output should be valid");

    // Assert
    assert_eq!(output, json!({ "name": "Ada" }));
    assert!(!schema.has_object_root());
}

#[test]
fn parses_valid_structured_output() {
    // Arrange
    let schema = OutputSchema::new(object_schema()).expect("schema should be valid");

    // Act
    let value = schema
        .parse_and_validate(r#"{"name":"Ada"}"#)
        .expect("output should be valid");

    // Assert
    assert_eq!(value, json!({ "name": "Ada" }));
}

#[test]
fn rejects_malformed_structured_output() {
    // Arrange
    let schema = OutputSchema::new(object_schema()).expect("schema should be valid");

    // Act
    let error = schema
        .parse_and_validate("not JSON")
        .expect_err("malformed output should fail");
    let empty = schema
        .parse_and_validate("  ")
        .expect_err("empty output should fail");
    let unbalanced = schema
        .parse_and_validate("prose } then {")
        .expect_err("unbalanced output should fail");

    // Assert
    assert!(matches!(
        &error,
        OutputValidationError::InvalidJson(reason)
            if reason.contains("content starts with 'n'") && reason.contains("8 bytes")
    ));
    assert!(matches!(
        empty,
        OutputValidationError::InvalidJson(reason) if reason.contains("content is empty")
    ));
    assert!(matches!(unbalanced, OutputValidationError::InvalidJson(_)));
}

#[test]
fn parses_fenced_or_prose_wrapped_structured_output() {
    // Arrange
    let schema = OutputSchema::new(object_schema()).expect("schema should be valid");

    // Act
    let fenced = schema
        .parse_and_validate("```json\n{\"name\":\"Ada\"}\n```")
        .expect("fenced output should parse");
    let prose = schema
        .parse_and_validate("Here is the object: {\"name\":\"Ada\"} Let me know.")
        .expect("prose-wrapped output should parse");
    let invalid_embedded = schema
        .parse_and_validate("```json\n{\"name\": Ada}\n```")
        .expect_err("malformed embedded output should fail");
    let violating = schema
        .parse_and_validate("```json\n{\"name\":1}\n```")
        .expect_err("embedded output still validates against the schema");

    // Assert
    assert_eq!(fenced, json!({ "name": "Ada" }));
    assert_eq!(prose, json!({ "name": "Ada" }));
    assert!(matches!(
        invalid_embedded,
        OutputValidationError::InvalidJson(_)
    ));
    assert!(matches!(
        violating,
        OutputValidationError::SchemaViolation { .. }
    ));
}

/// Returns a schema requiring only a string `answer`, beside an optional
/// `notes` array, as Agentty's session turns do.
fn text_answer_schema() -> OutputSchema {
    OutputSchema::new(json!({
        "type": "object",
        "properties": {
            "answer": { "type": "string" },
            "notes": { "type": "array", "items": { "type": "string" } }
        },
        "required": ["answer"],
        "additionalProperties": false
    }))
    .expect("schema should be valid")
}

#[test]
fn strips_leading_reasoning_before_parsing() {
    // Arrange
    let schema = OutputSchema::new(object_schema()).expect("schema should be valid");

    // Act
    let tagged = schema
        .parse_and_validate("<think>\nThe user wants {a name}.\n</think>\n\n{\"name\":\"Ada\"}")
        .expect("tagged reasoning should be dropped");
    let unopened = schema
        .parse_and_validate("A template opened it {}.\n</think>{\"name\":\"Ada\"}")
        .expect("reasoning a template opened should be dropped");
    let unclosed = schema
        .parse_and_validate("<think>{\"name\":\"Ada\"} is a guess")
        .expect_err("an unclosed block is all reasoning");

    // Assert
    assert_eq!(tagged, json!({ "name": "Ada" }));
    assert_eq!(unopened, json!({ "name": "Ada" }));
    assert!(matches!(
        unclosed,
        OutputValidationError::InvalidJson(reason) if reason.contains("content is empty")
    ));
}

#[test]
fn strip_reasoning_drops_only_reasoning_that_leads_the_answer() {
    // Arrange
    let answer_with_tags = "Wrap reasoning in <think></think> tags.";

    // Act / Assert
    assert_eq!(strip_reasoning("  plain"), "  plain");
    assert_eq!(strip_reasoning(answer_with_tags), answer_with_tags);
    assert_eq!(
        strip_reasoning(" <THINK>a</THINK>\n<thinking>b</thinking> é answer"),
        "é answer"
    );
    assert_eq!(
        strip_reasoning("a\n</Thinking>\n<think>b</think>answer"),
        "answer"
    );
    assert_eq!(strip_reasoning("</think> answer"), "answer");
    assert_eq!(strip_reasoning("<think>never closed"), "");
}

#[test]
fn strip_reasoning_keeps_a_lone_closing_tag_that_is_answer_text() {
    // Arrange
    let inline = "Models end reasoning with </think> before answering.";
    let object = "{\"answer\": \"a\n</think>\nb\"}";
    let fenced = "```text\n</think>\n```";

    // Act / Assert
    assert_eq!(strip_reasoning(inline), inline);
    assert_eq!(strip_reasoning(object), object);
    assert_eq!(strip_reasoning(fenced), fenced);
}

#[test]
fn accepts_a_plain_text_reply_under_a_schema_requiring_only_answer() {
    // Arrange
    let schema = text_answer_schema();

    // Act
    let plain = schema
        .parse_and_validate("\n\nhi there\n")
        .expect("a plain reply should stand as the answer");
    let reasoned = schema
        .parse_and_validate("<think>Say hi.</think>\n\nhi")
        .expect("a reasoned plain reply should stand as the answer");
    let number = schema
        .parse_and_validate("42")
        .expect("a reply that parses as a JSON number is still text");
    let code = schema
        .parse_and_validate("Use `fn main() {}` here.")
        .expect("braces in prose do not make an object");
    let object = schema
        .parse_and_validate(r#"{"answer":"hi","notes":["n"]}"#)
        .expect("an object still parses");
    let tag_in_object = schema
        .parse_and_validate(r#"{"answer":"Close the block with </think>."}"#)
        .expect("a closing tag inside the answer is its text");
    let tag_in_text = schema
        .parse_and_validate("Models end reasoning with </think> before answering.")
        .expect("a closing tag inside a plain reply is its text");

    // Assert
    assert_eq!(plain, json!({ "answer": "hi there" }));
    assert_eq!(reasoned, json!({ "answer": "hi" }));
    assert_eq!(number, json!({ "answer": "42" }));
    assert_eq!(code, json!({ "answer": "Use `fn main() {}` here." }));
    assert_eq!(object, json!({ "answer": "hi", "notes": ["n"] }));
    assert_eq!(
        tag_in_object,
        json!({ "answer": "Close the block with </think>." })
    );
    assert_eq!(
        tag_in_text,
        json!({ "answer": "Models end reasoning with </think> before answering." })
    );
}

#[test]
fn corrects_attempted_objects_and_other_schemas_instead_of_reading_text() {
    // Arrange
    let schema = text_answer_schema();
    let named = OutputSchema::new(object_schema()).expect("schema should be valid");
    let numeric = OutputSchema::new(json!({
        "type": "object",
        "properties": { "answer": { "type": "integer" } },
        "required": ["answer"]
    }))
    .expect("schema should be valid");

    // Act
    let violating = schema
        .parse_and_validate(r#"{"answer":1}"#)
        .expect_err("an object violating the schema should fail");
    let malformed = schema
        .parse_and_validate("{\"answer\": \"hi")
        .expect_err("a malformed object should fail");
    let fenced = schema
        .parse_and_validate("```json\n{\"answer\": hi}\n```")
        .expect_err("a malformed fenced object should fail");
    let fenced_unquoted = schema
        .parse_and_validate("```json\n{answer: hi}\n```")
        .expect_err("a fenced object with an unquoted key should fail");
    let fenced_violating = schema
        .parse_and_validate("```json\n{\"answer\": 1}\n```")
        .expect_err("a fenced object violating the schema should fail");
    let embedded = schema
        .parse_and_validate(
            "Here is my answer:\n```json\n{\"answer\": \"hi\", \"notes\": \"one\"}\n```",
        )
        .expect_err("prose around an object violating the schema should fail");
    let embedded_malformed = schema
        .parse_and_validate("Here is my answer:\n```json\n{\"answer\": \"a\nb\"}\n```")
        .expect_err("prose around a malformed object should fail");
    let blank = schema
        .parse_and_validate("<think>only reasoning</think>  ")
        .expect_err("a blank reply should fail");
    let other_schema = named
        .parse_and_validate("hi")
        .expect_err("a plain reply needs an answer-only schema");
    let rejected_text = numeric
        .parse_and_validate("hi")
        .expect_err("the text answer still validates against the schema");
    let rejected_number = numeric
        .parse_and_validate("4.5")
        .expect_err("a rejected text answer reports the parsed value's violation");

    // Assert
    assert!(matches!(
        violating,
        OutputValidationError::SchemaViolation { .. }
    ));
    assert!(matches!(malformed, OutputValidationError::InvalidJson(_)));
    assert!(matches!(fenced, OutputValidationError::InvalidJson(_)));
    assert!(matches!(
        fenced_unquoted,
        OutputValidationError::InvalidJson(_)
    ));
    assert!(matches!(
        fenced_violating,
        OutputValidationError::SchemaViolation { .. }
    ));
    assert!(matches!(
        embedded,
        OutputValidationError::SchemaViolation { .. }
    ));
    assert!(matches!(
        embedded_malformed,
        OutputValidationError::InvalidJson(_)
    ));
    assert!(matches!(blank, OutputValidationError::InvalidJson(_)));
    assert!(matches!(
        other_schema,
        OutputValidationError::InvalidJson(_)
    ));
    assert!(matches!(
        rejected_text,
        OutputValidationError::InvalidJson(_)
    ));
    assert!(matches!(
        rejected_number,
        OutputValidationError::SchemaViolation { .. }
    ));
}

#[test]
fn rejects_oversized_structured_output() {
    // Arrange
    let schema = OutputSchema::new(object_schema()).expect("schema should be valid");
    let output = "x".repeat(RESPONSE_CONTENT_LIMIT_BYTES + 1);

    // Act
    let error = schema
        .parse_and_validate(&output)
        .expect_err("oversized output should fail");

    // Assert
    assert_eq!(error, OutputValidationError::TooLarge);
}

#[test]
fn rejects_oversized_structured_value() {
    // Arrange
    let schema = OutputSchema::new(json!({ "type": "string" })).expect("schema should be valid");
    let output = Value::String("x".repeat(RESPONSE_CONTENT_LIMIT_BYTES));

    // Act
    let error = schema
        .validate_value(&output)
        .expect_err("oversized output should fail");

    // Assert
    assert_eq!(error, OutputValidationError::TooLarge);
}

#[test]
fn validates_bounded_structured_value_against_the_schema() {
    // Arrange
    let schema = OutputSchema::new(json!({ "type": "string" })).expect("schema should be valid");

    // Act
    let valid = schema.validate_value(&Value::String("Ada".to_string()));
    let invalid = schema.validate_value(&json!(7));

    // Assert
    assert_eq!(valid, Ok(()));
    assert!(matches!(
        invalid,
        Err(OutputValidationError::SchemaViolation { .. })
    ));
}

#[test]
fn flushes_content_size_writer() {
    // Arrange
    let mut writer = ContentSizeWriter { bytes_written: 0 };

    // Act
    let result = writer.flush();

    // Assert
    assert!(result.is_ok());
}

#[test]
fn reports_nested_schema_violation() {
    // Arrange
    let schema = OutputSchema::new(object_schema()).expect("schema should be valid");

    // Act
    let error = schema
        .parse_and_validate(r#"{"name":42}"#)
        .expect_err("schema violation should fail");

    // Assert
    assert!(matches!(
        error,
        OutputValidationError::SchemaViolation { path, reason }
            if path == "/name" && reason.contains("string")
    ));
}

#[test]
fn bounds_long_schema_violation_path() {
    // Arrange
    let schema = OutputSchema::new(json!({
        "type": "object",
        "additionalProperties": { "type": "string" }
    }))
    .expect("schema should be valid");
    let property = "x".repeat(DIAGNOSTIC_LIMIT_CHARS);
    let output = format!(r#"{{"{property}":42}}"#);

    // Act
    let error = schema
        .parse_and_validate(&output)
        .expect_err("schema violation should fail");

    // Assert
    assert!(matches!(
        error,
        OutputValidationError::SchemaViolation { path, reason }
            if path == format!("/{} ...", "x".repeat(DIAGNOSTIC_LIMIT_CHARS - 1))
                && reason.contains("string")
    ));
}

#[test]
fn reports_root_schema_violation() {
    // Arrange
    let schema = OutputSchema::new(object_schema()).expect("schema should be valid");

    // Act
    let error = schema
        .parse_and_validate("[]")
        .expect_err("root schema violation should fail");

    // Assert
    assert!(matches!(
        error,
        OutputValidationError::SchemaViolation { path, .. } if path == "$"
    ));
}

#[test]
fn reports_missing_required_property() {
    // Arrange
    let schema = OutputSchema::new(object_schema()).expect("schema should be valid");

    // Act
    let error = schema
        .parse_and_validate("{}")
        .expect_err("missing required property should fail");

    // Assert
    assert!(matches!(
        error,
        OutputValidationError::SchemaViolation { reason, .. }
            if reason.contains("required")
    ));
}

#[test]
fn reports_disallowed_additional_property() {
    // Arrange
    let schema = OutputSchema::new(object_schema()).expect("schema should be valid");

    // Act
    let error = schema
        .parse_and_validate(r#"{"name":"Ada","role":"engineer"}"#)
        .expect_err("additional property should fail");

    // Assert
    assert!(matches!(
        error,
        OutputValidationError::SchemaViolation { reason, .. }
            if reason.contains("Additional properties")
    ));
}

#[test]
fn violation_by_a_long_value_names_the_constraint_instead_of_the_value() {
    // Arrange
    let schema = OutputSchema::new(json!({
        "type": "object",
        "properties": {
            "name": { "type": "string", "maxLength": 600 }
        }
    }))
    .expect("schema should be valid");
    let long_name = json!({ "name": "é".repeat(601) }).to_string();
    let short_schema = OutputSchema::new(json!({
        "type": "object",
        "properties": {
            "name": { "type": "string", "maxLength": 2 }
        }
    }))
    .expect("schema should be valid");

    // Act
    let masked = schema
        .parse_and_validate(&long_name)
        .expect_err("an over-long string should fail");
    let quoted = short_schema
        .parse_and_validate(r#"{"name":"Ada"}"#)
        .expect_err("an over-long string should fail");

    // Assert
    assert_eq!(
        masked,
        OutputValidationError::SchemaViolation {
            path: "/name".to_string(),
            reason: "value is longer than 600 characters".to_string(),
        }
    );
    assert_eq!(
        quoted,
        OutputValidationError::SchemaViolation {
            path: "/name".to_string(),
            reason: "\"Ada\" is longer than 2 characters".to_string(),
        }
    );
}

#[test]
fn bounds_long_diagnostic() {
    // Arrange
    let reason = "é".repeat(DIAGNOSTIC_LIMIT_CHARS + 1);

    // Act
    let summary = bounded_diagnostic(reason);

    // Assert
    assert_eq!(
        summary,
        format!("{} ...", "é".repeat(DIAGNOSTIC_LIMIT_CHARS))
    );
}
