//! Protocol JSON Schema generation tests for prompt and transport schemas,
//! required keys, and metadata, and the copies of the session-turn and
//! graph-proposal schemas committed under `crates/ag-protocol/schema/`.

use serde_json::Value;

use crate::model::{ProtocolRequestProfile, questions_field_description};
use crate::schema::{
    SchemaRequiredPolicy, agent_response_json_schema, agent_response_output_schema,
    bounded_protocol_output_schema, focused_review_json_schema, inject_additional_properties_false,
    inject_dynamic_schema_guidance, inject_minimum_required_protocol_key,
    normalize_required_for_codex, protocol_json_schema_json, protocol_output_schema,
};

/// Directory of the committed schemas, relative to the repository root.
const COMMITTED_DIRECTORY: &str = "crates/ag-protocol/schema";
/// Environment variable that makes the drift check rewrite the committed
/// schemas.
const UPDATE_VARIABLE: &str = "AGENTTY_PROTOCOL_SCHEMA_UPDATE";
/// Command that regenerates the committed schemas.
const REGENERATE: &str =
    "AGENTTY_PROTOCOL_SCHEMA_UPDATE=1 cargo test --locked -p ag-protocol --lib schema::tests";
/// Unchanged lines shown before and after the changed lines of a stale
/// schema.
const DIFF_CONTEXT_LINES: usize = 3;

#[test]
/// Builds a schema object with required top-level response fields.
fn test_agent_response_output_schema_contains_required_fields() {
    // Arrange / Act
    let schema = agent_response_output_schema(SchemaRequiredPolicy::AllProperties);
    let required_fields = schema
        .get("required")
        .and_then(Value::as_array)
        .expect("schema required fields should exist");
    let properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .expect("schema properties should exist");

    // Assert
    assert!(
        required_fields
            .iter()
            .any(|value| value.as_str() == Some("answer"))
    );
    assert!(
        required_fields
            .iter()
            .any(|value| value.as_str() == Some("questions"))
    );
    assert!(
        required_fields
            .iter()
            .any(|value| value.as_str() == Some("review_comment_outcomes"))
    );
    assert!(
        required_fields
            .iter()
            .any(|value| value.as_str() == Some("notes"))
    );
    assert!(
        required_fields
            .iter()
            .any(|value| value.as_str() == Some("graph_directives"))
    );
    assert_eq!(required_fields.len(), 5);
    assert_eq!(properties.len(), 5);
    assert!(properties.contains_key("answer"));
    assert!(properties.contains_key("graph_directives"));
    assert!(properties.contains_key("notes"));
    assert!(properties.contains_key("questions"));
    assert!(properties.contains_key("review_comment_outcomes"));
}

#[test]
/// Session notes are a plain string array on every transport: Codex lists
/// them as required, other validators leave them optional, and neither gets
/// a keyword a provider might reject.
fn session_notes_are_a_plain_string_array_on_every_transport() {
    for (policy, is_required) in [
        (SchemaRequiredPolicy::AllProperties, true),
        (SchemaRequiredPolicy::MinimumProtocolKeys, false),
    ] {
        // Act
        let schema = protocol_output_schema(ProtocolRequestProfile::SessionTurn, policy);
        let notes = &schema["properties"]["notes"];
        let required = schema["required"].as_array().expect("required keys");

        // Assert
        assert_eq!(notes["type"], "array");
        assert_eq!(notes["items"], serde_json::json!({ "type": "string" }));
        assert_eq!(
            required.contains(&Value::String("notes".to_string())),
            is_required
        );
    }
}

