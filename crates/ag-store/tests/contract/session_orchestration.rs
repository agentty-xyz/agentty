//! Orchestrator directives are recorded with their turn, settle once, and
//! spend the session's provider-call pool atomically, including the graph
//! proposals structural directives publish.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use ag_contracts::TurnUsage;
use ag_protocol::GraphDirectiveNode;
use ag_session::{
    DirectivePublication, DirectiveTarget, ExecutionGraph, ExecutionGraphStatus,
    ExtendGraphBudgetRequest, GraphControlRequest, GraphProposalApproval, GraphProposalCandidate,
    GraphProposalState, GraphProposalVersionOutcome, directive_proposal,
};
use ag_store::{
    AutomaticTurnClaim, AutomaticTurnRelease, Database, NewOrchestrationEvent,
    NewOrchestratorDirective, ORCHESTRATOR_OFF_REFUSAL, OrchestrationEventKind,
    OrchestratorDirectiveKey, OrchestratorDirectiveState, OrchestratorTurnRecord, PoolAllotment,
    PoolGrant, ReportedOrchestratorDirective, SessionOrchestration, SessionTurnMetadata,
};

use super::graph_proposal::{approve_new_graph, seed};

/// The directive at `position` of batch `batch`.
fn key(batch: &str, position: u32) -> OrchestratorDirectiveKey {
    OrchestratorDirectiveKey {
        batch_id: batch.to_string(),
        position,
    }
}

/// The directive at `position` of batch `batch`, reported in `state`.
fn reported(
    batch: &str,
    position: u32,
    state: OrchestratorDirectiveState,
) -> ReportedOrchestratorDirective {
    ReportedOrchestratorDirective {
        key: key(batch, position),
        state,
    }
}

/// A turn's metadata that records `record`.
fn turn(record: OrchestratorTurnRecord) -> SessionTurnMetadata {
    SessionTurnMetadata {
        harness_turn_report: None,
        instruction_conversation_id: None,
        model: "gpt-6.1-sol".to_string(),
        orchestrator: Some(record),
        provider_conversation_id: None,
        questions_json: String::new(),
        review_comment_resolutions: Vec::new(),
        usage: TurnUsage::default(),
    }
}

/// A batch `batch` of one pending and one refused directive.
fn batch(batch: &str, reported: Vec<ReportedOrchestratorDirective>) -> OrchestratorTurnRecord {
    OrchestratorTurnRecord {
        batch_id: batch.to_string(),
        directives: vec![
            NewOrchestratorDirective {
                detail: String::new(),
                directive: "{\"kind\":\"resume_graph\"}".to_string(),
                position: 0,
                state: OrchestratorDirectiveState::Pending,
            },
            NewOrchestratorDirective {
                detail: "it names a graph the status did not list".to_string(),
                directive: "{}".to_string(),
                position: 1,
                state: OrchestratorDirectiveState::Refused,
            },
        ],
        events: Vec::new(),
        reported,
    }
}

#[tokio::test]
async fn directives_are_recorded_with_their_turn_settle_once_and_are_reported_once()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::open_in_memory().await?;
    seed(&database).await?;
    approve_new_graph(&database, "first", "research").await?;
    let orchestration = database.session_orchestration();
    let pending = OrchestratorDirectiveState::Pending;
    let applied = OrchestratorDirectiveState::Applied;

    // Act
    database
        .sessions()
        .persist_session_turn_metadata("session", &turn(batch("one", Vec::new())))
        .await?;
    let recorded = orchestration
        .orchestrator_directives("session", pending)
        .await?;
    let unreported = orchestration
        .unreported_orchestrator_directives("session")
        .await?;
    let first = orchestration
        .settle_orchestrator_directive(&key("one", 0), pending, applied, "Resumed `graph-1`.")
        .await?;
    let again = orchestration
        .settle_orchestrator_directive(&key("one", 0), pending, applied, "again")
        .await?;
    database
        .sessions()
        .persist_session_turn_metadata(
            "session",
            &turn(OrchestratorTurnRecord {
                batch_id: "two".to_string(),
                directives: Vec::new(),
                events: Vec::new(),
                reported: vec![
                    reported("one", 0, OrchestratorDirectiveState::Applied),
                    reported("one", 1, OrchestratorDirectiveState::Refused),
                ],
            }),
        )
        .await?;
    let after_report = orchestration
        .unreported_orchestrator_directives("session")
        .await?;
    let settled_after_report = orchestration
        .settle_orchestrator_directive(
            &key("one", 0),
            applied,
            OrchestratorDirectiveState::Declined,
            "Kept running.",
        )
        .await?;
    database
        .sessions()
        .persist_session_turn_metadata(
            "session",
            &turn(OrchestratorTurnRecord {
                batch_id: "three".to_string(),
                directives: Vec::new(),
                events: Vec::new(),
                reported: vec![reported("one", 0, applied)],
            }),
        )
        .await?;
    let reported_again = orchestration
        .unreported_orchestrator_directives("session")
        .await?;

    // Assert
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].key, key("one", 0));
    assert_eq!(recorded[0].directive, "{\"kind\":\"resume_graph\"}");
    assert_eq!(
        unreported
            .iter()
            .map(|record| (record.key.position, record.state))
            .collect::<Vec<_>>(),
        [(1, OrchestratorDirectiveState::Refused)]
    );
    assert!(first);
    assert!(!again);
    assert_eq!(after_report, []);
    assert!(settled_after_report);
    assert_eq!(reported_again.len(), 1);
    assert_eq!(reported_again[0].detail, "Kept running.");

    Ok(())
}

#[tokio::test]
async fn pending_directives_a_restart_left_are_refused_and_never_applied_late()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::open_in_memory().await?;
    seed(&database).await?;
    approve_new_graph(&database, "first", "research").await?;
    database
        .sessions()
        .persist_session_turn_metadata("session", &turn(batch("one", Vec::new())))
        .await?;
    let orchestration = database.session_orchestration();
    let mut awaiting = batch("two", Vec::new());
    awaiting.directives.truncate(1);
    database
        .sessions()
        .persist_session_turn_metadata("session", &turn(awaiting))
        .await?;
    orchestration
        .settle_orchestrator_directive(
            &key("two", 0),
            OrchestratorDirectiveState::Pending,
            OrchestratorDirectiveState::AwaitingConfirmation,
            "asks",
        )
        .await?;

    // Act
    let refused = orchestration
        .refuse_unsettled_orchestrator_directives("the application restarted")
        .await?;
    let pending = orchestration
        .orchestrator_directives("session", OrchestratorDirectiveState::Pending)
        .await?;
    let refused_again = orchestration
        .refuse_unsettled_orchestrator_directives("again")
        .await?;
    let late = orchestration
        .settle_orchestrator_directive(
            &key("one", 0),
            OrchestratorDirectiveState::Pending,
            OrchestratorDirectiveState::Applied,
            "late",
        )
        .await?;
    let refusals = orchestration
        .orchestrator_directives("session", OrchestratorDirectiveState::Refused)
        .await?;

    // Assert
    assert_eq!(refused, 2);
    assert_eq!(refused_again, 0);
    assert_eq!(pending, []);
    assert!(!late);
    assert_eq!(refusals.len(), 3);
    assert_eq!(refusals[0].detail, "the application restarted");

    Ok(())
}

