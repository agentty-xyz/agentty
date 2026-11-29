//! Orchestrator directive resolution, recording, and application tests.

use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::sync::Arc;

use ag_protocol::{
    GraphDirective, GraphDirectiveItem, GraphDirectiveKind, OrchestratorBriefOutcomeState,
    OrchestratorBriefWaitingKind,
};
use ag_session::{ExecutionGraphStatus, GraphExecutionRef, GraphNodeStatus, GraphResultRef};
use ag_store::MockGraphRepository;
use serde_json::json;
use tempfile::TempDir;

use super::{
    DirectiveAction, ORCHESTRATOR_ACTOR, RESTART_REFUSAL, StoredDirective, brief_outcome,
    confirmation_item, stored_directive,
};
use crate::app::App;
use crate::app::execution_graph::tests::seed_session;
use crate::app::graph_node_reply::tests::with_graph_defaults;
use crate::app::orchestrator_brief::{
    APPLIED_DIRECTIVE_KINDS, DirectiveRefusal, OrchestratorScope, ScopedGraph, ScopedNode,
};
use crate::domain::session::SessionId;
use crate::infra::db::{
    NewOrchestratorDirective, OrchestratorDirectiveKey, OrchestratorDirectiveRecord,
    OrchestratorDirectiveState, OrchestratorTurnRecord, SessionTurnMetadata,
};
use crate::presentation::execution_graph::tests::{acceptance_gated_view, graph_view};
use crate::test_support::{new_test_app_with_clients_and_pool, test_app_clients};

/// An execution of the utility run `run_id`.
pub(crate) fn execution(run_id: &str) -> GraphExecutionRef {
    GraphExecutionRef::UtilityRun {
        run_id: run_id.into(),
    }
}

/// An output version waiting for acceptance.
fn output() -> GraphResultRef {
    acceptance_gated_view().progress.expect("progress").nodes[0].results[0]
        .reference
        .clone()
}

/// A listed node in `status`, started as `started`.
fn node(status: GraphNodeStatus, started: Option<&str>) -> ScopedNode {
    ScopedNode {
        execution: started.map(execution),
        in_own_worktree: false,
        outputs: Vec::new(),
        question: None,
        status,
    }
}

/// The scope of a user's turn whose brief listed `graph-1`, paused at
/// revision 1 with one budget, and `graph-2`, completed with none.
fn scope() -> OrchestratorScope {
    let mut asking = node(GraphNodeStatus::AwaitingAnswers, Some("asking"));
    asking.question = Some(execution("asking"));
    let mut producer = node(GraphNodeStatus::Succeeded, Some("producing"));
    producer.outputs = vec![output()];
    let mut pair = node(GraphNodeStatus::Succeeded, Some("pairing"));
    pair.outputs = vec![output(), output()];
    let mut busy = node(GraphNodeStatus::Running, Some("busy"));
    busy.in_own_worktree = true;
    let nodes = [
        ("idle", node(GraphNodeStatus::Pending, None)),
        ("busy", busy),
        ("asking", asking),
        ("producer", producer),
        ("pair", pair),
    ]
    .into_iter()
    .map(|(id, node)| (id.to_string(), node))
    .collect();

    OrchestratorScope {
        graphs: [
            (
                "graph-1".to_string(),
                ScopedGraph {
                    budget_id: Some("graph:calls".into()),
                    graph_id: "graph".into(),
                    nodes,
                    revision: NonZeroU64::MIN,
                    status: ExecutionGraphStatus::Paused,
                },
            ),
            (
                "graph-2".to_string(),
                ScopedGraph {
                    budget_id: None,
                    graph_id: "done".into(),
                    nodes: BTreeMap::new(),
                    revision: NonZeroU64::MIN,
                    status: ExecutionGraphStatus::Completed,
                },
            ),
        ]
        .into(),
        kinds: APPLIED_DIRECTIVE_KINDS.to_vec(),
        user_message: Some("Use the cache.".into()),
        ..OrchestratorScope::default()
    }
}

/// A directive of `kind` on `graph` and `node`, with `calls` and `text`.
fn directive(
    kind: GraphDirectiveKind,
    graph: &str,
    node: Option<&str>,
    calls: Option<u32>,
    text: Option<&str>,
) -> GraphDirective {
    GraphDirective {
        calls,
        graph: Some(graph.into()),
        kind,
        label: None,
        node: node.map(Into::into),
        nodes: Vec::new(),
        text: text.map(Into::into),
    }
}

#[test]
fn every_kind_resolves_to_the_exact_target_the_brief_showed() {
    // Arrange
    let scope = scope();
    let revision = NonZeroU64::MIN;
    let on = |kind, node| directive(kind, "graph-1", node, None, None);

    // Act
    let resolved = [
        on(GraphDirectiveKind::WithdrawNode, Some("idle")),
        on(GraphDirectiveKind::CancelNode, Some("busy")),
        directive(
            GraphDirectiveKind::AnswerNode,
            "graph-1",
            Some("asking"),
            None,
            Some(" Use\u{200B} the cache. "),
        ),
        on(GraphDirectiveKind::AnswerNode, Some("asking")),
        on(GraphDirectiveKind::AcceptOutput, Some("producer")),
        on(GraphDirectiveKind::ResumeGraph, None),
        directive(
            GraphDirectiveKind::ExtendBudget,
            "graph-1",
            None,
            Some(20),
            None,
        ),
    ]
    .map(|directive| scope.resolve(&directive));

    // Assert
    assert_eq!(
        resolved,
        [
            Ok(DirectiveAction::WithdrawNode {
                graph_id: "graph".into(),
                node_id: "idle".into(),
                revision,
            }),
            Ok(DirectiveAction::CancelNode {
                execution: execution("busy"),
                graph_id: "graph".into(),
                in_own_worktree: true,
                node_id: "busy".into(),
                revision,
            }),
            Ok(DirectiveAction::AnswerNode {
                execution: execution("asking"),
                graph_id: "graph".into(),
                is_forwarded: false,
                message: "Answer from the session's orchestrator, not the user:\n\nUse the cache."
                    .into(),
                node_id: "asking".into(),
                revision,
            }),
            Ok(DirectiveAction::AnswerNode {
                execution: execution("asking"),
                graph_id: "graph".into(),
                is_forwarded: true,
                message: "Use the cache.".into(),
                node_id: "asking".into(),
                revision,
            }),
            Ok(DirectiveAction::AcceptOutput {
                reference: Box::new(output()),
            }),
            Ok(DirectiveAction::ResumeGraph {
                graph_id: "graph".into(),
                revision,
            }),
            Ok(DirectiveAction::ExtendBudget {
                budget_id: "graph:calls".into(),
                calls: 20,
                graph_id: "graph".into(),
                revision,
            }),
        ]
    );
}