#[test]
/// The bounded schema differs from the committed transport schema only by
/// the question bounds, on every profile that carries questions.
fn bounded_schema_adds_only_the_question_bounds_to_the_transport_schema() {
    for profile in [
        ProtocolRequestProfile::SessionTurn,
        ProtocolRequestProfile::GraphProposal,
    ] {
        // Arrange
        let policy = SchemaRequiredPolicy::MinimumProtocolKeys;
        let mut expected = protocol_output_schema(profile, policy);
        let question = &mut expected["$defs"]["QuestionItem"]["properties"];
        question["text"]["minLength"] = serde_json::json!(1);
        question["text"]["maxLength"] = serde_json::json!(2000);
        question["options"]["maxItems"] = serde_json::json!(5);
        question["options"]["items"]["minLength"] = serde_json::json!(1);
        question["options"]["items"]["maxLength"] = serde_json::json!(300);

        // Act
        let bounded = bounded_protocol_output_schema(profile, policy);

        // Assert
        assert_eq!(bounded, expected);
        assert_ne!(bounded, protocol_output_schema(profile, policy));
    }
}

#[test]
/// A profile whose answers carry no questions keeps its transport schema.
fn bounded_schema_leaves_a_profile_without_questions_unchanged() {
    for profile in [
        ProtocolRequestProfile::FocusedReview,
        ProtocolRequestProfile::ReviewMetadata,
        ProtocolRequestProfile::UtilityPrompt,
    ] {
        // Arrange
        let policy = SchemaRequiredPolicy::MinimumProtocolKeys;

        // Act
        let bounded = bounded_protocol_output_schema(profile, policy);

        // Assert
        assert_eq!(bounded, protocol_output_schema(profile, policy));
    }
}

#[test]
/// The bounded schema accepts an ordinary question, with or without
/// options, and rejects blank or over-long text and unusable options.
fn bounded_schema_accepts_usable_questions_and_rejects_degenerate_ones() {
    // Arrange
    let schema = bounded_protocol_output_schema(
        ProtocolRequestProfile::SessionTurn,
        SchemaRequiredPolicy::MinimumProtocolKeys,
    );
    let validator = jsonschema::validator_for(&schema).expect("valid schema");
    let response = |text: &str, options: Vec<String>| {
        let question = serde_json::json!({"text": text, "options": options});

        serde_json::json!({"answer": "a", "questions": [question]})
    };
    let option = |characters: usize| "é".repeat(characters);
    let usable = [
        response("Which approach should I pursue?", Vec::new()),
        response(&"é".repeat(2000), vec![option(1), option(300)]),
        response("Which?", vec![option(8); 5]),
    ];
    let degenerate = [
        response("", Vec::new()),
        response(&"é".repeat(2001), Vec::new()),
        response("Which?", vec![String::new()]),
        response("Which?", vec![option(301)]),
        response("Which?", vec![option(8); 6]),
    ];

    // Act
    let accepted = usable.map(|response| validator.is_valid(&response));
    let rejected = degenerate.map(|response| !validator.is_valid(&response));

    // Assert
    assert_eq!(accepted, [true; 3]);
    assert_eq!(rejected, [true; 5]);
}

#[test]
/// Leaves a schema untouched when a guidance-carrying property is absent,
/// so injection cannot panic or invent properties for partial schemas.
fn test_inject_dynamic_schema_guidance_skips_absent_properties() {
    // Arrange
    let mut schema = serde_json::json!({
        "properties": {
            "answer": { "type": "string" }
        }
    });
    let mut schema_without_properties = serde_json::json!({ "type": "object" });

    // Act
    inject_dynamic_schema_guidance(&mut schema);
    inject_dynamic_schema_guidance(&mut schema_without_properties);

    // Assert
    assert_eq!(
        schema,
        serde_json::json!({
            "properties": {
                "answer": { "type": "string" }
            }
        })
    );
    assert_eq!(
        schema_without_properties,
        serde_json::json!({ "type": "object" })
    );
}

#[test]
/// Adds `answer` to `required` once and leaves malformed schema shapes
/// untouched.
fn test_inject_minimum_required_protocol_key_handles_existing_and_malformed_required() {
    // Arrange
    let cases = [
        (
            serde_json::json!({ "required": ["answer"] }),
            serde_json::json!({ "required": ["answer"] }),
        ),
        (
            serde_json::json!({ "required": ["questions"] }),
            serde_json::json!({ "required": ["questions", "answer"] }),
        ),
        (
            serde_json::json!({ "required": "answer" }),
            serde_json::json!({ "required": "answer" }),
        ),
        (serde_json::json!(true), serde_json::json!(true)),
    ];

    for (mut schema, expected_schema) in cases {
        // Act
        inject_minimum_required_protocol_key(&mut schema);

        // Assert
        assert_eq!(schema, expected_schema);
    }
}

