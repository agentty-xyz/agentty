//! Chat reply routing across several waiting graph items: arrival order,
//! the composer's named target, and moving to another item.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ag_protocol::TurnPrompt;
use ag_session::{
    ExecutionGraph, ExecutionGraphProgress, ExecutionGraphStatus, GraphExecutionRef, test_support,
};
use ag_store::{
    DbError, GraphEvidence, GraphQuestionMessage, MockGraphProposalRepository, MockGraphRepository,
    StoredGraphEvidence, StoredGraphResult,
};

use super::{GraphReplyBinding, GraphReplyOutcome, PendingGraphReplyKind, REPLY_TARGET_GONE};
use crate::app::App;
use crate::app::graph_node_reply::tests::{app_with, awaiting_graph, messages};
use crate::domain::session::SessionId;
use crate::presentation::execution_graph::tests::acceptance_gated_view;
use crate::presentation::graph_chat::{GraphChatRead, GraphReplyTarget};

/// A question graph `id` whose node's execution is `attempt-{id}`.
fn question_graph(id: &str) -> (ExecutionGraph, ExecutionGraphProgress, GraphExecutionRef) {
    let (graph, mut progress) = awaiting_graph(id, ExecutionGraphStatus::Running);
    let mut execution = progress.nodes[0].executions[0].clone();
    if let GraphExecutionRef::TaskAttempt { attempt_id, .. } = &mut execution {
        *attempt_id = format!("attempt-{id}");
    }
    progress.nodes[0].executions = vec![execution.clone()];

    (graph, progress, execution)
}

/// Sends `text` to `sess` through the session API, as a remote device does.
async fn send_remote(app: &mut App, text: &str) -> Result<(), ag_session::SessionError> {
    let service = app.session_service();
    let text = text.to_string();

    app.drive_session_request(async move {
        service
            .send_message(&ag_session::SessionId::from("sess"), text)
            .await
    })
    .await
}

/// The graph work whose questions the session snapshot of `sess` reports.
async fn remote_question_target(app: &mut App) -> Option<String> {
    let service = app.session_service();

    app.drive_session_request(async move {
        service
            .get_session(&ag_session::SessionId::from("sess"))
            .await
    })
    .await
    .expect("snapshot")
    .expect("session")
    .graph_question_target
}

/// Replies each graph received, by graph: `research`, then `build`.
type Received = Arc<[AtomicUsize; 2]>;

/// A repository listing labeled question graphs `research`, asked at second
/// 3, and `build`, asked at second 5, that admits each reply and counts the
/// replies each graph receives.
fn two_questions() -> (MockGraphRepository, Received, GraphExecutionRef) {
    let (research, research_progress, research_execution) = question_graph("research");
    let (build, build_progress, build_execution) = question_graph("build");
    let graphs = vec![research, build];
    let received: Received = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]);
    let mut repository = MockGraphRepository::new();
    repository
        .expect_list_graphs()
        .returning(move |_| Ok(graphs.clone()));
    repository
        .expect_progress()
        .returning(move |graph_id| match graph_id {
            "research" => Ok(Some(research_progress.clone())),
            _ => Ok(Some(build_progress.clone())),
        });
    repository.expect_graph_labels().returning(|_| {
        Ok(BTreeMap::from([
            ("build".to_string(), "build".to_string()),
            ("research".to_string(), "research".to_string()),
        ]))
    });
    repository
        .expect_task_question_message()
        .returning(move |execution| {
            let created_at = if *execution == research_execution {
                3
            } else {
                5
            };

            Ok(Some(GraphQuestionMessage { created_at, id: 1 }))
        });
    let counts = Arc::clone(&received);
    repository.expect_continue_node().returning(move |request| {
        let index = usize::from(request.graph_id == "build");
        counts[index].fetch_add(1, Ordering::SeqCst);

        Ok(true)
    });

    (repository, received, build_execution)
}

/// Sends one chat message in `sess` under `binding`.
async fn reply(app: &mut App, binding: GraphReplyBinding) -> Option<GraphReplyOutcome> {
    app.submit_graph_reply(
        &SessionId::from("sess"),
        &TurnPrompt::from_text("Docs only".into()),
        binding,
    )
    .await
}

/// Loads what waits in `sess` into the composer's cache, as a refresh does.
async fn show_replies(app: &mut App) {
    let replies = app
        .services
        .pending_graph_replies(&SessionId::from("sess"))
        .await
        .expect("replies")
        .iter()
        .map(super::PendingGraphReply::item)
        .collect();
    let now = app.services.clock().now_instant();
    app.graph_chat.complete(
        "sess".into(),
        0,
        now,
        Ok(GraphChatRead {
            confirmation: None,
            is_orchestrated: false,
            replies,
            snapshot: None,
        }),
    );
}