#[tokio::test]
async fn budget_extensions_spend_the_pool_once_or_change_nothing() -> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::open_in_memory().await?;
    seed(&database).await?;
    let graph = approve_new_graph(&database, "first", "research").await?;
    let budget_id = database
        .graphs()
        .budget_remaining(&graph.id)
        .await?
        .into_keys()
        .next()
        .ok_or("budget")?;
    let extension = |action_id: &str, calls: usize, revision: u64| ExtendGraphBudgetRequest {
        action_id: action_id.to_string(),
        additional_calls: calls,
        budget_id: budget_id.clone(),
        graph: GraphControlRequest {
            graph_id: graph.id.clone(),
            revision: std::num::NonZeroU64::new(revision).unwrap_or(graph.revision),
        },
    };
    let mut record = batch("one", Vec::new());
    for position in 1..=3 {
        record.directives.push(NewOrchestratorDirective {
            detail: String::new(),
            directive: "{}".to_string(),
            position,
            state: OrchestratorDirectiveState::Pending,
        });
    }
    record.directives.remove(1);
    database
        .sessions()
        .persist_session_turn_metadata("session", &turn(record))
        .await?;
    let orchestration = database.session_orchestration();
    let before = database.graphs().budget_remaining(&graph.id).await?;

    // Act
    let granted = orchestration
        .extend_graph_budget_from_pool(&key("one", 0), "session", &extension("a", 20, 1), "Added")
        .await?;
    let redelivered = orchestration
        .extend_graph_budget_from_pool(&key("one", 0), "session", &extension("a", 20, 1), "Added")
        .await?;
    let short = orchestration
        .extend_graph_budget_from_pool(&key("one", 1), "session", &extension("b", 181, 1), "Added")
        .await?;
    let stale = orchestration
        .extend_graph_budget_from_pool(&key("one", 2), "session", &extension("c", 5, 9), "Added")
        .await;
    let foreign = orchestration
        .extend_graph_budget_from_pool(&key("one", 3), "elsewhere", &extension("d", 5, 1), "Added")
        .await?;
    let after = database.graphs().budget_remaining(&graph.id).await?;
    let pool = orchestration
        .load_session_orchestration("session")
        .await?
        .ok_or("orchestration")?;
    let still_pending = orchestration
        .orchestrator_directives("session", OrchestratorDirectiveState::Pending)
        .await?;

    // Assert
    assert_eq!(granted, PoolGrant::Granted { left: 180 });
    assert_eq!(redelivered, PoolGrant::Settled);
    assert_eq!(short, PoolGrant::Short { left: 180 });
    assert!(stale.is_err());
    assert_eq!(foreign, PoolGrant::Settled);
    assert_eq!(after[&budget_id], before[&budget_id] + 20);
    assert_eq!(pool.provider_call_allotted_count, 20);
    assert_eq!(
        still_pending
            .iter()
            .map(|record| record.key.position)
            .collect::<Vec<_>>(),
        [1, 2, 3]
    );

    Ok(())
}

#[tokio::test]
async fn the_user_raises_the_pool_once_per_action() -> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::open_in_memory().await?;
    seed(&database).await?;
    approve_new_graph(&database, "first", "research").await?;
    let orchestration = database.session_orchestration();

    // Act
    let raised = orchestration
        .extend_session_call_pool("session", "raise", 50)
        .await?;
    let redelivered = orchestration
        .extend_session_call_pool("session", "raise", 50)
        .await?;
    let reused = orchestration
        .extend_session_call_pool("session", "raise", 10)
        .await;
    let zero = orchestration
        .extend_session_call_pool("session", "zero", 0)
        .await;
    let unorchestrated = orchestration
        .extend_session_call_pool("elsewhere", "other", 5)
        .await;
    let pool = orchestration
        .load_session_orchestration("session")
        .await?
        .ok_or("orchestration")?;

    // Assert
    assert!(raised);
    assert!(!redelivered);
    assert!(reused.is_err());
    assert!(zero.is_err());
    assert!(unorchestrated.is_err());
    assert_eq!(pool.provider_call_pool_limit, 250);

    Ok(())
}

#[tokio::test]
async fn a_directive_whose_stored_state_is_unknown_fails_the_read() -> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::open_in_memory().await?;
    seed(&database).await?;
    database
        .sessions()
        .persist_session_turn_metadata("session", &turn(batch("one", Vec::new())))
        .await?;
    sqlx::query("PRAGMA ignore_check_constraints = ON")
        .execute(database.pool())
        .await?;
    sqlx::query("UPDATE session_orchestration_directive SET state = 'lost'")
        .execute(database.pool())
        .await?;

    // Act
    let read = database
        .session_orchestration()
        .unreported_orchestrator_directives("session")
        .await;

    // Assert
    assert!(read.is_err());

    Ok(())
}

/// A pending batch `batch` of `count` directives.
fn pending(batch: &str, count: u32) -> OrchestratorTurnRecord {
    OrchestratorTurnRecord {
        batch_id: batch.to_string(),
        directives: (0..count)
            .map(|position| NewOrchestratorDirective {
                detail: String::new(),
                directive: "{}".to_string(),
                position,
                state: OrchestratorDirectiveState::Pending,
            })
            .collect(),
        events: Vec::new(),
        reported: Vec::new(),
    }
}

/// The proposal of a structural directive at `position` of batch `batch`:
/// one reader `inspect` in a new graph labeled `impl` when `candidate` is
/// `None`, else added to it, with `calls` for a new graph's budget.
fn publication(
    batch: &str,
    position: u32,
    candidate: Option<GraphProposalCandidate>,
    calls: usize,
) -> Result<GraphProposalState, Box<dyn Error>> {
    let node = GraphDirectiveNode {
        agent_id: "inspector".to_string(),
        depends_on: Vec::new(),
        id: format!("step-{batch}-{position}"),
        parent_id: None,
        shares_session_worktree: false,
        task: "Inspect the change.".to_string(),
        writes: false,
    };
    let nodes = BTreeMap::new();
    let target = match &candidate {
        Some(candidate) => DirectiveTarget::Expansion {
            handle: "graph-1",
            nodes: &nodes,
            revision: candidate.graph.revision.get(),
        },
        None => DirectiveTarget::NewGraph {
            label: Some("impl"),
        },
    };
    let proposal = directive_proposal(&[node], &BTreeSet::from(["inspector".to_string()]), target)
        .map_err(ag_session::DirectiveNodeRefusal::reason)?;

    Ok(DirectivePublication {
        agent: ag_session::test_support::codex_selection(),
        candidate,
        definitions: vec![ag_session::test_support::agent_definition("inspector")],
        id: format!("orchestrator:{batch}:{position}"),
        proposal,
        provider_calls: calls,
        request: "Inspect it.".to_string(),
        session_id: "session".into(),
    }
    .state()?
    .0)
}

/// What `calls` from the pool takes for the directive at `position` of
/// batch `batch`.
fn allotment(batch: &str, position: u32, calls: u64) -> PoolAllotment {
    PoolAllotment {
        calls,
        detail: format!("Published {batch}:{position}"),
        directive: key(batch, position),
    }
}

#[tokio::test]
async fn publishing_a_directive_starts_a_graph_and_spends_the_pool_once()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::open_in_memory().await?;
    seed(&database).await?;
    approve_new_graph(&database, "first", "research").await?;
    database
        .sessions()
        .persist_session_turn_metadata("session", &turn(pending("one", 1)))
        .await?;
    let state = publication("one", 0, None, 40)?;
    let proposals = database.graph_proposals();

    // Act
    let granted = proposals.publish(&state, &allotment("one", 0, 40)).await?;
    let redelivered = proposals.publish(&state, &allotment("one", 0, 40)).await?;

    // Assert
    assert_eq!(granted, PoolGrant::Granted { left: 160 });
    assert_eq!(redelivered, PoolGrant::Settled);
    let published = proposals
        .get("orchestrator:one:0", None)
        .await?
        .ok_or("published proposal")?;
    let approval = published.version.approval.ok_or("approval receipt")?;
    assert_eq!(approval.graph_id, "proposal:orchestrator:one:0:1");
    assert_eq!(approval.limits.provider_calls, 40);
    let budgets = database
        .graphs()
        .budget_remaining(&approval.graph_id)
        .await?;
    assert_eq!(budgets.values().copied().sum::<usize>(), 40);
    let pool = database
        .session_orchestration()
        .load_session_orchestration("session")
        .await?
        .ok_or("orchestration")?;
    assert_eq!(pool.provider_call_allotted_count, 40);
    let applied = database
        .session_orchestration()
        .orchestrator_directives("session", OrchestratorDirectiveState::Applied)
        .await?;
    assert_eq!(applied.len(), 1);
    assert_eq!(applied[0].detail, "Published one:0");

    Ok(())
}