#[test]
fn targets_that_do_not_allow_the_action_are_refused() {
    // Arrange
    let scope = scope();
    let mut automatic = scope.clone();
    automatic.user_message = None;
    let mut all_kinds = scope.clone();
    all_kinds.kinds.extend([
        GraphDirectiveKind::StartGraph,
        GraphDirectiveKind::ExpandGraph,
    ]);
    let mut running = scope.clone();
    if let Some(graph) = running.graphs.get_mut("graph-1") {
        graph.status = ExecutionGraphStatus::Running;
        graph.budget_id = None;
    }
    let long = "x".repeat(GraphDirective::TEXT_MAX_BYTES + 1);
    let on = |kind, node| directive(kind, "graph-1", node, None, None);
    let answer = |text| {
        directive(
            GraphDirectiveKind::AnswerNode,
            "graph-1",
            Some("asking"),
            None,
            text,
        )
    };
    let extend =
        |graph, calls| directive(GraphDirectiveKind::ExtendBudget, graph, None, calls, None);

    // Act
    let refusals = [
        (&scope, on(GraphDirectiveKind::WithdrawNode, Some("busy"))),
        (&scope, on(GraphDirectiveKind::CancelNode, Some("idle"))),
        (&scope, on(GraphDirectiveKind::AnswerNode, Some("idle"))),
        (&scope, answer(Some(" "))),
        (&scope, answer(Some(&long))),
        (&automatic, answer(None)),
        (
            &automatic,
            on(GraphDirectiveKind::AcceptOutput, Some("producer")),
        ),
        (&scope, on(GraphDirectiveKind::AcceptOutput, Some("idle"))),
        (&scope, on(GraphDirectiveKind::AcceptOutput, Some("pair"))),
        (&running, on(GraphDirectiveKind::ResumeGraph, None)),
        (&scope, extend("graph-1", Some(0))),
        (&scope, extend("graph-1", None)),
        (&scope, extend("graph-2", Some(5))),
        (&running, extend("graph-1", Some(5))),
        (&scope, on(GraphDirectiveKind::ExpandGraph, None)),
        (&all_kinds, on(GraphDirectiveKind::ExpandGraph, None)),
        (
            &all_kinds,
            on(GraphDirectiveKind::ExpandGraph, Some("idle")),
        ),
    ]
    .map(|(scope, directive)| scope.resolve(&directive).err());

    // Assert
    assert_eq!(
        refusals,
        [
            DirectiveRefusal::NodeStarted,
            DirectiveRefusal::NodeNotRunning,
            DirectiveRefusal::NoQuestion,
            DirectiveRefusal::InvalidAnswer,
            DirectiveRefusal::InvalidAnswer,
            DirectiveRefusal::UserTurnOnly,
            DirectiveRefusal::UserTurnOnly,
            DirectiveRefusal::NoOutput,
            DirectiveRefusal::SeveralOutputs,
            DirectiveRefusal::NotPaused,
            DirectiveRefusal::CallsOutOfRange,
            DirectiveRefusal::CallsOutOfRange,
            DirectiveRefusal::SettledGraph,
            DirectiveRefusal::NoBudget,
            DirectiveRefusal::KindUnavailable,
            DirectiveRefusal::KindUnavailable,
            DirectiveRefusal::KindUnavailable,
        ]
        .map(Some)
    );
}

#[test]
fn a_turn_records_each_directive_it_reads_and_counts_those_past_the_bound() {
    // Arrange
    let scope = scope();
    let item =
        |kind, graph, node| GraphDirectiveItem::Directive(directive(kind, graph, node, None, None));
    let invented = item(GraphDirectiveKind::WithdrawNode, "graph-9", Some("made-up"));
    let mut flood = vec![
        item(GraphDirectiveKind::ResumeGraph, "graph-1", None),
        invented.clone(),
        invented,
        item(GraphDirectiveKind::WithdrawNode, "graph-1", Some("busy")),
        GraphDirectiveItem::from_value(json!("resume everything")),
    ];
    flood.extend(std::iter::repeat_n(
        GraphDirectiveItem::from_value(json!(1)),
        5000,
    ));

    // Act
    let recorded = scope.record_directives(&flood);
    let quiet = scope.record_directives(&flood[..1]);

    // Assert
    assert_eq!(recorded.directives.len(), GraphDirective::MAX_PER_RESPONSE);
    assert!(recorded.has_pending());
    assert_eq!(
        recorded
            .directives
            .iter()
            .map(|directive| directive.state)
            .take(4)
            .collect::<Vec<_>>(),
        [
            OrchestratorDirectiveState::Pending,
            OrchestratorDirectiveState::Refused,
            OrchestratorDirectiveState::Refused,
            OrchestratorDirectiveState::Refused,
        ]
    );
    let stored = |position: usize| {
        serde_json::from_str::<StoredDirective>(&recorded.directives[position].directive)
            .expect("stored")
    };
    assert_eq!((stored(1).graph, stored(1).node), (None, None));
    assert_eq!(
        (stored(3).graph.as_deref(), stored(3).node.as_deref()),
        (Some("graph-1"), Some("busy"))
    );
    assert_eq!(
        recorded.notice.as_deref(),
        Some(
            "The host refused 5004 of this turn's 5005 graph directive(s):\n- 2 × \
             `withdraw_node`: it names a graph the status did not list\n- 1 × `withdraw_node`: \
             the node started, so it can only be canceled\n- 4 × a malformed directive\n- 4997 \
             more past the limit of 8 per response"
        )
    );
    assert_eq!(quiet.notice, None);
}

