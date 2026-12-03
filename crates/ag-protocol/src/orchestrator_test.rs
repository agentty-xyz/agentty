//! Graph directive kind and item reading, and orchestrator brief bound,
//! unit tests.

use serde_json::json;

use super::{
    GraphDirectiveItem, GraphDirectiveKind, InvalidGraphDirective, InvalidGraphDirectiveReason,
    OrchestratorBrief, OrchestratorBriefAgent, OrchestratorBriefCount, OrchestratorBriefEvent,
    OrchestratorBriefEventKind, OrchestratorBriefGraph, OrchestratorBriefLimits,
    OrchestratorBriefNode, OrchestratorBriefNote, OrchestratorBriefOutcome,
    OrchestratorBriefOutcomeState, OrchestratorBriefWaitingItem, OrchestratorBriefWaitingKind,
};

/// A node `id` of every detail, with an error of `error_chars` characters.
fn node(id: &str, error_chars: usize) -> OrchestratorBriefNode {
    OrchestratorBriefNode {
        agent: Some("implementer".into()),
        environment: Some("shared".into()),
        error: Some("e".repeat(error_chars)),
        id: id.into(),
        parent: Some("parent".into()),
        pull_request: Some("PR #12 draft".into()),
        status: "pending".into(),
        waiting: Some("Waiting for a worktree (10 of 10 in use)".into()),
    }
}

/// Graph `ordinal` of `nodes` nodes, settled or not.
fn graph(ordinal: usize, nodes: usize, is_settled: bool) -> OrchestratorBriefGraph {
    OrchestratorBriefGraph {
        calls_left: 40,
        handle: format!("graph-{ordinal}"),
        is_settled,
        name: format!("graph {ordinal}"),
        nodes: (0..nodes)
            .map(|index| node(&format!("n{index}"), 10))
            .collect(),
        omitted_nodes: 0,
        revision: 1,
        status: if is_settled { "completed" } else { "running" }.into(),
    }
}

/// A waiting question whose text is `text`.
fn waiting(text: &str) -> OrchestratorBriefWaitingItem {
    OrchestratorBriefWaitingItem {
        graph: Some("graph-1".into()),
        kind: OrchestratorBriefWaitingKind::Question,
        node: Some("n0".into()),
        text: text.into(),
    }
}

/// The limits every brief of these tests reports.
fn limits() -> OrchestratorBriefLimits {
    OrchestratorBriefLimits {
        calls_allotted_by_chat: OrchestratorBriefCount {
            limit: 200,
            used: 0,
        },
        worktrees: OrchestratorBriefCount {
            limit: 10,
            used: 10,
        },
        writers: OrchestratorBriefCount { limit: 2, used: 2 },
        writers_waiting: 1,
    }
}

#[test]
fn graphs_nodes_and_outcomes_are_cut_to_their_bounds() {
    // Arrange
    let brief = OrchestratorBrief {
        graphs: (1..=10)
            .map(|ordinal| graph(ordinal, if ordinal == 10 { 20 } else { 1 }, false))
            .collect(),
        limits: limits(),
        outcomes: vec![
            OrchestratorBriefOutcome {
                detail: "refused".into(),
                graph: None,
                kind: None,
                node: None,
                state: OrchestratorBriefOutcomeState::Refused,
            };
            10
        ],
        ..OrchestratorBrief::default()
    };

    // Act
    let bounded = brief.bounded();

    // Assert
    let handles = bounded
        .graphs
        .iter()
        .map(|graph| graph.handle.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        handles,
        (3..=10)
            .map(|ordinal| format!("graph-{ordinal}"))
            .collect::<Vec<_>>()
    );
    assert_eq!(bounded.omitted_graphs, 2);
    let newest = &bounded.graphs[7];
    assert_eq!(newest.nodes.len(), OrchestratorBrief::MAX_NODES_PER_GRAPH);
    assert_eq!(newest.omitted_nodes, 4);
    assert_eq!(bounded.outcomes.len(), OrchestratorBrief::MAX_OUTCOMES);
    assert!(bounded.encoded_len() <= OrchestratorBrief::MAX_BYTES);
}