#[tokio::test]
async fn a_publication_that_cannot_complete_changes_nothing() -> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::open_in_memory().await?;
    seed(&database).await?;
    approve_new_graph(&database, "first", "research").await?;
    database
        .sessions()
        .persist_session_turn_metadata("session", &turn(pending("one", 4)))
        .await?;
    let proposals = database.graph_proposals();
    let mut mismatched = publication("one", 1, None, 40)?;
    mismatched.limits.provider_calls = 41;
    let mut approved = publication("one", 2, None, 40)?;
    approved.version.approval = Some(GraphProposalApproval {
        graph_id: "graph".into(),
        limits: approved.limits.clone(),
        version: 1,
    });
    let mut foreign = publication("one", 3, None, 40)?;
    foreign.input.session_id = "elsewhere".into();
    let mut clarifying = publication("one", 1, None, 40)?;
    if let GraphProposalVersionOutcome::Generated { response, .. } = &mut clarifying.version.outcome
    {
        response.outcome = ag_protocol::GraphProposalOutcome::Clarification {
            questions: vec![ag_protocol::QuestionItem::new("Which cache?")],
        };
    }

    // Act
    let short = proposals
        .publish(
            &publication("one", 0, None, 201)?,
            &allotment("one", 0, 201),
        )
        .await?;
    let mismatch = proposals
        .publish(&mismatched, &allotment("one", 1, 41))
        .await;
    // The pool allots exactly the new graph's budget.
    let unbound = proposals
        .publish(&publication("one", 1, None, 40)?, &allotment("one", 1, 201))
        .await;
    let invalid = proposals.publish(&approved, &allotment("one", 2, 40)).await;
    // A clarification is no graph to approve.
    let unresolved = proposals
        .publish(&clarifying, &allotment("one", 1, 40))
        .await;
    let elsewhere = proposals
        .publish(&foreign, &allotment("one", 3, 40))
        .await?;

    // Assert
    assert_eq!(short, PoolGrant::Short { left: 200 });
    assert!(mismatch.is_err());
    assert!(unbound.is_err());
    assert!(invalid.is_err());
    assert!(unresolved.is_err());
    assert_eq!(elsewhere, PoolGrant::Settled);
    for position in 0..2 {
        assert!(
            proposals
                .get(&format!("orchestrator:one:{position}"), None)
                .await?
                .is_none()
        );
    }
    let pool = database
        .session_orchestration()
        .load_session_orchestration("session")
        .await?
        .ok_or("orchestration")?;
    assert_eq!(pool.provider_call_allotted_count, 0);
    let still_pending = database
        .session_orchestration()
        .orchestrator_directives("session", OrchestratorDirectiveState::Pending)
        .await?;
    assert_eq!(still_pending.len(), 4);

    Ok(())
}

#[tokio::test]
async fn a_published_expansion_needs_the_exact_shown_revision_of_a_graph_not_canceled()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::open_in_memory().await?;
    seed(&database).await?;
    let graph = approve_new_graph(&database, "first", "research").await?;
    let canceled = approve_new_graph(&database, "second", "other").await?;
    database
        .graphs()
        .cancel(&GraphControlRequest {
            graph_id: canceled.id.clone(),
            revision: canceled.revision,
        })
        .await?;
    database
        .sessions()
        .persist_session_turn_metadata("session", &turn(pending("one", 3)))
        .await?;
    let candidate = |graph: &ExecutionGraph| GraphProposalCandidate {
        graph: graph.clone(),
        label: Some("research".into()),
        ordinal: Some(1),
        shares_label: false,
        status: ExecutionGraphStatus::Running,
    };
    let mut canceled_candidate = candidate(&canceled);
    canceled_candidate.label = Some("other".into());
    let proposals = database.graph_proposals();
    let expansion = publication("one", 0, Some(candidate(&graph)), 48)?;
    let stale = publication("one", 1, Some(candidate(&graph)), 48)?;
    let of_canceled = publication("one", 2, Some(canceled_candidate), 48)?;

    // Act
    let granted = proposals
        .publish(&expansion, &allotment("one", 0, 0))
        .await?;
    let moved_on = proposals.publish(&stale, &allotment("one", 1, 0)).await;
    let refused = proposals
        .publish(&of_canceled, &allotment("one", 2, 0))
        .await;

    // Assert
    assert_eq!(granted, PoolGrant::Granted { left: 200 });
    assert!(moved_on.is_err());
    assert!(refused.is_err());
    let expanded = database
        .graphs()
        .load_graph(&graph.id, None)
        .await?
        .ok_or("graph")?;
    assert_eq!(expanded.revision.get(), 2);
    assert_eq!(
        expanded.nodes.last().map(|node| node.id.as_str()),
        Some("step-one-0")
    );

    Ok(())
}

#[tokio::test]
async fn a_publication_waits_for_the_users_own_pending_proposal_and_never_hides_it()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::open_in_memory().await?;
    seed(&database).await?;
    approve_new_graph(&database, "first", "research").await?;
    database
        .sessions()
        .persist_session_turn_metadata("session", &turn(pending("one", 2)))
        .await?;
    let proposals = database.graph_proposals();
    let users = ag_session::test_support::graph_proposal_state("users", "session");
    proposals.create(&users).await?;

    // Act
    let waiting = proposals
        .publish(&publication("one", 0, None, 40)?, &allotment("one", 0, 40))
        .await;
    proposals.cancel("users", 1).await?;
    let published = proposals
        .publish(&publication("one", 1, None, 40)?, &allotment("one", 1, 40))
        .await?;
    let latest = proposals.latest("session").await?.ok_or("latest")?;

    // Assert
    assert!(waiting.err().is_some_and(|error| {
        error
            .to_string()
            .contains("a proposal of the user's awaits")
    }));
    assert_eq!(published, PoolGrant::Granted { left: 160 });
    // The orchestrator's approved proposal never becomes the latest one the
    // user's surfaces read.
    assert_eq!(latest.input.id, "users");
    assert_eq!(
        database
            .session_orchestration()
            .orchestrator_directives("session", OrchestratorDirectiveState::Applied)
            .await?
            .len(),
        1
    );

    Ok(())
}

/// A settlement of `kind` of node `node` of the graph `first` launched, in
/// execution `execution`, announced with a notice when `notice`.
fn settled(
    kind: OrchestrationEventKind,
    node: &str,
    execution: &str,
    notice: bool,
) -> NewOrchestrationEvent {
    NewOrchestrationEvent {
        excerpt: format!("{node} {}", kind.as_str()),
        execution: execution.to_string(),
        graph_id: "proposal:first:1".to_string(),
        kind,
        node_id: node.to_string(),
        notice: notice.then(|| format!("{node} settled")),
    }
}

/// Claims an execution of node `inspect` of the graph `first` launched.
async fn claim_inspect(database: &Database) -> Result<(), Box<dyn Error>> {
    database
        .graph_dispatch()
        .claim(
            "proposal:first:1",
            std::num::NonZeroU64::MIN,
            "inspect",
            &uuid::Uuid::new_v4().to_string(),
            &ag_worker::GraphEnvLocation::Folder("workspace".into()),
        )
        .await?;

    Ok(())
}