#[test]
/// Lists every property in `required`, creating the array when missing and
/// leaving empty or malformed shapes untouched.
fn test_normalize_required_for_codex_handles_missing_empty_and_malformed_required() {
    // Arrange
    let cases = [
        (
            serde_json::json!({ "properties": { "answer": {} } }),
            serde_json::json!({ "properties": { "answer": {} }, "required": ["answer"] }),
        ),
        (
            serde_json::json!({ "properties": {} }),
            serde_json::json!({ "properties": {} }),
        ),
        (
            serde_json::json!({ "properties": { "answer": {} }, "required": "answer" }),
            serde_json::json!({ "properties": { "answer": {} }, "required": "answer" }),
        ),
    ];

    for (mut schema, expected_schema) in cases {
        let object = schema.as_object_mut().expect("schema should be an object");

        // Act
        normalize_required_for_codex(object);

        // Assert
        assert_eq!(schema, expected_schema);
    }
}

#[test]
/// Ensures all transport schema object properties are listed in
/// `required`.
fn test_agent_response_output_schema_all_properties_are_required() {
    // Arrange / Act
    let schema = agent_response_output_schema(SchemaRequiredPolicy::AllProperties);

    // Assert
    assert!(
        all_properties_in_required(&schema),
        "every object with `properties` should list all keys in `required`"
    );
}

#[test]
/// Ensures the minimum-key policy demands only `answer`, so validators that
/// enforce `required` literally still accept replies that omit optional
/// protocol keys.
fn test_agent_response_output_schema_minimum_policy_requires_only_answer() {
    // Arrange / Act
    let schema = agent_response_output_schema(SchemaRequiredPolicy::MinimumProtocolKeys);
    let required_fields = schema
        .get("required")
        .and_then(Value::as_array)
        .expect("schema required fields should exist");

    // Assert
    assert_eq!(
        required_fields,
        &vec![Value::String("answer".to_string())],
        "only `answer` should be required; demanding optional response fields rejects ordinary \
         replies that omit them"
    );
}

#[test]
/// Ensures generated schema avoids `oneOf` so Codex `outputSchema`
/// validation accepts the payload.
fn test_agent_response_output_schema_does_not_contain_one_of() {
    // Arrange / Act
    let schema = agent_response_output_schema(SchemaRequiredPolicy::AllProperties);

    // Assert
    assert!(!contains_schema_key(&schema, "oneOf"));
}

#[test]
/// Ensures generated transport schemas omit `$schema` metadata so Claude
/// native schema validation does not need a bundled meta-schema resolver.
fn test_agent_response_output_schema_does_not_contain_schema_metadata() {
    // Arrange / Act
    let schema = agent_response_output_schema(SchemaRequiredPolicy::MinimumProtocolKeys);

    // Assert
    assert!(!contains_schema_key(&schema, "$schema"));
}

#[test]
/// Ensures the prompt schema requires `answer` so empty objects are
/// rejected by schema validation the same way the parser rejects them.
fn test_agent_response_json_schema_requires_answer_key() {
    // Arrange / Act
    let schema = agent_response_json_schema();
    let required_fields = schema
        .get("required")
        .and_then(Value::as_array)
        .expect("schema required fields should exist");

    // Assert
    assert!(
        required_fields
            .iter()
            .any(|value| value.as_str() == Some("answer")),
        "prompt schema should require `answer` to align with parser key-presence check"
    );
}

#[test]
/// Ensures every schema object with `properties` declares
/// `additionalProperties: false` so prompt guidance and transport
/// enforcement tell models not to add extra fields.
fn test_agent_response_json_schema_sets_additional_properties_false() {
    // Arrange / Act
    let schema = agent_response_json_schema();

    // Assert
    assert!(
        all_properties_objects_deny_additional(&schema),
        "every object with `properties` should set `additionalProperties: false`"
    );
}