#[test]
fn agents_waiting_items_and_notes_are_cut_to_their_bounds() {
    // Arrange
    let brief = OrchestratorBrief {
        agents: (0..20)
            .map(|index| OrchestratorBriefAgent {
                description: "d".repeat(300),
                id: format!("agent-{index}"),
            })
            .collect(),
        limits: limits(),
        notes: (0..4)
            .map(|index| OrchestratorBriefNote {
                author: "user".into(),
                text: format!("{index}{}", "n".repeat(1000)),
            })
            .collect(),
        waiting: (0..10).map(|_| waiting(&"w".repeat(600))).collect(),
        ..OrchestratorBrief::default()
    };

    // Act
    let bounded = brief.bounded();

    // Assert
    assert_eq!(bounded.agents.len(), OrchestratorBrief::MAX_AGENTS);
    assert!(bounded.agents.iter().all(|agent| {
        agent.description.chars().count() == OrchestratorBrief::AGENT_DESCRIPTION_MAX_CHARS
    }));
    assert_eq!(bounded.waiting.len(), OrchestratorBrief::MAX_WAITING);
    assert_eq!(bounded.omitted_waiting, 2);
    assert!(
        bounded
            .waiting
            .iter()
            .all(|item| item.text.chars().count() == OrchestratorBrief::WAITING_TEXT_MAX_CHARS)
    );
    let note_bytes = bounded
        .notes
        .iter()
        .map(|note| note.text.len())
        .sum::<usize>();
    assert!(note_bytes <= OrchestratorBrief::NOTES_MAX_BYTES);
    assert!(bounded.notes.iter().all(|note| !note.text.starts_with('0')));
    assert!(bounded.encoded_len() <= OrchestratorBrief::MAX_BYTES);
}

#[test]
fn errors_and_pull_requests_are_cut_and_settled_graphs_show_only_ids_statuses_and_pull_requests() {
    // Arrange
    let mut running = graph(1, 1, false);
    running.nodes[0].error = Some("e".repeat(300));
    running.nodes[0].pull_request = Some("p".repeat(300));
    let brief = OrchestratorBrief {
        graphs: vec![running, graph(2, 2, true)],
        limits: limits(),
        ..OrchestratorBrief::default()
    };

    // Act
    let bounded = brief.bounded();

    // Assert
    assert_eq!(
        bounded.graphs[0].nodes[0]
            .error
            .as_deref()
            .map(|error| error.chars().count()),
        Some(OrchestratorBrief::NODE_ERROR_MAX_CHARS)
    );
    assert_eq!(
        bounded.graphs[0].nodes[0]
            .pull_request
            .as_deref()
            .map(|pull_request| pull_request.chars().count()),
        Some(OrchestratorBrief::NODE_PULL_REQUEST_MAX_CHARS)
    );
    assert_eq!(
        bounded.graphs[1].nodes,
        [
            OrchestratorBriefNode {
                id: "n0".into(),
                pull_request: Some("PR #12 draft".into()),
                status: "pending".into(),
                ..OrchestratorBriefNode::default()
            },
            OrchestratorBriefNode {
                id: "n1".into(),
                pull_request: Some("PR #12 draft".into()),
                status: "pending".into(),
                ..OrchestratorBriefNode::default()
            },
        ]
    );
    assert_eq!(
        json!(bounded.graphs[1].nodes[0]),
        json!({"id": "n0", "pull_request": "PR #12 draft", "status": "pending"})
    );
}

#[test]
fn a_brief_over_its_size_drops_notes_then_settled_nodes_then_the_oldest_graphs() {
    // Arrange
    let large_note = OrchestratorBriefNote {
        author: "user".into(),
        text: "<".repeat(500),
    };
    let notes_only = OrchestratorBrief {
        graphs: vec![graph(1, 1, false)],
        limits: limits(),
        notes: vec![large_note.clone(); 6],
        ..OrchestratorBrief::default()
    };
    let mut finished = graph(1, 16, true);
    for node in &mut finished.nodes {
        node.id = "<".repeat(OrchestratorBrief::IDENTIFIER_MAX_CHARS);
    }
    let long_question = "<".repeat(OrchestratorBrief::WAITING_TEXT_MAX_CHARS);
    let settled = OrchestratorBrief {
        graphs: vec![finished, graph(2, 1, false)],
        limits: limits(),
        notes: vec![large_note],
        waiting: vec![waiting(&long_question), waiting(&long_question)],
        ..OrchestratorBrief::default()
    };
    let crowded = OrchestratorBrief {
        graphs: (1..=8).map(|ordinal| graph(ordinal, 16, false)).collect(),
        limits: limits(),
        waiting: vec![waiting("Which cache?")],
        ..OrchestratorBrief::default()
    };

    // Act
    let notes_only = notes_only.bounded();
    let settled = settled.bounded();
    let crowded = crowded.bounded();

    // Assert
    assert!(notes_only.notes.len() < 6);
    assert_eq!(notes_only.graphs.len(), 1);
    assert!(notes_only.encoded_len() <= OrchestratorBrief::MAX_BYTES);
    assert_eq!(settled.notes, []);
    assert_eq!(settled.graphs.len(), 2);
    assert_eq!(settled.graphs[1].nodes.len(), 1);
    assert_eq!(settled.graphs[0].nodes.len(), 0);
    assert_eq!(settled.graphs[0].omitted_nodes, 16);
    assert!(settled.encoded_len() <= OrchestratorBrief::MAX_BYTES);
    assert!(crowded.graphs.len() < 8);
    assert_eq!(
        usize::try_from(crowded.omitted_graphs).ok(),
        Some(8 - crowded.graphs.len())
    );
    assert_eq!(
        crowded.graphs.last().map(|graph| graph.handle.as_str()),
        Some("graph-8")
    );
    assert_eq!(crowded.waiting, [waiting("Which cache?")]);
    assert_eq!(crowded.limits, limits());
    assert!(crowded.encoded_len() <= OrchestratorBrief::MAX_BYTES);
}