#[tokio::test]
async fn settlements_are_recorded_once_and_claimed_by_the_turn_that_showed_them()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::open_in_memory().await?;
    seed(&database).await?;
    let orchestration = database.session_orchestration();
    let events = [
        settled(OrchestrationEventKind::NodeSucceeded, "inspect", "a1", true),
        settled(OrchestrationEventKind::NodeFailed, "inspect", "u1", true),
        settled(OrchestrationEventKind::GraphSettled, "", "revision:1", true),
        settled(OrchestrationEventKind::NodeAsked, "inspect", "d1", false),
        // A node without an execution settled nothing.
        settled(OrchestrationEventKind::NodeSucceeded, "ghost", "g1", true),
    ];
    let before = orchestration
        .record_orchestration_events("session", &events)
        .await?;
    approve_new_graph(&database, "first", "research").await?;
    claim_inspect(&database).await?;

    // Act
    let first = orchestration
        .record_orchestration_events("session", &events)
        .await?;
    let repeated = orchestration
        .record_orchestration_events(
            "session",
            &[
                settled(OrchestrationEventKind::NodeSucceeded, "inspect", "a1", true),
                settled(
                    OrchestrationEventKind::NodeSucceeded,
                    "inspect",
                    "a2",
                    false,
                ),
            ],
        )
        .await?;
    let (shown, total) = orchestration
        .unclaimed_orchestration_events("session", 2)
        .await?;
    let mut claiming = pending("turn", 0);
    claiming.events = shown.iter().map(|event| event.id).collect();
    database
        .sessions()
        .persist_session_turn_metadata("session", &turn(claiming))
        .await?;
    let mut late = pending("late", 0);
    late.events = shown.iter().map(|event| event.id).collect();
    database
        .sessions()
        .persist_session_turn_metadata("session", &turn(late))
        .await?;
    let (left, left_total) = orchestration
        .unclaimed_orchestration_events("session", 16)
        .await?;

    // Assert
    // A session that does not orchestrate its graphs records nothing.
    assert_eq!(before, 0);
    assert_eq!(first, 4);
    assert_eq!(repeated, 1);
    assert_eq!(total, 5);
    assert_eq!(
        shown
            .iter()
            .map(|event| (event.kind, event.excerpt.as_str()))
            .collect::<Vec<_>>(),
        [
            (
                OrchestrationEventKind::NodeSucceeded,
                "inspect node_succeeded"
            ),
            (OrchestrationEventKind::NodeFailed, "inspect node_failed"),
        ]
    );
    assert_eq!(left_total, 3);
    assert_eq!(
        left.iter().map(|event| event.kind).collect::<Vec<_>>(),
        [
            OrchestrationEventKind::GraphSettled,
            OrchestrationEventKind::NodeAsked,
            OrchestrationEventKind::NodeSucceeded
        ]
    );
    assert!(OrchestrationEventKind::parse("other").is_err());

    Ok(())
}

/// The transcript notices of `session` that hold `text`.
async fn notices(database: &Database, text: &str) -> Result<i64, Box<dyn Error>> {
    let count = sqlx::query_scalar(
        "SELECT COUNT(*) FROM session_message WHERE session_id = 'session' AND kind = \
         'workflow_notice' AND instr(content, ?) > 0",
    )
    .bind(text)
    .fetch_one(database.pool())
    .await?;

    Ok(count)
}

#[tokio::test]
async fn each_notice_is_announced_once_with_its_transcript_message() -> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::open_in_memory().await?;
    seed(&database).await?;
    approve_new_graph(&database, "first", "research").await?;
    claim_inspect(&database).await?;
    let orchestration = database.session_orchestration();
    let events = [
        settled(OrchestrationEventKind::NodeSucceeded, "inspect", "a1", true),
        settled(OrchestrationEventKind::NodeAsked, "inspect", "a1", false),
        settled(OrchestrationEventKind::GraphSettled, "", "revision:1", true),
    ];
    let new = orchestration
        .recordable_orchestration_events("session", &events)
        .await?;
    orchestration
        .record_orchestration_events("session", &events)
        .await?;
    let recorded = orchestration
        .recordable_orchestration_events("session", &events)
        .await?;

    // Act
    let unannounced = orchestration
        .unannounced_orchestration_events("session")
        .await?;
    let (first, graph) = (unannounced[0].0, unannounced[1].0);
    let announced = orchestration
        .announce_orchestration_event("session", first, "inspect settled")
        .await?;
    // Another process that read the same event announces nothing.
    let again = orchestration
        .announce_orchestration_event("session", first, "inspect settled")
        .await?;
    sqlx::query(
        "CREATE TRIGGER refuse_notice BEFORE INSERT ON session_message BEGIN SELECT RAISE(ABORT, \
         'refused'); END",
    )
    .execute(database.pool())
    .await?;
    let refused = orchestration
        .announce_orchestration_event("session", graph, "research completed")
        .await;
    let after_refusal = orchestration
        .unannounced_orchestration_events("session")
        .await?;
    sqlx::query("DROP TRIGGER refuse_notice")
        .execute(database.pool())
        .await?;
    let retried = orchestration
        .announce_orchestration_event("session", graph, "research completed")
        .await?;
    let after_all = orchestration
        .unannounced_orchestration_events("session")
        .await?;

    // Assert
    assert_eq!(new, [true, true, true]);
    assert_eq!(recorded, [false, false, false]);
    assert_eq!(
        unannounced
            .iter()
            .map(|(_, notice)| notice.as_str())
            .collect::<Vec<_>>(),
        ["inspect settled", " settled"]
    );
    assert!(announced);
    assert!(!again);
    assert_eq!(notices(&database, "inspect settled").await?, 1);
    // A notice that could not be written leaves its event unannounced.
    assert!(refused.is_err());
    assert_eq!(after_refusal.len(), 1);
    assert!(retried);
    assert_eq!(notices(&database, "research completed").await?, 1);
    assert_eq!(after_all, []);

    Ok(())
}

#[tokio::test]
async fn executions_from_before_a_session_orchestrated_record_nothing() -> Result<(), Box<dyn Error>>
{
    // Arrange: the graph ran before its session's first approval.
    let database = Database::open_in_memory().await?;
    seed(&database).await?;
    approve_new_graph(&database, "first", "research").await?;
    claim_inspect(&database).await?;
    sqlx::query(
        "UPDATE execution_graph_execution SET created_at = (SELECT enabled_at - 1 FROM \
         session_orchestration WHERE session_id = 'session')",
    )
    .execute(database.pool())
    .await?;
    let orchestration = database.session_orchestration();
    let events = [
        settled(OrchestrationEventKind::NodeFailed, "inspect", "a1", true),
        settled(OrchestrationEventKind::GraphSettled, "", "revision:1", true),
    ];

    // Act
    let recordable = orchestration
        .recordable_orchestration_events("session", &events)
        .await?;
    let recorded = orchestration
        .record_orchestration_events("session", &events)
        .await?;

    // Assert
    assert_eq!(recordable, [false, false]);
    assert_eq!(recorded, 0);

    Ok(())
}

#[tokio::test]
async fn an_event_of_an_unknown_kind_is_left_unclaimed_without_hiding_the_others()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::open_in_memory().await?;
    seed(&database).await?;
    sqlx::query("PRAGMA ignore_check_constraints = ON")
        .execute(database.pool())
        .await?;
    sqlx::query(
        "INSERT INTO session_orchestration_event (session_id, kind, graph_id, execution, \
         created_at) VALUES ('session', 'node_vanished', 'graph', 'x', 1), ('session', \
         'node_failed', 'graph', 'y', 1)",
    )
    .execute(database.pool())
    .await?;

    // Act
    let (events, total) = database
        .session_orchestration()
        .unclaimed_orchestration_events("session", 16)
        .await?;

    // Assert
    assert_eq!(
        events.iter().map(|event| event.kind).collect::<Vec<_>>(),
        [OrchestrationEventKind::NodeFailed]
    );
    assert_eq!(total, 1);

    Ok(())
}

