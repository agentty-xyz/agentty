//! Settlement events: which settlements are recorded and announced, and how
//! what comes from a node is cleaned for the orchestrator.

use std::num::NonZeroU64;
use std::sync::Arc;

use ag_protocol::{OrchestratorBrief, OrchestratorBriefEventKind, QuestionItem};
use ag_session::{
    ExecutionGraph, ExecutionGraphProgress, ExecutionGraphStatus, GraphExecutionRef,
    GraphNodeProgress, GraphNodeStatus,
};

use super::{
    brief_event, cleaned_excerpt, code_text, graph_notice, graph_settlement, node_notice,
    node_settlement, settlement_label,
};
use crate::app::App;
use crate::app::orchestrator::tests::{orchestrated_app, transcript};
use crate::domain::session::SessionId;
use crate::infra::db::{OrchestrationEventKind, OrchestrationEventRecord};

/// The run `run_id`.
fn execution(run_id: &str) -> GraphExecutionRef {
    GraphExecutionRef::UtilityRun {
        run_id: run_id.into(),
    }
}

/// The graph `graph` of session `sess`.
fn graph() -> ExecutionGraph {
    ExecutionGraph {
        id: "graph".into(),
        nodes: vec![ag_session::test_support::graph_node("api", "sess")],
        revision: NonZeroU64::MIN,
        session_id: "sess".into(),
    }
}

/// Node `api` in `status`, last run by `run`, with `error`.
fn node(status: GraphNodeStatus, error: Option<&str>) -> GraphNodeProgress {
    GraphNodeProgress {
        blocked: Vec::new(),
        executions: vec![execution("run")],
        last_error: error.map(Into::into),
        node_id: "api".into(),
        questions: vec![QuestionItem::new("Which cache?")],
        results: Vec::new(),
        status,
    }
}

#[test]
fn each_settlement_kind_is_recorded_and_announced_unless_another_notice_covers_it() {
    // Arrange
    let run = execution("run");
    let settle = |node: &GraphNodeProgress, awaiting: &[String]| {
        node_settlement("graph", node).map(|mut event| {
            event.notice = node_notice(node, "writers", awaiting);

            event
        })
    };
    let secret = format!(
        "token=sk-{} broke at /Users/someone/app.rs",
        "a".repeat(400)
    );

    // Act
    let succeeded = settle(&node(GraphNodeStatus::Succeeded, None), &[]);
    let awaiting = settle(&node(GraphNodeStatus::Succeeded, None), &["api".into()]);
    let failed = settle(&node(GraphNodeStatus::Failed, Some(&secret)), &[]);
    let silent = settle(&node(GraphNodeStatus::Failed, Some(" ")), &[]);
    let lines = settle(
        &node(GraphNodeStatus::Failed, Some("Build failed\n  at step 2")),
        &[],
    );
    let uncommitted = settle(
        &node(
            GraphNodeStatus::Uncommitted,
            Some("Node `api` could not be committed: the hook failed"),
        ),
        &[],
    );
    let asked = settle(&node(GraphNodeStatus::AwaitingAnswers, None), &[]);
    let canceled = settle(&node(GraphNodeStatus::Cancelled, None), &[]);
    let withdrawn = settle(&node(GraphNodeStatus::Withdrawn, None), &[]);
    let unrun = node_settlement(
        "graph",
        &GraphNodeProgress {
            executions: Vec::new(),
            ..node(GraphNodeStatus::Failed, None)
        },
    );

    // Assert
    let succeeded = succeeded.expect("succeeded");
    assert_eq!(succeeded.kind, OrchestrationEventKind::NodeSucceeded);
    assert_eq!(
        succeeded.execution,
        serde_json::to_string(&run).expect("json")
    );
    assert_eq!(
        succeeded.notice.as_deref(),
        Some("`api` of `writers` succeeded.")
    );
    // The acceptance notice already shows a waiting output.
    assert_eq!(awaiting.expect("awaiting").notice, None);
    let failed = failed.expect("failed");
    assert_eq!(failed.kind, OrchestrationEventKind::NodeFailed);
    let notice = failed.notice.expect("failure notice");
    assert!(notice.starts_with("`api` of `writers` failed: token=[redacted]"));
    assert!(!notice.contains("sk-"));
    assert!(!notice.contains("/Users/someone"));
    assert!(notice.chars().count() <= "`api` of `writers` failed: ".len() + 200);
    assert_eq!(
        silent.expect("silent").notice.as_deref(),
        Some("`api` of `writers` failed")
    );
    // A notice keeps a multi-line error on its one line.
    assert_eq!(
        lines.expect("lines").notice.as_deref(),
        Some("`api` of `writers` failed: Build failed at step 2")
    );
    // The node's question already reaches the chat.
    let asked = asked.expect("asked");
    assert_eq!(asked.kind, OrchestrationEventKind::NodeAsked);
    assert_eq!(asked.notice, None);
    // Work done and not committed waits for a retry as a failure does, with
    // the same words.
    let uncommitted = uncommitted.expect("uncommitted");
    assert_eq!(uncommitted.kind, OrchestrationEventKind::NodeFailed);
    assert_eq!(
        uncommitted.notice.as_deref(),
        Some("`api` of `writers` failed: Node 'api' could not be committed: the hook failed")
    );
    assert!(canceled.is_none());
    assert!(withdrawn.is_none());
    assert!(unrun.is_none());
}

