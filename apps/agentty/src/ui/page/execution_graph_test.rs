//! Execution graph inspector rendering, scrolling, and action-control unit
//! tests.

use ag_protocol::{ProtocolRequestProfile, QuestionItem};
use ag_session::{
    ExecutionGraphStatus, ForgeKind, GraphBlockedReason, GraphCompletionGate, GraphDependency,
    GraphNodeStatus, GraphNodeWithdrawal, GraphWorkspaceAccess, NodePullRequestLine,
    NodePullRequestState, NodeStackPlace,
};
use ag_tui_text::text_util::wrap_lines_breaking_long_words;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::CellWidth;
use ratatui::style::Modifier;

use super::{
    actions, details, editor_label, header_segments, node_list, pull_request_rows_before, render,
    render_details, segment_rows,
};
use crate::domain::input::InputState;
use crate::domain::node_commit::{NodeCommitAttempt, NodeCommitProgress, NodeCommitStep};
use crate::presentation::execution_graph::tests::{graph_view, parked_owner_view};
use crate::presentation::execution_graph::{GraphEditKind, GraphEditor, GraphViewOutput};
use crate::presentation::graph_chat::gate_label;
use crate::ui::markdown::MarkdownRenderCache;

#[test]
fn proposal_inspector_renders_scrollable_details_and_available_actions() {
    // Arrange
    let mut view = graph_view();
    let mut proposal = ag_session::test_support::graph_proposal_state("preview", "sess");
    proposal.version.outcome = ag_session::GraphProposalVersionOutcome::Generated {
        launch: Some(Box::new(ag_session::StartExecutionGraphRequest {
            graph: view.graphs[0].clone(),
            provider_call_limits: std::collections::BTreeMap::default(),
        })),
        response: ag_protocol::GraphProposalResponse {
            outcome: ag_protocol::GraphProposalOutcome::Proposal {
                proposal: ag_session::test_support::graph_proposal(),
            },
        },
    };
    view.proposal = Some(proposal);
    view.progress = None;
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("terminal");
    let markdown = MarkdownRenderCache::default();

    // Act
    terminal
        .draw(|frame| render(frame, frame.area(), &view, &markdown))
        .expect("render");

    // Assert
    let rendered = (0..30)
        .map(|row| {
            (1..99)
                .map(|column| terminal.backend().buffer()[(column, row)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join(" ");
    let buffer = rendered.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(buffer.contains("Proposal preview v1"));
    let hint = "reply in chat to approve, revise, or cancel";
    assert!(buffer.contains(hint), "{buffer}");
    assert!(!buffer.contains("approve displayed version"), "{buffer}");
    assert!(details(&view).contains("Captured instructions"));
    assert_eq!(
        actions(&view),
        [
            "q back",
            "[/] execution graphs",
            "r refresh",
            "J/K scroll",
            "N notes",
            hint
        ]
    );
    view.proposal
        .as_mut()
        .expect("proposal")
        .version
        .is_cancelled = true;
    assert!(!actions(&view).contains(&hint));
    view.is_proposal_selected = false;
    assert!(actions(&view).contains(&"p proposal"));
}

#[test]
fn nodes_awaiting_answers_point_to_chat_instead_of_an_editor() {
    // Arrange
    let mut view = graph_view();
    let node = &mut view.progress.as_mut().expect("progress").nodes[0];
    node.status = GraphNodeStatus::AwaitingAnswers;
    node.questions = vec![QuestionItem::new("Which target?")];

    // Act
    let awaiting = actions(&view);
    view.progress.as_mut().expect("progress").nodes[0].status = GraphNodeStatus::Succeeded;
    let settled = actions(&view);

    // Assert
    assert!(
        awaiting.contains(&"reply in chat to answer"),
        "{awaiting:?}"
    );
    assert!(!awaiting.contains(&"e reply/revise"), "{awaiting:?}");
    assert!(!settled.contains(&"reply in chat to answer"), "{settled:?}");
    assert!(settled.contains(&"e reply/revise"), "{settled:?}");
}

#[test]
fn inspector_lists_children_under_their_parent_with_its_progress() {
    // Arrange: `first` is a child of `second`, declared before it.
    let mut view = graph_view();
    view.graphs[0].nodes[0].parent_id = Some("second".into());
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("terminal");

    // Act
    let list = node_list(&view, &view.node_order(), 40);
    let narrow = node_list(&view, &view.node_order(), 36);
    let child_details = details(&view);
    terminal
        .draw(|frame| render(frame, frame.area(), &view, &MarkdownRenderCache::default()))
        .expect("render");
    view.selected_node = 1;
    let parent_details = details(&view);

    // Assert
    assert_eq!(
        list,
        "  second: Pending (1 of 1 child done)\n>   first: Succeeded\n"
    );
    // A row too wide for the column drops the children's progress first,
    // which the details pane repeats.
    assert_eq!(narrow, "  second: Pending\n>   first: Succeeded\n");
    assert!(child_details.contains("Parent: second (shares its workspace)\n"));
    assert!(!child_details.contains("Children:"));
    assert!(parent_details.contains("Children: first (1 of 1 child done)\n"));
    let rows = (0..30)
        .map(|row| {
            (0..30)
                .map(|column| terminal.backend().buffer()[(column, row)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>();
    assert!(rows[4].starts_with("│  second: Pending  "), "{rows:?}");
    assert!(!rows[4].contains("child"), "{rows:?}");
    assert!(rows[5].contains(">   first: Succeeded"), "{rows:?}");
}

#[test]
fn output_markdown_wraps_once_and_scrolls_styled_rendered_lines() {
    // Arrange
    let mut view = graph_view();
    let result = view.outputs.remove(0).result;
    view.outputs.push(GraphViewOutput::new(result, r###"{"answer":"## Readable heading\n\n**Bold answer**\n\n- A list item with enough words to wrap in the narrow pane and remain visible.\n\n```rust\n    let ready = true;\n```"}"###.into()));
    let markdown = MarkdownRenderCache::default();

    // Act / Assert
    for width in [80, 28] {
        let mut terminal = Terminal::new(TestBackend::new(width + 2, 8)).expect("terminal");
        let header_lines =
            wrap_lines_breaking_long_words(&details(&view), usize::from(width)).len();
        let output_lines = markdown.render(view.outputs[0].display(), usize::from(width));
        let mut saw_bold = false;
        let mut saw_code = false;
        for (offset, expected) in output_lines.iter().enumerate() {
            view.scroll = u16::try_from(header_lines + offset).expect("offset");
            terminal
                .draw(|frame| render_details(frame, frame.area(), &view, &markdown))
                .expect("render output");
            let buffer = terminal.backend().buffer();
            let line: String = (1..=width)
                .map(|column| buffer[(column, 1)].symbol())
                .collect();
            assert_eq!(
                line.trim_end(),
                expected.to_string().trim_end(),
                "width {width}, offset {offset}"
            );
            saw_bold |=
                (1..=width).any(|column| buffer[(column, 1)].modifier.contains(Modifier::BOLD));
            saw_code |= line.contains("let ready = true;");
            assert!(!line.contains(r#"{"answer""#));
            assert!(!line.contains(r"\n"));
        }
        assert!(saw_bold, "Markdown styles must reach the terminal");
        assert!(saw_code, "code must remain reachable by scrolling");
    }
}

#[test]
fn long_metadata_tokens_remain_complete_when_scrolling_narrow_panes() {
    // Arrange
    let mut view = graph_view();
    let objective = "apps/agentty/src/ui/page/a_very_long_objective_path.rs";
    let error = "https://example.test/a/very/long/error/reference/ERROR_SUFFIX";
    let question = "界界界界界界界界界界界界界界界界界界QUESTION_SUFFIX";
    view.graphs[0].nodes[0].objective = objective.into();
    let progress = &mut view.progress.as_mut().expect("progress").nodes[0];
    progress.last_error = Some(error.into());
    progress.questions = vec![QuestionItem::new(question)];
    view.outputs.clear();
    let markdown = MarkdownRenderCache::default();

    for width in [16, 23] {
        let mut terminal = Terminal::new(TestBackend::new(width + 2, 5)).expect("terminal");
        let metadata = details(&view);
        let line_count = wrap_lines_breaking_long_words(&metadata, usize::from(width)).len();
        let mut scrolled_text = String::new();

        // Act
        for offset in 0..line_count {
            view.scroll = u16::try_from(offset).expect("offset");
            terminal
                .draw(|frame| render_details(frame, frame.area(), &view, &markdown))
                .expect("render metadata");
            let buffer = terminal.backend().buffer();
            let mut line = String::new();
            let mut column = 1;
            while column <= width {
                let symbol = buffer[(column, 1)].symbol();
                line.push_str(symbol);
                column += symbol.cell_width().max(1);
            }
            scrolled_text.push_str(line.trim_end());
        }

        // Assert
        for token in [objective, error, question] {
            assert!(
                scrolled_text.contains(token),
                "width {width}: {scrolled_text}"
            );
        }
    }
}

#[test]
fn long_answer_tokens_remain_complete_when_scrolling_narrow_panes() {
    // Arrange
    let markdown = MarkdownRenderCache::default();
    let cases = [
        (
            "",
            "apps/agentty/src/ui/page/a_very_long_answer_path/ANSWER_SUFFIX",
            "",
        ),
        (
            "`",
            "https://example.test/a/very/long/answer/reference/INLINE_SUFFIX",
            "`",
        ),
        (
            "**",
            "界界e\u{301}👩‍💻界界e\u{301}👩‍💻界界e\u{301}👩‍💻UNICODE_SUFFIX",
            "**",
        ),
        ("```text\n", "a👩‍💻b👩‍💻CODE_SUFFIX", "\n```"),
    ];

    for (prefix, token, suffix) in cases {
        for width in [3, 16, 23] {
            let mut view = graph_view();
            let result = view.outputs.remove(0).result;
            let body = serde_json::json!({ "answer": format!("{prefix}{token}{suffix}") });
            view.outputs
                .push(GraphViewOutput::new(result, body.to_string()));
            let header_lines =
                wrap_lines_breaking_long_words(&details(&view), usize::from(width)).len();
            let mut terminal = Terminal::new(TestBackend::new(width + 2, 5)).expect("terminal");
            let mut scrolled_text = String::new();

            // Act
            for offset in 0..token.chars().count() + 8 {
                view.scroll = u16::try_from(header_lines + offset).expect("offset");
                terminal
                    .draw(|frame| render_details(frame, frame.area(), &view, &markdown))
                    .expect("render answer");
                let buffer = terminal.backend().buffer();
                let mut line = String::new();
                let mut column = 1;
                while column <= width {
                    let symbol = buffer[(column, 1)].symbol();
                    assert!(
                        !symbol.contains('👩') || symbol == "👩‍💻",
                        "partial joined emoji: {symbol:?}"
                    );
                    line.push_str(symbol);
                    column += symbol.cell_width().max(1);
                }
                scrolled_text.push_str(line.trim_end());
                if scrolled_text.contains(token) {
                    break;
                }
            }

            // Assert
            assert!(
                scrolled_text.contains(token),
                "width {width}, prefix {prefix}: {scrolled_text}"
            );
        }
    }
}

#[test]
fn inspector_renders_blocks_exact_output_and_supported_controls() {
    // Arrange
    let mut view = graph_view();
    view.graphs[0].nodes[0].dependencies = vec![GraphDependency {
        node_id: "upstream".into(),
        gate: GraphCompletionGate::ResultValidated {
            output_name: "data".into(),
        },
    }];
    let node = &mut view.progress.as_mut().expect("progress").nodes[0];
    node.blocked = vec![
        GraphBlockedReason::Dependency {
            gate: GraphCompletionGate::ResultAccepted {
                output_name: "plan".into(),
            },
            node_id: "planner".into(),
        },
        GraphBlockedReason::EnvironmentBusy,
        GraphBlockedReason::AwaitingDispatch,
        GraphBlockedReason::BudgetExhausted("calls".into()),
        GraphBlockedReason::ResumeRequired,
    ];
    node.questions = vec![QuestionItem::new("Which target?")];
    node.last_error = Some("Previous failure".into());

    // Act
    let text = details(&view);

    // Assert
    assert_eq!(
        gate_label(&GraphCompletionGate::ExecutionSucceeded),
        "successful execution without questions"
    );
    for expected in [
        "Inspect first",
        "validated data",
        "planner: accepted plan",
        "Workspace is busy",
        "Waiting for worker capacity",
        "Provider-call budget exhausted: calls",
        "resume required",
        "Previous failure",
        "Which target?",
        "response v1 (Validated)",
    ] {
        assert!(text.contains(expected), "details lack {expected:?}");
    }
    for kind in [
        None,
        Some(GraphEditKind::Reply),
        Some(GraphEditKind::Cancel),
        Some(GraphEditKind::ExtendBudget),
        Some(GraphEditKind::ExtendPool),
    ] {
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).expect("terminal");
        view.editor = kind.map(|kind| GraphEditor {
            input: InputState::with_text("Graph input text".into()),
            kind,
            needs_reconciliation: matches!(kind, GraphEditKind::Reply),
        });
        terminal
            .draw(|frame| render(frame, frame.area(), &view, &MarkdownRenderCache::default()))
            .expect("render");
        let buffer = terminal.backend().buffer();
        let rendered: String = buffer
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect();
        assert!(rendered.contains("Execution graphs"));
        assert!(rendered.contains("Exact output body"));
        assert!(rendered.contains(if kind.is_some() {
            "Graph input"
        } else {
            "a accept displayed version"
        }));
        if kind == Some(GraphEditKind::Reply) {
            assert!(rendered.contains("Ctrl+r reconcile draft"));
        }
        match kind {
            None => assert!(rendered.contains("b add provider calls")),
            Some(GraphEditKind::ExtendBudget) => {
                assert!(rendered.contains("provider calls to add to budget calls"));
            }
            Some(GraphEditKind::ExtendPool) => {
                assert!(rendered.contains("provider calls to add to the session's pool"));
            }
            Some(_) => {}
        }
    }
}

#[test]
fn inspector_offers_withdrawal_and_node_cancellation_only_where_they_apply() {
    // Arrange: `second` never started; `first` runs in `running`.
    let mut pending = graph_view();
    pending.selected_node = 1;
    let mut running = graph_view();
    running.progress.as_mut().expect("progress").nodes[0].status = GraphNodeStatus::Running;
    running.editor = Some(GraphEditor {
        input: InputState::default(),
        kind: GraphEditKind::CancelNode,
        needs_reconciliation: false,
    });
    let mut withdrawn = pending.clone();
    let node = &mut withdrawn.progress.as_mut().expect("progress").nodes[1];
    node.status = GraphNodeStatus::Withdrawn;
    node.blocked = vec![GraphBlockedReason::Withdrawn(GraphNodeWithdrawal {
        actor: "user".into(),
        requested_node_id: "second".into(),
    })];

    // Act
    let pending_actions = actions(&pending);
    let running_actions = actions(&running);
    let withdrawn_actions = actions(&withdrawn);
    let markdown = MarkdownRenderCache::default();
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).expect("terminal");
    terminal
        .draw(|frame| render(frame, frame.area(), &running, &markdown))
        .expect("render");
    let rendered: String = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect();

    // Assert
    assert!(pending_actions.contains(&"d withdraw node"));
    assert!(!pending_actions.contains(&"c cancel node"));
    assert!(running_actions.contains(&"c cancel node"));
    assert!(!running_actions.contains(&"d withdraw node"));
    assert!(!withdrawn_actions.contains(&"d withdraw node"));
    assert!(rendered.contains("stop running node first"));
    assert!(details(&withdrawn).contains("Status: Withdrawn"));
    assert!(details(&withdrawn).contains("\nWithdrawn by user"));
    assert!(!details(&withdrawn).contains("Blocked:"));
}

#[test]
fn withdrawal_confirmations_and_utility_nodes_explain_themselves() {
    // Arrange: withdrawing `second` leaves nothing to run; `first` runs as a
    // fresh utility in `utility`.
    let mut confirming = graph_view();
    confirming.selected_node = 1;
    confirming.editor = Some(GraphEditor {
        input: InputState::default(),
        kind: GraphEditKind::Withdraw,
        needs_reconciliation: false,
    });
    let mut utility = graph_view();
    let node = &mut utility.progress.as_mut().expect("progress").nodes[0];
    node.status = GraphNodeStatus::Running;
    node.executions = vec![ag_session::GraphExecutionRef::UtilityRun {
        run_id: "run".into(),
    }];
    let markdown = MarkdownRenderCache::default();
    let mut terminal = Terminal::new(TestBackend::new(160, 40)).expect("terminal");

    // Act
    terminal
        .draw(|frame| render(frame, frame.area(), &confirming, &markdown))
        .expect("render");
    let rendered: String = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect();

    // Assert
    assert!(rendered.contains("Withdraw second."));
    assert!(rendered.contains("the graph then completes"));
    assert!(actions(&utility).contains(&"utility node: stops only with its graph (x)"));
    assert!(!actions(&utility).contains(&"c cancel node"));
}

#[test]
fn inspector_renders_empty_failed_and_host_coordinated_graphs_at_small_sizes() {
    // Arrange
    let original = graph_view();

    // Act / Assert
    for scenario in [
        "none",
        "no-progress",
        "no-output",
        "node-missing",
        "failed",
        "focused",
    ] {
        let mut view = original.clone();
        match scenario {
            "none" => {
                view.graphs.clear();
                view.progress = None;
            }
            "no-progress" => view.progress = None,
            "no-output" => view.outputs.clear(),
            "node-missing" => view.selected_node = 9,
            "failed" => {
                view.progress.as_mut().expect("progress").nodes[0].status = GraphNodeStatus::Failed;
                view.progress.as_mut().expect("progress").status = ExecutionGraphStatus::Failed;
            }
            _ => {
                view.graphs[0].nodes[0].execution.response_profile =
                    ProtocolRequestProfile::FocusedReview;
                view.graphs[0].nodes[0].execution.workspace_access =
                    GraphWorkspaceAccess::BackgroundRead;
            }
        }
        let text = details(&view);
        if scenario == "focused" {
            assert!(text.contains("new generation"));
        }
        if scenario == "no-output" {
            assert!(!text.contains("Output 1/"));
        }
        for (width, height) in [(80, 24), (30, 12), (5, 3)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
            terminal
                .draw(|frame| render(frame, frame.area(), &view, &MarkdownRenderCache::default()))
                .expect("small render");
            if scenario == "no-progress" && width == 80 {
                let rendered: String = terminal
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .map(ratatui::buffer::Cell::symbol)
                    .collect();
                assert!(rendered.contains("Unavailable"));
            }
        }
    }
}

#[test]
fn editor_notices_wrap_and_scroll_without_hiding_the_draft() {
    // Arrange
    let mut view = graph_view();
    view.editor = Some(GraphEditor {
        input: InputState::with_text("Preserved draft".into()),
        kind: GraphEditKind::Reply,
        needs_reconciliation: true,
    });
    view.notice = format!(
        "Draft retained. Permission denied. {} FINAL_REASON. Ctrl+r to reconcile; Esc to discard.",
        "The persisted execution can no longer accept this revision. ".repeat(8)
    );

    // Act / Assert
    for (width, height) in [(80, 24), (120, 40), (30, 18)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
        let mut reached_end = false;
        for offset in 0..40 {
            view.notice_scroll = offset;
            terminal
                .draw(|frame| render(frame, frame.area(), &view, &MarkdownRenderCache::default()))
                .expect("render");
            let rendered: String = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect();
            assert!(rendered.contains("Preserved draft"));
            if offset == 0 {
                assert!(rendered.contains("Permission"));
                assert!(rendered.contains("denied."));
            }
            reached_end |= rendered.contains("FINAL_REASON");
        }
        assert!(
            reached_end,
            "complete notice should be reachable at width {width}"
        );
    }
    for (width, height) in [(5, 3), (0, 0)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), &view, &MarkdownRenderCache::default()))
            .expect("small render");
    }
}

/// The header as one line, as it reads when the terminal is wide enough.
fn header_title(view: &crate::presentation::execution_graph::GraphView) -> String {
    header_segments(view).join(" | ")
}

#[test]
fn the_header_breaks_between_segments_so_the_call_count_stays_visible() {
    // Arrange
    let mut view = graph_view();
    view.graphs[0].id = format!("graph-{}", "z".repeat(80));
    view.progress.as_mut().expect("progress").status = ExecutionGraphStatus::Completed;
    view.task_worktrees.worktrees = vec![(
        ag_session::TaskWorktreeId::for_node(&"sess".into(), "graph", "api"),
        None,
    )];
    view.is_orchestrating = Some(true);
    view.orchestrator_calls = Some((48, 200));
    let segments = ["Completed", "Worktrees 1/10", "Calls 48/200", "revision 1"];
    let rendered_at = |width: u16, view: &crate::presentation::execution_graph::GraphView| {
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), view, &MarkdownRenderCache::default()))
            .expect("render");
        let buffer = terminal.backend().buffer();

        (0..buffer.area.height)
            .map(|row| {
                (0..buffer.area.width)
                    .map(|column| buffer[(column, row)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
    };

    // Act
    let at_140 = rendered_at(140, &view);
    let at_80 = rendered_at(80, &view);
    let at_30 = rendered_at(30, &view);
    view.progress.as_mut().expect("progress").status = ExecutionGraphStatus::Running;
    let running_at_140 = rendered_at(140, &view);
    let wide = rendered_at(240, &view);

    // Assert
    for rows in [&at_140, &at_80, &at_30, &running_at_140] {
        let header = rows[..12].join("\n");
        for segment in &segments[1..] {
            assert!(header.contains(segment), "{segment} missing in\n{header}");
        }
    }
    assert!(at_140[..12].join("\n").contains("Completed"));
    assert!(running_at_140[..12].join("\n").contains("Running"));
    // The segments the header cannot fit on one row go to the next, and a
    // header that fits keeps its single row.
    assert!(at_140[1].contains("Graph 1/1"));
    assert!(!at_140[1].contains("Calls 48/200"));
    assert!(at_140[2].contains("Calls 48/200"));
    assert!(wide[1].contains("Calls 48/200"));
    assert!(wide[2].starts_with('└'));
    // At 80 columns the sections below the header still draw.
    assert!(at_80.join("\n").contains("Controls"));
    assert!(at_30.join("\n").contains("Execution graphs"));
    // A segment wider than the pane wraps inside itself, whole.
    assert_eq!(at_30[..12].join("").matches('z').count(), 80);
    // The header never takes more than half of a short terminal, so the
    // nodes keep their pane while an editor is open.
    view.editor = Some(GraphEditor {
        input: InputState::default(),
        kind: GraphEditKind::Reply,
        needs_reconciliation: false,
    });
    assert!(rendered_at(30, &view).join("\n").contains("Nodes"));
}

#[test]
fn controls_break_between_actions_and_never_inside_one() {
    // Arrange
    let actions = [
        "q back",
        "r refresh",
        "s resume graph",
        "a very long action label",
    ];

    // Act
    let rows = segment_rows(&actions, 20);

    // Assert
    assert_eq!(
        rows,
        [
            "q back | r refresh",
            "s resume graph",
            "a very long action label"
        ]
    );
    assert_eq!(segment_rows(&[] as &[&str], 20), Vec::<String>::new());
}

#[test]
fn inspector_header_names_the_graph_label_and_what_waits_for_a_reply() {
    // Arrange
    let mut view = crate::presentation::execution_graph::tests::acceptance_gated_view();
    let unnamed = header_title(&view);
    let launched = std::collections::BTreeSet::from(["graph".to_string()]);
    view.names = crate::presentation::graph_names::GraphNames::new(
        &view.graphs,
        &launched,
        &std::collections::BTreeMap::new(),
    );
    let unlabeled = header_title(&view);
    view.names = crate::presentation::graph_names::GraphNames::new(
        &view.graphs,
        &launched,
        &std::collections::BTreeMap::from([("graph".into(), "research".into())]),
    );
    let progress = view.progress.as_mut().expect("progress");
    progress.nodes[0].status = GraphNodeStatus::Succeeded;
    let labeled = header_title(&view);
    // An older paused graph's output waits for a resume, not for a reply.
    view.progress.as_mut().expect("progress").status = ExecutionGraphStatus::Paused;
    let mut newer = view.graphs[0].clone();
    newer.id = "newer".into();
    view.graphs.push(newer);
    let paused = header_title(&view);
    view.graphs.clear();
    let empty = header_title(&view);

    // Assert
    assert_eq!(
        unnamed,
        "Graph 1/1: graph | revision 1 | Blocked | 1 waiting for you"
    );
    assert_eq!(
        unlabeled,
        "Graph 1/1: graph 1 · graph | revision 1 | Blocked | 1 waiting for you"
    );
    assert_eq!(
        labeled,
        "Graph 1/1: research · graph | revision 1 | Blocked | 1 waiting for you"
    );
    assert_eq!(
        paused,
        "Graph 1/2: research · graph | revision 1 | Paused | 1 awaiting approval after a resume"
    );
    assert_eq!(empty, "Execution graphs: none saved for this session");
}

#[test]
fn standalone_owners_say_what_canceling_and_discarding_drop() {
    // Arrange
    let mut discarding = parked_owner_view(true);
    discarding.editor = Some(GraphEditor {
        input: InputState::default(),
        kind: GraphEditKind::DiscardWorktree,
        needs_reconciliation: false,
    });
    let mut canceling = parked_owner_view(false);
    canceling.progress.as_mut().expect("progress").nodes[0].status = GraphNodeStatus::Running;
    canceling.editor = Some(GraphEditor {
        input: InputState::default(),
        kind: GraphEditKind::CancelNode,
        needs_reconciliation: false,
    });
    let mut graph_canceling = canceling.clone();
    graph_canceling.editor.as_mut().expect("editor").kind = GraphEditKind::Cancel;
    let mut shared = graph_view();
    shared.editor = graph_canceling.editor.clone();
    let markdown = MarkdownRenderCache::default();
    let render_text = |view| {
        let mut terminal = Terminal::new(TestBackend::new(200, 40)).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), view, &markdown))
            .expect("render");
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>()
    };

    // Act
    let discard = render_text(&discarding);
    let cancel = render_text(&canceling);
    let graph_cancel = render_text(&graph_canceling);
    let shared_cancel = render_text(&shared);

    // Assert
    assert!(actions(&parked_owner_view(false)).contains(&"d discard worktree"));
    assert!(discard.contains("Type discard, then Enter to delete the worktree of node first"));
    assert!(cancel.contains("Its worktree goes with the changes it has not committed"));
    assert!(graph_cancel.contains("The worktrees of its running standalone nodes go"));
    assert!(!shared_cancel.contains("standalone"));
}

#[test]
fn the_confirmation_shows_every_directory_it_deletes_across_worktrees() {
    // Arrange: two worktrees, then one with more directories than fit.
    let mut two = reclaim_view(&[("api", &[2, 1]), ("ui", &[3])]);
    let mut many = reclaim_view(&[("api", &[1; 12])]);
    let many_offer = many.reclaim_offer.take().expect("offer");
    many.reclaim_offer =
        Some(many_offer.fit(crate::presentation::execution_graph::GraphView::RECLAIM_LISTING_ROWS));

    // Act
    let shown = render_text_at(&two, 200, 40);
    let two_fits = two.reclaim_shown.get();
    let crowded = render_text_at(&many, 200, 40);
    render_text_at(&two, 200, 12);
    let cramped_fits = two.reclaim_shown.get();
    two.notice_scroll = 3;
    let scrolled = render_text_at(&two, 200, 40);

    // Assert
    assert!(actions(&two).contains(&"f free disk space"));
    assert!(!actions(&graph_view()).contains(&"f free disk space"));
    for expected in [
        "delete the 3 directories in 2 worktrees listed below (6 MiB)",
        "They cannot be recovered",
        "  target-0/ 2 MiB",
        "  target-1/ 1 MiB",
        "  target-0/ 3 MiB",
        "Total: 6 MiB",
    ] {
        assert!(shown.contains(expected), "the listing shows everything");
        assert!(
            scrolled.contains(expected),
            "scrolling changes nothing shown"
        );
    }
    assert!(two_fits);
    assert!(!cramped_fits, "a listing cut off cannot be confirmed");
    assert!(crowded.contains("5 more not included; reclaim again for more"));
    assert!(crowded.contains("delete the 7 directories in 1 worktree"));
}

/// A graph view confirming the freeing of `worktrees`, each named with the
/// sizes in MiB of its directories `target-0/`, `target-1/`, and so on.
fn reclaim_view(worktrees: &[(&str, &[u64])]) -> crate::presentation::execution_graph::GraphView {
    let mut view = parked_owner_view(false);
    view.task_worktrees.worktrees =
        vec![(view.kept_worktree.as_ref().expect("kept").id.clone(), None)];
    view.reclaim_offer = Some(crate::domain::graph_resource::ReclaimOffer {
        omitted: 0,
        targets: worktrees
            .iter()
            .map(
                |(name, sizes)| crate::domain::graph_resource::ReclaimTarget {
                    directories: sizes
                        .iter()
                        .enumerate()
                        .map(
                            |(index, mib)| crate::domain::graph_resource::ReclaimDirectory {
                                path: format!("target-{index}/"),
                                size: crate::domain::graph_resource::MeasuredSize {
                                    bytes: mib << 20,
                                    is_lower_bound: false,
                                },
                            },
                        )
                        .collect(),
                    worktree: ag_session::TaskWorktreeId::for_node(&"sess".into(), "graph", name),
                },
            )
            .collect(),
    });
    view.editor = Some(GraphEditor {
        input: InputState::default(),
        kind: GraphEditKind::ReclaimSpace,
        needs_reconciliation: false,
    });

    view
}

/// Draws `view` on a `cols` by `rows` terminal, returning its text.
fn render_text_at(
    view: &crate::presentation::execution_graph::GraphView,
    cols: u16,
    rows: u16,
) -> String {
    let markdown = MarkdownRenderCache::default();
    let mut terminal = Terminal::new(TestBackend::new(cols, rows)).expect("terminal");
    terminal
        .draw(|frame| render(frame, frame.area(), view, &markdown))
        .expect("render");

    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect()
}

#[test]
fn the_controls_offer_raising_the_chat_call_pool_when_no_budget_is_spent() {
    // Arrange
    let mut view = graph_view();
    view.orchestrator_calls = Some((200, 200));
    let mut terminal = Terminal::new(TestBackend::new(160, 40)).expect("terminal");

    // Act
    terminal
        .draw(|frame| render(frame, frame.area(), &view, &MarkdownRenderCache::default()))
        .expect("render");

    // Assert
    let rendered: String = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect();
    assert!(rendered.contains("b raise chat call pool"));
}

#[test]
fn the_controls_offer_switching_the_orchestrator_the_other_way_and_the_header_shows_it_off() {
    // Arrange
    let rendered = |is_orchestrating| {
        let mut view = graph_view();
        view.is_orchestrating = is_orchestrating;
        let mut terminal = Terminal::new(TestBackend::new(160, 40)).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), &view, &MarkdownRenderCache::default()))
            .expect("render");

        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>()
    };

    // Act
    let shown = [Some(true), Some(false), None].map(rendered);

    // Assert: the header says when it is off.
    assert!(shown[0].contains("O switch orchestrator off"));
    assert!(!shown[0].contains("Orchestrator off"));
    assert!(shown[1].contains("O switch orchestrator on"));
    assert!(shown[1].contains("Orchestrator off"));
    assert!(!shown[2].contains("orchestrator"));
}

/// The line of an open GitHub pull request `#12` into `main`, as the host
/// stored it.
fn pull_request_line(text: &str) -> NodePullRequestLine {
    NodePullRequestLine {
        base: "main".into(),
        display_id: Some("#12".into()),
        forge: Some(ForgeKind::GitHub),
        is_draft: true,
        problem: None,
        stack: NodeStackPlace::Alone,
        state: NodePullRequestState::Open,
        text: text.into(),
        url: Some("https://github.com/acme/repo/pull/12".into()),
    }
}

#[test]
fn a_nodes_pull_request_is_a_row_under_it_that_selection_skips() {
    // Arrange
    let mut view = graph_view();
    view.pull_requests
        .insert("first".into(), pull_request_line("PR #12 draft"));

    // Act
    let list = node_list(&view, &view.node_order(), 40);
    let narrow = node_list(&view, &view.node_order(), 12);

    // Assert
    assert_eq!(
        list,
        "> first: Succeeded\n    PR #12 draft\n  second: Pending\n"
    );
    assert_eq!(
        narrow,
        "> first: Succeeded\n    PR #1...\n  second: Pending\n"
    );
    assert_eq!(view.node_order().len(), 2, "the row is not a node");
}

#[test]
fn the_selected_node_stays_in_view_below_pull_request_rows() {
    // Arrange: the list pane shows two rows, and `first` takes two of them.
    let mut view = graph_view();
    view.pull_requests
        .insert("first".into(), pull_request_line("PR #12 draft"));
    view.selected_node = 1;

    // Act
    let shown = render_text_at(&view, 100, 14);

    // Assert
    assert!(shown.contains("> second: Pending"), "{shown}");
}

#[test]
fn details_name_the_pull_request_its_address_base_and_stack() {
    // Arrange
    let mut view = graph_view();
    let mut line = pull_request_line("PR #12 draft · checks running · stack 7");
    line.stack = NodeStackPlace::Stack(7);
    view.pull_requests.insert("first".into(), line);

    // Act
    let shown = details(&view);
    view.selected_node = 1;
    let other = details(&view);

    // Assert
    assert!(shown.contains(
        "Pull request: PR #12 draft · checks running · stack 7\nAddress: \
         https://github.com/acme/repo/pull/12\nBase: main (stack 7)\n"
    ));
    assert!(!other.contains("Pull request:"));
}

#[test]
fn details_name_a_base_outside_a_stack_and_a_forge_without_stacks() {
    // Arrange
    let cases = [
        (
            NodeStackPlace::HandSet,
            "Base: wt/s-api (base set by hand)\n",
        ),
        (
            NodeStackPlace::LeftOut,
            "Base: wt/s-api (not in a stack: GitHub stacks are a line)\n",
        ),
        (
            NodeStackPlace::NoStacks,
            "Base: wt/s-api (GitLab has no stacks; the merge request targets the branch it builds \
             on)\n",
        ),
    ];

    for (place, expected) in cases {
        let mut view = graph_view();
        let mut line = pull_request_line("PR #12 draft");
        line.base = "wt/s-api".into();
        line.stack = place;
        view.pull_requests.insert("first".into(), line);

        // Act
        let shown = details(&view);

        // Assert
        assert!(shown.contains(expected), "{place:?} should show {expected}");
    }
}

#[test]
fn a_node_that_is_committing_shows_its_step_on_its_row_and_its_attempts_in_its_details() {
    // Arrange
    let mut view = graph_view();
    view.commits.insert(
        "first".into(),
        NodeCommitProgress {
            attempts: vec![NodeCommitAttempt {
                error: "git hook run pre-commit: ruff....Failed".into(),
                max_attempts: 10,
                number: 1,
            }],
            step: NodeCommitStep::Resolving {
                attempt: 1,
                max_attempts: 10,
            },
        },
    );

    // Act
    let list = node_list(&view, &view.node_order(), 80);
    let shown = details(&view);
    view.selected_node = 1;
    let other = details(&view);

    // Assert
    assert_eq!(
        list,
        "> first: Succeeded, fixing a commit failure, attempt 1/10\n  second: Pending\n"
    );
    assert!(shown.contains(
        "Commit: fixing a commit failure, attempt 1/10\nCommit attempt 1/10 failed: git hook run \
         pre-commit: ruff....Failed\n"
    ));
    assert!(!other.contains("Commit"));
}

#[test]
fn an_uncommitted_node_says_its_work_is_done_and_offers_to_commit_it_again() {
    // Arrange
    let mut failed = graph_view();
    failed.progress.as_mut().expect("progress").nodes[0].status = GraphNodeStatus::Failed;
    let mut uncommitted = graph_view();
    let node = &mut uncommitted.progress.as_mut().expect("progress").nodes[0];
    node.status = GraphNodeStatus::Uncommitted;
    node.last_error = Some("Node `first` could not be committed".into());

    // Act
    let shown = details(&uncommitted);
    let controls = actions(&uncommitted);
    let failed_shown = details(&failed);
    let failed_controls = actions(&failed);

    // Assert
    assert!(shown.contains("Status: Uncommitted | Attempts: 1\n"));
    assert!(shown.contains(
        "Work done, not committed: `t` commits it again without running the turn\nError: Node \
         `first` could not be committed\n"
    ));
    assert!(controls.contains(&"t retry commit"));
    assert!(!controls.contains(&"t retry node"));
    assert!(!failed_shown.contains("Work done"));
    assert!(failed_controls.contains(&"t retry node"));
}

#[test]
fn a_pull_request_without_an_address_shows_no_address_and_no_stack() {
    // Arrange
    let mut view = graph_view();
    let mut line = pull_request_line("pushed, no pull request yet");
    line.display_id = None;
    line.forge = None;
    line.url = None;
    view.pull_requests.insert("first".into(), line);

    // Act
    let shown = details(&view);

    // Assert
    assert!(shown.contains("Pull request: pushed, no pull request yet\nBase: main\n"));
    assert!(!shown.contains("Address:") && !shown.contains("Base: main ("));
}

#[test]
fn v_is_offered_only_for_a_pull_request_with_an_address_worded_per_forge() {
    // Arrange
    let mut view = graph_view();
    let mut gitlab = pull_request_line("MR !12 draft");
    gitlab.forge = Some(ForgeKind::GitLab);
    let mut unknown = pull_request_line("open");
    unknown.forge = None;
    let mut unaddressed = pull_request_line("publishing");
    unaddressed.url = None;

    // Act
    let none = actions(&view);
    view.pull_requests
        .insert("first".into(), pull_request_line("PR #12 draft"));
    let github = actions(&view);
    view.pull_requests.insert("first".into(), gitlab);
    let merge = actions(&view);
    view.pull_requests.insert("first".into(), unknown);
    let bare = actions(&view);
    view.pull_requests.insert("first".into(), unaddressed);
    let without_address = actions(&view);

    // Assert
    assert!(!none.iter().any(|action| action.starts_with("v ")));
    assert!(github.contains(&"v open pull request"), "{github:?}");
    assert!(merge.contains(&"v open merge request"), "{merge:?}");
    assert!(bare.contains(&"v open pull request"), "{bare:?}");
    assert!(
        !without_address
            .iter()
            .any(|action| action.starts_with("v "))
    );
}

#[test]
fn a_gitlab_nodes_details_say_merge_request() {
    // Arrange
    let mut view = graph_view();
    let mut line = pull_request_line("MR !4 merged");
    line.forge = Some(ForgeKind::GitLab);
    view.pull_requests.insert("first".into(), line);

    // Act
    let shown = details(&view);

    // Assert
    assert!(shown.contains("Merge request: MR !4 merged\n"));
}

#[test]
fn every_pull_request_row_above_a_node_scrolls_the_list() {
    // Arrange
    let mut view = graph_view();
    for node in ["first", "second"] {
        view.pull_requests
            .insert(node.into(), pull_request_line("PR #12 draft"));
    }
    let order = view.node_order();

    // Act
    let before = [0, 1, 2].map(|position| pull_request_rows_before(&view, &order, position));

    // Assert
    assert_eq!(before, [0, 1, 2]);
}

/// `view` with an editor of `kind` open.
fn editing(
    mut view: crate::presentation::execution_graph::GraphView,
    kind: GraphEditKind,
) -> crate::presentation::execution_graph::GraphView {
    view.editor = Some(GraphEditor {
        input: InputState::default(),
        kind,
        needs_reconciliation: false,
    });

    view
}

/// The label of the editor `view` has open.
fn label_of(view: &crate::presentation::execution_graph::GraphView) -> String {
    editor_label(view, view.editor.as_ref().expect("editor"))
}

/// A running standalone owner whose node `first` published the pull request
/// `line`.
fn publishing_owner(
    line: NodePullRequestLine,
    kind: GraphEditKind,
) -> crate::presentation::execution_graph::GraphView {
    let mut view = parked_owner_view(true);
    view.progress.as_mut().expect("progress").nodes[0].status = GraphNodeStatus::Running;
    view.pull_requests.insert("first".into(), line);

    editing(view, kind)
}

#[test]
fn removing_confirmations_without_a_record_keep_their_words() {
    // Arrange
    let discarding = editing(parked_owner_view(true), GraphEditKind::DiscardWorktree);
    let mut canceling = parked_owner_view(false);
    canceling.progress.as_mut().expect("progress").nodes[0].status = GraphNodeStatus::Running;
    let node = editing(canceling.clone(), GraphEditKind::CancelNode);
    let graph = editing(canceling, GraphEditKind::Cancel);
    let mut merged = pull_request_line("PR #12 merged");
    merged.state = NodePullRequestState::Merged;
    let finished = publishing_owner(merged, GraphEditKind::DiscardWorktree);

    // Act
    let labels = [&discarding, &node, &graph, &finished].map(label_of);

    // Assert
    assert_eq!(
        labels,
        [
            discard_label_without_clause(&discarding),
            "Type cancel, then Enter to stop running node first; the rest of the graph keeps \
             running. Its worktree goes with the changes it has not committed, unless it holds \
             commits"
                .to_string(),
            "Type cancel, then Enter to cancel this graph. The worktrees of its running \
             standalone nodes go with the changes they have not committed, unless they hold \
             commits"
                .to_string(),
            discard_label_without_clause(&finished),
        ]
    );
}

/// The discard label of `view` as it reads with no clause.
fn discard_label_without_clause(view: &crate::presentation::execution_graph::GraphView) -> String {
    format!(
        "Type discard, then Enter to delete the worktree of node first, its branch {}, and the \
         work in them that nothing else keeps: its commits and uncommitted changes",
        view.kept_worktree.as_ref().expect("kept").id.branch()
    )
}

#[test]
fn removing_confirmations_say_which_open_pull_requests_stay() {
    // Arrange
    let draft = pull_request_line("PR #12 draft");
    let mut merge_request = pull_request_line("MR !4 draft");
    merge_request.display_id = Some("!4".into());
    merge_request.forge = Some(ForgeKind::GitLab);
    let discarding = publishing_owner(draft.clone(), GraphEditKind::DiscardWorktree);
    let node = publishing_owner(merge_request, GraphEditKind::CancelNode);
    let graph = publishing_owner(draft, GraphEditKind::Cancel);
    let mut shared = graph.clone();
    shared.progress.as_mut().expect("progress").nodes[0].status = GraphNodeStatus::Running;
    shared.graphs[0].nodes[0].env_id = ag_session::EnvId::SessionWorktree("sess".into());

    // Act
    let discard = label_of(&discarding);
    let cancel_node = label_of(&node);
    let cancel_graph = label_of(&graph);
    let shared_cancel_node = label_of(&editing(shared, GraphEditKind::CancelNode));

    // Assert
    assert!(discard.ends_with(
        "uncommitted changes. The draft pull request #12 stays open and its remote branch is not \
         deleted."
    ));
    assert!(cancel_node.ends_with(
        "unless it holds commits. The draft merge request !4 stays open and its remote branch is \
         not deleted."
    ));
    assert!(cancel_graph.ends_with(
        "unless they hold commits. The draft pull request #12 stays open and its remote branch is \
         not deleted."
    ));
    assert!(
        !shared_cancel_node.contains("stays open"),
        "a node without a worktree of its own removes nothing"
    );
}

#[test]
fn a_graph_cancel_without_standalone_nodes_still_names_the_pull_requests_that_stay() {
    // Arrange
    let mut view = editing(graph_view(), GraphEditKind::Cancel);
    view.pull_requests
        .insert("first".into(), pull_request_line("PR #12 draft"));
    view.pull_requests
        .insert("second".into(), pull_request_line("PR #13 draft"));
    view.pull_requests
        .get_mut("second")
        .expect("second")
        .display_id = Some("#13".into());

    // Act
    let label = label_of(&view);

    // Assert
    assert_eq!(
        label,
        "Type cancel, then Enter to cancel this graph. The draft pull requests #12 and #13 stay \
         open and their remote branches are not deleted."
    );
}

#[test]
fn a_long_clause_grows_the_confirmation_instead_of_being_cut_off() {
    // Arrange
    let view = publishing_owner(
        pull_request_line("PR #12 draft"),
        GraphEditKind::DiscardWorktree,
    );

    // Act
    let wide = render_text_at(&view, 200, 30);
    let narrow = [40, 60, 80, 120].map(|columns| render_text_at(&view, columns, 40));

    // Assert
    assert!(wide.contains("not deleted."));
    for text in narrow {
        assert!(text.contains("deleted."), "the last row of the label shows");
        assert!(text.contains("Graph input"), "the input is still there");
    }
}
