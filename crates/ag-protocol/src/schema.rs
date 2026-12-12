//! JSON Schema generation and transport-compatibility normalization for the
//! structured response protocol.

use std::collections::BTreeSet;

use serde_json::Value;

use super::graph_proposal::GraphProposalResponse;
use super::model::{
    AgentResponse, ProtocolRequestProfile, ReviewMetadata, SessionTurnKind, UtilityResponse,
    questions_field_description,
};
use super::question::QuestionItem;
use super::review::FocusedReview;

/// Selects how a provider transport lists `required` schema properties.
///
/// Providers disagree on what a valid schema looks like. Codex rejects schemas
/// whose `properties` contain keys missing from `required`, so it needs every
/// key listed. Validators that enforce `required` literally, such as Claude,
/// must only demand `answer`; listing optional keys there rejects ordinary
/// replies that omit optional array fields, even though the parser accepts
/// them through `#[serde(default)]`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SchemaRequiredPolicy {
    /// Lists every `properties` key in `required` for Codex compatibility.
    AllProperties,
    /// Lists only the minimum protocol keys the parser insists on.
    MinimumProtocolKeys,
}

/// Returns the JSON Schema used for structured assistant output.
///
/// The returned value is passed directly to providers that support enforced
/// output schemas. It starts from the self-descriptive response schema and then
/// applies compatibility normalization required by schema-enforcing agents.
/// `required_policy` selects how strictly optional protocol keys are demanded.
pub fn agent_response_output_schema(required_policy: SchemaRequiredPolicy) -> Value {
    let mut value = agent_response_json_schema();
    normalize_schema_for_transport(&mut value, required_policy);

    value
}

/// Returns the output schema selected for one protocol request profile.
///
/// A session turn's schema offers every optional field, as for a turn of
/// no particular kind; [`turn_output_schema`] offers only the fields one
/// [`SessionTurnKind`] uses.
pub fn protocol_output_schema(
    profile: ProtocolRequestProfile,
    required_policy: SchemaRequiredPolicy,
) -> Value {
    output_schema(profile, None, required_policy)
}

/// Returns the output schema selected for one protocol request profile,
/// whose session-turn schema offers only the optional fields its
/// `session_turn` kind uses; other profiles ignore the kind.
pub fn turn_output_schema(
    profile: ProtocolRequestProfile,
    session_turn: SessionTurnKind,
    required_policy: SchemaRequiredPolicy,
) -> Value {
    output_schema(profile, Some(session_turn), required_policy)
}

/// Returns [`protocol_output_schema`] with the bounds of a usable
/// clarification question declared on [`QuestionItem`]: a nonempty `text`
/// of at most [`QuestionItem::MAX_TEXT_CHARS`] characters, and at most
/// [`QuestionItem::MAX_OPTIONS`] `options`, each nonempty and at most
/// [`QuestionItem::MAX_OPTION_CHARS`] characters. A profile without
/// questions returns the transport schema unchanged.
///
/// For a transport that validates the answer against this schema itself
/// and asks the model again when it fails, so a degenerate question is
/// corrected rather than shown to the user. The schema
/// [`protocol_output_schema`] returns leaves the bounds out because not every
/// provider accepts `minLength`, `maxLength`, or `maxItems` in a schema it
/// enforces.
pub fn bounded_protocol_output_schema(
    profile: ProtocolRequestProfile,
    required_policy: SchemaRequiredPolicy,
) -> Value {
    with_question_bounds(protocol_output_schema(profile, required_policy))
}

/// Returns [`turn_output_schema`] with the question bounds
/// [`bounded_protocol_output_schema`] adds.
pub fn bounded_turn_output_schema(
    profile: ProtocolRequestProfile,
    session_turn: SessionTurnKind,
    required_policy: SchemaRequiredPolicy,
) -> Value {
    with_question_bounds(turn_output_schema(profile, session_turn, required_policy))
}

/// Returns the transport schema for `profile`, keeping only the optional
/// session-turn fields `session_turn` offers, or all of them for `None`.
fn output_schema(
    profile: ProtocolRequestProfile,
    session_turn: Option<SessionTurnKind>,
    required_policy: SchemaRequiredPolicy,
) -> Value {
    let mut schema = protocol_schema(profile, session_turn);
    normalize_schema_for_transport(&mut schema, required_policy);

    schema
}

