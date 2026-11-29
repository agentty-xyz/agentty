//! Orchestrator directives are recorded with their turn, settle once, and
//! spend the session's provider-call pool atomically.

use std::error::Error;

use ag_contracts::TurnUsage;
use ag_session::{ExtendGraphBudgetRequest, GraphControlRequest};
use ag_store::{
    Database, NewOrchestratorDirective, OrchestratorDirectiveKey, OrchestratorDirectiveState,
    OrchestratorTurnRecord, PoolGrant, ReportedOrchestratorDirective, SessionTurnMetadata,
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
