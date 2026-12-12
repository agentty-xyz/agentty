use std::collections::HashSet;
use std::time::{Duration, UNIX_EPOCH};

use ag_contracts::{
    TranscriptItem, TranscriptToolCall, TranscriptTurn, TranscriptTurnStatus, TranscriptUsage,
};

use crate::domain::trajectory::{
    TokenTotal, Trajectory, TrajectoryDetail, TrajectoryExpansion, TrajectoryNode, TrajectoryRole,
    TrajectoryRow, TurnStats, status_label,
};

/// Envelope Agentty's protocol wraps around the first turn's prompt.
const ENVELOPE_INPUT: &str =
    "Structured response protocol:\n\n- Return \
     JSON.\n\n______________________________________________________________________\n\n# \
     Response Style\n\nBe concise.\n\nCreate notes";

/// Returns a completed turn at `index` with `input`, `instructions`, and
/// `items`, three seconds long, with usage.
fn turn(
    index: u64,
    input: &[&str],
    instructions: Option<&str>,
    items: Vec<TranscriptItem>,
) -> TranscriptTurn {
    let mut turn = TranscriptTurn::new(
        index,
        TranscriptTurnStatus::Completed,
        UNIX_EPOCH + Duration::from_secs(10),
        UNIX_EPOCH + Duration::from_secs(13),
    );
    turn.input = input.iter().map(ToString::to_string).collect();
    turn.instructions = instructions.map(str::to_string);
    turn.items = items;
    let mut usage = TranscriptUsage::new(100, 20);
    usage.cache_read = 5;
    usage.reasoning = Some(4);
    turn.usage = Some(usage);

    turn
}

/// Returns a tool call of `name` with `arguments`, answered with `output`
/// when given.
fn call(name: &str, arguments: &str, output: Option<&str>) -> TranscriptItem {
    TranscriptItem::ToolCall(TranscriptToolCall {
        answered: output.is_some(),
        arguments: arguments.to_string(),
        name: name.to_string(),
        output: output.unwrap_or_default().to_string(),
    })
}