/// Records settled events of `session`, one per execution in `executions`.
async fn settle_each(database: &Database, executions: &[&str]) -> Result<(), Box<dyn Error>> {
    for execution in executions {
        sqlx::query(
            "INSERT INTO session_orchestration_event (session_id, kind, graph_id, execution, \
             is_announced, created_at) VALUES ('session', 'node_failed', 'graph', ?, 1, \
             unixepoch())",
        )
        .bind(execution)
        .execute(database.pool())
        .await?;
    }

    Ok(())
}

/// The automatic turns `session` counts in its row, and the calls it
/// allotted.
async fn counted(database: &Database) -> Result<(u64, u64), Box<dyn Error>> {
    let orchestration = orchestration_of(database).await?;

    Ok((
        orchestration.automatic_turn_count,
        orchestration.provider_call_allotted_count,
    ))
}

/// The orchestration state of `session`.
async fn orchestration_of(database: &Database) -> Result<SessionOrchestration, Box<dyn Error>> {
    Ok(database
        .session_orchestration()
        .load_session_orchestration("session")
        .await?
        .ok_or("orchestrated")?)
}

/// Claims the automatic turn `batch` of `session`.
async fn claim(database: &Database, batch: &str) -> Result<AutomaticTurnClaim, Box<dyn Error>> {
    Ok(database
        .session_orchestration()
        .claim_automatic_turn("session", batch)
        .await?)
}

/// The identities of the events the claim `claimed` holds.
fn held(claimed: &AutomaticTurnClaim) -> Result<Vec<i64>, Box<dyn Error>> {
    let AutomaticTurnClaim::Claimed { events, .. } = claimed else {
        return Err("the automatic turn is claimed".into());
    };

    Ok(events.iter().map(|event| event.id).collect())
}

/// Persists the turn `record` of `session`.
async fn persist(
    database: &Database,
    record: OrchestratorTurnRecord,
) -> Result<(), Box<dyn Error>> {
    database
        .sessions()
        .persist_session_turn_metadata("session", &turn(record))
        .await?;

    Ok(())
}

/// The record of a turn of `batch` that shows `events` and sends `count`
/// directives to apply.
fn showing(batch: &str, count: u32, events: Vec<i64>) -> OrchestratorTurnRecord {
    OrchestratorTurnRecord {
        events,
        ..pending(batch, count)
    }
}

/// The identities of the events the user's next brief of `session` shows.
async fn shown_to_user(database: &Database) -> Result<Vec<i64>, Box<dyn Error>> {
    Ok(database
        .session_orchestration()
        .unclaimed_orchestration_events("session", 32)
        .await?
        .0
        .iter()
        .map(|event| event.id)
        .collect())
}

/// An orchestrated `session` with settlements at `executions`.
async fn orchestrated_with(executions: &[&str]) -> Result<Database, Box<dyn Error>> {
    let database = Database::open_in_memory().await?;
    seed(&database).await?;
    approve_new_graph(&database, "first", "research").await?;
    settle_each(&database, executions).await?;

    Ok(database)
}

#[tokio::test]
async fn an_automatic_turn_holds_its_events_from_the_claim() -> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::open_in_memory().await?;
    seed(&database).await?;
    let before_orchestration = claim(&database, "early").await?;
    approve_new_graph(&database, "first", "research").await?;
    let orchestration = database.session_orchestration();
    let before_events = orchestration.awaits_automatic_turn("session").await?;
    settle_each(&database, &["x1", "x2"]).await?;

    // Act
    let awaits = orchestration.awaits_automatic_turn("session").await?;
    let first = claim(&database, "auto-1").await?;
    let awaits_while_queued = orchestration.awaits_automatic_turn("session").await?;
    let while_queued = claim(&database, "auto-2").await?;
    let held_events = orchestration
        .automatic_turn_events("session", "auto-1")
        .await?;

    // Assert
    assert_eq!(before_orchestration, AutomaticTurnClaim::Nothing);
    assert_eq!(
        (before_events, awaits, awaits_while_queued),
        (false, true, false)
    );
    let AutomaticTurnClaim::Claimed { events, ordinal } = first else {
        return Err("the first automatic turn is claimed".into());
    };
    assert_eq!(ordinal, 1);
    assert_eq!(events.len(), 2);
    assert_eq!(held_events, events);
    assert_eq!(while_queued, AutomaticTurnClaim::Nothing);
    assert_eq!(shown_to_user(&database).await?, Vec::<i64>::new());
    assert_eq!(
        counted(&database).await?,
        (1, SessionOrchestration::AUTOMATIC_TURN_CALLS)
    );

    Ok(())
}

#[tokio::test]
async fn an_automatic_turn_that_sends_nothing_to_apply_stops_counting_and_keeps_its_calls()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let database = orchestrated_with(&["x1", "x2"]).await?;
    let claimed = claim(&database, "auto-1").await?;

    // Act
    persist(&database, showing("auto-1", 0, held(&claimed)?)).await?;

    // Assert
    // Its calls stay allotted: the pool never takes calls back.
    assert_eq!(
        counted(&database).await?,
        (0, SessionOrchestration::AUTOMATIC_TURN_CALLS)
    );
    assert_eq!(
        database
            .session_orchestration()
            .automatic_turn_events("session", "auto-1")
            .await?,
        []
    );
    assert_eq!(shown_to_user(&database).await?, Vec::<i64>::new());

    Ok(())
}

#[tokio::test]
async fn a_finished_automatic_turn_gives_back_the_events_its_record_does_not_list()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let database = orchestrated_with(&["x1", "x2"]).await?;
    let claimed = claim(&database, "auto-1").await?;
    let held_ids = held(&claimed)?;

    // Act: its brief showed only the first.
    persist(&database, showing("auto-1", 0, held_ids[..1].to_vec())).await?;

    // Assert
    assert_eq!(shown_to_user(&database).await?, held_ids[1..].to_vec());
    assert!(
        database
            .session_orchestration()
            .awaits_automatic_turn("session")
            .await?
    );

    Ok(())
}