/// A record of `stored` in `state`.
fn record(
    stored: &StoredDirective,
    state: OrchestratorDirectiveState,
) -> OrchestratorDirectiveRecord {
    OrchestratorDirectiveRecord {
        created_at: 1,
        detail: "Resumed `graph-1`.".into(),
        directive: serde_json::to_string(stored).expect("json"),
        key: OrchestratorDirectiveKey {
            batch_id: "batch".into(),
            position: 0,
        },
        state,
    }
}

#[test]
fn outcomes_and_confirmations_read_back_from_their_records() {
    // Arrange
    let stored = StoredDirective {
        action: None,
        graph: Some("graph-1".into()),
        kind: Some(GraphDirectiveKind::CancelNode),
        node: Some("busy".into()),
    };
    let mut unreadable = record(&stored, OrchestratorDirectiveState::Refused);
    unreadable.directive = "not json".into();

    // Act
    let states = [
        OrchestratorDirectiveState::Applied,
        OrchestratorDirectiveState::Confirmed,
        OrchestratorDirectiveState::Refused,
        OrchestratorDirectiveState::Declined,
        OrchestratorDirectiveState::AwaitingConfirmation,
        OrchestratorDirectiveState::Pending,
    ]
    .map(|state| brief_outcome(&record(&stored, state)).state);
    let outcome = brief_outcome(&record(&stored, OrchestratorDirectiveState::Applied));
    let waiting = confirmation_item(&record(
        &stored,
        OrchestratorDirectiveState::AwaitingConfirmation,
    ));

    // Assert
    assert_eq!(
        states,
        [
            OrchestratorBriefOutcomeState::Applied,
            OrchestratorBriefOutcomeState::Applied,
            OrchestratorBriefOutcomeState::Refused,
            OrchestratorBriefOutcomeState::Declined,
            OrchestratorBriefOutcomeState::AwaitingConfirmation,
            OrchestratorBriefOutcomeState::AwaitingConfirmation,
        ]
    );
    assert_eq!(
        (
            outcome.detail.as_str(),
            outcome.graph.as_deref(),
            outcome.kind,
            outcome.node.as_deref()
        ),
        (
            "Resumed `graph-1`.",
            Some("graph-1"),
            Some(GraphDirectiveKind::CancelNode),
            Some("busy")
        )
    );
    assert_eq!(waiting.kind, OrchestratorBriefWaitingKind::Confirmation);
    assert_eq!(waiting.node.as_deref(), Some("busy"));
    assert_eq!(stored_directive(&unreadable), StoredDirective::default());
}

/// An app viewing `sess`, whose graphs come from `repository` when one is
/// given and from the database otherwise, with orchestration switched on.
pub(crate) async fn orchestrated_app(repository: Option<MockGraphRepository>) -> (App, TempDir) {
    let (mut app, directory, pool) = new_test_app_with_clients_and_pool(test_app_clients()).await;
    seed_session(&mut app.sessions, app.services.db()).await;
    sqlx::query("INSERT INTO session_orchestration (session_id, enabled_at) VALUES ('sess', 0)")
        .execute(&pool)
        .await
        .expect("orchestration");
    if let Some(repository) = repository {
        app.services
            .set_graph_repository(Arc::new(with_graph_defaults(repository)));
    }

    (app, directory)
}

/// Records `actions` as the pending directives of batch `batch` of `sess`,
/// each naming `node` of `graph-1`.
pub(crate) async fn record_pending(
    app: &App,
    batch: &str,
    node: &str,
    actions: Vec<Option<DirectiveAction>>,
) {
    let directives = (0_u32..)
        .zip(actions)
        .map(|(position, action)| NewOrchestratorDirective {
            detail: String::new(),
            directive: serde_json::to_string(&StoredDirective {
                kind: Some(match &action {
                    Some(DirectiveAction::CancelNode { .. }) => GraphDirectiveKind::CancelNode,
                    _ => GraphDirectiveKind::ResumeGraph,
                }),
                action,
                graph: Some("graph-1".into()),
                node: Some(node.into()),
            })
            .expect("json"),
            position,
            state: OrchestratorDirectiveState::Pending,
        })
        .collect();
    app.services
        .db()
        .sessions()
        .persist_session_turn_metadata(
            "sess",
            &SessionTurnMetadata {
                harness_turn_report: None,
                instruction_conversation_id: None,
                model: "gpt-6.1-sol".into(),
                orchestrator: Some(OrchestratorTurnRecord {
                    batch_id: batch.into(),
                    directives,
                    reported: Vec::new(),
                }),
                provider_conversation_id: None,
                questions_json: String::new(),
                review_comment_resolutions: Vec::new(),
                usage: ag_contracts::TurnUsage::default(),
            },
        )
        .await
        .expect("record");
}

/// The details of `sess`'s directives in `state`.
pub(crate) async fn details(app: &App, state: OrchestratorDirectiveState) -> Vec<String> {
    app.services
        .db()
        .session_orchestration()
        .orchestrator_directives("sess", state)
        .await
        .expect("directives")
        .into_iter()
        .map(|record| record.detail)
        .collect()
}

/// The text of `sess`'s transcript.
pub(crate) fn transcript(app: &App) -> String {
    let handles = app
        .sessions
        .session_handles_or_err("sess")
        .expect("handles");
    let transcript = handles.transcript.lock().expect("transcript");

    transcript.replay_text().unwrap_or_default()
}

