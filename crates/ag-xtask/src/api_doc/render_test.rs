//! Rendering of value tables from JSON Schemas, including the committed
//! schemas the reference pages read.

use serde_json::{Value, json};

use super::{code, render};

/// Session-turn transport schema a Claude or native harness turn is given.
const SESSION_TURN: &str =
    include_str!("../../../ag-protocol/schema/session_turn.minimum_protocol_keys.json");
/// Graph proposal transport schema a Claude or native harness turn is given.
const GRAPH_PROPOSAL: &str =
    include_str!("../../../ag-protocol/schema/graph_proposal.minimum_protocol_keys.json");
/// Remote-control frame schema.
const REMOTE_PROTOCOL: &str = include_str!("../../../ag-remote/schema/remote_protocol.json");

/// Returns a schema with each encoding of a set of values.
fn schema() -> Value {
    json!({
        "oneOf": [{"const": "x|y"}, {"const": 2}],
        "$defs": {
            "Blank": {"enum": [""]},
            "Empty": {"enum": []},
            "Kinds": {"enum": ["a", "b"]},
            "Shape": {"anyOf": [{"type": "object"}]},
            "Item": {"type": "object"}
        }
    })
}

#[test]
fn variants_list_enum_values_and_constant_branches() {
    // Arrange
    let schema = schema();

    // Act
    let kinds = render("variants", &schema, Some("Kinds"));
    let root = render("variants", &schema, None);

    // Assert
    assert_eq!(
        kinds.as_deref(),
        Ok("| Value |\n| ----- |\n| `a`   |\n| `b`   |")
    );
    assert_eq!(
        root.as_deref(),
        Ok("| Value  |\n| ------ |\n| `x\\|y` |\n| `2`    |")
    );
}

#[test]
fn values_are_written_as_code_spans_that_show_them_exactly() {
    // Arrange
    let values = ["a`b", "``", " x ", " ", "x|y", "", "a\nb", "a\rb"];

    // Act
    let cells = values.map(code);

    // Assert
    let refused = |value: &str| Err(format!("{value:?} cannot be shown as code in a table cell"));
    assert_eq!(
        cells,
        [
            Ok("`` a`b ``".to_string()),
            Ok("``` `` ```".to_string()),
            Ok("`  x  `".to_string()),
            Ok("` `".to_string()),
            Ok("`x\\|y`".to_string()),
            refused(""),
            refused("a\nb"),
            refused("a\rb"),
        ]
    );
}

#[test]
fn render_rejects_unknown_renderers_definitions_shapes_and_empty_tables() {
    // Arrange
    let schema = schema();

    // Act
    let renderer = render("rows", &schema, None);
    let definition = render("variants", &schema, Some("Missing"));
    let no_union = render("variants", &schema, Some("Item"));
    let no_constant = render("variants", &schema, Some("Shape"));
    let empty = render("variants", &schema, Some("Empty"));

    // Assert
    assert_eq!(renderer, Err("unknown renderer `rows`".to_string()));
    assert_eq!(
        definition,
        Err("the schema has no definition `Missing`".to_string())
    );
    assert_eq!(
        no_union,
        Err("Item is neither an enum nor a union".to_string())
    );
    assert_eq!(
        no_constant,
        Err("a branch of Shape has no constant value".to_string())
    );
    assert_eq!(empty, Err("Empty renders no rows".to_string()));
    assert_eq!(
        render("variants", &schema, Some("Blank")),
        Err("\"\" cannot be shown as code in a table cell".to_string())
    );
}

#[test]
fn committed_schemas_render_directive_proposal_and_remote_value_sets() {
    // Arrange
    let parse = |text: &str| serde_json::from_str::<Value>(text).expect("committed schema");
    let (session_turn, proposal, remote) = (
        parse(SESSION_TURN),
        parse(GRAPH_PROPOSAL),
        parse(REMOTE_PROTOCOL),
    );

    // Act
    let kinds = render("variants", &session_turn, Some("GraphDirectiveKind"))
        .expect("directive kinds render");
    let targets = render("variants", &proposal, Some("GraphProposalTargetKind"))
        .expect("proposal target kinds render");
    let statuses = render("variants", &remote, Some("RemoteGraphStatus"))
        .expect("remote graph statuses render");

    // Assert
    for kind in [
        "start_graph",
        "expand_graph",
        "answer_node",
        "extend_budget",
    ] {
        assert!(kinds.contains(&format!("| `{kind}`")), "{kinds}");
    }
    assert!(targets.contains("| `new_graph` |"), "{targets}");
    assert!(targets.contains("| `expansion` |"), "{targets}");
    assert!(statuses.contains("| `completed`"), "{statuses}");
}