#[test]
/// `inject_additional_properties_false` preserves a pre-existing
/// `additionalProperties` value instead of overwriting it.
fn test_inject_additional_properties_false_preserves_existing_value() {
    // Arrange
    let mut schema = serde_json::json!({
        "type": "object",
        "properties": {
            "extra": { "type": "object", "additionalProperties": { "type": "string" } }
        }
    });

    // Act
    inject_additional_properties_false(&mut schema);

    // Assert - top-level gets injected (was absent)
    assert_eq!(schema["additionalProperties"], Value::Bool(false));
    // Assert - nested keeps its original map-type constraint (was present)
    assert_eq!(
        schema["properties"]["extra"]["additionalProperties"],
        serde_json::json!({ "type": "string" })
    );
}

#[test]
/// Ensures no schema object uses `$ref` with sibling keys.
fn test_agent_response_output_schema_ref_objects_have_no_sibling_keywords() {
    // Arrange / Act
    let schema = agent_response_output_schema(SchemaRequiredPolicy::AllProperties);

    // Assert
    assert!(!contains_ref_with_sibling_keywords(&schema));
}

#[test]
fn focused_review_json_schema_describes_structured_findings() {
    // Arrange / Act
    let schema = focused_review_json_schema();
    let properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .expect("focused review properties should exist");
    let suggestion_properties = schema_definition_properties(&schema, "FocusedReviewSuggestion");

    // Assert
    assert_eq!(
        schema.get("title").and_then(Value::as_str),
        Some("FocusedReview")
    );
    assert_eq!(
        schema.get("additionalProperties"),
        Some(&Value::Bool(false))
    );
    assert!(properties.contains_key("project_impact"));
    assert!(properties.contains_key("suggestions"));
    assert_eq!(
        suggestion_properties.get("additionalProperties"),
        None,
        "definition properties should contain only fields"
    );
    assert!(suggestion_properties.contains_key("details"));
    assert!(suggestion_properties.contains_key("evidence"));
    assert!(suggestion_properties.contains_key("severity"));
    assert_eq!(
        schema["$defs"]["FocusedReviewSuggestion"]["additionalProperties"],
        Value::Bool(false)
    );
    assert!(
        schema["$defs"]["FocusedReviewDecision"]["required"]
            .as_array()
            .expect("prompt decision required fields should exist")
            .contains(&serde_json::json!("suggestion_index"))
    );
}

#[test]
fn focused_review_output_schema_is_transport_compatible() {
    // Arrange / Act
    let schema = protocol_output_schema(
        ProtocolRequestProfile::FocusedReview,
        SchemaRequiredPolicy::AllProperties,
    );

    // Assert
    assert_eq!(schema.get("$schema"), None);
    assert_eq!(
        schema.get("required"),
        Some(&serde_json::json!([
            "project_impact",
            "suggestions",
            "candidate_decisions"
        ]))
    );
    assert_eq!(schema["additionalProperties"], Value::Bool(false));
    assert_eq!(schema["properties"].get("answer"), None);
}

#[test]
/// Keeps response schemas self-descriptive so inline schema docs include
/// explicit top-level `schemars` metadata.
fn test_agent_response_json_schema_preserves_explicit_payload_metadata() {
    // Arrange / Act
    let schema = agent_response_json_schema();

    // Assert
    assert_eq!(
        schema.get("title").and_then(Value::as_str),
        Some("AgentResponse")
    );
    assert_eq!(
        schema.get("description").and_then(Value::as_str),
        Some(
            "Wire-format protocol payload used for schema-driven provider output. Return this \
             object as the entire assistant response payload. Providers that support output \
             schemas (for example, Codex app-server) are asked to emit this object directly."
        )
    );
}