#[tokio::test]
async fn withdrawals_apply_once_and_stale_or_unreadable_directives_are_refused() {
    // Arrange
    let (mut app, _directory) = orchestrated_app(None).await;
    let graph = graph_view().graphs[0].clone();
    app.services
        .db()
        .graphs()
        .save_graph(&graph, None)
        .await
        .expect("graph");
    let session = SessionId::from("sess");
    let stale = NonZeroU64::new(9).expect("revision");
    record_pending(
        &app,
        "one",
        "second",
        vec![
            Some(DirectiveAction::WithdrawNode {
                graph_id: graph.id.clone(),
                node_id: "second".into(),
                revision: graph.revision,
            }),
            Some(DirectiveAction::ResumeGraph {
                graph_id: graph.id.clone(),
                revision: stale,
            }),
            None,
        ],
    )
    .await;

    // Act
    app.apply_orchestrator_directives(&session).await;
    app.apply_orchestrator_directives(&session).await;

    // Assert
    let applied = details(&app, OrchestratorDirectiveState::Applied).await;
    assert_eq!(applied.len(), 1);
    assert!(applied[0].starts_with("Withdrew second"));
    assert!(applied[0].ends_with("The chat asked for this in `second` of `graph-1`."));
    assert_eq!(
        details(&app, OrchestratorDirectiveState::Refused).await,
        [
            "the graph is no longer paused at the revision the chat saw",
            "the recorded directive could not be read"
        ]
    );
    let transcript = transcript(&app);
    assert_eq!(transcript.matches("[Graph] Withdrew second").count(), 1);
    assert!(transcript.contains(
        "[Graph Refused] `resume_graph` on `second` of `graph-1`: the graph is no longer paused"
    ));
    let progress = app
        .services
        .db()
        .graphs()
        .progress(&graph.id)
        .await
        .expect("progress")
        .expect("graph");
    assert!(progress.nodes.iter().any(|node| {
        node.blocked.iter().any(|reason| {
            matches!(
                reason,
                ag_session::GraphBlockedReason::Withdrawn(withdrawal)
                    if withdrawal.actor == ORCHESTRATOR_ACTOR
            )
        })
    }));
}

#[tokio::test]
async fn leftover_pending_directives_are_refused_and_never_applied() {
    // Arrange
    let (mut app, _directory) = orchestrated_app(None).await;
    record_pending(
        &app,
        "one",
        "second",
        vec![Some(DirectiveAction::ResumeGraph {
            graph_id: "graph".into(),
            revision: NonZeroU64::MIN,
        })],
    )
    .await;

    // Act
    App::refuse_leftover_orchestrator_directives(app.services.db()).await;
    app.apply_orchestrator_directives(&SessionId::from("sess"))
        .await;

    // Assert
    assert_eq!(
        details(&app, OrchestratorDirectiveState::Refused).await,
        [RESTART_REFUSAL]
    );
    assert!(!transcript(&app).contains("[Graph"));
}

/// A cancel of `first` of `graph`, as the turn saw it running.
fn cancel_of(graph: &ag_session::ExecutionGraph, in_own_worktree: bool) -> DirectiveAction {
    DirectiveAction::CancelNode {
        execution: execution("running"),
        graph_id: graph.id.clone(),
        in_own_worktree,
        node_id: "first".into(),
        revision: graph.revision,
    }
}

/// The key of the directive at `position` of batch `batch`.
fn key(batch: &str, position: u32) -> OrchestratorDirectiveKey {
    OrchestratorDirectiveKey {
        batch_id: batch.into(),
        position,
    }
}

#[tokio::test]
async fn a_cancel_asks_first_and_is_declined_confirmed_or_refused_once() {
    // Arrange
    let view = graph_view();
    let graph = view.graphs[0].clone();
    let progress = view.progress.expect("progress");
    let mut repository = MockGraphRepository::new();
    let loaded = graph.clone();
    repository
        .expect_load_graph()
        .returning(move |_, _| Ok(Some(loaded.clone())));
    repository
        .expect_progress()
        .returning(move |_| Ok(Some(progress.clone())));
    let mut cancels = 0;
    repository.expect_cancel_node().returning(move |_| {
        cancels += 1;
        if cancels == 1 {
            Ok(Some("operation".into()))
        } else {
            Err(ag_store::DbError::InvalidData {
                entity: "graph",
                reason: "the execution is no longer running".into(),
            })
        }
    });
    let (mut app, _directory) = orchestrated_app(Some(repository)).await;
    let session = SessionId::from("sess");
    record_pending(
        &app,
        "one",
        "first",
        vec![
            Some(cancel_of(&graph, true)),
            Some(cancel_of(&graph, false)),
            Some(cancel_of(&graph, false)),
        ],
    )
    .await;

    // Act
    app.apply_orchestrator_directives(&session).await;
    let asked = app.pending_orchestrator_confirmation(&session).await;
    app.decide_orchestrator_cancel(&session, &key("one", 0), false)
        .await;
    let next = app.pending_orchestrator_confirmation(&session).await;
    app.decide_orchestrator_cancel(&session, &key("one", 1), true)
        .await;
    app.decide_orchestrator_cancel(&session, &key("one", 1), true)
        .await;
    app.decide_orchestrator_cancel(&session, &key("one", 2), true)
        .await;

    // Assert
    let (asked_key, question) = asked.expect("asked");
    assert_eq!(asked_key, key("one", 0));
    assert!(question.starts_with(
        "The session's chat asks to cancel `first` of `graph-1`, which is running. Canceling \
         stops its turn, which then produces no result."
    ));
    assert!(question.ends_with(&format!(
        " {}.",
        crate::presentation::execution_graph::OWNED_WORKTREE_CANCEL_DROPS
    )));
    let (next_key, next_question) = next.expect("next");
    assert_eq!(next_key, key("one", 1));
    assert!(!next_question.contains("worktree"));
    assert_eq!(
        details(&app, OrchestratorDirectiveState::Declined).await,
        ["Kept `first` of `graph-1` running, as you chose."]
    );
    assert_eq!(
        details(&app, OrchestratorDirectiveState::Confirmed).await,
        ["Canceled `first` of `graph-1`, as you confirmed."]
    );
    assert_eq!(
        details(&app, OrchestratorDirectiveState::Refused).await,
        [
            "`cancel_node` on `first` of `graph-1`: Invalid graph: the execution is no longer \
             running"
        ]
    );
    assert!(
        app.pending_orchestrator_confirmation(&session)
            .await
            .is_none()
    );
    let transcript = transcript(&app);
    assert_eq!(
        transcript
            .matches("[Graph] The chat asks to cancel `first` of `graph-1`")
            .count(),
        3
    );
    assert_eq!(transcript.matches("[Graph] Canceled").count(), 1);
}