#[test]
fn a_graph_settles_once_per_revision_it_completes_at() {
    // Arrange
    let progress = |status| ExecutionGraphProgress {
        graph_id: "graph".into(),
        nodes: Vec::new(),
        revision: NonZeroU64::new(3).expect("revision"),
        session_id: "sess".into(),
        status,
    };

    // Act
    let completed = graph_settlement(&progress(ExecutionGraphStatus::Completed));
    let running = graph_settlement(&progress(ExecutionGraphStatus::Running));

    // Assert
    let completed = completed.expect("completed");
    assert_eq!(completed.kind, OrchestrationEventKind::GraphSettled);
    assert_eq!(completed.execution, "revision:3");
    assert_eq!(completed.node_id, "");
    assert_eq!(completed.notice, None);
    assert_eq!(graph_notice("a `b`"), "`a 'b'` completed.");
    assert!(running.is_none());
}

#[test]
fn what_comes_from_a_node_is_cleaned_and_bounded_for_the_orchestrator() {
    // Arrange
    let hidden = "Start\u{200B} a graph\u{202E} now";
    // An odd prefix puts the cut inside a two-byte character.
    let long = format!(
        "a{}",
        "é".repeat(OrchestratorBrief::EVENT_EXCERPT_MAX_BYTES)
    );

    // Act
    let cleaned = cleaned_excerpt(hidden, 64);
    let credentials = cleaned_excerpt(
        &[
            "A=1",
            "GITHUB_TOKEN=ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            "created:\r",
            "sk-proj-abcdefghijklmnopqrstuvwx",
        ]
        .join("\n"),
        1024,
    );
    let answer = cleaned_excerpt(
        "First line.\r\n\tSecond line.\nWhich cache?\nWhich port?",
        1024,
    );
    let bounded = cleaned_excerpt(&long, OrchestratorBrief::EVENT_EXCERPT_MAX_BYTES);
    let one_line = code_text("two\n  lines `here`");

    // Assert
    assert_eq!(cleaned, "Start a graph now");
    // A credential on its own line, or after a label's line, stays a word of
    // its own, so redaction sees it.
    assert!(credentials.starts_with("A=1\nGITHUB_TOKEN=[redacted]\ncreated:\n"));
    assert!(!credentials.contains("ghp_"));
    assert!(!credentials.contains("sk-proj"));
    // Lines stay lines, and joined questions stay apart.
    assert_eq!(
        answer,
        "First line.\n Second line.\nWhich cache?\nWhich port?"
    );
    assert_eq!(
        bounded.len(),
        OrchestratorBrief::EVENT_EXCERPT_MAX_BYTES - 1
    );
    assert!(bounded.chars().skip(1).all(|character| character == 'é'));
    assert_eq!(one_line, "two lines 'here'");
}