#[test]
/// Keeps nested response-schema models self-descriptive for inline docs.
fn test_agent_response_json_schema_preserves_nested_metadata() {
    // Arrange / Act
    let schema = agent_response_json_schema();
    let question_definition = schema
        .get("$defs")
        .and_then(|value| value.get("QuestionItem"))
        .and_then(Value::as_object)
        .expect("question definition should exist");
    let review_comment_outcome_definition = schema
        .get("$defs")
        .and_then(|value| value.get("ReviewCommentOutcome"))
        .and_then(Value::as_object)
        .expect("review comment outcome definition should exist");
    let review_comment_resolution_definition = schema
        .get("$defs")
        .and_then(|value| value.get("ReviewCommentResolution"))
        .and_then(Value::as_object)
        .expect("review comment resolution definition should exist");

    // Assert
    assert_eq!(
        question_definition.get("title").and_then(Value::as_str),
        Some("QuestionItem")
    );
    assert_eq!(
        review_comment_outcome_definition
            .get("title")
            .and_then(Value::as_str),
        Some("ReviewCommentOutcome")
    );
    assert_eq!(
        review_comment_resolution_definition
            .get("title")
            .and_then(Value::as_str),
        Some("ReviewCommentResolution")
    );
}

#[test]
/// Keeps response-schema fields self-descriptive for inline schema docs.
fn test_agent_response_json_schema_preserves_field_metadata() {
    // Arrange / Act
    let schema = agent_response_json_schema();
    let response_properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .expect("response properties should exist");
    let question_properties = schema_definition_properties(&schema, "QuestionItem");
    let review_comment_outcome_properties =
        schema_definition_properties(&schema, "ReviewCommentOutcome");
    let expected_questions_description = questions_field_description();

    // Assert
    assert_schema_property_title_and_description(
        response_properties,
        "answer",
        "answer",
        "Markdown answer text for delivered work, status updates, or concise completion notes. \
         Keep clarification requests out of this field and emit them through `questions` instead.",
    );
    assert_eq!(
        response_properties
            .get("questions")
            .and_then(|value| value.get("description"))
            .and_then(Value::as_str),
        Some(expected_questions_description.as_str())
    );
    assert_schema_property_title_and_description(
        response_properties,
        "notes",
        "notes",
        "Short notes for the session's shared document: findings, decisions, or hand-offs that \
         other agents of this session need. Emit an empty array unless the prompt explicitly \
         invites session notes.",
    );
    assert_schema_property_title_and_description(
        response_properties,
        "review_comment_outcomes",
        "review_comment_outcomes",
        "Per-thread outcomes for an agent-driven forge comment-resolution turn. Emit an empty \
         array unless the prompt explicitly supplies forge thread IDs. Copy each reported \
         `thread_id` exactly from the prompt.",
    );
    assert_schema_property_title_and_description(
        question_properties,
        "text",
        "text",
        "Human-readable markdown text for this question. Ask one specific actionable question \
         instead of bundling multiple decisions into one item.",
    );
    assert_schema_property_title(question_properties, "options", "options");
    assert_schema_property_title_and_description(
        review_comment_outcome_properties,
        "reply",
        "reply",
        "Concise reply suitable for posting to the forge review thread.",
    );
    assert_schema_property_title_and_description(
        review_comment_outcome_properties,
        "resolution",
        "resolution",
        "Whether the targeted thread was fixed or required no change.",
    );
    assert_schema_property_title_and_description(
        review_comment_outcome_properties,
        "thread_id",
        "thread_id",
        "Opaque forge thread identifier copied exactly from the turn prompt.",
    );
}

#[test]
/// Preserves optional prompt fields in the raw schema instead of forcing
/// transport-only requirements into prompt docs.
fn test_agent_response_json_schema_keeps_optional_question_options() {
    // Arrange / Act
    let schema = agent_response_json_schema();
    let question_definition = schema
        .get("$defs")
        .and_then(|value| value.get("QuestionItem"))
        .and_then(Value::as_object)
        .expect("question definition should exist");
    let question_required_fields = question_definition
        .get("required")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    // Assert
    assert!(
        question_required_fields
            .iter()
            .all(|field| field.as_str() != Some("options")),
        "question schema should keep `options` optional for omitted empty lists"
    );
}