#[tokio::test]
async fn answers_apply_only_while_their_execution_waits() {
    // Arrange
    let (mut waiting, asking) =
        crate::app::graph_question::tests::awaiting_node_repository(usize::MAX);
    waiting.expect_continue_node().returning(|_| Ok(true));
    let (mut app, _directory) = orchestrated_app(Some(waiting)).await;
    let (gone, _) = crate::app::graph_question::tests::awaiting_node_repository(0);
    let (mut stale_app, _stale_directory) = orchestrated_app(Some(gone)).await;
    let session = SessionId::from("sess");
    let answer = |is_forwarded, message: &str| DirectiveAction::AnswerNode {
        execution: asking.clone(),
        graph_id: "graph".into(),
        is_forwarded,
        message: message.into(),
        node_id: "first".into(),
        revision: NonZeroU64::MIN,
    };
    record_pending(
        &app,
        "one",
        "first",
        vec![
            Some(answer(
                false,
                "Answer from the session's orchestrator, not the user:\n\nUse `docs`.",
            )),
            Some(answer(true, "Docs, please.")),
        ],
    )
    .await;
    record_pending(
        &stale_app,
        "one",
        "first",
        vec![Some(answer(true, "Docs."))],
    )
    .await;

    // Act
    app.apply_orchestrator_directives(&session).await;
    stale_app.apply_orchestrator_directives(&session).await;

    // Assert
    assert_eq!(
        details(&app, OrchestratorDirectiveState::Applied).await,
        [
            "Answered `first` of `graph-1` for the chat: Use 'docs'.",
            "Forwarded your message to `first` of `graph-1` as its answer."
        ]
    );
    assert_eq!(
        details(&stale_app, OrchestratorDirectiveState::Refused).await,
        ["the node no longer waits for this answer"]
    );
}

/// A repository whose only graph has `progress`'s output waiting for
/// acceptance while `is_waiting`, and accepts it.
fn output_repository(is_waiting: bool) -> MockGraphRepository {
    let gated = acceptance_gated_view();
    let listed = if is_waiting {
        vec![gated.graphs[0].clone()]
    } else {
        Vec::new()
    };
    let progress = gated.progress.expect("progress");
    let result = progress.nodes[0].results[0].clone();
    let mut repository = MockGraphRepository::new();
    repository
        .expect_list_graphs()
        .returning(move |_| Ok(listed.clone()));
    repository
        .expect_progress()
        .returning(move |_| Ok(Some(progress.clone())));
    repository.expect_load_result().returning(move |_| {
        Ok(Some(ag_store::StoredGraphResult {
            acceptance: None,
            body: "{}".into(),
            result: result.clone(),
            validation: None,
        }))
    });
    repository
        .expect_accept_result()
        .withf(|_, evidence| evidence.actor == ORCHESTRATOR_ACTOR)
        .returning(|_, _| Ok(true));

    repository
}

#[tokio::test]
async fn acceptances_apply_only_while_their_output_waits() {
    // Arrange
    let (mut app, _directory) = orchestrated_app(Some(output_repository(true))).await;
    let (mut stale_app, _stale_directory) = orchestrated_app(Some(output_repository(false))).await;
    let session = SessionId::from("sess");
    let accept = DirectiveAction::AcceptOutput {
        reference: Box::new(output()),
    };
    record_pending(&app, "one", "first", vec![Some(accept.clone())]).await;
    record_pending(&stale_app, "one", "first", vec![Some(accept)]).await;

    // Act
    app.apply_orchestrator_directives(&session).await;
    stale_app.apply_orchestrator_directives(&session).await;

    // Assert
    assert_eq!(
        details(&app, OrchestratorDirectiveState::Applied).await,
        ["Accepted output `response` of `first` of `graph-1`, as you asked."]
    );
    assert_eq!(
        details(&stale_app, OrchestratorDirectiveState::Refused).await,
        ["the output no longer waits for acceptance"]
    );
}

#[tokio::test]
async fn budget_extensions_spend_the_pool_and_resumes_restart_the_paused_graph() {
    // Arrange
    let (mut app, _directory) = orchestrated_app(None).await;
    let graph = graph_view().graphs[0].clone();
    let limits = BTreeMap::from([("calls".to_string(), 48)]);
    app.services
        .db()
        .graphs()
        .launch_graph(&graph, &limits)
        .await
        .expect("launch");
    let session = SessionId::from("sess");
    let extend = |calls, revision| DirectiveAction::ExtendBudget {
        budget_id: "calls".into(),
        calls,
        graph_id: graph.id.clone(),
        revision,
    };
    let stale = NonZeroU64::new(9).expect("revision");
    record_pending(
        &app,
        "one",
        "first",
        vec![
            Some(extend(20, graph.revision)),
            Some(extend(500, graph.revision)),
            Some(extend(5, stale)),
            Some(DirectiveAction::ResumeGraph {
                graph_id: graph.id.clone(),
                revision: graph.revision,
            }),
        ],
    )
    .await;

    // Act
    app.apply_orchestrator_directives(&session).await;
    let settled = app
        .extend_graph_budget_from_pool(
            &session,
            &key("one", 0),
            "`graph-1`",
            &ag_session::ExtendGraphBudgetRequest {
                action_id: "again".into(),
                additional_calls: 1,
                budget_id: "calls".into(),
                graph: ag_session::GraphControlRequest {
                    graph_id: graph.id.clone(),
                    revision: graph.revision,
                },
            },
        )
        .await;
    let pool = app
        .services
        .db()
        .session_orchestration()
        .load_session_orchestration("sess")
        .await
        .expect("pool")
        .expect("orchestration");

    // Assert
    assert_eq!(pool.provider_call_allotted_count, 20);
    assert_eq!(settled.state, OrchestratorDirectiveState::Applied);
    let applied = details(&app, OrchestratorDirectiveState::Applied).await;
    assert_eq!(
        applied,
        [
            "Added 20 calls to `first` of `graph-1` from the session's pool.",
            "Resumed `first` of `graph-1`."
        ]
    );
    let refused = details(&app, OrchestratorDirectiveState::Refused).await;
    assert_eq!(
        refused[0],
        "the session's pool has 180 calls left; raise it from the graph view"
    );
    assert_eq!(refused.len(), 2);
    assert!(transcript(&app).contains(
        "[Graph] Added 20 calls to `first` of `graph-1` from the session's pool. 180 calls are \
         left in the pool."
    ));
    app.services.stop_graph_drivers(None);
    app.services.wait_for_cleanup_tasks(None).await;
}