/// Declares the bounds of a usable clarification question in `schema`,
/// which is returned unchanged when it has no questions.
fn with_question_bounds(mut schema: Value) -> Value {
    let text = "/$defs/QuestionItem/properties/text";
    let options = "/$defs/QuestionItem/properties/options";
    let option = "/$defs/QuestionItem/properties/options/items";
    let bounds = [
        (text, "minLength", 1),
        (text, "maxLength", QuestionItem::MAX_TEXT_CHARS),
        (options, "maxItems", QuestionItem::MAX_OPTIONS),
        (option, "minLength", 1),
        (option, "maxLength", QuestionItem::MAX_OPTION_CHARS),
    ];
    for (pointer, keyword, bound) in bounds {
        if let Some(field) = schema.pointer_mut(pointer).and_then(Value::as_object_mut) {
            field.insert(keyword.to_string(), Value::from(bound));
        }
    }

    schema
}

/// Returns the prompt-facing schema selected for one protocol request profile.
///
/// A session turn's copy offers every optional field: the envelope that
/// embeds it is rendered without the turn's kind, and the parser accepts
/// every field whatever the kind.
pub(crate) fn protocol_json_schema_json(profile: ProtocolRequestProfile) -> String {
    stringify_schema_json(&protocol_schema(profile, None))
}

/// Optional session-turn fields, each offered only to the
/// [`SessionTurnKind`] whose prompt uses it.
const OPTIONAL_SESSION_TURN_FIELDS: [&str; 3] =
    ["graph_directives", "notes", "review_comment_outcomes"];

/// Selects a task-specific schema before provider normalization. A session
/// turn of a `session_turn` kind keeps only the optional fields that kind
/// offers; `None` keeps them all.
fn protocol_schema(
    profile: ProtocolRequestProfile,
    session_turn: Option<SessionTurnKind>,
) -> Value {
    match profile {
        ProtocolRequestProfile::FocusedReview => focused_review_json_schema(),
        ProtocolRequestProfile::GraphProposal => {
            let mut schema = serde_json::json!(schemars::schema_for!(GraphProposalResponse));
            normalize_proposal_unions(&mut schema);
            inject_additional_properties_false(&mut schema);

            schema
        }
        ProtocolRequestProfile::SessionTurn => {
            let mut schema = agent_response_json_schema();
            if let Some(session_turn) = session_turn {
                keep_session_turn_fields(&mut schema, session_turn);
            }

            schema
        }
        ProtocolRequestProfile::UtilityPrompt => {
            serde_json::json!(schemars::schema_for!(UtilityResponse))
        }
        ProtocolRequestProfile::ReviewMetadata => {
            serde_json::json!(schemars::schema_for!(ReviewMetadata))
        }
    }
}

/// Removes from a session-turn `schema` each optional field that
/// `session_turn` does not offer, and every definition that only the
/// removed fields referenced.
fn keep_session_turn_fields(schema: &mut Value, session_turn: SessionTurnKind) {
    let offered = session_turn.optional_field();
    if let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        properties.retain(|name, _| {
            !OPTIONAL_SESSION_TURN_FIELDS.contains(&name.as_str()) || offered == Some(name.as_str())
        });
    }
    remove_unreferenced_definitions(schema);
}

/// Removes every `$defs` entry of `schema` that no reference reaches from
/// outside `$defs`, directly or through other definitions.
fn remove_unreferenced_definitions(schema: &mut Value) {
    let mut pending = Vec::new();
    let roots = schema
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| key.as_str() != "$defs");
    for (_, value) in roots {
        collect_definition_references(value, &mut pending);
    }
    let mut reachable = BTreeSet::new();
    while let Some(name) = pending.pop() {
        if let Some(definition) = schema.pointer(&format!("/$defs/{name}"))
            && reachable.insert(name)
        {
            collect_definition_references(definition, &mut pending);
        }
    }
    if let Some(definitions) = schema.get_mut("$defs").and_then(Value::as_object_mut) {
        definitions.retain(|name, _| reachable.contains(name));
    }
}