/// Recursively checks whether one JSON value tree contains a schema key.
fn contains_schema_key(value: &Value, key: &str) -> bool {
    match value {
        Value::Object(object) => {
            if object.contains_key(key) {
                return true;
            }

            object
                .values()
                .any(|nested_value| contains_schema_key(nested_value, key))
        }
        Value::Array(array) => array
            .iter()
            .any(|nested_value| contains_schema_key(nested_value, key)),
        _ => false,
    }
}

/// Recursively checks whether any `$ref` object has extra sibling keys.
fn contains_ref_with_sibling_keywords(value: &Value) -> bool {
    match value {
        Value::Object(object) => {
            if object.contains_key("$ref") && object.len() > 1 {
                return true;
            }

            object.values().any(contains_ref_with_sibling_keywords)
        }
        Value::Array(array) => array.iter().any(contains_ref_with_sibling_keywords),
        _ => false,
    }
}

/// Recursively checks that every object with `properties` lists all
/// property keys in `required`.
fn all_properties_in_required(value: &Value) -> bool {
    match value {
        Value::Object(object) => {
            if let Some(properties) = object.get("properties").and_then(Value::as_object) {
                let required_keys: Vec<&str> = object
                    .get("required")
                    .and_then(Value::as_array)
                    .map_or_default(|array| array.iter().filter_map(Value::as_str).collect());

                for key in properties.keys() {
                    if !required_keys.contains(&key.as_str()) {
                        return false;
                    }
                }
            }

            object.values().all(all_properties_in_required)
        }
        Value::Array(array) => array.iter().all(all_properties_in_required),
        _ => true,
    }
}

/// Recursively checks that every object with `properties` sets
/// `additionalProperties: false`.
fn all_properties_objects_deny_additional(value: &Value) -> bool {
    match value {
        Value::Object(object) => {
            if object.contains_key("properties")
                && object.get("additionalProperties") != Some(&Value::Bool(false))
            {
                return false;
            }

            object.values().all(all_properties_objects_deny_additional)
        }
        Value::Array(array) => array.iter().all(all_properties_objects_deny_additional),
        _ => true,
    }
}

/// Returns the properties object for one named schema definition.
fn schema_definition_properties<'a>(
    schema: &'a Value,
    definition_name: &str,
) -> &'a serde_json::Map<String, Value> {
    schema
        .get("$defs")
        .and_then(|value| value.get(definition_name))
        .and_then(|value| value.get("properties"))
        .and_then(Value::as_object)
        .expect("schema definition properties should exist")
}

/// Asserts one property schema has the expected `title`.
fn assert_schema_property_title(
    properties: &serde_json::Map<String, Value>,
    property_name: &str,
    expected_title: &str,
) {
    assert_eq!(
        properties
            .get(property_name)
            .and_then(|value| value.get("title"))
            .and_then(Value::as_str),
        Some(expected_title)
    );
}

/// Asserts one property schema has the expected `title` and
/// `description`.
fn assert_schema_property_title_and_description(
    properties: &serde_json::Map<String, Value>,
    property_name: &str,
    expected_title: &str,
    expected_description: &str,
) {
    assert_schema_property_title(properties, property_name, expected_title);
    assert_eq!(
        properties
            .get(property_name)
            .and_then(|value| value.get("description"))
            .and_then(Value::as_str),
        Some(expected_description)
    );
}

#[test]
fn utility_schemas_require_only_task_fields_on_every_transport() {
    // Arrange
    for policy in [
        crate::SchemaRequiredPolicy::AllProperties,
        crate::SchemaRequiredPolicy::MinimumProtocolKeys,
    ] {
        for (profile, keys) in [
            (crate::ProtocolRequestProfile::UtilityPrompt, vec!["answer"]),
            (
                crate::ProtocolRequestProfile::ReviewMetadata,
                vec!["description", "is_title_change_significant", "title"],
            ),
        ] {
            // Act
            let schema = crate::protocol_output_schema(profile, policy);
            let properties = schema["properties"].as_object().expect("properties");

            // Assert
            assert_eq!(
                properties.keys().map(String::as_str).collect::<Vec<_>>(),
                keys
            );
            assert_eq!(schema["required"], serde_json::json!(keys));
            assert_eq!(schema["additionalProperties"], false);
        }
    }
}