#[tokio::test]
async fn an_automatic_turn_holds_no_more_events_than_a_brief_lists() -> Result<(), Box<dyn Error>> {
    // Arrange: one settlement more than a brief lists.
    let executions = (0..=SessionOrchestration::AUTOMATIC_TURN_EVENTS)
        .map(|index| format!("x{index}"))
        .collect::<Vec<_>>();
    let database =
        orchestrated_with(&executions.iter().map(String::as_str).collect::<Vec<_>>()).await?;

    let oldest = shown_to_user(&database).await?[0];

    // Act
    let claimed = claim(&database, "auto-1").await?;
    let held_events = held(&claimed)?;
    persist(&database, showing("auto-1", 0, held_events.clone())).await?;

    // Assert: the newest, oldest first; the oldest one stays for the user.
    assert_eq!(
        held_events.len(),
        usize::try_from(SessionOrchestration::AUTOMATIC_TURN_EVENTS)?
    );
    assert!(held_events.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(!held_events.contains(&oldest));
    assert_eq!(shown_to_user(&database).await?, [oldest]);

    Ok(())
}

#[tokio::test]
async fn a_reset_before_a_quiet_turn_persists_leaves_the_count_at_zero()
-> Result<(), Box<dyn Error>> {
    // Arrange: the user wrote while the automatic turn ran.
    let database = orchestrated_with(&["x1"]).await?;
    let claimed = claim(&database, "auto-1").await?;
    database
        .session_orchestration()
        .reset_automatic_turns("session")
        .await?;

    // Act
    persist(&database, showing("auto-1", 0, held(&claimed)?)).await?;

    // Assert
    assert_eq!(counted(&database).await?.0, 0);

    Ok(())
}

#[tokio::test]
async fn a_user_turn_leaves_an_event_a_queued_automatic_turn_holds() -> Result<(), Box<dyn Error>> {
    // Arrange
    let database = orchestrated_with(&["x1"]).await?;
    let claimed = claim(&database, "auto-1").await?;

    // Act: a user turn's record names the held event.
    persist(&database, showing("user", 0, held(&claimed)?)).await?;

    // Assert
    assert_eq!(
        database
            .session_orchestration()
            .automatic_turn_events("session", "auto-1")
            .await?
            .iter()
            .map(|event| event.id)
            .collect::<Vec<_>>(),
        held(&claimed)?
    );

    Ok(())
}

#[tokio::test]
async fn automatic_turns_stop_at_their_cap_say_so_once_and_restart_when_the_user_writes()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let database = orchestrated_with(&[]).await?;
    let orchestration = database.session_orchestration();
    for turn in 1..=SessionOrchestration::AUTOMATIC_TURN_CAP {
        let batch = format!("auto-{turn}");
        settle_each(&database, &[batch.as_str()]).await?;
        let claimed = claim(&database, &batch).await?;
        // A turn that sends a directive to apply keeps counting.
        persist(&database, showing(&batch, 1, held(&claimed)?)).await?;
    }
    settle_each(&database, &["late"]).await?;

    // Act
    let capped = claim(&database, "over").await?;
    let again = claim(&database, "over-again").await?;
    let announced = orchestration_of(&database).await?;
    orchestration.reset_automatic_turns("session").await?;
    let after_reset = orchestration_of(&database).await?;
    let fresh = claim(&database, "fresh").await?;

    // Assert
    assert_eq!(capped, AutomaticTurnClaim::CapReached { announce: true });
    assert_eq!(again, AutomaticTurnClaim::CapReached { announce: false });
    assert!(announced.is_automatic_turn_stop_announced);
    assert!(!after_reset.is_automatic_turn_stop_announced);
    assert_eq!(after_reset.automatic_turn_count, 0);
    assert!(matches!(
        fresh,
        AutomaticTurnClaim::Claimed { ordinal: 1, .. }
    ));

    Ok(())
}

#[tokio::test]
async fn a_stop_announced_once_is_announced_again_once_automatic_turns_resumed()
-> Result<(), Box<dyn Error>> {
    // Arrange: the pool has 2 calls left.
    let database = orchestrated_with(&["x0"]).await?;
    sqlx::query(
        "UPDATE session_orchestration SET provider_call_pool_limit = provider_call_allotted_count \
         + 2",
    )
    .execute(database.pool())
    .await?;
    let short = claim(&database, "short").await?;
    database
        .session_orchestration()
        .extend_session_call_pool("session", "raise", 100)
        .await?;

    // Act: turns resume and reach the cap.
    let mut resumed = Vec::new();
    for turn in 1..=SessionOrchestration::AUTOMATIC_TURN_CAP {
        let batch = format!("auto-{turn}");
        let claimed = claim(&database, &batch).await?;
        resumed.push(matches!(claimed, AutomaticTurnClaim::Claimed { .. }));
        persist(&database, showing(&batch, 1, held(&claimed)?)).await?;
        settle_each(&database, &[batch.as_str()]).await?;
    }
    let capped = claim(&database, "over").await?;

    // Assert
    assert_eq!(
        short,
        AutomaticTurnClaim::PoolExhausted {
            announce: true,
            left: 2
        }
    );
    assert_eq!(resumed, [true, true, true]);
    assert_eq!(capped, AutomaticTurnClaim::CapReached { announce: true });

    Ok(())
}

#[tokio::test]
async fn an_automatic_turn_needs_its_calls_in_the_pool() -> Result<(), Box<dyn Error>> {
    // Arrange
    let database = orchestrated_with(&["x1"]).await?;
    sqlx::query(
        "UPDATE session_orchestration SET provider_call_pool_limit = provider_call_allotted_count \
         + 2",
    )
    .execute(database.pool())
    .await?;

    // Act
    let short = claim(&database, "short").await?;
    let again = claim(&database, "short-again").await?;

    // Assert
    assert_eq!(
        short,
        AutomaticTurnClaim::PoolExhausted {
            announce: true,
            left: 2
        }
    );
    assert_eq!(
        again,
        AutomaticTurnClaim::PoolExhausted {
            announce: false,
            left: 2
        }
    );

    Ok(())
}

#[tokio::test]
async fn a_session_with_automatic_turns_off_awaits_and_claims_none() -> Result<(), Box<dyn Error>> {
    // Arrange
    let database = orchestrated_with(&["x1"]).await?;
    sqlx::query("UPDATE session_orchestration SET is_automatic_turn_enabled = 0")
        .execute(database.pool())
        .await?;

    // Act
    let awaits = database
        .session_orchestration()
        .awaits_automatic_turn("session")
        .await?;
    let off = claim(&database, "off").await?;

    // Assert
    assert!(!awaits);
    assert_eq!(off, AutomaticTurnClaim::Nothing);

    Ok(())
}

#[tokio::test]
async fn automatic_turns_that_change_nothing_never_reach_the_cap() -> Result<(), Box<dyn Error>> {
    // Arrange
    let database = orchestrated_with(&[]).await?;
    let mut claims = Vec::new();
    for turn in 1..=SessionOrchestration::AUTOMATIC_TURN_CAP {
        let batch = format!("quiet-{turn}");
        settle_each(&database, &[batch.as_str()]).await?;
        let claimed = claim(&database, &batch).await?;
        claims.push(matches!(
            claimed,
            AutomaticTurnClaim::Claimed { ordinal: 1, .. }
        ));
        persist(&database, showing(&batch, 0, held(&claimed)?)).await?;
    }
    settle_each(&database, &["fourth"]).await?;

    // Act
    let fourth = claim(&database, "fourth").await?;

    // Assert
    assert_eq!(claims, [true, true, true]);
    assert!(matches!(
        fourth,
        AutomaticTurnClaim::Claimed { ordinal: 1, .. }
    ));
    assert_eq!(held(&fourth)?.len(), 1);
    assert_eq!(
        counted(&database).await?.1,
        4 * SessionOrchestration::AUTOMATIC_TURN_CALLS
    );
    assert!(
        !orchestration_of(&database)
            .await?
            .is_automatic_turn_stop_announced
    );

    Ok(())
}

#[tokio::test]
async fn a_released_automatic_turn_leaves_its_events_to_the_next_user_turn_only()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::open_in_memory().await?;
    seed(&database).await?;
    approve_new_graph(&database, "first", "research").await?;
    settle_each(&database, &["x1"]).await?;
    let orchestration = database.session_orchestration();
    claim(&database, "auto-1").await?;

    // Act
    let released = orchestration
        .release_automatic_turn("session", "auto-1", AutomaticTurnRelease::Abandoned)
        .await?;
    let again = orchestration
        .release_automatic_turn("session", "auto-1", AutomaticTurnRelease::Abandoned)
        .await?;
    let retriggered = claim(&database, "auto-2").await?;
    let (shown, total) = orchestration
        .unclaimed_orchestration_events("session", 16)
        .await?;
    let mut user = pending("user", 0);
    user.events = shown.iter().map(|event| event.id).collect();
    persist(&database, user).await?;
    let (left, _) = orchestration
        .unclaimed_orchestration_events("session", 16)
        .await?;
    // A restart releases what it left queued.
    settle_each(&database, &["x2"]).await?;
    claim(&database, "auto-3").await?;
    let restarted = orchestration.release_unfinished_automatic_turns().await?;
    let nothing_left = orchestration.release_unfinished_automatic_turns().await?;

    // Assert
    assert!(released);
    assert!(!again);
    assert_eq!(retriggered, AutomaticTurnClaim::Nothing);
    assert_eq!((shown.len(), total), (1, 1));
    assert_eq!(left, []);
    assert_eq!((restarted, nothing_left), (1, 0));
    assert_eq!(counted(&database).await?.0, 0);

    Ok(())
}