#[tokio::test]
async fn an_orchestrated_terminal_message_reaches_the_orchestrator_while_an_item_waits() {
    // Arrange
    let (waiting, _) = crate::app::graph_question::tests::awaiting_node_repository(usize::MAX);
    let (mut app, _directory) = orchestrated_app(Some(waiting)).await;
    let session = SessionId::from("sess");
    let prompt = crate::domain::turn_prompt::TurnPrompt::from_text("What runs?".into());

    // Act
    let shown = app
        .submit_graph_reply(
            &session,
            &prompt,
            crate::presentation::graph_chat::GraphReplyBinding::Shown(None),
        )
        .await;
    let unread = app
        .submit_graph_reply(
            &session,
            &prompt,
            crate::presentation::graph_chat::GraphReplyBinding::Next,
        )
        .await;

    // Assert
    assert!(shown.is_none());
    assert!(unread.is_none());
}

#[tokio::test]
async fn the_terminal_raises_the_chat_call_pool_through_the_gateway() {
    // Arrange
    let (mut app, _directory) = orchestrated_app(None).await;
    let raise = |action_id: &str| {
        crate::app::command_gateway::SessionCommand::new(
            crate::app::command_gateway::CommandInitiator::SessionView,
            crate::app::command_gateway::CommandDelivery::Admission {
                request: crate::app::command_gateway::SessionMutation::ExtendSessionCallPool(
                    crate::app::command_gateway::SessionCallPoolExtension {
                        action_id: action_id.into(),
                        additional_calls: 50,
                        session_id: "sess".into(),
                    },
                ),
                response_tx: None,
            },
        )
    };

    let view = graph_view();
    let mutation =
        crate::app::graph_view::GraphViewAction::ExtendPool(50).mutation(view.action_target());

    // Act
    let raised = app.admit_session_command(raise("raise")).await;
    let redelivered = app.admit_session_command(raise("raise")).await;
    let foreign = app
        .admit_session_command(crate::app::command_gateway::SessionCommand::new(
            crate::app::command_gateway::CommandInitiator::SessionView,
            crate::app::command_gateway::CommandDelivery::Admission {
                request: crate::app::command_gateway::SessionMutation::ExtendSessionCallPool(
                    crate::app::command_gateway::SessionCallPoolExtension {
                        action_id: "other".into(),
                        additional_calls: 5,
                        session_id: "elsewhere".into(),
                    },
                ),
                response_tx: None,
            },
        ))
        .await;
    let pool = app
        .services
        .db()
        .session_orchestration()
        .load_session_orchestration("sess")
        .await
        .expect("pool")
        .expect("orchestration");

    // Assert
    assert!(matches!(
        mutation,
        Ok(crate::app::command_gateway::SessionMutation::ExtendSessionCallPool(ref extension))
            if extension.additional_calls == 50 && extension.session_id == "sess"
    ));
    assert!(raised.is_ok());
    assert!(redelivered.is_ok());
    assert!(foreign.is_err());
    assert_eq!(pool.provider_call_pool_limit, 250);
}

#[test]
fn each_directive_has_its_own_stable_action_identity() {
    // Arrange
    let first = OrchestratorDirectiveKey {
        batch_id: "batch".into(),
        position: 0,
    };
    let second = OrchestratorDirectiveKey {
        position: 1,
        ..first.clone()
    };

    // Act
    let identities = [&first, &first, &second].map(super::action_id);

    // Assert
    assert_eq!(identities[0], identities[1]);
    assert_ne!(identities[0], identities[2]);
    assert!(uuid::Uuid::parse_str(&identities[0]).is_ok());
}

/// A repository whose graph's top-level `first` runs `running` in a
/// standalone worktree of its own, and whose cancels succeed.
fn owner_repository() -> (MockGraphRepository, ag_session::TaskWorktreeId) {
    let view = graph_view();
    let mut graph = view.graphs[0].clone();
    let worktree = ag_session::TaskWorktreeId {
        session_id: "sess".into(),
        worktree_id: "first".into(),
    };
    graph.nodes[0].env_id = ag_session::EnvId::TaskWorktree(worktree.clone());
    graph.nodes[0].parent_id = None;
    let mut progress = view.progress.expect("progress");
    progress.nodes[0].status = GraphNodeStatus::Running;
    progress.nodes[0].executions = vec![execution("running")];
    let mut repository = MockGraphRepository::new();
    repository
        .expect_list_graphs()
        .returning(|_| Ok(Vec::new()));
    repository
        .expect_load_graph()
        .returning(move |_, _| Ok(Some(graph.clone())));
    repository
        .expect_progress()
        .returning(move |_| Ok(Some(progress.clone())));
    repository.expect_cancel_node().returning(|_| Ok(None));

    (repository, worktree)
}

