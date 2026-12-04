//! Graph inspector key routing, navigation, and editor tests.

use ag_protocol::QuestionItem;
use ag_session::{
    ExecutionGraphStatus, GraphBlockedReason, GraphNodeContinuation, GraphNodeStatus,
    GraphNodeWithdrawal, GraphProposalVersionOutcome,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{
    AdmittedAction, GraphKeyAction, NO_ORCHESTRATOR, open_editor, resolve_editor_key, resolve_key,
};
use crate::app::graph_view::GraphViewAction;
use crate::domain::input::InputState;
use crate::presentation::execution_graph::tests::{
    budget_exhausted_view, graph_view, parked_owner_view,
};
use crate::presentation::execution_graph::{GraphEditKind, GraphView};

fn key(view: &mut GraphView, code: KeyCode) -> GraphKeyAction {
    resolve_key(view, KeyEvent::new(code, KeyModifiers::NONE))
}

#[test]
fn proposal_selection_is_read_only_and_ignores_former_action_keys() {
    // Arrange
    let mut view = graph_view();
    let mut proposal = ag_session::test_support::graph_proposal_state("preview", "sess");
    proposal.version.outcome = GraphProposalVersionOutcome::Generated {
        launch: None,
        response: ag_protocol::GraphProposalResponse {
            outcome: ag_protocol::GraphProposalOutcome::Clarification {
                questions: vec![QuestionItem::new("Target?")],
            },
        },
    };
    view.proposal = Some(proposal);
    view.progress = None;
    let inspected = view.clone();

    // Act
    let actions: Vec<GraphKeyAction> = ['a', 'g', 'n', 'x', 'e', 't', 's']
        .into_iter()
        .map(|code| key(&mut view, KeyCode::Char(code)))
        .collect();
    key(&mut view, KeyCode::Char(']'));
    let deselected = view.is_proposal_selected;
    let reselected = key(&mut view, KeyCode::Char('p'));

    // Assert
    assert!(
        actions
            .iter()
            .all(|action| matches!(action, GraphKeyAction::None))
    );
    assert!(inspected.graph().is_none());
    assert!(!deselected);
    assert!(matches!(reselected, GraphKeyAction::Refresh));
    assert!(view.is_proposal_selected);
    assert!(view.editor.is_none());
    assert!(!view.can_reconcile_editor(&view.clone()));
}

#[test]
fn editor_submission_without_an_active_editor_preserves_the_snapshot() {
    // Arrange
    let mut view = graph_view();
    let original = view.clone();

    // Act
    let action = resolve_editor_key(&mut view, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

    // Assert
    assert!(matches!(action, GraphKeyAction::None));
    assert_eq!(view, original);
}

#[test]
fn navigation_selects_graph_node_and_output_without_editing_chat() {
    // Arrange
    let mut view = graph_view();
    view.graphs.push(view.graphs[0].clone());
    view.outputs.push(view.outputs[0].clone());

    // Act / Assert
    assert!(matches!(
        resolve_key(
            &mut view,
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL)
        ),
        GraphKeyAction::None
    ));
    for (code, graph_index, node_index) in [
        (KeyCode::Char(']'), 1, 0),
        (KeyCode::Char('['), 0, 0),
        (KeyCode::Char('['), 1, 0),
        (KeyCode::Char(']'), 0, 0),
        (KeyCode::Char('j'), 0, 1),
        (KeyCode::Char('j'), 0, 0),
        (KeyCode::Up, 0, 1),
        (KeyCode::Down, 0, 0),
    ] {
        assert!(matches!(key(&mut view, code), GraphKeyAction::Refresh));
        assert_eq!(
            (view.selected_graph, view.selected_node),
            (graph_index, node_index)
        );
    }
    view.selects_first_node = false;
    key(&mut view, KeyCode::Char(']'));
    assert!(
        view.selects_first_node,
        "another graph starts on its first row"
    );
    key(&mut view, KeyCode::Char('['));
    key(&mut view, KeyCode::Char('o'));
    assert_eq!(view.selected_output, 1);
    key(&mut view, KeyCode::PageDown);
    assert_eq!(view.scroll, 5);
    key(&mut view, KeyCode::PageUp);
    assert_eq!(view.scroll, 0);
    key(&mut view, KeyCode::Char('J'));
    key(&mut view, KeyCode::Home);
    assert_eq!(view.scroll, 0);
    assert!(matches!(
        key(&mut view, KeyCode::Char('r')),
        GraphKeyAction::Refresh
    ));
    assert!(matches!(
        key(&mut view, KeyCode::Char('?')),
        GraphKeyAction::None
    ));
    view.graphs.clear();
    view.progress = None;
    view.outputs.clear();
    for code in ['[', ']', 'j', 'k', 'o', 'a', 't', 'e', 'n', 'x', 's'] {
        assert!(matches!(
            key(&mut view, KeyCode::Char(code)),
            GraphKeyAction::None
        ));
    }
}

#[test]
fn notice_scrolling_keeps_editor_input_and_bindings_unchanged() {
    // Arrange
    let mut view = graph_view();
    open_editor(&mut view, GraphEditKind::Reply);
    view.editor.as_mut().expect("editor").input = InputState::with_text("Keep this draft".into());
    view.editor.as_mut().expect("editor").needs_reconciliation = true;
    let original = view.clone();

    // Act / Assert
    for (code, offset) in [
        (KeyCode::PageUp, 0),
        (KeyCode::PageDown, 1),
        (KeyCode::PageDown, 2),
        (KeyCode::PageUp, 1),
    ] {
        assert!(matches!(key(&mut view, code), GraphKeyAction::None));
        assert_eq!(view.notice_scroll, offset);
        assert_eq!(view.editor, original.editor);
        assert_eq!(view.progress, original.progress);
    }
    key(&mut view, KeyCode::Enter);
    assert_eq!(view.notice_scroll, 0);
    assert_eq!(view.editor, original.editor);

    // Act: rejected drafts remain editable without changing their bindings.
    key(&mut view, KeyCode::Char('!'));
    let edited = view.editor.clone().expect("editor");
    resolve_key(&mut view, KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE));

    // Assert
    assert_eq!(edited.input.text(), "Keep this draft!");
    assert!(edited.needs_reconciliation);
    assert_eq!(view.editor.as_ref(), Some(&edited));
    assert_eq!(view.progress, original.progress);
}