/// Returns a two-turn trajectory: the first reasons, narrates, writes a
/// file, and answers; the second runs a command the turn never answered.
fn trajectory() -> Trajectory {
    let mut stopped = turn(
        1,
        &["Run the tests"],
        Some("Stay in the repository."),
        vec![call("bash", r#"{"command":"cargo test"}"#, None)],
    );
    stopped.status = TranscriptTurnStatus::Failed;
    stopped.failure = Some("transport".to_string());
    stopped.usage = None;

    Trajectory::new(vec![
        turn(
            0,
            &[ENVELOPE_INPUT],
            None,
            vec![
                TranscriptItem::Reasoning("Plan the write.\nThen answer.".to_string()),
                TranscriptItem::Message("\n  I will write notes.  \n".to_string()),
                call(
                    "write",
                    r#"{"path":"notes.txt","patch":"+harness"}"#,
                    Some(r#"{"bytes_written":8}"#),
                ),
                TranscriptItem::Output(r#"{"answer":"Created notes.","questions":[]}"#.to_string()),
            ],
        ),
        stopped,
    ])
}

/// Returns the rows' nodes with their depth and expansion.
fn shape(rows: &[TrajectoryRow]) -> Vec<(u8, TrajectoryExpansion, TrajectoryNode)> {
    rows.iter()
        .map(|row| (row.depth, row.expansion, row.node))
        .collect()
}

#[test]
fn default_rows_expand_the_newest_turn_and_every_tool_call() {
    // Arrange
    let trajectory = trajectory();

    // Act
    let rows = trajectory.rows(&trajectory.default_expanded(), "");

    // Assert
    assert_eq!(
        shape(&rows),
        vec![
            (0, TrajectoryExpansion::Collapsed, TrajectoryNode::Turn(0)),
            (0, TrajectoryExpansion::Expanded, TrajectoryNode::Turn(1)),
            (
                1,
                TrajectoryExpansion::Leaf,
                TrajectoryNode::Input { input: 0, turn: 1 }
            ),
            (
                1,
                TrajectoryExpansion::Leaf,
                TrajectoryNode::Instructions(1)
            ),
            (
                1,
                TrajectoryExpansion::Expanded,
                TrajectoryNode::Item { item: 0, turn: 1 }
            ),
            (
                2,
                TrajectoryExpansion::Leaf,
                TrajectoryNode::ToolResult { item: 0, turn: 1 }
            ),
        ]
    );
}

#[test]
fn expanded_turn_lists_its_envelope_prompt_and_items_with_folded_calls() {
    // Arrange
    let trajectory = trajectory();
    let expanded = HashSet::from([TrajectoryNode::Turn(0)]);

    // Act
    let rows = trajectory.rows(&expanded, "");

    // Assert
    assert_eq!(
        shape(&rows)[..7],
        [
            (0, TrajectoryExpansion::Expanded, TrajectoryNode::Turn(0)),
            (
                1,
                TrajectoryExpansion::Leaf,
                TrajectoryNode::Envelope { input: 0, turn: 0 }
            ),
            (
                1,
                TrajectoryExpansion::Leaf,
                TrajectoryNode::Input { input: 0, turn: 0 }
            ),
            (
                1,
                TrajectoryExpansion::Leaf,
                TrajectoryNode::Item { item: 0, turn: 0 }
            ),
            (
                1,
                TrajectoryExpansion::Leaf,
                TrajectoryNode::Item { item: 1, turn: 0 }
            ),
            (
                1,
                TrajectoryExpansion::Collapsed,
                TrajectoryNode::Item { item: 2, turn: 0 }
            ),
            (
                1,
                TrajectoryExpansion::Leaf,
                TrajectoryNode::Item { item: 3, turn: 0 }
            ),
        ]
    );
    assert_eq!(rows.len(), 8);
}

#[test]
fn filter_shows_matching_nodes_with_the_nodes_that_hold_them() {
    // Arrange
    let trajectory = trajectory();
    let none = HashSet::new();

    // Act
    let by_result = trajectory.rows(&none, "BYTES_WRITTEN");
    let by_call = trajectory.rows(&none, "cargo");
    let by_turn = trajectory.rows(&none, "turn 2");
    let unmatched = trajectory.rows(&none, "no such text");

    // Assert
    assert_eq!(
        shape(&by_result),
        vec![
            (0, TrajectoryExpansion::Expanded, TrajectoryNode::Turn(0)),
            (
                1,
                TrajectoryExpansion::Expanded,
                TrajectoryNode::Item { item: 2, turn: 0 }
            ),
            (
                2,
                TrajectoryExpansion::Leaf,
                TrajectoryNode::ToolResult { item: 2, turn: 0 }
            ),
        ]
    );
    assert_eq!(
        shape(&by_call),
        vec![
            (0, TrajectoryExpansion::Expanded, TrajectoryNode::Turn(1)),
            (
                1,
                TrajectoryExpansion::Expanded,
                TrajectoryNode::Item { item: 0, turn: 1 }
            ),
            (
                2,
                TrajectoryExpansion::Leaf,
                TrajectoryNode::ToolResult { item: 0, turn: 1 }
            ),
        ]
    );
    assert_eq!(by_turn.len(), 5, "a matching turn shows whole");
    assert_eq!(by_turn[0].node, TrajectoryNode::Turn(1));
    assert_eq!(unmatched, Vec::new());
}

#[test]
fn filter_keeps_a_matching_turn_without_children_collapsed() {
    // Arrange
    let trajectory = Trajectory::new(vec![turn(0, &[], None, Vec::new())]);

    // Act
    let rows = trajectory.rows(&HashSet::new(), "turn 1");

    // Assert
    assert_eq!(
        shape(&rows),
        vec![(0, TrajectoryExpansion::Collapsed, TrajectoryNode::Turn(0))]
    );
}

#[test]
fn nodes_have_roles_and_one_line_previews() {
    // Arrange
    let trajectory = trajectory();
    let item = |turn, item| TrajectoryNode::Item { item, turn };
    let cases = [
        (TrajectoryNode::Turn(0), None, "Turn 1"),
        (
            TrajectoryNode::Envelope { input: 0, turn: 0 },
            Some(TrajectoryRole::Context),
            "Structured response protocol:",
        ),
        (
            TrajectoryNode::Input { input: 0, turn: 0 },
            Some(TrajectoryRole::User),
            "Create notes",
        ),
        (
            TrajectoryNode::Input { input: 0, turn: 1 },
            Some(TrajectoryRole::User),
            "Run the tests",
        ),
        (
            TrajectoryNode::Instructions(1),
            Some(TrajectoryRole::Context),
            "Stay in the repository.",
        ),
        (
            item(0, 0),
            Some(TrajectoryRole::Thinking),
            "Plan the write.",
        ),
        (
            item(0, 1),
            Some(TrajectoryRole::Assistant),
            "I will write notes.",
        ),
        (
            item(0, 2),
            Some(TrajectoryRole::ToolCall),
            "write notes.txt",
        ),
        (item(0, 3), Some(TrajectoryRole::Answer), "Created notes."),
        (
            item(1, 0),
            Some(TrajectoryRole::ToolCall),
            "bash cargo test",
        ),
        (
            TrajectoryNode::ToolResult { item: 2, turn: 0 },
            Some(TrajectoryRole::Result),
            r#"1 line · {"bytes_written":8}"#,
        ),
        (
            TrajectoryNode::ToolResult { item: 0, turn: 1 },
            Some(TrajectoryRole::ResultMissing),
            "The turn stopped before the call was answered.",
        ),
    ];

    for (node, role, preview) in cases {
        // Act, Assert
        assert_eq!(trajectory.role(node), role, "{node:?}");
        assert_eq!(trajectory.preview(node), preview, "{node:?}");
    }
}

#[test]
fn previews_fall_back_for_plain_output_untargeted_calls_and_multiline_results() {
    // Arrange
    let trajectory = Trajectory::new(vec![turn(
        0,
        &["Look"],
        None,
        vec![
            call("list", "not json", Some("a\nb")),
            TranscriptItem::Output("Plain answer".to_string()),
        ],
    )]);

    // Act
    let call_preview = trajectory.preview(TrajectoryNode::Item { item: 0, turn: 0 });
    let result_preview = trajectory.preview(TrajectoryNode::ToolResult { item: 0, turn: 0 });
    let output_preview = trajectory.preview(TrajectoryNode::Item { item: 1, turn: 0 });

    // Assert
    assert_eq!(call_preview, "list");
    assert_eq!(result_preview, "2 lines · a");
    assert_eq!(output_preview, "Plain answer");
}

#[test]
fn role_labels_name_each_badge() {
    // Arrange
    let roles = [
        (TrajectoryRole::Answer, "ANSWER"),
        (TrajectoryRole::Assistant, "ASSISTANT"),
        (TrajectoryRole::Context, "CONTEXT"),
        (TrajectoryRole::Result, "RESULT"),
        (TrajectoryRole::ResultMissing, "NO RESULT"),
        (TrajectoryRole::Thinking, "THINKING"),
        (TrajectoryRole::ToolCall, "TOOL CALL"),
        (TrajectoryRole::User, "USER"),
    ];

    for (role, label) in roles {
        // Act, Assert
        assert_eq!(role.label(), label);
    }
}

#[test]
fn nodes_name_the_node_that_holds_them() {
    // Arrange
    let cases = [
        (TrajectoryNode::Turn(1), None),
        (
            TrajectoryNode::Envelope { input: 0, turn: 1 },
            Some(TrajectoryNode::Turn(1)),
        ),
        (
            TrajectoryNode::Input { input: 0, turn: 1 },
            Some(TrajectoryNode::Turn(1)),
        ),
        (
            TrajectoryNode::Instructions(1),
            Some(TrajectoryNode::Turn(1)),
        ),
        (
            TrajectoryNode::Item { item: 2, turn: 1 },
            Some(TrajectoryNode::Turn(1)),
        ),
        (
            TrajectoryNode::ToolResult { item: 2, turn: 1 },
            Some(TrajectoryNode::Item { item: 2, turn: 1 }),
        ),
    ];

    for (node, parent) in cases {
        // Act, Assert
        assert_eq!(node.parent(), parent, "{node:?}");
    }
}

/// Returns an exact token total of `count`.
fn known(count: u64) -> TokenTotal {
    TokenTotal::Known {
        count,
        is_lower_bound: false,
    }
}

/// Returns a trajectory of one turn per usage in `usages`, each `(input,
/// output, unreported_requests)`.
fn trajectory_with_usage(usages: &[(u64, u64, u32)]) -> Trajectory {
    let turns = usages
        .iter()
        .zip(0..)
        .map(|(&(input, output, unreported_requests), index)| {
            let mut turn = turn(index, &["Create notes"], None, Vec::new());
            let mut usage = TranscriptUsage::new(input, output);
            usage.cache_read = 5;
            usage.reasoning = Some(4);
            usage.unreported_requests = unreported_requests;
            turn.usage = Some(usage);

            turn
        })
        .collect();

    Trajectory::new(turns)
}

/// Returns a lower-bound token total of `count`.
fn lower_bound(count: u64) -> TokenTotal {
    TokenTotal::Known {
        count,
        is_lower_bound: true,
    }
}

#[test]
fn turn_stats_mark_unreported_requests_as_the_usage_panel_does() {
    // Arrange
    let cases = [
        ("every request reported", (100, 20, 0), known(120)),
        ("reported zero", (0, 0, 0), known(0)),
        ("partly reported", (100, 0, 1), lower_bound(100)),
        ("nothing reported", (0, 0, 1), TokenTotal::Unreported),
    ];

    for (name, usage, expected) in cases {
        // Act
        let stats = trajectory_with_usage(&[usage]).turn_stats(0);

        // Assert
        assert_eq!(stats.tokens, Some(expected), "{name}");
    }
}

#[test]
fn token_totals_mark_unreported_requests_as_the_usage_panel_does() {
    // Arrange
    let cases = [
        ("one reported turn", vec![(100, 20, 0)], known(120)),
        (
            "nothing reported in any turn",
            vec![(0, 0, 1), (0, 0, 2)],
            TokenTotal::Unreported,
        ),
        (
            "one turn unreported",
            vec![(100, 20, 0), (0, 0, 1)],
            lower_bound(120),
        ),
        (
            "one turn unreported first",
            vec![(0, 0, 1), (100, 20, 0)],
            lower_bound(120),
        ),
        (
            "one turn partly reported",
            vec![(100, 20, 0), (30, 0, 1)],
            lower_bound(150),
        ),
    ];

    for (name, usages, expected) in cases {
        let trajectory = trajectory_with_usage(&usages);

        // Act
        let (_, tokens) = trajectory.totals();

        // Assert
        assert_eq!(tokens, expected, "{name}");
    }
}

#[test]
fn token_totals_are_unknown_when_no_turn_recorded_usage() {
    // Arrange
    let without_usage = |index| {
        let mut turn = turn(index, &["Create notes"], None, Vec::new());
        turn.usage = None;

        turn
    };
    let trajectory = Trajectory::new(vec![without_usage(0), without_usage(1)]);

    // Act
    let (_, tokens) = trajectory.totals();

    // Assert
    assert_eq!(tokens, TokenTotal::Unreported);
    assert_eq!(Trajectory::new(Vec::new()).totals(), (0, known(0)));
}

#[test]
fn token_total_labels_spell_unknown_and_lower_bounds_as_the_usage_panel_does() {
    // Arrange
    let cases = [
        (known(1_500), "1500"),
        (lower_bound(1_500), "≥1500"),
        (TokenTotal::Unreported, "?"),
    ];

    for (total, expected) in cases {
        // Act
        let label = total.label(|count| count.to_string());

        // Assert
        assert_eq!(label, expected);
    }
}

#[test]
fn turn_details_show_unreported_token_counts_as_the_usage_panel_does() {
    // Arrange
    let cases = [
        (
            "every request reported",
            (100, 20, 0),
            ["100", "5", "20", "4"],
        ),
        ("reported zero", (0, 0, 0), ["0", "5", "0", "4"]),
        ("partly reported", (100, 0, 1), ["≥100", "—", "≥0", "—"]),
        ("nothing reported", (0, 0, 1), ["?", "?", "?", "?"]),
    ];

    for (name, usage, expected) in cases {
        // Act
        let detail = trajectory_with_usage(&[usage]).detail(TrajectoryNode::Turn(0));

        // Assert
        let tokens = detail
            .facts
            .iter()
            .filter(|(label, _)| label.ends_with(" tokens"))
            .map(|(_, value)| value.as_str())
            .collect::<Vec<_>>();
        assert_eq!(tokens, expected, "{name}");
    }
}

#[test]
fn turn_stats_and_totals_count_calls_tokens_and_duration() {
    // Arrange
    let trajectory = trajectory();

    // Act
    let first = trajectory.turn_stats(0);
    let second = trajectory.turn_stats(1);

    // Assert
    assert_eq!(
        first,
        TurnStats {
            calls: 1,
            duration: Duration::from_secs(3),
            status: TranscriptTurnStatus::Completed,
            tokens: Some(known(120)),
        }
    );
    assert_eq!(second.status, TranscriptTurnStatus::Failed);
    assert_eq!(second.tokens, None);
    assert_eq!(trajectory.totals(), (2, lower_bound(120)));
    assert_eq!(trajectory.turn_count(), 2);
    assert!(!trajectory.is_empty());
    assert!(Trajectory::new(Vec::new()).is_empty());
    assert_eq!(
        trajectory.expandable_nodes(),
        HashSet::from([
            TrajectoryNode::Turn(0),
            TrajectoryNode::Turn(1),
            TrajectoryNode::Item { item: 2, turn: 0 },
            TrajectoryNode::Item { item: 0, turn: 1 },
        ])
    );
    assert_eq!(
        Trajectory::new(Vec::new()).default_expanded(),
        HashSet::new()
    );
}

#[test]
fn turn_details_list_status_duration_usage_and_failure() {
    // Arrange
    let trajectory = trajectory();

    // Act
    let completed = trajectory.detail(TrajectoryNode::Turn(0));
    let failed = trajectory.detail(TrajectoryNode::Turn(1));

    // Assert
    assert_eq!(
        completed,
        TrajectoryDetail {
            facts: vec![
                ("Status", "completed".to_string()),
                ("Duration", "3s".to_string()),
                ("Tool calls", "1".to_string()),
                ("Items", "4".to_string()),
                ("Input tokens", "100".to_string()),
                ("Cached tokens", "5".to_string()),
                ("Output tokens", "20".to_string()),
                ("Reasoning tokens", "4".to_string()),
            ],
            sections: Vec::new(),
            title: "Turn 1".to_string(),
        }
    );
    assert_eq!(
        failed.facts,
        vec![
            ("Status", "failed".to_string()),
            ("Duration", "3s".to_string()),
            ("Tool calls", "1".to_string()),
            ("Items", "1".to_string()),
            ("Failure", "transport".to_string()),
        ]
    );
}

#[test]
fn turn_details_show_an_unknown_reasoning_count_apart_from_zero() {
    // Arrange
    let with_reasoning = |reasoning: Option<u64>| {
        let mut turn = turn(0, &["Create notes"], None, Vec::new());
        let mut usage = TranscriptUsage::new(100, 20);
        usage.reasoning = reasoning;
        turn.usage = Some(usage);

        Trajectory::new(vec![turn])
    };
    let cases = [
        ("unknown", None, "—"),
        ("reported zero", Some(0), "0"),
        ("reported count", Some(12), "12"),
    ];

    for (name, reasoning, expected) in cases {
        // Act
        let detail = with_reasoning(reasoning).detail(TrajectoryNode::Turn(0));

        // Assert
        assert!(
            detail
                .facts
                .contains(&("Reasoning tokens", expected.to_string())),
            "{name}: {:?}",
            detail.facts
        );
    }
}

#[test]
fn node_details_show_full_content_with_pretty_json() {
    // Arrange
    let trajectory = trajectory();
    let item = |turn, item| TrajectoryNode::Item { item, turn };

    // Act
    let envelope = trajectory.detail(TrajectoryNode::Envelope { input: 0, turn: 0 });
    let prompt = trajectory.detail(TrajectoryNode::Input { input: 0, turn: 0 });
    let instructions = trajectory.detail(TrajectoryNode::Instructions(1));
    let reasoning = trajectory.detail(item(0, 0));
    let message = trajectory.detail(item(0, 1));
    let tool_call = trajectory.detail(item(0, 2));
    let answer = trajectory.detail(item(0, 3));
    let result = trajectory.detail(TrajectoryNode::ToolResult { item: 2, turn: 0 });
    let missing = trajectory.detail(TrajectoryNode::ToolResult { item: 0, turn: 1 });

    // Assert
    assert_eq!(envelope.title, "Prompt envelope · turn 1");
    assert_eq!(
        envelope.sections,
        vec![(
            "Instructions",
            "Structured response protocol:\n\n- Return JSON.".to_string()
        )]
    );
    assert_eq!(prompt.title, "User prompt · turn 1");
    assert_eq!(
        prompt.sections,
        vec![(
            "Prompt",
            "# Response Style\n\nBe concise.\n\nCreate notes".to_string()
        )]
    );
    assert_eq!(instructions.title, "Turn instructions · turn 2");
    assert_eq!(
        instructions.sections,
        vec![("Instructions", "Stay in the repository.".to_string())]
    );
    assert_eq!(reasoning.title, "Thinking · turn 1");
    assert_eq!(reasoning.facts, vec![("Characters", "28".to_string())]);
    assert_eq!(message.title, "Assistant message · turn 1");
    assert_eq!(tool_call.title, "Tool call · write");
    assert_eq!(
        tool_call.facts,
        vec![
            ("Tool", "write".to_string()),
            ("Target", "notes.txt".to_string()),
            ("Status", "answered".to_string()),
        ]
    );
    assert_eq!(
        tool_call.sections,
        vec![
            (
                "Arguments",
                "{\n  \"path\": \"notes.txt\",\n  \"patch\": \"+harness\"\n}".to_string()
            ),
            ("Result", "{\n  \"bytes_written\": 8\n}".to_string()),
        ]
    );
    assert_eq!(answer.title, "Final answer · turn 1");
    assert_eq!(answer.sections[0], ("Answer", "Created notes.".to_string()));
    assert_eq!(answer.sections[1].0, "Raw output");
    assert_eq!(result.title, "Tool result · write");
    assert_eq!(
        result.facts,
        vec![
            ("Status", "answered".to_string()),
            ("Lines", "1".to_string()),
        ]
    );
    assert_eq!(
        missing.facts,
        vec![
            ("Status", "no result: the turn stopped first".to_string()),
            ("Lines", "0".to_string()),
        ]
    );
}

#[test]
fn plain_output_and_untargeted_calls_keep_their_text() {
    // Arrange
    let trajectory = Trajectory::new(vec![turn(
        0,
        &["Look"],
        None,
        vec![
            call("list", "[1, 2]", None),
            TranscriptItem::Output("Plain answer".to_string()),
        ],
    )]);

    // Act
    let tool_call = trajectory.detail(TrajectoryNode::Item { item: 0, turn: 0 });
    let output = trajectory.detail(TrajectoryNode::Item { item: 1, turn: 0 });

    // Assert
    assert_eq!(
        tool_call.facts,
        vec![
            ("Tool", "list".to_string()),
            ("Status", "no result: the turn stopped first".to_string()),
        ]
    );
    assert_eq!(tool_call.sections[0].1, "[\n  1,\n  2\n]");
    assert_eq!(
        output.sections,
        vec![("Output", "Plain answer".to_string())]
    );
}

#[test]
fn status_labels_name_how_turns_end() {
    // Arrange, Act, Assert
    assert_eq!(status_label(TranscriptTurnStatus::Completed), "completed");
    assert_eq!(status_label(TranscriptTurnStatus::Failed), "failed");
    assert_eq!(
        status_label(TranscriptTurnStatus::Interrupted),
        "interrupted"
    );
}