#[tokio::test]
async fn a_turn_whose_directives_were_all_refused_stops_counting_and_one_that_applied_keeps_it()
-> Result<(), Box<dyn Error>> {
    // Arrange: two finished automatic turns, each with a directive to apply.
    let database = Database::open_in_memory().await?;
    seed(&database).await?;
    approve_new_graph(&database, "first", "research").await?;
    let orchestration = database.session_orchestration();
    for (batch, applied) in [("refused", false), ("applied", true)] {
        settle_each(&database, &[batch]).await?;
        claim(&database, batch).await?;
        persist(&database, pending(batch, 1)).await?;
        orchestration
            .settle_orchestrator_directive(
                &key(batch, 0),
                OrchestratorDirectiveState::Pending,
                if applied {
                    OrchestratorDirectiveState::Applied
                } else {
                    OrchestratorDirectiveState::Refused
                },
                "settled",
            )
            .await?;
    }

    // Act
    let refused = orchestration
        .settle_automatic_turn("session", "refused")
        .await?;
    let applied = orchestration
        .settle_automatic_turn("session", "applied")
        .await?;
    let again = orchestration
        .settle_automatic_turn("session", "refused")
        .await?;

    // Assert
    assert!(refused);
    assert!(!applied);
    assert!(!again);
    assert_eq!(
        counted(&database).await?,
        (1, 2 * SessionOrchestration::AUTOMATIC_TURN_CALLS)
    );

    Ok(())
}

#[tokio::test]
async fn a_failed_automatic_turn_stays_counted_and_an_abandoned_one_does_not()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let database = orchestrated_with(&["x1"]).await?;
    let orchestration = database.session_orchestration();
    claim(&database, "failed").await?;

    // Act
    orchestration
        .release_automatic_turn("session", "failed", AutomaticTurnRelease::Failed)
        .await?;
    let after_failure = counted(&database).await?.0;
    settle_each(&database, &["x2"]).await?;
    claim(&database, "stopped").await?;
    orchestration
        .release_automatic_turn("session", "stopped", AutomaticTurnRelease::Abandoned)
        .await?;
    let after_stop = counted(&database).await?.0;

    // Assert: both hand their events to the user's next brief.
    assert_eq!(after_failure, 1);
    assert_eq!(after_stop, 1);
    assert_eq!(shown_to_user(&database).await?.len(), 2);

    Ok(())
}

#[tokio::test]
async fn a_turn_counted_before_a_reset_gives_nothing_back_to_the_new_row()
-> Result<(), Box<dyn Error>> {
    // Arrange: the user writes while T1 runs, and T2 starts before T1's
    // directive is applied.
    let database = orchestrated_with(&["x1"]).await?;
    let orchestration = database.session_orchestration();
    let first = claim(&database, "t1").await?;
    orchestration.reset_automatic_turns("session").await?;
    persist(&database, showing("t1", 1, held(&first)?)).await?;
    settle_each(&database, &["x2"]).await?;
    claim(&database, "t2").await?;

    // Act: T1's directive is refused when applied.
    orchestration
        .settle_orchestrator_directive(
            &key("t1", 0),
            OrchestratorDirectiveState::Pending,
            OrchestratorDirectiveState::Refused,
            "refused",
        )
        .await?;
    let gave_back = orchestration.settle_automatic_turn("session", "t1").await?;

    // Assert
    assert!(!gave_back);
    assert_eq!(counted(&database).await?.0, 1);

    Ok(())
}

#[tokio::test]
async fn a_turn_released_after_a_reset_leaves_the_count_at_zero() -> Result<(), Box<dyn Error>> {
    // Arrange
    let database = orchestrated_with(&["x1"]).await?;
    let orchestration = database.session_orchestration();
    claim(&database, "auto-1").await?;
    orchestration.reset_automatic_turns("session").await?;

    // Act
    let released = orchestration
        .release_automatic_turn("session", "auto-1", AutomaticTurnRelease::Abandoned)
        .await?;

    // Assert
    assert!(released);
    assert_eq!(counted(&database).await?.0, 0);

    Ok(())
}

#[tokio::test]
async fn a_claim_takes_only_fresh_events_beside_released_ones() -> Result<(), Box<dyn Error>> {
    // Arrange
    let database = orchestrated_with(&["x1"]).await?;
    let orchestration = database.session_orchestration();
    let released = claim(&database, "auto-1").await?;
    orchestration
        .release_automatic_turn("session", "auto-1", AutomaticTurnRelease::Abandoned)
        .await?;
    settle_each(&database, &["x2"]).await?;

    // Act
    let fresh = claim(&database, "auto-2").await?;

    // Assert
    let released_ids = held(&released)?;
    let fresh_ids = held(&fresh)?;
    assert_eq!(fresh_ids.len(), 1);
    assert!(!fresh_ids.contains(&released_ids[0]));

    Ok(())
}

#[tokio::test]
async fn a_confirmed_directive_keeps_its_automatic_turn_counted() -> Result<(), Box<dyn Error>> {
    // Arrange
    let database = orchestrated_with(&["x1"]).await?;
    let orchestration = database.session_orchestration();
    claim(&database, "auto-1").await?;
    persist(&database, showing("auto-1", 1, Vec::new())).await?;
    for (from, to) in [
        (
            OrchestratorDirectiveState::Pending,
            OrchestratorDirectiveState::AwaitingConfirmation,
        ),
        (
            OrchestratorDirectiveState::AwaitingConfirmation,
            OrchestratorDirectiveState::Confirmed,
        ),
    ] {
        orchestration
            .settle_orchestrator_directive(&key("auto-1", 0), from, to, "confirmed")
            .await?;
    }

    // Act
    let gave_back = orchestration
        .settle_automatic_turn("session", "auto-1")
        .await?;

    // Assert
    assert!(!gave_back);
    assert_eq!(counted(&database).await?.0, 1);

    Ok(())
}

#[tokio::test]
async fn a_queued_automatic_turn_is_not_settled() -> Result<(), Box<dyn Error>> {
    // Arrange
    let database = orchestrated_with(&["x1"]).await?;
    claim(&database, "auto-1").await?;

    // Act
    let gave_back = database
        .session_orchestration()
        .settle_automatic_turn("session", "auto-1")
        .await?;

    // Assert
    assert!(!gave_back);
    assert_eq!(counted(&database).await?.0, 1);

    Ok(())
}

#[tokio::test]
async fn only_an_event_younger_than_an_hour_awaits_an_automatic_turn() -> Result<(), Box<dyn Error>>
{
    // Arrange: the store's clock stands still, and `session` has one
    // unclaimed settlement.
    const NOW: i64 = 1_000_000;
    let database =
        Database::open_in_memory_with_timestamp_source(std::sync::Arc::new(|| NOW)).await?;
    seed(&database).await?;
    approve_new_graph(&database, "first", "research").await?;
    settle_each(&database, &["x1"]).await?;
    let mut awaits = Vec::new();

    // Act: the settlement is exactly the bound old, then just younger.
    for age in [
        SessionOrchestration::AUTOMATIC_TURN_EVENT_MAX_AGE_SECONDS,
        SessionOrchestration::AUTOMATIC_TURN_EVENT_MAX_AGE_SECONDS - 1,
    ] {
        sqlx::query("UPDATE session_orchestration_event SET created_at = ?")
            .bind(NOW - age)
            .execute(database.pool())
            .await?;
        awaits.push(
            database
                .session_orchestration()
                .awaits_automatic_turn("session")
                .await?,
        );
    }

    // Assert: the old one waits for the user's next brief.
    assert_eq!(awaits, [false, true]);
    assert_eq!(shown_to_user(&database).await?.len(), 1);

    Ok(())
}