#[tokio::test]
async fn only_a_confirmed_chat_cancel_lets_that_executions_worktree_go() {
    // Arrange
    let (repository, worktree) = owner_repository();
    let (mut app, _directory) = orchestrated_app(Some(repository)).await;
    let (stale_repository, _) = owner_repository();
    let (mut stale_app, _stale_directory) = orchestrated_app(Some(stale_repository)).await;
    let session = SessionId::from("sess");
    let cancel = |run_id: &str| DirectiveAction::CancelNode {
        execution: execution(run_id),
        graph_id: "graph".into(),
        in_own_worktree: true,
        node_id: "first".into(),
        revision: NonZeroU64::MIN,
    };
    record_pending(
        &app,
        "one",
        "first",
        vec![Some(cancel("running")), Some(cancel("running"))],
    )
    .await;
    record_pending(&stale_app, "one", "first", vec![Some(cancel("earlier"))]).await;
    app.apply_orchestrator_directives(&session).await;
    stale_app.apply_orchestrator_directives(&session).await;
    let ledger = app.services.task_worktree_ledger.clone();
    let running = execution("running");

    // Act
    let asked = ledger.confirms_cancel(&worktree, &running);
    app.decide_orchestrator_cancel(&session, &key("one", 0), false)
        .await;
    let declined = ledger.confirms_cancel(&worktree, &running);
    app.decide_orchestrator_cancel(&session, &key("one", 1), true)
        .await;
    let confirmed = ledger.confirms_cancel(&worktree, &running);
    stale_app
        .decide_orchestrator_cancel(&session, &key("one", 0), true)
        .await;
    let stale_ledger = &stale_app.services.task_worktree_ledger;

    // Assert
    assert!(!asked);
    assert!(!declined);
    assert!(confirmed);
    assert!(!stale_ledger.confirms_cancel(&worktree, &running));
    assert!(!stale_ledger.confirms_cancel(&worktree, &execution("earlier")));
}

#[test]
fn notices_bound_quoted_text_and_name_a_graph_without_a_node() {
    // Arrange
    let long = format!("`{}`\u{200B}", "x".repeat(300));
    let graph_only = StoredDirective {
        graph: Some("graph-1".into()),
        ..StoredDirective::default()
    };

    // Act
    let quoted = super::quoted(&long);
    let named = super::target_name(&graph_only);

    // Assert
    assert_eq!(quoted.chars().count(), 201);
    assert!(quoted.starts_with('\'') && quoted.ends_with('…'));
    assert_eq!(named, "`graph-1`");
}

/// A store failure every failing orchestration call of these tests reports.
fn unavailable() -> ag_store::DbError {
    ag_store::DbError::InvalidData {
        entity: "session orchestration",
        reason: "unavailable".into(),
    }
}

#[tokio::test]
async fn failed_orchestration_reads_and_writes_change_nothing() {
    // Arrange
    let (mut failing_app, _failing_directory) = orchestrated_app(None).await;
    let mut failing = ag_store::MockSessionOrchestrationRepository::new();
    failing
        .expect_refuse_pending_orchestrator_directives()
        .returning(|_| Err(unavailable()));
    failing
        .expect_orchestrator_directives()
        .returning(|_, _| Err(unavailable()));
    failing_app
        .services
        .set_session_orchestration_repository(Arc::new(failing));
    let (mut settling_app, _settling_directory) = orchestrated_app(None).await;
    let unread = record(
        &StoredDirective::default(),
        OrchestratorDirectiveState::Pending,
    );
    let mut settling = ag_store::MockSessionOrchestrationRepository::new();
    settling
        .expect_orchestrator_directives()
        .returning(move |_, _| Ok(vec![unread.clone()]));
    settling
        .expect_settle_orchestrator_directive()
        .returning(|_, _, _, _| Err(unavailable()));
    settling_app
        .services
        .set_session_orchestration_repository(Arc::new(settling));
    let session = SessionId::from("sess");

    // Act
    App::refuse_leftover_orchestrator_directives(failing_app.services.db()).await;
    failing_app.apply_orchestrator_directives(&session).await;
    let failing_question = failing_app
        .pending_orchestrator_confirmation(&session)
        .await;
    failing_app
        .decide_orchestrator_cancel(&session, &key("batch", 0), true)
        .await;
    settling_app.apply_orchestrator_directives(&session).await;
    let not_a_cancel = settling_app
        .pending_orchestrator_confirmation(&session)
        .await;
    settling_app
        .decide_orchestrator_cancel(&session, &key("batch", 0), true)
        .await;

    // Assert
    assert!(failing_question.is_none());
    assert!(!transcript(&failing_app).contains("[Graph"));
    assert!(not_a_cancel.is_none());
    let settled = transcript(&settling_app);
    assert!(settled.contains("the recorded directive could not be read"));
    assert!(settled.contains("[Graph] Kept a graph running, as you chose."));
}

/// A graph whose `first` waits for an answer and whose output `response`
/// waits for acceptance, with every write and the reads `reads_fail` names
/// failing.
fn failing_repository(reads_fail: &'static str) -> MockGraphRepository {
    let (mut repository, _) =
        crate::app::graph_question::tests::awaiting_node_repository(if reads_fail == "graphs" {
            0
        } else {
            usize::MAX
        });
    if reads_fail == "graphs" {
        repository = MockGraphRepository::new();
        repository.expect_list_graphs().returning(|_| {
            Err(ag_store::DbError::InvalidData {
                entity: "graph",
                reason: "unavailable".into(),
            })
        });
        repository.expect_load_graph().returning(|_, _| {
            Err(ag_store::DbError::InvalidData {
                entity: "graph",
                reason: "unavailable".into(),
            })
        });
    }
    repository.expect_continue_node().returning(|_| {
        Err(ag_store::DbError::InvalidData {
            entity: "graph",
            reason: "unavailable".into(),
        })
    });

    repository
}