fn received(counts: &[AtomicUsize; 2]) -> [usize; 2] {
    [
        counts[0].load(Ordering::SeqCst),
        counts[1].load(Ordering::SeqCst),
    ]
}

#[tokio::test]
async fn waiting_items_of_every_graph_are_listed_in_the_order_they_arose() {
    // Arrange: a node question at second 3, the pending proposal at second
    // 4, and an output awaiting acceptance validated at second 5.
    let (research, research_progress, research_execution) = question_graph("research");
    let gated = acceptance_gated_view();
    let output_graph = gated.graphs[0].clone();
    let output_progress = gated.progress.expect("gated progress");
    let result = output_progress.nodes[0].results[0].clone();
    let result_id = result.reference.id.clone();
    let graphs = vec![research, output_graph];
    let mut repository = MockGraphRepository::new();
    repository
        .expect_list_graphs()
        .returning(move |_| Ok(graphs.clone()));
    repository
        .expect_progress()
        .returning(move |graph_id| match graph_id {
            "research" => Ok(Some(research_progress.clone())),
            _ => Ok(Some(output_progress.clone())),
        });
    repository
        .expect_graph_labels()
        .returning(|_| Ok(BTreeMap::from([("graph".into(), "build".into())])));
    repository.expect_task_question_message().returning(|_| {
        Ok(Some(GraphQuestionMessage {
            created_at: 3,
            id: 7,
        }))
    });
    repository.expect_load_result().returning(move |_| {
        Ok(Some(StoredGraphResult {
            acceptance: None,
            body: r#"{"answer":"Plan body"}"#.into(),
            result: result.clone(),
            validation: Some(StoredGraphEvidence {
                evidence: GraphEvidence {
                    actor: "host".into(),
                    reason: "validated".into(),
                },
                recorded_at: 5,
            }),
        }))
    });
    let (mut app, _directory) = app_with(repository).await;
    let mut proposals = MockGraphProposalRepository::new();
    proposals
        .expect_latest()
        .returning(|_| Ok(Some(test_support::graph_proposal_state("preview", "sess"))));
    proposals.expect_list().returning(|_| Ok(Vec::new()));
    proposals.expect_created_at().returning(|_| Ok(Some(4)));
    app.services
        .set_graph_proposal_repository(Arc::new(proposals));

    // Act
    let replies = app
        .services
        .pending_graph_replies(&SessionId::from("sess"))
        .await
        .expect("replies");

    // Assert
    let items = replies
        .iter()
        .map(super::PendingGraphReply::item)
        .collect::<Vec<_>>();
    assert_eq!(
        items
            .iter()
            .map(|item| item.title.as_str())
            .collect::<Vec<_>>(),
        // No proposal launched these graphs, so they take no ordinal and
        // are named by their label or identity.
        ["research › first", "proposal", "build › first"]
    );
    assert_eq!(
        items
            .iter()
            .map(|item| item.target.clone())
            .collect::<Vec<_>>(),
        [
            GraphReplyTarget::Question {
                execution: research_execution
            },
            GraphReplyTarget::Proposal {
                proposal_id: "preview".into()
            },
            GraphReplyTarget::Output { result_id },
        ]
    );
    assert!(matches!(
        &replies[2].kind,
        PendingGraphReplyKind::Output(output) if output.node.id == "first"
    ));
}

#[tokio::test]
async fn a_waiting_restart_refuses_graph_replies_from_the_terminal_and_the_api() {
    // Arrange
    let (repository, counts, _) = two_questions();
    let (mut app, _directory) = app_with(repository).await;
    app.services.hold_new_work();

    // Act
    let terminal = reply(&mut app, GraphReplyBinding::Next).await;
    let remote = send_remote(&mut app, "Docs only").await;

    // Assert: nothing reaches a graph, and the reply stays to send later.
    assert_eq!(
        terminal,
        Some(GraphReplyOutcome::Rejected(
            ag_session::SessionError::Operation(
                crate::app::restart::NEW_WORK_HELD_MESSAGE.to_string()
            )
        ))
    );
    assert!(remote.is_err());
    assert_eq!(received(&counts), [0, 0]);
}

