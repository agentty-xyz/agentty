//! Tool argument repair tests: what a schema settles is repaired, and
//! everything else is left as sent.

use serde_json::{Value, json};

use crate::argument_repair::{ArgumentRepair, repair};

/// Returns `arguments` after repair against `schema`, and whether the
/// repair changed them.
fn repaired(schema: &Value, mut arguments: Value) -> (Value, bool) {
    let changed = !repair(schema, &mut arguments).is_empty();

    (arguments, changed)
}

#[test]
fn each_kind_of_repair_is_reported_once_and_unrepaired_arguments_report_none() {
    // Arrange
    let schema = json!({
        "type": "object",
        "properties": {
            "filter": {"type": "object"},
            "tags": {"type": "array", "items": {"type": "integer"}},
            "limit": {"type": "integer"},
            "deep": {"type": "boolean"},
            "path": {"type": "string", "minLength": 1},
            "offset": {"type": "integer"}
        }
    });
    let cases = [
        (json!({"limit": 5, "path": "a.rs"}), vec![]),
        (
            json!({"filter": "{}", "tags": "[]"}),
            vec![ArgumentRepair::DecodedString],
        ),
        (
            json!({"limit": "5", "deep": "true", "tags": ["1", "2"]}),
            vec![ArgumentRepair::ConvertedScalar],
        ),
        (
            json!({"path": "", "offset": null}),
            vec![ArgumentRepair::DroppedPlaceholder],
        ),
        (
            json!({"offset": null, "limit": "5", "tags": "[\"1\"]"}),
            vec![
                ArgumentRepair::DecodedString,
                ArgumentRepair::ConvertedScalar,
                ArgumentRepair::DroppedPlaceholder,
            ],
        ),
    ];

    for (mut arguments, expected) in cases {
        // Act
        let repairs = repair(&schema, &mut arguments);

        // Assert
        assert_eq!(repairs, expected, "{arguments}");
    }
    assert_eq!(
        serde_json::to_value([
            ArgumentRepair::DecodedString,
            ArgumentRepair::ConvertedScalar,
            ArgumentRepair::DroppedPlaceholder,
        ])
        .expect("JSON"),
        json!(["decoded_string", "converted_scalar", "dropped_placeholder"])
    );
}

#[test]
fn strings_holding_the_declared_type_are_decoded() {
    // Arrange
    let schema = json!({
        "type": "object",
        "properties": {
            "filter": {"type": "object"},
            "tags": {"type": ["array", "null"]},
            "limit": {"type": "integer"},
            "ratio": {"type": "number"},
            "whole": {"type": "number"},
            "deep": {"type": "boolean"},
            "strict": {"type": "boolean"}
        }
    });
    let arguments = json!({
        "filter": "{\"kind\":\"open\"}",
        "tags": " [\"a\",\"b\"] ",
        "limit": "500",
        "ratio": "0.5",
        "whole": "2",
        "deep": "True",
        "strict": "false"
    });

    // Act
    let (arguments, changed) = repaired(&schema, arguments);

    // Assert
    assert!(changed);
    assert_eq!(
        arguments,
        json!({
            "filter": {"kind": "open"},
            "tags": ["a", "b"],
            "limit": 500,
            "ratio": 0.5,
            "whole": 2,
            "deep": true,
            "strict": false
        })
    );
}

#[test]
fn strings_the_schema_does_not_settle_are_left_as_sent() {
    // Arrange
    let schema = json!({
        "type": "object",
        "properties": {
            "text": {"type": "string"},
            "either": {"type": ["string", "integer"]},
            "untyped": {"description": "anything"},
            "union": {"anyOf": [{"type": "integer"}, {"type": "boolean"}]},
            "odd_type": {"type": 1},
            "limit": {"type": "integer"},
            "fraction": {"type": "integer"},
            "flag": {"type": "boolean"},
            "list": {"type": "array"},
            "object": {"type": "object"},
            "quoted": {"type": "integer"},
            "nothing": {"type": ["integer", "null"]},
            "dialect": {"type": "INTEGER"},
            "mixed": {"type": ["boolean", 1]},
            "listed": {"type": "integer", "enum": [1, "2"]},
            "fixed": {"type": "boolean", "const": "true"}
        }
    });
    let arguments = json!({
        "text": "5",
        "either": "5",
        "untyped": "5",
        "union": "5",
        "odd_type": "5",
        "limit": "five",
        "fraction": "0.5",
        "flag": "1",
        "list": "{}",
        "object": "[]",
        "quoted": "\"5\"",
        "nothing": "null",
        "dialect": "5",
        "mixed": "true",
        "listed": "2",
        "fixed": "true"
    });

    // Act
    let (repaired_arguments, changed) = repaired(&schema, arguments.clone());

    // Assert
    assert!(!changed);
    assert_eq!(repaired_arguments, arguments);
}

