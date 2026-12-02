//! Repair of tool-call arguments a model got slightly wrong.
//!
//! A repair changes arguments only where the tool's own parameters schema
//! leaves one reading of them; everything else is left for the tool to
//! accept or reject. It applies to the arguments a tool runs with, never to
//! the arguments recorded and replayed as the model wrote them.

use serde_json::{Map, Value};

/// Repairs `arguments` against `schema`, the JSON Schema they are meant to
/// follow, and returns whether it changed them:
///
/// - a string where the schema declares types without `string`, holding JSON of
///   a type the schema does declare (an object, an array, a number, or a
///   boolean in any letter case), becomes that value;
/// - an optional property given as `null` where its schema declares types
///   without `null`, or as an empty string its schema cannot accept, is
///   removed, as if left out;
/// - a property the schema does not declare is removed when the schema is
///   closed with `"additionalProperties": false`.
///
/// Declared properties and array items are repaired the same way. A schema
/// that declares no `type` for a value, such as one built from `anyOf`,
/// leaves that value untouched.
pub(crate) fn repair(schema: &Value, arguments: &mut Value) -> bool {
    let mut changed = false;
    if let Value::String(text) = arguments
        && let Some(decoded) = decoded_string(schema, text)
    {
        *arguments = decoded;
        changed = true;
    }
    match arguments {
        Value::Object(fields) => changed |= repair_object(schema, fields),
        Value::Array(items) => {
            if let Some(item_schema) = schema.get("items").filter(|items| items.is_object()) {
                for item in items {
                    changed |= repair(item_schema, item);
                }
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }

    changed
}

/// Returns the value `text` holds as JSON when `schema` accepts that
/// value's type and no string.
fn decoded_string(schema: &Value, text: &str) -> Option<Value> {
    let types = declared_types(schema);
    if types.is_empty() || types.contains(&"string") {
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

/// Removes the placeholders and undeclared properties of `fields` that
/// `schema` settles, repairs the declared ones, and returns whether it
/// changed anything.
fn repair_object(schema: &Value, fields: &mut Map<String, Value>) -> bool {
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return false;
    };
    let required = schema.get("required").and_then(Value::as_array);
    let is_required =
        |name: &str| required.is_some_and(|required| required.iter().any(|field| field == name));
    // Pattern properties declare names `properties` does not list.
    let closed = schema.get("additionalProperties") == Some(&Value::Bool(false))
        && schema.get("patternProperties").is_none();
    let sent = fields.len();
    fields.retain(|name, value| match properties.get(name) {
        Some(property) => is_required(name) || !is_placeholder(property, value),
        None => !closed,
    });
    let mut changed = fields.len() != sent;
    for (name, value) in fields.iter_mut() {
        if let Some(property) = properties.get(name) {
            changed |= repair(property, value);
        }
    }

    changed
}

/// Returns whether `value` stands for "no value" under `property`, the
/// schema of an optional property: a `null` the schema's declared types
/// exclude, or an empty string the schema cannot accept.
fn is_placeholder(property: &Value, value: &Value) -> bool {
    let types = declared_types(property);
    match value {
        Value::Null => !types.is_empty() && !types.contains(&"null"),
        Value::String(text) if text.is_empty() => {
            (!types.is_empty() && !types.contains(&"string"))
                || property
                    .get("minLength")
                    .and_then(Value::as_u64)
                    .is_some_and(|shortest| shortest > 0)
                || property
                    .get("enum")
                    .and_then(Value::as_array)
                    .is_some_and(|allowed| !allowed.contains(value))
        }
        _ => false,
    }
}

/// Returns the JSON types `schema` declares with `type`, or none when it
/// declares no type.
fn declared_types(schema: &Value) -> Vec<&str> {
    match schema.get("type") {
        Some(Value::String(name)) => vec![name.as_str()],
        Some(Value::Array(names)) => names.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
#[path = "argument_repair_test.rs"]
mod tests;
