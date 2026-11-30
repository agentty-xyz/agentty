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
