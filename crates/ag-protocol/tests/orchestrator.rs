//! Public graph-directive wire, schema, and instruction contracts.

use std::path::Path;

use ag_protocol::{
    AgentResponse, GraphDirective, GraphDirectiveItem, GraphDirectiveKind, GraphDirectiveNode,
    InvalidGraphDirective, InvalidGraphDirectiveReason, ProtocolRequestProfile,
    ProtocolSchemaInstructionMode, SchemaRequiredPolicy, SessionTurnKind,
    parse_agent_response_strict, prepend_protocol_instructions, prepend_protocol_refresh_reminder,
    protocol_output_schema,
};
use serde_json::{Value, json};

/// One directive of every key, as a model writes it for `start_graph`.
fn start_graph() -> Value {
    json!({
        "calls": null,
        "graph": null,
        "kind": "start_graph",
        "label": "research",
        "node": null,
        "nodes": [node("map")],
        "text": null,
    })
}

/// One node `id` of a `start_graph` directive.
fn node(id: &str) -> Value {
    json!({
        "agent_id": "researcher",
        "depends_on": [],
        "id": id,
        "parent_id": null,
        "shares_session_worktree": false,
        "task": "Map the parser.",
        "writes": false,
    })
}

/// One `extend_budget` directive, whose `calls` is a number.
fn extend_budget() -> Value {
    json!({
        "calls": 20,
        "graph": "graph-2",
        "kind": "extend_budget",
        "label": null,
        "node": null,
        "nodes": [],
        "text": null,
    })
}

/// Returns a response whose `graph_directives` is `directives`.
fn response_with(directives: &Value) -> String {
    json!({"answer": "Started.", "graph_directives": directives, "questions": []}).to_string()
}

/// The summary kept of the invalid entry `entry`.
fn invalid(entry: &Value, reason: InvalidGraphDirectiveReason) -> GraphDirectiveItem {
    GraphDirectiveItem::Invalid(InvalidGraphDirective {
        bytes: entry.to_string().len(),
        reason,
    })
}

#[test]
fn directives_parse_one_entry_at_a_time_and_keep_only_a_summary_of_the_rest() {
    // Arrange
    let mut extra_key = start_graph();
    extra_key["status"] = json!("running");
    let mut missing_key = extend_budget();
    missing_key
        .as_object_mut()
        .expect("directive object")
        .remove("nodes");
    let mut unknown_kind = extend_budget();
    unknown_kind["kind"] = json!("retry_node");
    let mut crowded = start_graph();
    crowded["nodes"] = (0..=GraphDirective::MAX_NODES)
        .map(|index| node(&format!("n{index}")))
        .collect();
    let mut full = start_graph();
    full["nodes"] = (0..GraphDirective::MAX_NODES)
        .map(|index| node(&format!("n{index}")))
        .collect();
    let prose = json!("start a graph");
    let raw = response_with(&json!([
        start_graph(),
        extra_key,
        missing_key,
        unknown_kind,
        prose,
        crowded,
        full,
        extend_budget(),
    ]));

    // Act
    let response = parse_agent_response_strict(&raw).expect("a malformed entry fails no response");

    // Assert
    let started = GraphDirective {
        calls: None,
        graph: None,
        kind: GraphDirectiveKind::StartGraph,
        label: Some("research".into()),
        node: None,
        nodes: vec![GraphDirectiveNode {
            agent_id: "researcher".into(),
            depends_on: Vec::new(),
            id: "map".into(),
            parent_id: None,
            shares_session_worktree: false,
            task: "Map the parser.".into(),
            writes: false,
        }],
        text: None,
    };
    // Numbers survive `serde_json`'s `arbitrary_precision` feature.
    let extended = GraphDirective {
        calls: Some(20),
        graph: Some("graph-2".into()),
        kind: GraphDirectiveKind::ExtendBudget,
        label: None,
        node: None,
        nodes: Vec::new(),
        text: None,
    };
    let malformed = InvalidGraphDirectiveReason::Malformed;
    assert_eq!(
        response.graph_directives,
        [
            GraphDirectiveItem::Directive(started),
            invalid(&extra_key, malformed),
            invalid(&missing_key, malformed),
            invalid(&unknown_kind, malformed),
            invalid(&prose, InvalidGraphDirectiveReason::NotAnObject),
            invalid(&crowded, InvalidGraphDirectiveReason::TooManyNodes),
            GraphDirectiveItem::from_value(full),
            GraphDirectiveItem::Directive(extended),
        ]
    );
    assert!(matches!(
        response.graph_directives[6],
        GraphDirectiveItem::Directive(_)
    ));
    assert_eq!(response.answer, "Started.");
}