#[test]
fn committed_schemas_match_the_generated_schemas() {
    // Arrange
    let schemas = committed_schemas();

    // Act
    let stale: Vec<String> = schemas
        .iter()
        .filter(|schema| schema.committed != schema.generated)
        .map(|schema| {
            format!(
                "{COMMITTED_DIRECTORY}/{} is stale:\n{}",
                schema.name,
                line_diff(schema.committed, &schema.generated)
            )
        })
        .collect();

    // Assert
    if std::env::var(UPDATE_VARIABLE).is_ok_and(|update| update == "1") {
        let crate_root = env!("CARGO_MANIFEST_DIR");
        for schema in &schemas {
            std::fs::write(
                format!("{crate_root}/schema/{}", schema.name),
                &schema.generated,
            )
            .expect("the schema should be written");
        }

        return;
    }
    assert!(
        stale.is_empty(),
        "{}\n\nA committed schema no longer matches the generated one. Regenerate the files with \
         `{REGENERATE}` and review the diff. A changed `*.all_properties.json` or \
         `*.minimum_protocol_keys.json` file changes what a model is given, which is a prompt \
         change that `skills/evaluate-prompts/SKILL.md` covers. A changed \
         `session_turn.prompt.json` changes the instruction fingerprint, so every persistent \
         provider conversation receives its full instructions again, once.",
        stale.join("\n\n")
    );
}

/// One committed copy of a generated schema.
struct CommittedSchema {
    /// The text committed under [`COMMITTED_DIRECTORY`].
    committed: &'static str,
    /// The committed text generated from the current types and transforms.
    generated: String,
    /// File name under [`COMMITTED_DIRECTORY`].
    name: &'static str,
}

impl CommittedSchema {
    /// Pairs the committed copy of a transport schema, the schema a model is
    /// given, with the current one, pretty-printed. A transport sends the
    /// compact encoding of the same value, which the committed text
    /// determines byte for byte.
    fn transport(
        name: &'static str,
        committed: &'static str,
        profile: ProtocolRequestProfile,
        policy: SchemaRequiredPolicy,
    ) -> Self {
        let schema = protocol_output_schema(profile, policy);
        let generated = format!(
            "{}\n",
            serde_json::to_string_pretty(&schema).expect("the schema should encode")
        );

        Self {
            committed,
            generated,
            name,
        }
    }

    /// Pairs the committed copy of a prompt-facing schema with the current
    /// one, plus the final newline. It is what the public envelope API embeds
    /// in `PromptSchema` mode, which no provider selects today, so no model
    /// is shown it. The session turn's copy is an input of the instruction
    /// fingerprint, and nothing pins the fingerprint's value: any byte change
    /// here sends the full instructions again, once, to every persistent
    /// provider conversation.
    fn prompt(
        name: &'static str,
        committed: &'static str,
        profile: ProtocolRequestProfile,
    ) -> Self {
        Self {
            committed,
            generated: format!("{}\n", protocol_json_schema_json(profile)),
            name,
        }
    }
}