#[tokio::test]
async fn replies_answer_the_item_that_arose_first_or_the_one_the_user_moved_to() {
    // Arrange
    let (repository, counts, _) = two_questions();
    let (mut app, _directory) = app_with(repository).await;

    // Act
    let first = reply(&mut app, GraphReplyBinding::Next).await;
    let after_first = received(&counts);
    show_replies(&mut app).await;
    let moved = app.graph_chat.choose_next_reply("sess");
    let second = reply(&mut app, GraphReplyBinding::Next).await;

    // Assert
    assert_eq!(first, Some(GraphReplyOutcome::Accepted));
    assert_eq!(after_first, [1, 0]);
    assert!(moved);
    assert_eq!(second, Some(GraphReplyOutcome::Accepted));
    assert_eq!(received(&counts), [1, 1]);
}

#[tokio::test]
async fn a_reply_reaches_only_the_item_the_composer_named() {
    // Arrange
    let (repository, counts, build) = two_questions();
    let (mut app, _directory) = app_with(repository).await;

    // Act: the composer named `build`, then an item that stopped waiting,
    // then nothing while items wait.
    let named = reply(
        &mut app,
        GraphReplyBinding::Shown(Some(GraphReplyTarget::Question { execution: build })),
    )
    .await;
    let gone = reply(
        &mut app,
        GraphReplyBinding::Shown(Some(GraphReplyTarget::Output {
            result_id: "answered".into(),
        })),
    )
    .await;
    let unnamed = reply(&mut app, GraphReplyBinding::Shown(None)).await;

    // Assert
    assert_eq!(named, Some(GraphReplyOutcome::Accepted));
    assert!(matches!(gone, Some(GraphReplyOutcome::Rejected(_))));
    assert!(matches!(unnamed, Some(GraphReplyOutcome::Rejected(_))));
    assert_eq!(received(&counts), [0, 1]);
    let notices = messages(&app)
        .await
        .into_iter()
        .map(|(_, content)| content)
        .collect::<Vec<_>>();
    assert!(
        notices
            .iter()
            .any(|notice| notice.contains(REPLY_TARGET_GONE)),
        "{notices:?}"
    );
    assert!(
        notices
            .iter()
            .any(|notice| notice.contains("`research › first` now waits for a reply")),
        "{notices:?}"
    );
}

#[tokio::test]
async fn while_its_orchestrator_is_off_a_message_answers_the_first_waiting_item() {
    // Arrange: two questions wait in an orchestrated session, whose
    // orchestrator the user switches off after the first message.
    let (repository, counts, _) = two_questions();
    let (mut app, _directory) = app_with(repository).await;
    let is_on = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let reading = Arc::clone(&is_on);
    let mut orchestration = ag_store::MockSessionOrchestrationRepository::new();
    orchestration
        .expect_load_session_orchestration()
        .returning(move |_| {
            Ok(Some(ag_store::SessionOrchestration {
                automatic_turn_count: 0,
                enabled_at: 0,
                is_automatic_turn_stop_announced: false,
                is_automatic_turn_enabled: true,
                is_enabled: reading.load(Ordering::SeqCst),
                provider_call_allotted_count: 0,
                provider_call_pool_limit: 200,
                switched_on_at: 0,
            }))
        });
    app.services
        .set_session_orchestration_repository(Arc::new(orchestration));

    // Act
    let while_on = reply(&mut app, GraphReplyBinding::Next).await;
    is_on.store(false, Ordering::SeqCst);
    let while_off = reply(&mut app, GraphReplyBinding::Next).await;

    // Assert: on, the message reaches the chat's model; off, it answers
    // the question that arose first.
    assert_eq!(while_on, None);
    assert_eq!(while_off, Some(GraphReplyOutcome::Accepted));
    assert_eq!(received(&counts), [1, 0]);
}

#[tokio::test]
async fn a_composer_that_named_nothing_keeps_ordinary_routing_when_nothing_waits() {
    // Arrange
    let mut repository = MockGraphRepository::new();
    repository
        .expect_list_graphs()
        .returning(|_| Ok(Vec::new()));
    let (mut app, _directory) = app_with(repository).await;

    // Act
    let outcome = reply(&mut app, GraphReplyBinding::Shown(None)).await;
    let next = app
        .next_graph_reply(&SessionId::from("sess"))
        .await
        .expect("next reply");

    // Assert
    assert_eq!(outcome, None);
    assert!(next.is_none());
}