/// Returns a schema with one object of each property shape `fields` reads.
fn object_schema() -> Value {
    json!({
        "properties": {"item": {"$ref": "#/$defs/Item"}},
        "required": ["item"],
        "$defs": {
            "Base": {
                "properties": {"session_id": {"type": "string"}},
                "required": ["session_id"]
            },
            "Item": {
                "$ref": "#/$defs/Base",
                "properties": {
                    "version": {"const": 2, "description": "First line\nwraps.\n\nSecond."},
                    "any": {},
                    "anything": true,
                    "choice": {"oneOf": [{"type": "string"}, {"type": "integer"}]},
                    "list": {"type": "array"},
                    "map": {"type": "object", "additionalProperties": {"$ref": "#/$defs/Base"}},
                    "mode": {"enum": ["fast", null]},
                    "nullable": {"type": ["integer", "null"]},
                    "object": {"type": "object"},
                    "refs": {"type": ["array", "null"], "items": {"$ref": "#/$defs/Base"}},
                    "slots": {"type": "array", "items": {"anyOf": [{"$ref": "#/$defs/Base"}, {"type": "null"}]}}
                }
            },
            "Kinds": {
                "oneOf": [
                    {"const": "a", "description": "The [`Kind::A`] value."},
                    {"const": "b"}
                ]
            }
        }
    })
}

#[test]
fn fields_name_every_type_and_flatten_references_and_members() {
    // Arrange
    let schema = object_schema();

    // Act
    let item = render("fields", &schema, Some("Item"));
    let root = render("fields", &schema, None);
    let none = render("fields", &schema, Some("Kinds"));

    // Assert
    assert_eq!(
        item.as_deref(),
        Ok("| Field        | Type                      | Required | Description       |\n\
            | ------------ | ------------------------- | -------- | ----------------- |\n\
            | `version`    | `2`                       | no       | First line wraps. |\n\
            | `any`        | any                       | no       |                   |\n\
            | `anything`   | any                       | no       |                   |\n\
            | `choice`     | string or integer         | no       |                   |\n\
            | `list`       | array                     | no       |                   |\n\
            | `map`        | map of `Base`             | no       |                   |\n\
            | `mode`       | `\"fast\"` or `null`        | no       |                   |\n\
            | `nullable`   | integer or null           | no       |                   |\n\
            | `object`     | object                    | no       |                   |\n\
            | `refs`       | array of `Base` or null   | no       |                   |\n\
            | `slots`      | array of (`Base` or null) | no       |                   |\n\
            | `session_id` | string                    | yes      |                   |")
    );
    assert_eq!(
        root.as_deref(),
        Ok(
            "| Field  | Type   | Required |\n| ------ | ------ | -------- |\n| `item` | `Item` | \
             yes      |"
        )
    );
    assert_eq!(
        none,
        Err("Kinds uses `oneOf`, whose fields a table cannot list".to_string())
    );
}

#[test]
fn variants_carry_their_descriptions_and_drop_an_empty_column() {
    // Arrange
    let schema = object_schema();

    // Act
    let kinds = render("variants", &schema, Some("Kinds"));

    // Assert
    assert_eq!(
        kinds.as_deref(),
        Ok(
            "| Value | Description          |\n| ----- | -------------------- |\n| `a`   | The \
             `Kind::A` value. |\n| `b`   |                      |"
        )
    );
}

#[test]
fn cells_escape_what_would_break_a_row_or_vanish_and_write_code_as_mdformat_does() {
    // Arrange
    let cases = [
        ("Holds `a|b` or a | c.", "Holds `a\\|b` or a \\| c."),
        ("A <kind> as `<kind>`.", "A \\<kind> as `<kind>`."),
        (
            "Counts ``tick`s`` and `` x ``.",
            "Counts `` tick`s `` and `x`.",
        ),
        ("Pads ` `` ` and `  `.", "Pads ``` `` ``` and ` `."),
        ("One ` and <tag>.", "One ` and \\<tag>."),
        (
            "See [`A::B`], [`c`](https://example.com), [`D`][d], [`e",
            "See `A::B`, [`c`](https://example.com), [`D`][d], [`e",
        ),
        (
            "Parent of a \\<name> probe and \\<b>bold\\</b> and \\<script>alert(1)\\</script>.",
            "Parent of a \\<name> probe and \\<b>bold\\</b> and \\<script>alert(1)\\</script>.",
        ),
        ("Ends in \\", "Ends in \\"),
        (
            "An escaped \\| pipe and \\x.",
            "An escaped \\| pipe and \\x.",
        ),
    ];

    // Act
    let cells: Vec<String> = cases
        .iter()
        .map(|(text, _)| super::description(&json!({"description": text})))
        .collect();

    // Assert
    let expected: Vec<&str> = cases.iter().map(|(_, cell)| *cell).collect();
    assert_eq!(cells, expected);
}