/// Pushes the name of every `$defs` entry that `value` references.
fn collect_definition_references(value: &Value, names: &mut Vec<String>) {
    match value {
        Value::Object(object) => {
            for (key, nested_value) in object {
                match (key.as_str(), nested_value.as_str()) {
                    ("$ref", Some(reference)) => {
                        if let Some(name) = reference.strip_prefix("#/$defs/") {
                            names.push(name.to_string());
                        }
                    }
                    _ => collect_definition_references(nested_value, names),
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_definition_references(item, names);
            }
        }
        _ => {}
    }
}

/// Tagged proposal variants are disjoint. `anyOf` preserves their meaning
/// while avoiding `oneOf`, which structured-output transports do not support.
fn normalize_proposal_unions(value: &mut Value) {
    match value {
        Value::Object(object) => {
            if let Some(variants) = object.remove("oneOf") {
                object.insert("anyOf".to_string(), variants);
            }
            for nested in object.values_mut() {
                normalize_proposal_unions(nested);
            }
        }
        Value::Array(items) => {
            for item in items {
                normalize_proposal_unions(item);
            }
        }
        _ => {}
    }
}

/// Returns the self-descriptive focused-review JSON Schema.
fn focused_review_json_schema() -> Value {
    let schema = schemars::schema_for!(FocusedReview);
    let mut schema_value = serde_json::to_value(schema).unwrap_or(Value::Null);

    inject_additional_properties_false(&mut schema_value);

    schema_value
}

/// Returns the self-descriptive JSON Schema for the response payload.
///
/// This keeps the `schemars` output, whose field descriptions are the
/// model's instructions for filling each field. Every request carries them,
/// so each is one sentence, and the types say which descriptions they drop.
fn agent_response_json_schema() -> Value {
    let schema = schemars::schema_for!(AgentResponse);
    let mut schema_value = serde_json::to_value(schema).unwrap_or(Value::Null);

    inject_dynamic_schema_guidance(&mut schema_value);
    inject_additional_properties_false(&mut schema_value);
    inject_minimum_required_protocol_key(&mut schema_value);

    schema_value
}

/// Injects dynamic prompt guidance that depends on runtime constants into the
/// schema metadata shown to providers.
fn inject_dynamic_schema_guidance(schema: &mut Value) {
    let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) else {
        return;
    };

    let Some(property) = properties
        .get_mut("questions")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    property.insert(
        "description".to_string(),
        Value::String(questions_field_description()),
    );
}

/// Recursively injects `additionalProperties: false` into every schema object
/// that declares `properties` and does not already set `additionalProperties`.
///
/// Most wire-format structs omit `#[serde(deny_unknown_fields)]` so their
/// deserialization tolerates extra fields that LLM providers sometimes add.
/// Focused-review structs are stricter because their dedicated parser must
/// match the direct transport schema. This function restores the
/// `additionalProperties: false` constraint elsewhere so prompt-level guidance
/// still tells models not to add extra fields. Pre-existing
/// `additionalProperties` values (e.g. on map-like schema fields) are
/// preserved.
fn inject_additional_properties_false(value: &mut Value) {
    match value {
        Value::Object(object) => {
            if object.contains_key("properties") && !object.contains_key("additionalProperties") {
                object.insert("additionalProperties".to_string(), Value::Bool(false));
            }

            for nested_value in object.values_mut() {
                inject_additional_properties_false(nested_value);
            }
        }
        Value::Array(array) => {
            for nested_value in array {
                inject_additional_properties_false(nested_value);
            }
        }
        _ => {}
    }
}

/// Ensures the top-level `required` array includes `answer` so the prompt
/// schema rejects `{}` the same way the parser does.
///
/// The parser requires at least one recognized protocol key. The schema is
/// intentionally stricter: it
/// requires `answer` specifically, because models should always include it.
/// If a model omits `answer` but includes another recognized key, the
/// parser still accepts the payload gracefully thanks to `#[serde(default)]`.
fn inject_minimum_required_protocol_key(schema: &mut Value) {
    let Some(object) = schema.as_object_mut() else {
        return;
    };

    let required = object
        .entry("required")
        .or_insert_with(|| Value::Array(Vec::new()));

    let Some(required_array) = required.as_array_mut() else {
        return;
    };

    let already_listed = required_array
        .iter()
        .any(|value| value.as_str() == Some("answer"));

    if !already_listed {
        required_array.push(Value::String("answer".to_string()));
    }
}

