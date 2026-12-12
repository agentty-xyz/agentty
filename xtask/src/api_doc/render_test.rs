//! Rendering of field, value, and request tables from JSON Schemas,
//! including the committed schemas the reference pages read.

use serde_json::{Value, json};

use super::{code, render as render_omitting};

/// Renders the whole table `renderer` describes for `target`.
fn render(renderer: &str, schema: &Value, target: Option<&str>) -> Result<String, String> {
    render_omitting(renderer, schema, target, &[])
}

/// Orchestrator session-turn transport schema a Claude or native harness
/// turn is given.
const ORCHESTRATOR_TURN: &str = include_str!(
    "../../../crates/ag-protocol/schema/session_turn.orchestrator.minimum_protocol_keys.json"
);
/// Graph-node session-turn transport schema a Claude or native harness turn
/// is given.
const GRAPH_NODE_TURN: &str = include_str!(
    "../../../crates/ag-protocol/schema/session_turn.graph_node.minimum_protocol_keys.json"
);
/// Graph proposal transport schema a Claude or native harness turn is given.
const GRAPH_PROPOSAL: &str =
    include_str!("../../../crates/ag-protocol/schema/graph_proposal.minimum_protocol_keys.json");
/// Remote-control frame schema.
const REMOTE_PROTOCOL: &str = include_str!("../../../crates/ag-remote/schema/remote_protocol.json");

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
        parse(ORCHESTRATOR_TURN),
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
            "Is [`Refused`](crate::ReviewRequestMergeOutcome::Refused), [`Y`][crate::Y], \
             [`P`](@/docs/page.md), or [`Q`](page.md).",
            "Is `Refused`, `Y`, [`P`](@/docs/page.md), or [`Q`](page.md).",
        ),
        (
            "Within `1..=`[`crate::Limit::MAX`] and [`(`](",
            "Within `1..=` `Limit::MAX` and `(`(",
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
    let parse = |text: &str| serde_json::from_str::<Value>(text).expect("committed schema");
    let (orchestrator_turn, graph_node_turn) = (parse(ORCHESTRATOR_TURN), parse(GRAPH_NODE_TURN));

    // Act
    let directive = render("fields", &orchestrator_turn, Some("GraphDirective"))
        .expect("directive fields render");
    let response = render("fields", &graph_node_turn, None).expect("response fields render");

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

/// Returns a schema with a tagged union and a union of requests.
fn union_schema() -> Value {
    json!({
        "$defs": {
            "Base": {
                "properties": {"session_id": {"type": "string"}, "note": {"type": "string"}},
                "required": ["session_id"]
            },
            "Gate": {
                "anyOf": [
                    {"properties": {"kind": {"const": "ran"}}, "description": "It ran."},
                    {
                        "properties": {"kind": {"const": "checked"}, "output": {"type": "string"}},
                        "description": "It was checked."
                    },
                    {
                        "properties": {"kind": {"const": "pinned"}, "version": {"const": 2}},
                        "description": "It is pinned."
                    }
                ]
            },
            "Request": {
                "oneOf": [
                    {
                        "$ref": "#/$defs/Base",
                        "properties": {"method": {"const": "open"}},
                        "required": ["method"],
                        "description": "Opens.\n\nRefuses an unknown session."
                    },
                    {"properties": {"method": {"const": "list"}}}
                ]
            }
        }
    })
}

#[test]
fn tagged_variants_name_their_fields_and_requests_split_them_by_presence() {
    // Arrange
    let schema = union_schema();

    // Act
    let gates = render("variants", &schema, Some("Gate"));
    let requests = render("requests", &schema, Some("Request"));

    // Assert
    assert_eq!(
        gates.as_deref(),
        Ok(
            "| Value     | Fields    | Description     |\n| --------- | --------- | \
             --------------- |\n| `ran`     |           | It ran.         |\n| `checked` | \
             `output`  | It was checked. |\n| `pinned`  | `version` | It is pinned.   |"
        )
    );
    assert_eq!(
        requests.as_deref(),
        Ok(
            "| Method | Required     | Optional | Description |\n| ------ | ------------ | \
             -------- | ----------- |\n| `open` | `session_id` | `note`   | Opens.      |\n| \
             `list` |              |          |             |"
        )
    );
}

#[test]
fn omit_leaves_out_rows_and_rejects_rows_that_do_not_exist() {
    // Arrange
    let schema = union_schema();
    let omit = |names: &[&str]| names.iter().map(ToString::to_string).collect::<Vec<_>>();

    // Act
    let kept = render_omitting("requests", &schema, Some("Request"), &omit(&["list"]));
    let unknown = render_omitting("requests", &schema, Some("Request"), &omit(&["close"]));
    let everything = render_omitting(
        "variants",
        &schema,
        Some("Gate"),
        &omit(&["ran", "checked", "pinned"]),
    );

    // Assert
    assert!(
        kept.as_deref().is_ok_and(|table| !table.contains("`list`")),
        "{kept:?}"
    );
    assert_eq!(
        unknown,
        Err("`omit` names [\"close\"], which Request does not have".to_string())
    );
    assert_eq!(everything, Err("Gate renders no rows".to_string()));
}

#[test]
fn a_tag_or_field_no_code_span_can_show_fails() {
    // Arrange
    let blank_method = json!({"oneOf": [{"properties": {"method": {"const": ""}}}]});
    let blank_field = json!({"oneOf": [{"properties": {"kind": {"const": "a"}, "": {}}}]});

    // Act
    let request = render("requests", &blank_method, None);
    let variant = render("variants", &blank_field, None);

    // Assert
    let refused = Err("\"\" cannot be shown as code in a table cell".to_string());
    assert_eq!((request, variant), (refused.clone(), refused));
}

#[test]
fn committed_schemas_render_proposal_gates_and_remote_requests() {
    // Arrange
    let proposal = serde_json::from_str::<Value>(GRAPH_PROPOSAL).expect("committed schema");
    let remote = serde_json::from_str::<Value>(REMOTE_PROTOCOL).expect("committed schema");

    // Act
    let gates =
        render("variants", &proposal, Some("GraphProposalGate")).expect("proposal gates render");
    let requests =
        render("requests", &remote, Some("RemoteRequest")).expect("remote requests render");

    // Assert
    let row = |table: &str, key: &str| -> Vec<String> {
        table
            .lines()
            .find(|line| line.starts_with(&format!("| `{key}`")))
            .expect("the value is a row")
            .split('|')
            .map(|cell| cell.trim().to_string())
            .collect()
    };
    assert_eq!(row(&gates, "result_validated")[2], "`output_name`");
    assert!(
        row(&requests, "act_on_session_graph")[2].contains("`session_id`"),
        "{requests}"
    );
    assert!(row(&requests, "answer_questions")[3].contains("`graph_question_target`"));
}