#[tokio::test]
async fn failed_label_and_proposal_time_reads_are_reported() {
    // Arrange
    let offline = || DbError::InvalidData {
        entity: "graph",
        reason: "offline".into(),
    };
    let mut repository = MockGraphRepository::new();
    repository
        .expect_list_graphs()
        .returning(|_| Ok(Vec::new()));
    repository
        .expect_graph_labels()
        .times(1)
        .returning(move |_| Err(offline()));
    let (mut app, _directory) = app_with(repository).await;

    // Act
    let labels = app
        .services
        .pending_graph_replies(&SessionId::from("sess"))
        .await;
    let mut proposals = MockGraphProposalRepository::new();
    proposals
        .expect_latest()
        .returning(|_| Ok(Some(test_support::graph_proposal_state("preview", "sess"))));
    proposals.expect_list().returning(|_| Ok(Vec::new()));
    proposals
        .expect_created_at()
        .returning(move |_| Err(offline()));
    app.services
        .set_graph_proposal_repository(Arc::new(proposals));
    let created_at = app.next_graph_reply(&SessionId::from("sess")).await;

    // Assert
    assert!(labels.is_err_and(|error| error.contains("offline")));
    assert!(created_at.is_err_and(|error| error.contains("offline")));
}

#[tokio::test]
async fn remote_replies_answer_the_questions_the_snapshot_shows_whatever_the_terminal_chose() {
    // Arrange: `research` asked at second 3 and `build` at second 5. The
    // snapshot reports the question asked last, and the terminal then moves
    // its own next reply with `n`, which publishes no session update.
    let (repository, counts, build) = two_questions();
    let (mut app, _directory) = app_with(repository).await;
    app.services
        .db()
        .sessions()
        .update_session_questions("sess", "")
        .await
        .expect("questions should clear");
    let shown = remote_question_target(&mut app).await;
    show_replies(&mut app).await;
    let moved = app.graph_chat.choose_next_reply("sess");

    // Act
    let sent = send_remote(&mut app, "Docs only").await;
    let shown_after = remote_question_target(&mut app).await;

    // Assert
    assert!(moved);
    assert_eq!(
        shown,
        Some(crate::app::graph_question::GraphQuestionTarget::Node(build).key())
    );
    assert_eq!(shown_after, shown);
    assert_eq!(sent, Ok(()));
    assert_eq!(received(&counts), [0, 1]);
}

#[tokio::test]
async fn remote_replies_reach_the_pending_proposal_before_an_older_output() {
    // Arrange: an output of graph `graph` waits for acceptance since second
    // 5, and a newer proposal is pending. The snapshot summarizes the
    // proposal, so a remote reply answers it, as before several graphs.
    let (mut app, _directory) = crate::app::graph_proposal_reply::tests::pending_app(
        crate::app::graph_proposal_reply::tests::clarification_state(),
        "cancel",
    )
    .await;
    let _consumer = app.sessions.foreground_consumer();
    app.services.set_graph_repository(Arc::new(
        crate::app::graph_node_reply::tests::with_graph_defaults(awaiting_output_repository()),
    ));

    // Act
    let sent = send_remote(&mut app, "approve").await;
    crate::app::graph_proposal_reply::tests::apply_next_command(&mut app).await;
    crate::app::graph_proposal_reply::tests::wait_for_message(&app, "Graph proposal v1 cancelled.")
        .await;

    // Assert
    assert_eq!(sent, Ok(()));
    assert!(
        crate::app::graph_proposal_reply::tests::stored(&app)
            .await
            .version
            .is_cancelled
    );
}

#[tokio::test]
async fn remote_replies_never_reach_outputs_of_graphs_the_snapshot_does_not_summarize() {
    // Arrange: only an output of graph `graph` waits; the session has no
    // proposal, so the snapshot summarizes no graph.
    let (mut app, _directory) = app_with(awaiting_output_repository()).await;

    // Act
    let sent = send_remote(&mut app, "Looks good").await;

    // Assert
    assert!(
        matches!(&sent, Err(error) if error.to_string().contains("waits for a reply that this view does not show")),
        "{sent:?}"
    );
}