#[test]
fn what_a_brief_never_drops_is_shortened_when_it_alone_is_too_long() {
    // Arrange
    let brief = OrchestratorBrief {
        agents: (0..16)
            .map(|index| OrchestratorBriefAgent {
                description: "<".repeat(200),
                id: format!("agent-{index}"),
            })
            .collect(),
        limits: limits(),
        waiting: (0..8).map(|_| waiting(&"<".repeat(500))).collect(),
        ..OrchestratorBrief::default()
    };

    // Act
    let bounded = brief.bounded();

    // Assert
    assert_eq!(bounded.waiting.len(), 8);
    assert!(
        bounded
            .waiting
            .iter()
            .all(|item| item.text.chars().count() < OrchestratorBrief::WAITING_TEXT_MAX_CHARS / 2)
    );
    assert!(
        bounded
            .agents
            .iter()
            .all(|agent| agent.description.is_empty())
    );
    assert_eq!(bounded.agents.len(), 16);
    assert!(bounded.encoded_len() <= OrchestratorBrief::MAX_BYTES);
}

#[test]
fn only_directives_that_add_nodes_are_structural_and_each_kind_keeps_its_wire_name() {
    // Arrange
    let kinds = [
        (GraphDirectiveKind::StartGraph, true),
        (GraphDirectiveKind::ExpandGraph, true),
        (GraphDirectiveKind::WithdrawNode, false),
        (GraphDirectiveKind::CancelNode, false),
        (GraphDirectiveKind::AnswerNode, false),
        (GraphDirectiveKind::AcceptOutput, false),
        (GraphDirectiveKind::ResumeGraph, false),
        (GraphDirectiveKind::ExtendBudget, false),
    ];

    // Act, Assert
    for (kind, is_structural) in kinds {
        assert_eq!(kind.is_structural(), is_structural);
        assert_eq!(json!(kind), json!(kind.as_str()));
    }
}

#[test]
fn an_entry_that_is_not_a_directive_keeps_only_its_reason_and_size() {
    // Arrange
    let entries = [
        (
            json!({"kind": "resume_graph", "graph": "graph-1"}),
            InvalidGraphDirectiveReason::Malformed,
        ),
        (
            json!(["resume_graph"]),
            InvalidGraphDirectiveReason::NotAnObject,
        ),
        (json!(7), InvalidGraphDirectiveReason::NotAnObject),
    ];

    for (entry, reason) in entries {
        // Act
        let item = GraphDirectiveItem::from_value(entry.clone());

        // Assert
        assert_eq!(
            item,
            GraphDirectiveItem::Invalid(InvalidGraphDirective {
                bytes: entry.to_string().len(),
                reason,
            })
        );
    }
}