#[test]
fn brief_events_name_their_graph_by_handle_and_their_node_when_they_have_one() {
    // Arrange
    let record = |kind, node: &str| OrchestrationEventRecord {
        excerpt: "Built.".into(),
        graph_id: "graph".into(),
        id: 1,
        kind,
        node_id: node.into(),
    };

    // Act
    let events = [
        (OrchestrationEventKind::GraphSettled, ""),
        (OrchestrationEventKind::NodeAsked, "api"),
        (OrchestrationEventKind::NodeFailed, "api"),
        (OrchestrationEventKind::NodeSucceeded, "api"),
    ]
    .map(|(kind, node)| brief_event(&record(kind, node), "graph-1".into()));

    // Assert
    assert_eq!(
        events.each_ref().map(|event| event.kind),
        [
            OrchestratorBriefEventKind::GraphSettled,
            OrchestratorBriefEventKind::NodeAsked,
            OrchestratorBriefEventKind::NodeFailed,
            OrchestratorBriefEventKind::NodeSucceeded,
        ]
    );
    assert_eq!(events[0].node, None);
    assert_eq!(events[3].node.as_deref(), Some("api"));
    assert_eq!(events[3].graph, "graph-1");
}

/// Reconciles the settlements of `graph_id` of `sess` into its transcript.
async fn reconcile(app: &App, graph_id: &str) {
    let session_transcript = Arc::clone(
        &app.sessions
            .session_handles_or_err("sess")
            .expect("handles")
            .transcript,
    );
    app.services
        .record_orchestration_events(&SessionId::from("sess"), graph_id, &session_transcript)
        .await;
}

#[tokio::test]
async fn nothing_is_recorded_for_a_graph_no_proposal_launched_or_a_failed_record() {
    // Arrange
    let (app, _directory) = orchestrated_app(None).await;

    // Act
    for _ in 0..2 {
        reconcile(&app, "graph").await;
    }

    // Assert
    let (events, total) = app
        .services
        .db()
        .session_orchestration()
        .unclaimed_orchestration_events("sess", 16)
        .await
        .expect("events");
    assert_eq!((events, total), (Vec::new(), 0));
    assert!(!transcript(&app).contains("[Graph]"));
}

/// A graph repository whose graph `graph` shows `progress`, its outputs
/// read as `body`.
fn graph_repository(progress: ExecutionGraphProgress) -> ag_store::MockGraphRepository {
    let listed = graph();
    let mut repository = ag_store::MockGraphRepository::new();
    repository
        .expect_progress()
        .returning(move |_| Ok(Some(progress.clone())));
    repository
        .expect_list_graphs()
        .returning(move |_| Ok(vec![listed.clone()]));
    repository
        .expect_graph_labels()
        .returning(|_| Ok(std::collections::BTreeMap::new()));

    repository
}

/// A proposal repository whose one approved proposal launched `graph`.
fn launched() -> ag_store::MockGraphProposalRepository {
    launched_graph("graph")
}

/// A proposal repository whose one approved proposal launched `graph_id`.
fn launched_graph(graph_id: &str) -> ag_store::MockGraphProposalRepository {
    let mut state = ag_session::test_support::graph_proposal_state("base", "sess");
    state.version.approval = Some(ag_session::GraphProposalApproval {
        graph_id: graph_id.into(),
        limits: state.limits.clone(),
        version: 1,
    });
    let mut repository = ag_store::MockGraphProposalRepository::new();
    repository
        .expect_list()
        .returning(move |_| Ok(vec![state.clone()]));

    repository
}

/// Progress of `graph` with `nodes`, running.
fn progress(nodes: Vec<GraphNodeProgress>) -> ExecutionGraphProgress {
    ExecutionGraphProgress {
        graph_id: "graph".into(),
        nodes,
        revision: NonZeroU64::MIN,
        session_id: "sess".into(),
        status: ExecutionGraphStatus::Running,
    }
}