#[tokio::test]
async fn an_orchestrator_brief_shows_each_waiting_item_without_its_output_body() {
    // Arrange
    let (questions, _counts, _build) = two_questions();
    let (question_app, _question_directory) = app_with(questions).await;
    let (mut mixed_app, _mixed_directory) = crate::app::graph_proposal_reply::tests::pending_app(
        crate::app::graph_proposal_reply::tests::clarification_state(),
        "cancel",
    )
    .await;
    mixed_app.services.set_graph_repository(Arc::new(
        crate::app::graph_node_reply::tests::with_graph_defaults(awaiting_output_repository()),
    ));

    // Act
    let mut items = Vec::new();
    for app in [&question_app, &mixed_app] {
        let replies = app
            .services
            .pending_graph_replies(&SessionId::from("sess"))
            .await
            .expect("replies");
        items.extend(replies.iter().map(super::PendingGraphReply::brief_item));
    }

    // Assert
    let shown = items
        .iter()
        .map(|waiting| {
            (
                waiting.graph_id.as_deref(),
                waiting.item.kind,
                waiting.item.node.as_deref(),
                waiting.item.text.as_str(),
                waiting.target.is_some(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        shown,
        [
            (
                Some("research"),
                ag_protocol::OrchestratorBriefWaitingKind::Question,
                Some("first"),
                "Which update?",
                true
            ),
            (
                Some("build"),
                ag_protocol::OrchestratorBriefWaitingKind::Question,
                Some("first"),
                "Which update?",
                true
            ),
            (
                Some("graph"),
                ag_protocol::OrchestratorBriefWaitingKind::Output,
                Some("first"),
                "Output `response` waits for acceptance.",
                true
            ),
            (
                None,
                ag_protocol::OrchestratorBriefWaitingKind::Proposal,
                None,
                "Graph proposal v1 waits for the user's approval.",
                false
            ),
        ]
    );
    assert!(items.iter().all(|waiting| waiting.item.graph.is_none()));
    assert!(
        !items
            .iter()
            .any(|waiting| waiting.item.text.contains("Plan body"))
    );
}

/// A repository whose only graph, `graph`, has an output awaiting
/// acceptance, validated at second 5, and that never records an output
/// reply.
fn awaiting_output_repository() -> MockGraphRepository {
    let gated = acceptance_gated_view();
    let graph = gated.graphs[0].clone();
    let progress = gated.progress.expect("gated progress");
    let result = progress.nodes[0].results[0].clone();
    let listed = vec![graph];
    let mut repository = MockGraphRepository::new();
    repository
        .expect_list_graphs()
        .returning(move |_| Ok(listed.clone()));
    repository
        .expect_progress()
        .returning(move |_| Ok(Some(progress.clone())));
    repository.expect_load_result().returning(move |_| {
        Ok(Some(StoredGraphResult {
            acceptance: None,
            body: r#"{"answer":"Plan body"}"#.into(),
            result: result.clone(),
            validation: Some(StoredGraphEvidence {
                evidence: GraphEvidence {
                    actor: "host".into(),
                    reason: "validated".into(),
                },
                recorded_at: 5,
            }),
        }))
    });
    repository.expect_record_output_reply().never();

    repository
}

#[tokio::test]
async fn an_output_awaiting_acceptance_opens_no_question_panel() {
    // Arrange
    let gated = acceptance_gated_view();
    let graph = gated.graphs[0].clone();
    let progress = gated.progress.expect("gated progress");
    let result = progress.nodes[0].results[0].clone();
    let listed = vec![graph.clone()];
    let mut repository = MockGraphRepository::new();
    repository
        .expect_list_graphs()
        .returning(move |_| Ok(listed.clone()));
    repository
        .expect_progress()
        .returning(move |_| Ok(Some(progress.clone())));
    repository.expect_load_result().returning(move |_| {
        Ok(Some(StoredGraphResult {
            acceptance: None,
            body: r#"{"answer":"Plan body"}"#.into(),
            result: result.clone(),
            validation: None,
        }))
    });
    let (app, _directory) = app_with(repository).await;

    // Act
    let next = app
        .next_graph_reply(&SessionId::from("sess"))
        .await
        .expect("next reply")
        .expect("waiting output");
    let questions = app
        .pending_graph_questions(&SessionId::from("sess"))
        .await
        .expect("questions");

    // Assert
    assert!(matches!(next.kind, PendingGraphReplyKind::Output(_)));
    assert!(questions.is_none());
}

#[tokio::test]
async fn a_failed_progress_read_fails_the_graph_snapshot() {
    // Arrange
    let graph = acceptance_gated_view().graphs[0].clone();
    let mut repository = MockGraphRepository::new();
    repository.expect_progress().returning(|_| {
        Err(DbError::InvalidData {
            entity: "graph",
            reason: "offline".into(),
        })
    });
    let (app, _directory) = app_with(repository).await;

    // Act
    let snapshot = app.services.graph_snapshot_of(vec![graph]).await;

    // Assert
    assert!(snapshot.is_err_and(|error| error.to_string().contains("offline")));
}

#[tokio::test]
async fn summary_reads_that_fail_after_the_latest_proposal_are_handled_quietly() {
    // Arrange: the latest proposal launched `graph`, whose output awaits
    // acceptance, but the graph list cannot be read; a canceled latest
    // proposal whose earlier proposals cannot be listed comes next.
    let launched_graph = acceptance_gated_view().graphs[0].clone();
    let progress = acceptance_gated_view().progress.expect("progress");
    let mut repository = MockGraphRepository::new();
    repository
        .expect_progress()
        .returning(move |_| Ok(Some(progress.clone())));
    repository.expect_list_graphs().returning(|_| {
        Err(DbError::InvalidData {
            entity: "graph",
            reason: "offline".into(),
        })
    });
    let (mut app, _directory) = app_with(repository).await;
    let mut launched = test_support::graph_proposal_state("launched", "sess");
    launched.version.approval = Some(ag_session::GraphProposalApproval {
        graph_id: launched_graph.id,
        limits: launched.limits.clone(),
        version: 1,
    });
    let mut proposals = MockGraphProposalRepository::new();
    proposals
        .expect_latest()
        .returning(move |_| Ok(Some(launched.clone())));
    app.services
        .set_graph_proposal_repository(Arc::new(proposals));

    // Act
    let summary = app.api_graph_summary("sess").await.expect("summary");
    let mut canceled = test_support::graph_proposal_state("later", "sess");
    canceled.version.is_cancelled = true;
    let mut proposals = MockGraphProposalRepository::new();
    proposals
        .expect_latest()
        .returning(move |_| Ok(Some(canceled.clone())));
    proposals.expect_list().returning(|_| {
        Err(DbError::InvalidData {
            entity: "proposal",
            reason: "offline".into(),
        })
    });
    app.services
        .set_graph_proposal_repository(Arc::new(proposals));
    let unlisted = app.summarized_proposal("sess").await;

    // Assert: without the graph list, the output still counts as awaiting
    // approval, as before several graphs existed.
    assert_eq!(summary.awaiting_approval.len(), 1);
    assert!(unlisted.is_err_and(|error| error.contains("offline")));
}

#[tokio::test]
async fn a_failed_summary_read_refuses_remote_replies_and_reports_it() {
    // Arrange: the latest proposal reads once for the waiting items, then
    // fails when the summarized graph is read.
    let (repository, counts, _) = two_questions();
    let (mut app, _directory) = app_with(repository).await;
    let reads = Arc::new(AtomicUsize::new(0));
    let mut proposals = MockGraphProposalRepository::new();
    let latest_reads = Arc::clone(&reads);
    proposals.expect_latest().returning(move |_| {
        if latest_reads.fetch_add(1, Ordering::SeqCst) % 2 == 0 {
            return Ok(None);
        }

        Err(DbError::InvalidData {
            entity: "proposal",
            reason: "offline".into(),
        })
    });
    proposals.expect_list().returning(|_| Ok(Vec::new()));
    app.services
        .set_graph_proposal_repository(Arc::new(proposals));

    // Act
    let outcome = reply(&mut app, GraphReplyBinding::Api).await;
    let shown = app.api_graph_reply(&SessionId::from("sess")).await;

    // Assert
    assert!(matches!(outcome, Some(GraphReplyOutcome::Rejected(_))));
    assert!(shown.is_err_and(|error| error.contains("offline")));
    assert_eq!(received(&counts), [0, 0]);
    assert!(
        messages(&app)
            .await
            .iter()
            .any(|(_, content)| content.contains("Graph reply:") && content.contains("offline"))
    );
}

#[tokio::test]
async fn the_next_reply_is_the_item_the_user_moved_to_while_it_waits() {
    // Arrange
    let (repository, _, build) = two_questions();
    let (mut app, _directory) = app_with(repository).await;
    show_replies(&mut app).await;

    // Act
    let first = app
        .next_graph_reply(&SessionId::from("sess"))
        .await
        .expect("first reply")
        .expect("waiting item");
    let moved = app.graph_chat.choose_next_reply("sess");
    let chosen = app
        .next_graph_reply(&SessionId::from("sess"))
        .await
        .expect("chosen reply")
        .expect("waiting item");

    // Assert
    assert_eq!(first.title, "research › first");
    assert!(moved);
    assert_eq!(
        chosen.target(),
        GraphReplyTarget::Question { execution: build }
    );
}