#[test]
fn shapes_a_cell_cannot_show_fail_instead_of_rendering_a_guess() {
    // Arrange
    let schema = json!({"$defs": {"Base": {"properties": {}}}});
    let field = |property: Value| {
        let schema = json!({
            "properties": {"x": property},
            "$defs": schema["$defs"].clone()
        });

        render("fields", &schema, None)
    };
    let object = |node: Value| {
        let mut schema = node;
        schema["$defs"] = json!({"Base": {"properties": {}}, "Union": {"oneOf": []}});

        render("fields", &schema, None)
    };

    // Act
    let errors = [
        field(json!({"allOf": [{"$ref": "#/$defs/Base"}]})),
        field(json!({"not": {}})),
        field(json!(false)),
        field(json!({"type": "array", "prefixItems": [{}]})),
        field(json!({"oneOf": [{"type": "object", "properties": {}}, {"type": "null"}]})),
        field(json!({"$ref": "#/$defs/Gone"})),
        field(json!({"$ref": "other.json#/$defs/Base"})),
        field(json!({"type": 1})),
        object(json!({"$ref": "#/$defs/Gone", "properties": {}})),
        object(json!({"properties": {"a": {}}, "oneOf": []})),
        object(json!({"properties": {"a": {}}, "required": ["b"]})),
        object(json!({"$ref": "#/$defs/Union", "properties": {}})),
        field(json!({"type": ["string", 1]})),
        field(json!({})).map(|_| String::new()),
    ];

    // Assert
    assert_eq!(
        errors,
        [
            Err("`x`: `allOf` is not supported".to_string()),
            Err("`x`: `not` is not supported".to_string()),
            Err("`x`: the `false` schema accepts nothing".to_string()),
            Err("`x`: `prefixItems` is not supported".to_string()),
            Err("`x`: an inline object in a union needs a definition of its own".to_string()),
            Err("`x`: the schema has no definition `Gone`".to_string()),
            Err("`x`: `other.json#/$defs/Base` does not point into the file's `$defs`".to_string()),
            Err("`x`: `type` 1 is not a type name".to_string()),
            Err("the schema has no definition `Gone`".to_string()),
            Err("the schema uses `oneOf`, whose fields a table cannot list".to_string()),
            Err("the schema requires `b`, which is not one of its properties".to_string()),
            Err("Union uses `oneOf`, whose fields a table cannot list".to_string()),
            Err("`x`: `type` 1 is not a type name".to_string()),
            Ok(String::new()),
        ]
    );
}

#[test]
fn committed_schemas_render_directive_and_response_fields() {
    // Arrange
    let session_turn = serde_json::from_str::<Value>(SESSION_TURN).expect("committed schema");

    // Act
    let directive =
        render("fields", &session_turn, Some("GraphDirective")).expect("directive fields render");
    let response = render("fields", &session_turn, None).expect("response fields render");

    // Assert
    let row = |table: &str, field: &str| -> Vec<String> {
        table
            .lines()
            .find(|line| line.starts_with(&format!("| `{field}`")))
            .expect("the field is a row")
            .split('|')
            .map(|cell| cell.trim().to_string())
            .collect()
    };
    assert_eq!(
        row(&directive, "kind")[2..4],
        ["`GraphDirectiveKind`", "yes"]
    );
    assert_eq!(
        row(&directive, "nodes")[2..4],
        ["array of `GraphDirectiveNode`", "yes"]
    );
    assert_eq!(row(&directive, "graph")[2..4], ["string or null", "yes"]);
    assert_eq!(row(&response, "answer")[2..4], ["string", "yes"]);
    assert_eq!(row(&response, "notes")[2..4], ["array of string", "no"]);
}