#[test]
fn every_field_is_cut_to_its_own_bound_and_descriptions_go_before_graphs() {
    // Arrange
    let long = "x".repeat(1000);
    let mut wide = graph(1, 1, false);
    wide.nodes[0] = OrchestratorBriefNode {
        agent: Some(long.clone()),
        id: long.clone(),
        parent: Some(long.clone()),
        waiting: Some(long.clone()),
        ..node("n0", 10)
    };
    let brief = OrchestratorBrief {
        agents: vec![
            OrchestratorBriefAgent {
                description: "<".repeat(OrchestratorBrief::AGENT_DESCRIPTION_MAX_CHARS),
                id: long.clone(),
            };
            OrchestratorBrief::MAX_AGENTS
        ],
        graphs: vec![wide, graph(2, 16, false), graph(3, 16, false)],
        limits: limits(),
        notes: vec![OrchestratorBriefNote {
            author: long,
            text: "Noted.".into(),
        }],
        ..OrchestratorBrief::default()
    };

    // Act
    let bounded = brief.bounded();

    // Assert
    let node = &bounded.graphs[0].nodes[0];
    let chars = |text: Option<&str>| text.map(|text| text.chars().count());
    assert_eq!(
        chars(Some(&node.id)),
        Some(OrchestratorBrief::IDENTIFIER_MAX_CHARS)
    );
    assert_eq!(
        chars(node.agent.as_deref()),
        Some(OrchestratorBrief::IDENTIFIER_MAX_CHARS)
    );
    assert_eq!(
        chars(node.parent.as_deref()),
        Some(OrchestratorBrief::IDENTIFIER_MAX_CHARS)
    );
    assert_eq!(
        chars(node.waiting.as_deref()),
        Some(OrchestratorBrief::NODE_WAITING_MAX_CHARS)
    );
    assert_eq!(
        chars(Some(&bounded.agents[0].id)),
        Some(OrchestratorBrief::IDENTIFIER_MAX_CHARS)
    );
    assert!(
        bounded
            .agents
            .iter()
            .all(|agent| agent.description.is_empty())
    );
    assert_eq!(bounded.graphs.len(), 3);
    assert!(bounded.encoded_len() <= OrchestratorBrief::MAX_BYTES);
}

/// A succeeded event of node `node` whose excerpt is `excerpt`.
fn event(node: &str, excerpt: &str) -> OrchestratorBriefEvent {
    OrchestratorBriefEvent {
        excerpt: excerpt.into(),
        graph: "graph-1".into(),
        kind: OrchestratorBriefEventKind::NodeSucceeded,
        node: Some(node.into()),
    }
}

#[test]
fn events_and_their_excerpts_are_cut_to_their_bounds_and_counted() {
    // Arrange
    // An odd prefix puts each cut inside a two-byte character.
    let long = format!(
        "a{}",
        "é".repeat(OrchestratorBrief::EVENT_EXCERPT_MAX_BYTES)
    );
    let mut long_graph = event("n", &long);
    long_graph.graph = "g".repeat(OrchestratorBrief::IDENTIFIER_MAX_CHARS + 10);
    let few = OrchestratorBrief {
        events: vec![event("one", &long), long_graph],
        limits: limits(),
        ..OrchestratorBrief::default()
    };
    let many = OrchestratorBrief {
        events: (0..20)
            .map(|index| event(&format!("n{index}"), &long))
            .collect(),
        limits: limits(),
        ..OrchestratorBrief::default()
    };
    let quiet = OrchestratorBrief {
        limits: limits(),
        ..OrchestratorBrief::default()
    };

    // Act
    let few = few.bounded();
    let many = many.bounded();
    let quiet = serde_json::to_value(quiet.bounded()).expect("json");

    // Assert
    // A few events take up to their own bound each.
    assert_eq!(
        few.events
            .iter()
            .map(|event| event.excerpt.len())
            .collect::<Vec<_>>(),
        [1023, 1023]
    );
    assert_eq!(
        few.events[1].graph.chars().count(),
        OrchestratorBrief::IDENTIFIER_MAX_CHARS
    );
    // Many share the total equally, so every one keeps a start.
    assert_eq!(many.events.len(), OrchestratorBrief::MAX_EVENTS);
    assert_eq!(many.omitted_events, Some(4));
    assert!(many.events.iter().all(|event| event.excerpt.len() == 255));
    assert!(many.events.iter().all(|event| {
        event
            .excerpt
            .chars()
            .skip(1)
            .all(|character| character == 'é')
    }));
    // A brief without events renders as it did before events existed.
    assert!(quiet.get("events").is_none());
    assert!(quiet.get("omitted_events").is_none());
}

#[test]
fn a_brief_over_its_size_halves_excerpts_before_dropping_anything_and_keeps_each_start() {
    // Arrange
    // Each `<` takes six bytes once escaped.
    let escaped_heavy = "<".repeat(1000);
    let brief = OrchestratorBrief {
        events: (0..16)
            .map(|index| event(&format!("n{index}"), &escaped_heavy))
            .collect(),
        graphs: (1..=8).map(|ordinal| graph(ordinal, 16, false)).collect(),
        limits: limits(),
        notes: vec![
            OrchestratorBriefNote {
                author: "user".into(),
                text: "x".repeat(500),
            };
            2
        ],
        ..OrchestratorBrief::default()
    };

    // Act
    let bounded = brief.bounded();

    // Assert
    assert_eq!(bounded.events.len(), 16);
    for event in &bounded.events {
        let escaped = crate::escaped_json_string(&event.excerpt).len() - 2;
        assert_ne!(event.excerpt, "");
        assert!(escaped <= 64);
    }
    assert!(bounded.encoded_len() <= OrchestratorBrief::MAX_BYTES);
}
