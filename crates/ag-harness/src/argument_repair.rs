//! Repair of tool-call arguments a model got slightly wrong.
//!
//! A repair changes arguments only where the tool's own parameters schema
//! leaves one reading of them; everything else is left for the tool to
//! accept or reject. It applies to the arguments a tool runs with, never to
//! the arguments recorded and replayed as the model wrote them.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The type names of JSON Schema, the only ones a repair reasons about.
const JSON_TYPES: [&str; 7] = [
    "array", "boolean", "integer", "null", "number", "object", "string",
];

/// One kind of change the harness made to a tool call's arguments before
/// the tool read them, because the tool's parameters schema left one
/// reading of what the model sent. It names the form of the model's
/// mistake, never the argument or its value.
#[derive(
    Clone, Copy, Debug, Deserialize, Eq, Hash, JsonSchema, Ord, PartialEq, PartialOrd, Serialize,
)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ArgumentRepair {
    /// A string holding a JSON object or array became that value.
    DecodedString,
    /// A string holding a number or boolean became that value.
    ConvertedScalar,
    /// An optional property sent as a `null` or empty string its schema
    /// excludes was left out.
    DroppedPlaceholder,
}

/// Repairs `arguments` against `schema`, the JSON Schema they are meant to
/// follow, and returns each kind of change it made, in declaration order
/// and once each; none when it left them as sent:
///
/// - a string where the schema declares types without `string`, holding JSON of
///   a type the schema does declare (an object, an array, a number, or a
///   boolean in any letter case), becomes that value;
/// - an optional property given as `null` where its schema declares types
///   without `null`, or as an empty string its schema cannot accept, is
///   removed, as if left out.
///
/// Declared properties and array items are repaired the same way. A schema
/// that declares no `type` for a value, such as one built from `anyOf`, or
/// a `type` that is not made of JSON Schema type names, such as `STRING`,
/// leaves that value untouched, as does one that accepts the value as sent
/// through `"nullable": true`, `enum`, or `const`. A property the schema does
/// not declare is never removed, even from a closed schema: running without it
/// would silently change what the model asked for, so the tool rejects it.
pub(crate) fn repair(schema: &Value, arguments: &mut Value) -> Vec<ArgumentRepair> {
    let mut repairs = BTreeSet::new();
    repair_value(schema, arguments, &mut repairs);

    repairs.into_iter().collect()
}

/// Repairs `value` against `schema` and adds each kind of change to
/// `repairs`.
fn repair_value(schema: &Value, value: &mut Value, repairs: &mut BTreeSet<ArgumentRepair>) {
    if let Value::String(text) = value
        && let Some(decoded) = decoded_string(schema, text)
    {
        repairs.insert(match decoded {
            Value::Object(_) | Value::Array(_) => ArgumentRepair::DecodedString,
            _ => ArgumentRepair::ConvertedScalar,
        });
        *value = decoded;
    }
    match value {
        Value::Object(fields) => repair_object(schema, fields, repairs),
        Value::Array(items) => {
            if let Some(item_schema) = schema.get("items").filter(|items| items.is_object()) {
                for item in items {
                    repair_value(item_schema, item, repairs);
                }
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

/// Returns the value `text` holds as JSON when `schema` accepts that
/// value's type and no string, and does not list the string itself in
/// `enum` or as `const`.
fn decoded_string(schema: &Value, text: &str) -> Option<Value> {
    let types = declared_types(schema)?;
    if types.is_empty()
        || types.contains(&"string")
        || is_listed(schema, &Value::String(text.to_string()))
    {
        return None;
    }
    let text = text.trim();
    let decoded = if text.eq_ignore_ascii_case("true") {
        Value::Bool(true)
    } else if text.eq_ignore_ascii_case("false") {
        Value::Bool(false)
    } else {
        serde_json::from_str(text).ok()?
    };
    let accepted = match &decoded {
        Value::Object(_) => types.contains(&"object"),
        Value::Array(_) => types.contains(&"array"),
        Value::Bool(_) => types.contains(&"boolean"),
        Value::Number(number) => {
            types.contains(&"number")
                || ((number.is_i64() || number.is_u64()) && types.contains(&"integer"))
        }
        Value::Null | Value::String(_) => false,
    };

    accepted.then_some(decoded)
}

/// Removes the placeholders of `fields` that `schema` settles, repairs the
/// other declared properties, and adds each kind of change to `repairs`.
fn repair_object(
    schema: &Value,
    fields: &mut Map<String, Value>,
    repairs: &mut BTreeSet<ArgumentRepair>,
) {
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return;
    };
    let required = schema.get("required").and_then(Value::as_array);
    let is_required =
        |name: &str| required.is_some_and(|required| required.iter().any(|field| field == name));
    let sent = fields.len();
    fields.retain(|name, value| {
        is_required(name)
            || !properties
                .get(name)
                .is_some_and(|property| is_placeholder(property, value))
    });
    if fields.len() != sent {
        repairs.insert(ArgumentRepair::DroppedPlaceholder);
    }
    for (name, value) in fields.iter_mut() {
        if let Some(property) = properties.get(name) {
            repair_value(property, value, repairs);
        }
    }
}

/// Returns whether `value` stands for "no value" under `property`, the
/// schema of an optional property: a `null` the schema's declared types
/// exclude, or an empty string the schema cannot accept.
///
/// A value the schema lists in `enum` or as `const`, a `null` under
/// `"nullable": true`, and any value under a `type` this module does not
/// understand are never placeholders.
fn is_placeholder(property: &Value, value: &Value) -> bool {
    let Some(types) = declared_types(property) else {
        return false;
    };
    if is_listed(property, value) {
        return false;
    }
    match value {
        Value::Null => {
            !types.is_empty()
                && !types.contains(&"null")
                && property.get("nullable") != Some(&Value::Bool(true))
        }
        Value::String(text) if text.is_empty() => {
            (!types.is_empty() && !types.contains(&"string"))
                || property
                    .get("minLength")
                    .and_then(Value::as_u64)
                    .is_some_and(|shortest| shortest > 0)
                || property.get("enum").is_some_and(Value::is_array)
        }
        _ => false,
    }
}

/// Returns whether `schema` names `value` itself as accepted, in `enum` or
/// as `const`.
fn is_listed(schema: &Value, value: &Value) -> bool {
    schema.get("const") == Some(value)
        || schema
            .get("enum")
            .and_then(Value::as_array)
            .is_some_and(|allowed| allowed.contains(value))
}

/// Returns the JSON types `schema` declares with `type`: none when it
/// declares no type, and `None` when `type` is anything but JSON Schema
/// type names, such as the upper-case names of another schema dialect,
/// whose meaning this module does not judge.
fn declared_types(schema: &Value) -> Option<Vec<&str>> {
    let types = match schema.get("type") {
        None => Vec::new(),
        Some(Value::String(name)) => vec![name.as_str()],
        Some(Value::Array(names)) => names.iter().map(Value::as_str).collect::<Option<_>>()?,
        Some(_) => return None,
    };

    types
        .iter()
        .all(|name| JSON_TYPES.contains(name))
        .then_some(types)
}

#[cfg(test)]
#[path = "argument_repair_test.rs"]
mod tests;