#[test]
fn calls_that_are_no_unsigned_32_bit_integer_make_the_entry_invalid() {
    for calls in [
        json!(-1),
        json!(1.5),
        serde_json::from_str::<Value>("1e2").expect("number"),
        json!(4_294_967_296_u64),
        json!("20"),
    ] {
        // Arrange
        let mut directive = extend_budget();
        directive["calls"] = calls;

        // Act
        let item = GraphDirectiveItem::from_value(directive.clone());

        // Assert
        assert_eq!(
            item,
            invalid(&directive, InvalidGraphDirectiveReason::Malformed)
        );
    }
}

#[test]
fn no_shape_of_the_directive_field_fails_a_response() {
    let object = json!({"kind": "start_graph"});
    let text = json!("none");
    for (directives, expected) in [
        (json!(null), Vec::new()),
        (json!([]), Vec::new()),
        (
            object.clone(),
            vec![invalid(&object, InvalidGraphDirectiveReason::Malformed)],
        ),
        (
            text.clone(),
            vec![invalid(&text, InvalidGraphDirectiveReason::NotAnObject)],
        ),
    ] {
        // Act
        let response = parse_agent_response_strict(&response_with(&directives))
            .expect("the directive field fails no response");

        // Assert
        assert_eq!(response.graph_directives, expected);
    }
    let without = parse_agent_response_strict(r#"{"answer":"Done."}"#).expect("plain response");
    assert_eq!(without.graph_directives, []);
}

#[test]
fn an_object_holding_only_directives_is_not_a_response() {
    // Arrange
    let quoted = json!({"graph_directives": [start_graph()]}).to_string();

    // Act
    let parsed = parse_agent_response_strict(&quoted);

    // Assert
    assert!(parsed.is_err());
}

#[test]
fn stored_responses_keep_directives_and_only_summaries_of_invalid_entries() {
    // Arrange
    let plain = AgentResponse::plain("Done.");
    let mut directed = AgentResponse::plain("Started.");
    let prose = json!("start a graph");
    directed.graph_directives = vec![
        GraphDirectiveItem::from_value(start_graph()),
        GraphDirectiveItem::from_value(prose.clone()),
    ];

    // Act
    let plain_json = json!(plain);
    let directed_json = json!(directed);

    // Assert
    assert!(plain_json.get("graph_directives").is_none());
    let summary = json!({"bytes": prose.to_string().len(), "reason": "not_an_object"});
    assert_eq!(
        directed_json["graph_directives"],
        json!([start_graph(), summary])
    );
    let reread: AgentResponse =
        serde_json::from_value(directed_json).expect("stored response reads back");
    assert_eq!(reread.graph_directives[0], directed.graph_directives[0]);
    assert_eq!(
        reread.graph_directives[1],
        invalid(&summary, InvalidGraphDirectiveReason::Malformed)
    );
}

#[test]
fn directive_schemas_require_every_key_on_every_transport() {
    for policy in [
        SchemaRequiredPolicy::AllProperties,
        SchemaRequiredPolicy::MinimumProtocolKeys,
    ] {
        // Arrange
        let schema = protocol_output_schema(
            ProtocolRequestProfile::SessionTurn,
            SessionTurnKind::Orchestrator,
            policy,
        );
        let validator = jsonschema::validator_for(&schema).expect("valid schema");
        let response = |directives: Value| json!({"answer": "a", "graph_directives": directives, "questions": []});
        let mut omitted = response(json!([]));
        omitted
            .as_object_mut()
            .expect("response object")
            .remove("graph_directives");

        // Act
        let field = &schema["properties"]["graph_directives"];
        let required = schema["required"].as_array().expect("required keys");

        // Assert
        assert_eq!(field["type"], "array");
        assert_eq!(
            required.contains(&json!("graph_directives")),
            policy == SchemaRequiredPolicy::AllProperties
        );
        assert!(!schema.to_string().contains("\"oneOf\""));
        assert_eq!(
            validator.is_valid(&omitted),
            policy == SchemaRequiredPolicy::MinimumProtocolKeys
        );
        assert!(validator.is_valid(&response(json!([]))));
        assert!(validator.is_valid(&response(json!([start_graph(), extend_budget()]))));
        // The host, not the schema, bounds the list.
        let many = vec![extend_budget(); GraphDirective::MAX_PER_RESPONSE + 1];
        assert!(validator.is_valid(&response(json!(many))));
        let mut extra_key = start_graph();
        extra_key["status"] = json!("running");
        let mut missing_key = extend_budget();
        missing_key
            .as_object_mut()
            .expect("directive object")
            .remove("text");
        let mut missing_node_key = start_graph();
        missing_node_key["nodes"][0]
            .as_object_mut()
            .expect("node object")
            .remove("parent_id");
        let mut unknown_kind = extend_budget();
        unknown_kind["kind"] = json!("cancel_graph");
        for invalid in [extra_key, missing_key, missing_node_key, unknown_kind] {
            assert!(!validator.is_valid(&response(json!([invalid]))));
        }
    }
}

#[test]
fn directive_schemas_carry_only_their_shape_and_no_list_bound() {
    // Arrange
    let schema = protocol_output_schema(
        ProtocolRequestProfile::SessionTurn,
        SessionTurnKind::Orchestrator,
        SchemaRequiredPolicy::AllProperties,
    );
    let definitions = &schema["$defs"];
    let field = &schema["properties"]["graph_directives"];

    // Act
    let added = [
        field.to_string(),
        definitions["GraphDirective"].to_string(),
        definitions["GraphDirectiveKind"].to_string(),
        definitions["GraphDirectiveNode"].to_string(),
    ];

    // Assert
    assert_eq!(
        field["description"],
        "Up to 8 graph actions; empty unless the prompt holds an `orchestrator-status` block."
    );
    assert_eq!(GraphDirective::MAX_PER_RESPONSE, 8);
    for keyword in ["maxItems", "minItems"] {
        assert!(!schema.to_string().contains(keyword));
    }
    for definition in &added[1..] {
        assert!(!definition.contains("\"description\""));
        assert!(!definition.contains("\"title\""));
    }
    assert_eq!(
        definitions["GraphDirectiveKind"]["enum"],
        json!([
            "start_graph",
            "expand_graph",
            "withdraw_node",
            "cancel_node",
            "answer_node",
            "accept_output",
            "resume_graph",
            "extend_budget"
        ])
    );
    let added_bytes = added.iter().map(String::len).sum::<usize>();
    assert!(
        added_bytes < 1536,
        "the directive schema grew past its budget"
    );
}

#[test]
fn session_turn_instructions_limit_directives_to_turns_with_a_status_block() {
    // Arrange
    let workspace = Path::new("/tmp/workspace");

    // Act
    let bootstrap = prepend_protocol_instructions(
        "",
        ProtocolRequestProfile::SessionTurn,
        ProtocolSchemaInstructionMode::TransportSchema,
        workspace,
    );
    let refresh =
        prepend_protocol_refresh_reminder("", ProtocolRequestProfile::SessionTurn, workspace);
    let descriptions = [
        SchemaRequiredPolicy::AllProperties,
        SchemaRequiredPolicy::MinimumProtocolKeys,
    ]
    .map(|policy| {
        let schema = protocol_output_schema(
            ProtocolRequestProfile::SessionTurn,
            SessionTurnKind::Orchestrator,
            policy,
        );

        schema["properties"]["graph_directives"]["description"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    });

    // Assert: the instructions defer to the schema, which names the block.
    let bootstrap = bootstrap.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(bootstrap.contains(
        "Leave every other array empty unless the turn meets the condition its schema description \
         names."
    ));
    for description in descriptions {
        assert!(
            description.contains("`orchestrator-status`"),
            "{description}"
        );
    }
    let refresh = refresh.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(refresh.contains("with only the fields of this turn's response schema"));
}

#[test]
fn only_an_orchestrator_turn_is_offered_directives() {
    for kind in [
        SessionTurnKind::Chat,
        SessionTurnKind::GraphNode,
        SessionTurnKind::ReviewComments,
    ] {
        // Arrange
        let schema = protocol_output_schema(
            ProtocolRequestProfile::SessionTurn,
            kind,
            SchemaRequiredPolicy::MinimumProtocolKeys,
        );
        let validator = jsonschema::validator_for(&schema).expect("valid schema");
        let directed = json!({"answer": "a", "graph_directives": [extend_budget()]});

        // Act
        let parsed = parse_agent_response_strict(&directed.to_string()).expect("parsed response");

        // Assert: the schema refuses the field, and the parser still reads
        // it, so the run worker can drop it.
        assert!(!validator.is_valid(&directed), "{kind:?}");
        assert!(!schema.to_string().contains("GraphDirective"), "{kind:?}");
        assert_eq!(parsed.graph_directives.len(), 1);
    }
}