#[test]
fn optional_placeholders_the_schema_excludes_read_as_left_out() {
    // Arrange
    let schema = json!({
        "type": "object",
        "properties": {
            "path": {"type": "string", "minLength": 1},
            "side": {"type": "string", "enum": ["base", "head"]},
            "limit": {"type": "integer"},
            "offset": {"type": "integer"},
            "query": {"type": "string"}
        }
    });
    let arguments = json!({"path": "", "side": "", "limit": "", "offset": null, "query": "needle"});

    // Act
    let (arguments, changed) = repaired(&schema, arguments);

    // Assert
    assert!(changed);
    assert_eq!(arguments, json!({"query": "needle"}));
}

#[test]
fn placeholders_the_schema_accepts_or_requires_are_left_as_sent() {
    // Arrange
    let schema = json!({
        "type": "object",
        "properties": {
            "command": {"type": "string", "minLength": 1},
            "path": {"type": "string"},
            "note": {"type": "string", "minLength": 0},
            "mode": {"type": "string", "enum": ["", "fast"]},
            "cursor": {"type": ["string", "null"]},
            "untyped": {"description": "anything"},
            "count": {"type": "integer"},
            "assignee": {"type": "string", "nullable": true},
            "label": {"type": "string", "enum": ["a", null]},
            "cleared": {"type": "string", "const": null},
            "blank": {"type": "integer", "const": ""},
            "dialect": {"type": "STRING"},
            "dialect_null": {"type": "INTEGER"},
            "mixed": {"type": ["integer", 1]},
            "odd_type": {"type": 1, "minLength": 1}
        },
        "required": ["command", "path"]
    });
    let arguments = json!({
        "command": "",
        "path": null,
        "note": "",
        "mode": "",
        "cursor": null,
        "untyped": null,
        "count": 0,
        "assignee": null,
        "label": null,
        "cleared": null,
        "blank": "",
        "dialect": "",
        "dialect_null": null,
        "mixed": null,
        "odd_type": ""
    });

    // Act
    let (repaired_arguments, changed) = repaired(&schema, arguments.clone());

    // Assert
    assert!(!changed);
    assert_eq!(repaired_arguments, arguments);
}

#[test]
fn undeclared_properties_are_left_for_the_tool_to_reject() {
    // Arrange
    let properties = json!({"path": {"type": "string"}});
    let closed = json!({
        "type": "object",
        "properties": properties,
        "additionalProperties": false
    });
    let open = json!({"type": "object", "properties": properties});
    let without_properties = json!({"type": "object", "additionalProperties": false});
    let arguments = json!({"path": "a.rs", "cwd": "/", "mode": null, "note": ""});

    // Act
    let kept =
        [closed, open, without_properties].map(|schema| repaired(&schema, arguments.clone()));

    // Assert
    for (kept, changed) in kept {
        assert!(!changed);
        assert_eq!(kept, arguments);
    }
}

#[test]
fn nested_objects_and_array_items_are_repaired() {
    // Arrange
    let schema = json!({
        "type": "object",
        "properties": {
            "edits": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "line": {"type": "integer"},
                        "note": {"type": "string", "minLength": 1}
                    },
                    "required": ["line"],
                    "additionalProperties": false
                }
            },
            "ranges": {"type": "array", "items": {"type": "integer"}},
            "tuple": {"type": "array", "items": [{"type": "integer"}]},
            "loose": {"type": "array"}
        }
    });
    let arguments = json!({
        "edits": "[{\"line\":\"3\",\"note\":\"\",\"extra\":true},{\"line\":4}]",
        "ranges": ["1", 2],
        "tuple": ["1"],
        "loose": ["1"]
    });

    // Act
    let (arguments, changed) = repaired(&schema, arguments);

    // Assert
    assert!(changed);
    assert_eq!(
        arguments,
        json!({
            "edits": [{"line": 3, "extra": true}, {"line": 4}],
            "ranges": [1, 2],
            "tuple": ["1"],
            "loose": ["1"]
        })
    );
}

#[test]
fn arguments_a_schema_already_accepts_are_unchanged() {
    // Arrange
    let schema = json!({
        "type": "object",
        "properties": {
            "path": {"type": "string"},
            "limit": {"type": "integer"},
            "deep": {"type": "boolean"}
        },
        "required": ["path"],
        "additionalProperties": false
    });
    let arguments = json!({"path": "a.rs", "limit": 5, "deep": true});

    // Act
    let (repaired_arguments, changed) = repaired(&schema, arguments.clone());
    let (scalar, scalar_changed) = repaired(&json!({"type": "integer"}), json!(null));

    // Assert
    assert!(!changed);
    assert_eq!(repaired_arguments, arguments);
    assert!(!scalar_changed);
    assert_eq!(scalar, Value::Null);
}