/// A repository whose graph's output waits for acceptance, whose result
/// read fails when `load_fails`, and whose acceptance always fails.
fn failing_output_repository(load_fails: bool) -> MockGraphRepository {
    let gated = acceptance_gated_view();
    let listed = vec![gated.graphs[0].clone()];
    let progress = gated.progress.expect("progress");
    let result = progress.nodes[0].results[0].clone();
    let failure = || ag_store::DbError::InvalidData {
        entity: "graph",
        reason: "unavailable".into(),
    };
    let mut repository = MockGraphRepository::new();
    repository
        .expect_list_graphs()
        .returning(move |_| Ok(listed.clone()));
    repository
        .expect_progress()
        .returning(move |_| Ok(Some(progress.clone())));
    repository.expect_load_result().returning(move |_| {
        if load_fails {
            return Err(failure());
        }

        Ok(Some(ag_store::StoredGraphResult {
            acceptance: None,
            body: "{}".into(),
            result: result.clone(),
            validation: None,
        }))
    });
    repository
        .expect_accept_result()
        .returning(move |_, _| Err(failure()));

    repository
}

#[tokio::test]
async fn directives_whose_target_cannot_be_read_or_changed_are_refused() {
    // Arrange
    let answer = |execution: GraphExecutionRef| DirectiveAction::AnswerNode {
        execution,
        graph_id: "graph".into(),
        is_forwarded: true,
        message: "Docs.".into(),
        node_id: "first".into(),
        revision: NonZeroU64::MIN,
    };
    let (_, asking) = crate::app::graph_question::tests::awaiting_node_repository(0);
    let accept = DirectiveAction::AcceptOutput {
        reference: Box::new(output()),
    };
    let accepting = failing_output_repository(true);
    let refusing = failing_output_repository(false);
    let mut paused = MockGraphRepository::new();
    let mut paused_progress = graph_view().progress.expect("progress");
    paused_progress.status = ExecutionGraphStatus::Paused;
    paused_progress.revision = NonZeroU64::MIN;
    paused
        .expect_progress()
        .returning(move |_| Ok(Some(paused_progress.clone())));
    paused.expect_load_graph().returning(|_, _| Ok(None));
    let mut unreadable = MockGraphRepository::new();
    unreadable.expect_progress().returning(|_| {
        Err(ag_store::DbError::InvalidData {
            entity: "graph",
            reason: "unavailable".into(),
        })
    });
    let resume = DirectiveAction::ResumeGraph {
        graph_id: "graph".into(),
        revision: NonZeroU64::MIN,
    };
    let withdraw = DirectiveAction::WithdrawNode {
        graph_id: "graph".into(),
        node_id: "first".into(),
        revision: NonZeroU64::MIN,
    };
    let cases = vec![
        (failing_repository("graphs"), answer(asking.clone())),
        (failing_repository("writes"), answer(asking)),
        (failing_repository("graphs"), accept.clone()),
        (accepting, accept.clone()),
        (refusing, accept),
        (unreadable, resume.clone()),
        (paused, resume),
        (failing_repository("graphs"), withdraw),
    ];
    let mut refusals = Vec::new();

    // Act
    for (repository, action) in cases {
        let (mut app, _directory) = orchestrated_app(Some(repository)).await;
        record_pending(&app, "one", "first", vec![Some(action)]).await;
        app.apply_orchestrator_directives(&SessionId::from("sess"))
            .await;
        refusals.push(
            details(&app, OrchestratorDirectiveState::Refused)
                .await
                .len(),
        );
    }

    // Assert
    assert_eq!(refusals, [1; 8]);
}

#[tokio::test]
async fn the_recorded_directives_event_applies_them_and_the_next_brief_reports_them() {
    // Arrange
    let (mut app, directory) = orchestrated_app(None).await;
    let session = SessionId::from("sess");
    let cancel = DirectiveAction::CancelNode {
        execution: execution("running"),
        graph_id: "graph".into(),
        in_own_worktree: false,
        node_id: "first".into(),
        revision: NonZeroU64::MIN,
    };
    record_pending(&app, "one", "first", vec![None, Some(cancel)]).await;
    let _ =
        app.services
            .event_sender()
            .send(crate::app::AppEvent::OrchestratorDirectivesRecorded {
                session_id: session.clone(),
            });

    // Act
    app.process_pending_app_events().await;
    let turn = crate::app::orchestrator_brief::OrchestratorBriefSource::orchestrator_turn(
        &app.services,
        &session,
        directory.path(),
    )
    .await
    .expect("orchestrated");

    // Assert
    assert_eq!(turn.brief.outcomes.len(), 2);
    assert_eq!(
        turn.brief.waiting.last().map(|item| item.kind),
        Some(OrchestratorBriefWaitingKind::Confirmation)
    );
    assert_eq!(turn.scope.reported.len(), 2);
}

#[tokio::test]
async fn an_unreadable_orchestration_state_fails_the_chat_refresh() {
    // Arrange
    let (mut app, _directory) = orchestrated_app(None).await;
    let mut failing = ag_store::MockSessionOrchestrationRepository::new();
    failing
        .expect_load_session_orchestration()
        .returning(|_| Err(unavailable()));
    app.services
        .set_session_orchestration_repository(Arc::new(failing));
    app.mode = crate::presentation::app_mode::AppMode::View {
        session_id: "sess".into(),
        scroll_offset: None,
    };

    // Act
    app.refresh_graph_chat_if_needed().await;

    // Assert
    assert!(!app.graph_chat.is_orchestrated("sess"));
}

#[tokio::test]
async fn answering_with_no_cancel_asked_changes_nothing() {
    // Arrange
    let (mut app, _directory) = orchestrated_app(None).await;
    app.mode = crate::presentation::app_mode::AppMode::List;

    // Act
    app.answer_orchestrator_cancel(true).await;

    // Assert
    assert!(matches!(
        app.mode,
        crate::presentation::app_mode::AppMode::List
    ));
    assert!(!transcript(&app).contains("[Graph"));
}