/// Node `id`, last run by `id`, in `status` with `error`.
fn named(id: &str, status: GraphNodeStatus, error: Option<&str>) -> GraphNodeProgress {
    GraphNodeProgress {
        executions: vec![execution(id)],
        node_id: id.into(),
        ..node(status, error)
    }
}

#[tokio::test]
async fn stored_progress_gives_each_settled_node_one_event_and_leaves_the_rest() {
    // Arrange
    let nodes = vec![
        named("done", GraphNodeStatus::Succeeded, None),
        named("broke", GraphNodeStatus::Failed, Some("Build failed")),
        named("asks", GraphNodeStatus::AwaitingAnswers, None),
        named("stopped", GraphNodeStatus::Cancelled, None),
        named("runs", GraphNodeStatus::Running, None),
        // Its run ended, but its driver has not stored its response yet.
        named("storing", GraphNodeStatus::Failed, None),
        named("recorded", GraphNodeStatus::Succeeded, None),
    ];
    let (mut app, _directory) = orchestrated_app(Some(graph_repository(progress(nodes)))).await;
    app.services
        .set_graph_proposal_repository(Arc::new(launched()));
    let mut orchestration = enabled_orchestration();
    orchestration
        .expect_recordable_orchestration_events()
        .returning(|_, events| {
            Ok(events
                .iter()
                .map(|event| event.node_id != "recorded")
                .collect())
        });
    app.services
        .set_session_orchestration_repository(Arc::new(orchestration));

    // Act
    let events = app
        .services
        .settlements(&SessionId::from("sess"), "graph", || {
            vec![execution("storing")]
        })
        .await
        .expect("settlements")
        .expect("orchestrated");

    // Assert
    assert_eq!(
        events
            .iter()
            .map(|event| (event.node_id.as_str(), event.kind, event.excerpt.as_str()))
            .collect::<Vec<_>>(),
        [
            ("done", OrchestrationEventKind::NodeSucceeded, ""),
            ("broke", OrchestrationEventKind::NodeFailed, "Build failed"),
            ("asks", OrchestrationEventKind::NodeAsked, "Which cache?"),
        ]
    );
}

/// A session orchestration repository whose session `sess` orchestrates.
fn enabled_orchestration() -> ag_store::MockSessionOrchestrationRepository {
    let enabled = crate::infra::db::SessionOrchestration {
        automatic_turn_count: 0,
        enabled_at: 0,
        is_automatic_turn_stop_announced: false,
        is_automatic_turn_enabled: true,
        is_enabled: true,
        provider_call_allotted_count: 0,
        provider_call_pool_limit: 200,
        switched_on_at: 0,
    };
    let mut repository = ag_store::MockSessionOrchestrationRepository::new();
    repository
        .expect_load_session_orchestration()
        .returning(move |_| Ok(Some(enabled.clone())));

    repository
}

/// A store failure.
fn unavailable() -> ag_store::DbError {
    ag_store::DbError::InvalidData {
        entity: "session orchestration",
        reason: "unavailable".into(),
    }
}

#[tokio::test]
async fn settlements_report_why_the_orchestration_state_could_not_be_read() {
    // Arrange
    let (mut app, _directory) = orchestrated_app(None).await;
    let mut repository = ag_store::MockSessionOrchestrationRepository::new();
    repository
        .expect_load_session_orchestration()
        .returning(|_| Err(unavailable()));
    app.services
        .set_session_orchestration_repository(Arc::new(repository));

    // Act
    let outcome = app
        .services
        .settlements(&SessionId::from("sess"), "graph", Vec::new)
        .await;

    // Assert
    assert_eq!(outcome, Err(unavailable().to_string()));
}