/// An in-memory store whose clock reads the returned value, which starts
/// at `start`, with `session` seeded.
async fn clocked(start: i64) -> Result<(Database, Arc<AtomicI64>), Box<dyn Error>> {
    let clock = Arc::new(AtomicI64::new(start));
    let reading = Arc::clone(&clock);
    let database = Database::open_in_memory_with_timestamp_source(Arc::new(move || {
        reading.load(Ordering::SeqCst)
    }))
    .await?;
    seed(&database).await?;

    Ok((database, clock))
}

/// Records that every execution's run of `session`'s graphs finished `at`.
async fn finish_executions(database: &Database, at: i64) -> Result<(), Box<dyn Error>> {
    sqlx::query(
        "UPDATE agent_run SET finished_at = ? WHERE id IN (SELECT agent_run_id FROM \
         execution_graph_execution)",
    )
    .bind(at)
    .execute(database.pool())
    .await?;
    sqlx::query(
        "UPDATE session_operation SET finished_at = ? WHERE id IN (SELECT \
         attempt.session_operation_id FROM task_attempt attempt JOIN execution_graph_execution \
         execution ON execution.task_attempt_id = attempt.id)",
    )
    .bind(at)
    .execute(database.pool())
    .await?;

    Ok(())
}

#[tokio::test]
async fn switching_the_orchestrator_off_refuses_what_waits_and_on_keeps_its_first_time()
-> Result<(), Box<dyn Error>> {
    // Arrange: `session` orchestrates with one directive pending, one
    // waiting for the user's confirmation, and one unclaimed settlement.
    const FIRST: i64 = 2_000_000;
    let (database, clock) = clocked(FIRST).await?;
    approve_new_graph(&database, "first", "research").await?;
    persist(&database, pending("one", 2)).await?;
    let orchestration = database.session_orchestration();
    orchestration
        .settle_orchestrator_directive(
            &key("one", 1),
            OrchestratorDirectiveState::Pending,
            OrchestratorDirectiveState::AwaitingConfirmation,
            "asks first",
        )
        .await?;
    settle_each(&database, &["x1"]).await?;

    // Act
    clock.store(FIRST + 100, Ordering::SeqCst);
    let off = orchestration
        .set_session_orchestration_enabled("session", false)
        .await?;
    let off_again = orchestration
        .set_session_orchestration_enabled("session", false)
        .await?;
    let while_off = orchestration_of(&database).await?;
    let awaits_while_off = orchestration.awaits_automatic_turn("session").await?;
    let refusals = orchestration
        .orchestrator_directives("session", OrchestratorDirectiveState::Refused)
        .await?;
    clock.store(FIRST + 200, Ordering::SeqCst);
    let on = orchestration
        .set_session_orchestration_enabled("session", true)
        .await?;
    let switched_on = orchestration_of(&database).await?;
    let missing = orchestration
        .set_session_orchestration_enabled("elsewhere", false)
        .await?;

    // Assert
    assert_eq!(
        (off, off_again, on, missing),
        (Some(2), None, Some(0), None)
    );
    assert!(!while_off.is_enabled && !while_off.is_automatic_turn_enabled);
    assert!(!awaits_while_off);
    assert_eq!(
        refusals
            .iter()
            .map(|refusal| (refusal.key.position, refusal.detail.as_str()))
            .collect::<Vec<_>>(),
        [(0, ORCHESTRATOR_OFF_REFUSAL), (1, ORCHESTRATOR_OFF_REFUSAL)]
    );
    assert!(switched_on.is_enabled && switched_on.is_automatic_turn_enabled);
    assert_eq!(
        (switched_on.enabled_at, switched_on.switched_on_at),
        (FIRST, FIRST + 200)
    );
    // The settlement recorded before the switch stays for the next brief.
    assert_eq!(shown_to_user(&database).await?.len(), 1);

    Ok(())
}

#[tokio::test]
async fn work_running_across_a_switch_is_recorded_when_it_settles_and_not_what_settled_while_off()
-> Result<(), Box<dyn Error>> {
    // Arrange: a node runs while the orchestrator is on, which the user
    // switches off and on again.
    const FIRST: i64 = 3_000_000;
    let (database, clock) = clocked(FIRST).await?;
    approve_new_graph(&database, "first", "research").await?;
    clock.store(FIRST + 10, Ordering::SeqCst);
    claim_inspect(&database).await?;
    let orchestration = database.session_orchestration();
    clock.store(FIRST + 20, Ordering::SeqCst);
    orchestration
        .set_session_orchestration_enabled("session", false)
        .await?;
    clock.store(FIRST + 30, Ordering::SeqCst);
    orchestration
        .set_session_orchestration_enabled("session", true)
        .await?;
    let succeeded = [
        settled(OrchestrationEventKind::NodeSucceeded, "inspect", "a1", true),
        settled(OrchestrationEventKind::GraphSettled, "", "revision:1", true),
    ];

    // Act: it settles while on; then it settles again, as if it had while
    // the orchestrator was off.
    finish_executions(&database, FIRST + 40).await?;
    let recorded_running = orchestration
        .record_orchestration_events("session", &succeeded)
        .await?;
    finish_executions(&database, FIRST + 25).await?;
    let settled_while_off = [
        settled(OrchestrationEventKind::NodeFailed, "inspect", "a2", true),
        settled(OrchestrationEventKind::GraphSettled, "", "revision:2", true),
    ];
    let recordable_while_off = orchestration
        .recordable_orchestration_events("session", &settled_while_off)
        .await?;
    let recorded_while_off = orchestration
        .record_orchestration_events("session", &settled_while_off)
        .await?;

    // Assert
    assert_eq!(recorded_running, 2);
    assert_eq!(recordable_while_off, [false, false]);
    assert_eq!(recorded_while_off, 0);

    Ok(())
}

#[tokio::test]
async fn a_turn_that_persists_after_the_switch_went_off_has_its_directives_refused()
-> Result<(), Box<dyn Error>> {
    // Arrange: a user turn and a queued automatic turn run while the user
    // switches the orchestrator off.
    let database = orchestrated_with(&["x1"]).await?;
    claim(&database, "auto-1").await?;
    let orchestration = database.session_orchestration();
    orchestration
        .set_session_orchestration_enabled("session", false)
        .await?;

    // Act
    persist(&database, pending("auto-1", 1)).await?;
    persist(&database, batch("user", Vec::new())).await?;
    let refused = orchestration
        .orchestrator_directives("session", OrchestratorDirectiveState::Refused)
        .await?;
    let still_pending = orchestration
        .orchestrator_directives("session", OrchestratorDirectiveState::Pending)
        .await?;

    // Assert: what the host refused for itself keeps its reason, and the
    // automatic turn that applied nothing no longer counts.
    assert_eq!(still_pending.len(), 0);
    assert_eq!(
        refused
            .iter()
            .map(|refusal| (
                refusal.key.batch_id.as_str(),
                refusal.key.position,
                refusal.detail.as_str()
            ))
            .collect::<Vec<_>>(),
        [
            ("auto-1", 0, ORCHESTRATOR_OFF_REFUSAL),
            ("user", 0, ORCHESTRATOR_OFF_REFUSAL),
            ("user", 1, "it names a graph the status did not list"),
        ]
    );
    assert_eq!(counted(&database).await?.0, 0);

    Ok(())
}

#[tokio::test]
async fn the_read_only_chat_is_announced_once_per_orchestrated_session()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let database = orchestrated_with(&[]).await?;
    let orchestration = database.session_orchestration();

    // Act
    let first = orchestration
        .claim_read_only_announcement("session")
        .await?;
    let again = orchestration
        .claim_read_only_announcement("session")
        .await?;
    let elsewhere = orchestration
        .claim_read_only_announcement("not-orchestrated")
        .await?;

    // Assert
    assert_eq!((first, again, elsewhere), (true, false, false));

    Ok(())
}