#[test]
fn actions_and_editors_keep_exact_node_intent() {
    // Arrange
    let mut view = graph_view();

    // Act / Assert
    assert!(matches!(
        key(&mut view, KeyCode::Char('a')),
        GraphKeyAction::Submit(GraphViewAction::Accept)
    ));
    view.progress.as_mut().expect("progress").nodes[0].status = GraphNodeStatus::Failed;
    assert!(matches!(
        key(&mut view, KeyCode::Char('t')),
        GraphKeyAction::Submit(GraphViewAction::Continue(GraphNodeContinuation::Retry))
    ));
    key(&mut view, KeyCode::Char('e'));
    assert_eq!(
        view.editor.as_ref().expect("editor").kind,
        GraphEditKind::Reply
    );
    key(&mut view, KeyCode::Enter);
    assert_eq!(view.notice, "Enter a reply");
    for character in "revise q".chars() {
        key(&mut view, KeyCode::Char(character));
    }
    resolve_key(&mut view, KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
    assert!(
        view.editor
            .as_ref()
            .expect("editor")
            .input
            .text()
            .ends_with('\n')
    );
    assert!(
        matches!(key(&mut view, KeyCode::Enter), GraphKeyAction::Submit(GraphViewAction::Continue(GraphNodeContinuation::Reply { message, attachments })) if message == "revise q" && attachments.is_empty())
    );
    key(&mut view, KeyCode::Esc);
    assert!(view.editor.is_none());
    key(&mut view, KeyCode::Char('x'));
    key(&mut view, KeyCode::Enter);
    assert!(view.notice.contains("Type cancel"));
    view.editor.as_mut().expect("editor").input = InputState::with_text("cancel".into());
    assert!(matches!(
        key(&mut view, KeyCode::Enter),
        GraphKeyAction::Submit(GraphViewAction::Cancel)
    ));
    key(&mut view, KeyCode::Esc);
    assert!(matches!(
        key(&mut view, KeyCode::Char('s')),
        GraphKeyAction::Submit(GraphViewAction::Resume)
    ));
    assert!(view.editor.is_none());
    view.progress.as_mut().expect("progress").status = ExecutionGraphStatus::Cancelled;
    assert!(matches!(
        key(&mut view, KeyCode::Char('s')),
        GraphKeyAction::None
    ));
}

#[test]
fn withdraw_submits_at_once_and_node_cancellation_needs_typed_confirmation() {
    // Arrange: `first` succeeded and `second` never started; in `busy`, an
    // independent `third` still waits too.
    let mut view = graph_view();
    let mut busy = view.clone();
    let mut third = busy.graphs[0].nodes[1].clone();
    third.id = "third".into();
    busy.graphs[0].nodes.push(third);
    let progress = busy.progress.as_mut().expect("progress");
    let mut state = progress.nodes[1].clone();
    state.node_id = "third".into();
    progress.nodes.push(state);
    busy.selected_node = 1;

    // Act
    let settled_withdraw = key(&mut view, KeyCode::Char('d'));
    let withdraw = key(&mut busy, KeyCode::Char('d'));
    view.selected_node = 1;
    let completing = key(&mut view, KeyCode::Char('d'));
    let completing_kind = view.editor.as_ref().map(|editor| editor.kind);
    let confirmed_withdraw = key(&mut view, KeyCode::Enter);
    view.editor = None;
    let pending_cancel = key(&mut view, KeyCode::Char('c'));
    view.selected_node = 0;
    view.progress.as_mut().expect("progress").nodes[0].status = GraphNodeStatus::Running;
    key(&mut view, KeyCode::Char('c'));
    let kind = view.editor.as_ref().map(|editor| editor.kind);
    key(&mut view, KeyCode::Enter);
    let unconfirmed = view.notice.clone();
    view.editor.as_mut().expect("editor").input = InputState::with_text("cancel".into());
    let confirmed = key(&mut view, KeyCode::Enter);

    // Assert
    assert!(matches!(settled_withdraw, GraphKeyAction::None));
    assert!(matches!(
        withdraw,
        GraphKeyAction::Submit(GraphViewAction::Withdraw)
    ));
    // Withdrawing the last pending node completes the graph, so it asks.
    assert!(matches!(completing, GraphKeyAction::None));
    assert_eq!(completing_kind, Some(GraphEditKind::Withdraw));
    assert!(matches!(
        confirmed_withdraw,
        GraphKeyAction::Submit(GraphViewAction::Withdraw)
    ));
    assert!(matches!(pending_cancel, GraphKeyAction::None));
    assert_eq!(kind, Some(GraphEditKind::CancelNode));
    assert_eq!(unconfirmed, "Type cancel to confirm stopping node first");
    assert!(matches!(
        confirmed,
        GraphKeyAction::Submit(GraphViewAction::CancelNode)
    ));
}

#[test]
fn admitted_node_actions_say_what_they_did_to_the_node() {
    // Arrange
    let mut view = graph_view();
    view.selected_node = 1;
    let mut withdrawn = view.clone();
    let node = &mut withdrawn.progress.as_mut().expect("progress").nodes[1];
    node.status = GraphNodeStatus::Withdrawn;
    node.blocked = vec![GraphBlockedReason::Withdrawn(GraphNodeWithdrawal {
        actor: "user".into(),
        requested_node_id: "second".into(),
    })];

    // Act
    let notices = [
        GraphViewAction::Withdraw,
        GraphViewAction::CancelNode,
        GraphViewAction::DiscardWorktree { confirmed: false },
        GraphViewAction::Resume,
    ]
    .map(|action| AdmittedAction::of(&action, &view).notice(&withdrawn));

    // Assert
    assert_eq!(
        notices,
        [
            "Withdrew second; it will not run.".to_string(),
            "Stopping node second; the rest of the graph keeps running. Refresh to inspect \
             progress."
                .to_string(),
            "Discarding the worktree of node second; the chat says how it ends.".to_string(),
            "Action admitted. Refresh to inspect progress.".to_string(),
        ]
    );
}

#[test]
fn budget_key_opens_a_call_count_editor_only_for_a_spent_budget() {
    // Arrange
    let mut view = budget_exhausted_view();
    let mut credited = graph_view();

    // Act
    let unavailable = key(&mut credited, KeyCode::Char('b'));
    key(&mut view, KeyCode::Char('b'));
    let kind = view.editor.as_ref().expect("editor").kind;
    let rejected: Vec<String> = ["0", "1001", "four", ""]
        .into_iter()
        .map(|text| {
            view.editor.as_mut().expect("editor").input = InputState::with_text(text.into());
            key(&mut view, KeyCode::Enter);

            view.notice.clone()
        })
        .collect();
    view.editor.as_mut().expect("editor").input = InputState::with_text(" 12 ".into());
    let submitted = key(&mut view, KeyCode::Enter);

    // Assert
    assert!(matches!(unavailable, GraphKeyAction::None));
    assert!(credited.editor.is_none());
    assert_eq!(kind, GraphEditKind::ExtendBudget);
    for notice in rejected {
        assert_eq!(
            notice,
            "Enter a whole number of provider calls from 1 to 1000"
        );
    }
    assert!(matches!(
        submitted,
        GraphKeyAction::Submit(GraphViewAction::ExtendBudget(12))
    ));
}

#[test]
fn nodes_awaiting_answers_open_no_inspector_editor() {
    // Arrange
    let mut view = graph_view();
    let node = &mut view.progress.as_mut().expect("progress").nodes[0];
    node.status = GraphNodeStatus::AwaitingAnswers;
    node.questions = vec![QuestionItem::new("Which target?")];

    // Act
    let actions: Vec<GraphKeyAction> = ['n', 'e']
        .into_iter()
        .map(|code| key(&mut view, KeyCode::Char(code)))
        .collect();

    // Assert: chat replies answer the node's questions.
    assert!(
        actions
            .iter()
            .all(|action| matches!(action, GraphKeyAction::None))
    );
    assert!(!view.can_continue());
    assert!(view.editor.is_none());
}

#[test]
fn d_discards_a_parked_worktree_and_asks_first_only_for_commits() {
    // Arrange
    let mut empty = parked_owner_view(false);
    let mut committed = parked_owner_view(true);

    // Act
    let at_once = key(&mut empty, KeyCode::Char('d'));
    let asked = key(&mut committed, KeyCode::Char('d'));
    let kind = committed.editor.as_ref().map(|editor| editor.kind);
    key(&mut committed, KeyCode::Enter);
    let unconfirmed = committed.notice.clone();
    committed.editor.as_mut().expect("editor").input = InputState::with_text("discard".into());
    let confirmed = key(&mut committed, KeyCode::Enter);

    // Assert
    assert!(matches!(
        at_once,
        GraphKeyAction::Submit(GraphViewAction::DiscardWorktree { confirmed: false })
    ));
    assert!(matches!(asked, GraphKeyAction::None));
    assert_eq!(kind, Some(GraphEditKind::DiscardWorktree));
    assert_eq!(
        unconfirmed,
        "Type discard to confirm deleting the worktree with the work it holds"
    );
    assert!(matches!(
        confirmed,
        GraphKeyAction::Submit(GraphViewAction::DiscardWorktree { confirmed: true })
    ));
}

#[test]
fn f_lists_space_to_free_only_while_the_session_keeps_a_worktree_and_asks_for_reclaim() {
    // Arrange
    let mut shared = graph_view();
    let mut kept = parked_owner_view(false);
    kept.task_worktrees.worktrees =
        vec![(kept.kept_worktree.as_ref().expect("kept").id.clone(), None)];
    let mut asking = kept.clone();
    open_editor(&mut asking, GraphEditKind::ReclaimSpace);

    // Act
    let unavailable = key(&mut shared, KeyCode::Char('f'));
    let offered = key(&mut kept, KeyCode::Char('f'));
    key(&mut asking, KeyCode::Enter);
    let unconfirmed = asking.notice.clone();
    asking.editor.as_mut().expect("editor").input = InputState::with_text("reclaim".into());
    let confirmed = key(&mut asking, KeyCode::Enter);
    let notice = AdmittedAction::of(&GraphViewAction::ReclaimSpace, &kept).notice(&kept);

    // Assert
    assert!(matches!(unavailable, GraphKeyAction::None));
    assert!(matches!(offered, GraphKeyAction::OfferReclaim));
    assert_eq!(
        unconfirmed,
        "Type reclaim to confirm deleting the directories listed"
    );
    assert!(matches!(
        confirmed,
        GraphKeyAction::Submit(GraphViewAction::ReclaimSpace)
    ));
    assert_eq!(
        notice,
        "Freeing the listed directories; the chat says what went."
    );
}

#[test]
fn b_raises_the_chat_call_pool_once_no_spent_budget_is_selected() {
    // Arrange
    let mut orchestrated = graph_view();
    orchestrated.orchestrator_calls = Some((200, 200));
    let mut plain = graph_view();
    let mut exhausted = budget_exhausted_view();
    exhausted.orchestrator_calls = Some((200, 200));

    // Act
    let unoffered = key(&mut plain, KeyCode::Char('b'));
    let plain_editor = plain.editor.is_some();
    key(&mut exhausted, KeyCode::Char('b'));
    let budget_kind = exhausted.editor.as_ref().map(|editor| editor.kind);
    key(&mut orchestrated, KeyCode::Char('b'));
    let pool_kind = orchestrated.editor.as_ref().map(|editor| editor.kind);
    let out_of_range = ["0", "four"].map(|text| {
        orchestrated.editor.as_mut().expect("editor").input = InputState::with_text(text.into());
        key(&mut orchestrated, KeyCode::Enter);

        orchestrated.notice.clone()
    });
    orchestrated.editor.as_mut().expect("editor").input = InputState::with_text("50".into());
    let raised = key(&mut orchestrated, KeyCode::Enter);
    let refreshed = graph_view();
    let mut reconciling = graph_view();
    reconciling.orchestrator_calls = Some((0, 200));
    reconciling.editor = Some(crate::presentation::execution_graph::GraphEditor {
        input: InputState::with_text("50".into()),
        kind: GraphEditKind::ExtendPool,
        needs_reconciliation: true,
    });

    // Assert
    assert!(matches!(unoffered, GraphKeyAction::None));
    assert!(!plain_editor);
    assert_eq!(budget_kind, Some(GraphEditKind::ExtendBudget));
    assert_eq!(pool_kind, Some(GraphEditKind::ExtendPool));
    assert_eq!(
        out_of_range,
        ["Enter a whole number of provider calls from 1 to 1000"; 2]
    );
    assert!(matches!(
        raised,
        GraphKeyAction::Submit(GraphViewAction::ExtendPool(50))
    ));
    assert!(reconciling.can_reconcile_editor(&reconciling.clone()));
    assert!(!reconciling.can_reconcile_editor(&refreshed));
}

#[test]
fn o_switches_an_orchestrated_sessions_orchestrator_the_other_way_and_explains_none() {
    // Arrange
    let mut never = graph_view();
    let mut on = graph_view();
    on.is_orchestrating = Some(true);
    let mut off = graph_view();
    off.is_orchestrating = Some(false);

    // Act
    let actions = [&mut never, &mut on, &mut off].map(|view| key(view, KeyCode::Char('O')));

    // Assert: a session that never orchestrated says why nothing switched.
    assert!(matches!(actions[0], GraphKeyAction::None));
    assert_eq!(never.notice, NO_ORCHESTRATOR);
    assert!(matches!(
        actions[1],
        GraphKeyAction::SwitchOrchestrator(false)
    ));
    assert!(matches!(
        actions[2],
        GraphKeyAction::SwitchOrchestrator(true)
    ));
}