/// Normalizes one schema tree for transport-level provider compatibility.
///
/// Claude rejects schemas with a top-level `$schema` URI when its validator
/// cannot resolve that meta-schema. Codex rejects schemas that use `oneOf` for
/// enum-like constants. Schemars can emit both shapes, so this normalizer
/// strips transport-only metadata and rewrites enum fragments to string `enum`
/// definitions. `required_policy` decides whether optional properties are also
/// forced into `required`.
fn normalize_schema_for_transport(value: &mut Value, required_policy: SchemaRequiredPolicy) {
    match value {
        Value::Object(object) => {
            object.remove("$schema");

            for nested_value in object.values_mut() {
                normalize_schema_for_transport(nested_value, required_policy);
            }

            normalize_ref_object_for_codex(object);
            if required_policy == SchemaRequiredPolicy::AllProperties {
                normalize_required_for_codex(object);
            }

            let one_of_values = object
                .get("oneOf")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_object)
                        .map(|item| item.get("const").and_then(Value::as_str))
                        .collect::<Option<Vec<_>>>()
                })
                .map(|option| {
                    option.map(|values| {
                        values
                            .into_iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                    })
                });

            if let Some(Some(enum_variants)) = one_of_values {
                object.remove("oneOf");
                object.insert("type".to_string(), Value::String("string".to_string()));
                object.insert(
                    "enum".to_string(),
                    Value::Array(enum_variants.into_iter().map(Value::String).collect()),
                );
            }
        }
        Value::Array(array) => {
            for nested_value in array {
                normalize_schema_for_transport(nested_value, required_policy);
            }
        }
        _ => {}
    }
}

/// Rewrites one `$ref` schema object to Codex-compatible form.
///
/// Codex rejects sibling keywords alongside `$ref` (for example
/// `{ "$ref": "...", "description": "..." }`), so this keeps only the
/// reference key when present.
fn normalize_ref_object_for_codex(object: &mut serde_json::Map<String, Value>) {
    let Some(reference) = object.get("$ref").cloned() else {
        return;
    };

    object.clear();
    object.insert("$ref".to_string(), reference);
}

/// Ensures all `properties` keys appear in `required` for Codex compatibility.
///
/// Codex rejects schemas where `properties` contains keys not listed in
/// `required`. Schemars omits optional fields from `required`, so this
/// normalizer adds any missing property keys.
fn normalize_required_for_codex(object: &mut serde_json::Map<String, Value>) {
    let Some(properties) = object.get("properties").and_then(Value::as_object) else {
        return;
    };

    let property_keys: Vec<String> = properties.keys().cloned().collect();
    if property_keys.is_empty() {
        return;
    }

    let required = object
        .entry("required")
        .or_insert_with(|| Value::Array(Vec::new()));

    let Some(required_array) = required.as_array_mut() else {
        return;
    };

    for key in &property_keys {
        let already_listed = required_array
            .iter()
            .any(|value| value.as_str() == Some(key));

        if !already_listed {
            required_array.push(Value::String(key.clone()));
        }
    }
}

/// Lists every property of `schema` as required, keeping nullable ones
/// nullable, so every transport demands each key of the object, even under
/// policies that list only minimum protocol keys.
pub(crate) fn require_every_key(schema: &mut schemars::Schema) {
    let keys = schema
        .get("properties")
        .and_then(Value::as_object)
        .map_or_default(|properties| {
            properties
                .keys()
                .cloned()
                .map(Value::String)
                .collect::<Vec<_>>()
        });
    schema.insert("required".into(), Value::Array(keys));
}

/// Removes the title and description that doc comments give `schema`, each
/// of its properties, and each of its variants, so a type whose meaning a
/// task prompt explains costs only its shape in every schema carrying it.
pub(crate) fn without_descriptions(schema: &mut schemars::Schema) {
    let strip = |object: &mut serde_json::Map<String, Value>| {
        object.remove("description");
        object.remove("title");
    };
    let objects = schema.as_object_mut().into_iter();
    for object in objects {
        strip(object);
        let properties = object
            .get_mut("properties")
            .and_then(Value::as_object_mut)
            .into_iter()
            .flat_map(|properties| properties.values_mut());
        for property in properties.filter_map(Value::as_object_mut) {
            strip(property);
        }
        let variants = object
            .get_mut("oneOf")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten();
        for variant in variants.filter_map(Value::as_object_mut) {
            strip(variant);
        }
    }
}

/// Removes the title and description that doc comments give `schema`
/// itself, keeping those of its properties, so a type that the field
/// holding it introduces costs no second introduction.
pub(crate) fn without_own_description(schema: &mut schemars::Schema) {
    schema.remove("description");
    schema.remove("title");
}

/// Pretty-prints one schema document for prompt or transport wiring.
fn stringify_schema_json(schema: &Value) -> String {
    serde_json::to_string_pretty(schema).unwrap_or("null".to_string())
}

#[cfg(test)]
#[path = "schema_test.rs"]
mod tests;