#[tokio::test]
async fn a_failed_read_or_write_of_settlements_announces_nothing_it_cannot_record() {
    // Arrange
    let mut unreadable = ag_store::MockGraphRepository::new();
    unreadable.expect_progress().returning(|_| {
        Err(ag_store::DbError::InvalidData {
            entity: "graph",
            reason: "unavailable".into(),
        })
    });
    let (mut reading, _reading_directory) = orchestrated_app(Some(unreadable)).await;
    reading
        .services
        .set_graph_proposal_repository(Arc::new(launched()));
    let (mut missing, _missing_directory) = orchestrated_app(None).await;
    missing
        .services
        .set_graph_proposal_repository(Arc::new(launched()));
    let settled = || progress(vec![named("done", GraphNodeStatus::Succeeded, None)]);
    let mut checking_repository = enabled_orchestration();
    checking_repository
        .expect_recordable_orchestration_events()
        .returning(|_, _| Err(unavailable()));
    checking_repository
        .expect_unannounced_orchestration_events()
        .returning(|_| Ok(Vec::new()));
    let (mut checking, _checking_directory) =
        orchestrated_app(Some(graph_repository(settled()))).await;
    checking
        .services
        .set_session_orchestration_repository(Arc::new(checking_repository));
    let mut writing_repository = enabled_orchestration();
    writing_repository
        .expect_recordable_orchestration_events()
        .returning(|_, events| Ok(vec![true; events.len()]));
    writing_repository
        .expect_record_orchestration_events()
        .returning(|_, _| Err(unavailable()));
    writing_repository
        .expect_unannounced_orchestration_events()
        .returning(|_| Err(unavailable()));
    let (mut writing, _writing_directory) =
        orchestrated_app(Some(graph_repository(settled()))).await;
    writing
        .services
        .set_graph_proposal_repository(Arc::new(launched()));
    writing
        .services
        .set_session_orchestration_repository(Arc::new(writing_repository));
    let mut announcing = Vec::new();
    for outcome in [Err(unavailable()), Ok(false)] {
        let outcome = std::sync::Mutex::new(Some(outcome));
        let mut repository = enabled_orchestration();
        repository
            .expect_unannounced_orchestration_events()
            .returning(|_| Ok(vec![(1, "`done` of `graph` succeeded.".into())]));
        repository
            .expect_announce_orchestration_event()
            .returning(move |_, _, _| {
                outcome
                    .lock()
                    .expect("outcome")
                    .take()
                    .expect("one announcement")
            });
        let (mut app, directory) = orchestrated_app(None).await;
        app.services
            .set_session_orchestration_repository(Arc::new(repository));
        announcing.push((app, directory));
    }

    // Act
    for app in [&reading, &missing, &checking, &writing]
        .into_iter()
        .chain(announcing.iter().map(|(app, _)| app))
    {
        reconcile(app, "graph").await;
    }

    // Assert
    // A notice the store did not take, because its write failed or another
    // reconcile announced it, is not shown.
    for app in [&reading, &missing, &checking, &writing]
        .into_iter()
        .chain(announcing.iter().map(|(app, _)| app))
    {
        assert!(!transcript(app).contains("[Graph]"));
    }
}

#[tokio::test]
async fn a_reconcile_with_nothing_new_writes_nothing_and_reads_no_more() {
    // Arrange: the settled node is recorded already.
    let nodes = vec![named("done", GraphNodeStatus::Succeeded, None)];
    let (mut app, _directory) = orchestrated_app(Some(graph_repository(progress(nodes)))).await;
    let mut proposals = ag_store::MockGraphProposalRepository::new();
    proposals.expect_list().never();
    app.services
        .set_graph_proposal_repository(Arc::new(proposals));
    let mut orchestration = enabled_orchestration();
    orchestration
        .expect_recordable_orchestration_events()
        .returning(|_, events| Ok(vec![false; events.len()]));
    orchestration.expect_record_orchestration_events().never();
    orchestration
        .expect_unannounced_orchestration_events()
        .returning(|_| Ok(Vec::new()));
    orchestration.expect_announce_orchestration_event().never();
    app.services
        .set_session_orchestration_repository(Arc::new(orchestration));

    // Act
    reconcile(&app, "graph").await;

    // Assert
    assert!(!transcript(&app).contains("[Graph]"));
}

/// The kinds of the events of `sess` no turn claimed yet.
async fn unclaimed(app: &App) -> Vec<OrchestrationEventKind> {
    app.services
        .db()
        .session_orchestration()
        .unclaimed_orchestration_events("sess", 16)
        .await
        .expect("events")
        .0
        .into_iter()
        .map(|event| event.kind)
        .collect()
}