/// Returns every committed schema beside its current text: the transport
/// schema of the session turn, which user chat turns and graph task nodes
/// share, and of the graph proposal under each [`SchemaRequiredPolicy`],
/// and the session turn's prompt-facing schema.
///
/// Not covered: Anthropic's native JSON mode sends `ag-router`'s
/// `wire_schema` of the transport schema, which moves unsupported keywords
/// such as `format`, `minimum`, and `maxItems` into descriptions, so a
/// change there moves none of these files; so do the instruction sentences
/// a router puts before the schema, whatever the provider command-line
/// tools do with it, and the utility, focused-review, and review-metadata
/// profiles, which graph utility and review nodes use. The native harness
/// is given `bounded_protocol_output_schema`, whose only difference from
/// the transport schema, the question bounds, has its own test above.
///
/// This list is the only inventory of [`COMMITTED_DIRECTORY`]: readers name
/// these files, never every file in the directory, so a file dropped from
/// the list is not read as current.
fn committed_schemas() -> [CommittedSchema; 5] {
    [
        CommittedSchema::transport(
            "session_turn.all_properties.json",
            include_str!("../schema/session_turn.all_properties.json"),
            ProtocolRequestProfile::SessionTurn,
            SchemaRequiredPolicy::AllProperties,
        ),
        CommittedSchema::transport(
            "session_turn.minimum_protocol_keys.json",
            include_str!("../schema/session_turn.minimum_protocol_keys.json"),
            ProtocolRequestProfile::SessionTurn,
            SchemaRequiredPolicy::MinimumProtocolKeys,
        ),
        CommittedSchema::prompt(
            "session_turn.prompt.json",
            include_str!("../schema/session_turn.prompt.json"),
            ProtocolRequestProfile::SessionTurn,
        ),
        CommittedSchema::transport(
            "graph_proposal.all_properties.json",
            include_str!("../schema/graph_proposal.all_properties.json"),
            ProtocolRequestProfile::GraphProposal,
            SchemaRequiredPolicy::AllProperties,
        ),
        CommittedSchema::transport(
            "graph_proposal.minimum_protocol_keys.json",
            include_str!("../schema/graph_proposal.minimum_protocol_keys.json"),
            ProtocolRequestProfile::GraphProposal,
            SchemaRequiredPolicy::MinimumProtocolKeys,
        ),
    ]
}

/// Renders the lines that differ between `committed` and `generated` as one
/// unified hunk with [`DIFF_CONTEXT_LINES`] unchanged lines on each side.
fn line_diff(committed: &str, generated: &str) -> String {
    let old_lines: Vec<&str> = committed.lines().collect();
    let new_lines: Vec<&str> = generated.lines().collect();
    let prefix = old_lines
        .iter()
        .zip(&new_lines)
        .take_while(|(old, new)| old == new)
        .count();
    let suffix = old_lines[prefix..]
        .iter()
        .rev()
        .zip(new_lines[prefix..].iter().rev())
        .take_while(|(old, new)| old == new)
        .count();
    let old_end = old_lines.len() - suffix;
    let new_end = new_lines.len() - suffix;
    if old_end == prefix && new_end == prefix {
        return "only line endings or the final newline differ".to_string();
    }
    let start = prefix.saturating_sub(DIFF_CONTEXT_LINES);
    let trailing = suffix.min(DIFF_CONTEXT_LINES);
    let mut hunk = vec![format!(
        "@@ -{},{} +{},{} @@",
        start + 1,
        old_end + trailing - start,
        start + 1,
        new_end + trailing - start
    )];
    hunk.extend(
        old_lines[start..prefix]
            .iter()
            .map(|line| format!(" {line}")),
    );
    hunk.extend(
        old_lines[prefix..old_end]
            .iter()
            .map(|line| format!("-{line}")),
    );
    hunk.extend(
        new_lines[prefix..new_end]
            .iter()
            .map(|line| format!("+{line}")),
    );
    hunk.extend(
        old_lines[old_end..old_end + trailing]
            .iter()
            .map(|line| format!(" {line}")),
    );

    hunk.join("\n")
}

#[test]
fn line_diff_shows_changed_lines_with_context() {
    // Arrange
    let committed = "a\nb\nc\nd\ne\nf\ng\nh\ni\n";
    let generated = "a\nb\nc\nd\nE\nf\ng\nh\ni\n";

    // Act
    let diff = line_diff(committed, generated);
    let newline_only = line_diff("a\nb\n", "a\r\nb");

    // Assert
    assert_eq!(diff, "@@ -2,7 +2,7 @@\n b\n c\n d\n-e\n+E\n f\n g\n h");
    assert_eq!(
        newline_only,
        "only line endings or the final newline differ"
    );
}