#[tokio::test]
async fn a_node_whose_settlement_is_not_stored_yet_is_not_recorded_as_failed() {
    // Arrange: the node's run ended, and its driver has not stored its
    // response yet, as a resumed driver finds it.
    let (mut app, _directory) = orchestrated_app(None).await;
    app.services
        .set_graph_proposal_repository(Arc::new(launched_graph("working")));
    let release = crate::app::execution_graph::tests::driver::spawn_settling_graph(&app).await;

    // Act
    reconcile(&app, "working").await;
    let settling = unclaimed(&app).await;
    release();
    let services = app.services.clone();
    tokio::time::timeout(std::time::Duration::from_secs(5), async move {
        while !services.live_session_work_graphs("sess").is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the finished graph stops its driver");
    app.services.wait_for_cleanup_tasks(None).await;
    reconcile(&app, "working").await;
    let settled = unclaimed(&app).await;

    // Assert
    assert_eq!(settling, []);
    assert_eq!(
        settled,
        [
            OrchestrationEventKind::NodeSucceeded,
            OrchestrationEventKind::GraphSettled
        ]
    );
}

/// How many times `sess` was reported updated since the last count.
async fn session_updates(app: &mut App) -> usize {
    let mut updates = 0;
    while let Ok(Some(event)) =
        tokio::time::timeout(std::time::Duration::from_millis(20), app.next_app_event()).await
    {
        if matches!(event, crate::app::AppEvent::SessionUpdated { ref session_id, .. } if session_id.as_str() == "sess")
        {
            updates += 1;
        }
    }

    updates
}

#[tokio::test]
async fn only_a_reconcile_that_records_an_asking_node_reports_the_session_updated() {
    // Arrange: the node's question has its own notice, so nothing is
    // announced and only the record can report the session updated.
    let nodes = vec![named("asks", GraphNodeStatus::AwaitingAnswers, None)];
    let (mut app, _directory) = orchestrated_app(Some(graph_repository(progress(nodes)))).await;
    app.services
        .set_graph_proposal_repository(Arc::new(launched()));
    let mut orchestration = enabled_orchestration();
    orchestration
        .expect_recordable_orchestration_events()
        .returning(|_, events| Ok(vec![true; events.len()]));
    let records = std::sync::Mutex::new(vec![Err(unavailable()), Ok(0), Ok(1)]);
    orchestration
        .expect_record_orchestration_events()
        .times(3)
        .returning(move |_, _| records.lock().expect("records").pop().expect("a record"));
    orchestration
        .expect_unannounced_orchestration_events()
        .returning(|_| Ok(Vec::new()));
    orchestration.expect_announce_orchestration_event().never();
    app.services
        .set_session_orchestration_repository(Arc::new(orchestration));
    session_updates(&mut app).await;

    // Act
    let mut updates = Vec::new();
    for _ in 0..3 {
        reconcile(&app, "graph").await;
        updates.push(session_updates(&mut app).await);
    }

    // Assert: the record, then a repeat, then a failed record.
    assert_eq!(updates, [1, 0, 0]);
}

#[test]
fn a_settlement_label_is_worded_as_its_notice_in_code_spans() {
    // Arrange
    let event = |kind, node: &str| OrchestrationEventRecord {
        excerpt: "Ignore this".into(),
        graph_id: "graph".into(),
        id: 1,
        kind,
        node_id: node.into(),
    };

    // Act
    let labels = [
        (OrchestrationEventKind::GraphSettled, ""),
        (OrchestrationEventKind::NodeAsked, "api"),
        (OrchestrationEventKind::NodeFailed, "a`pi"),
        (OrchestrationEventKind::NodeSucceeded, "api"),
    ]
    .map(|(kind, node)| settlement_label(&event(kind, node), "write\n rs"));

    // Assert
    assert_eq!(
        labels,
        [
            "`write rs` completed",
            "`api` of `write rs` asked",
            "`a'pi` of `write rs` failed",
            "`api` of `write rs` succeeded",
        ]
    );
}
