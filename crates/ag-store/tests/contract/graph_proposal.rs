//! Proposal approval is an atomic publication receipt, never execution
//! admission.

use std::collections::BTreeMap;
use std::error::Error;

use ag_protocol::{
    GraphProposal, GraphProposalOutcome, GraphProposalResponse, GraphProposalTarget, QuestionItem,
    TurnPrompt, TurnPromptAttachment,
};
use ag_session::test_support::{graph_proposal, graph_proposal_state};
use ag_session::{
    ExecutionGraph, ExecutionGraphStatus, GraphControlRequest, GraphProposalAction,
    GraphProposalCandidate, GraphProposalReplyOutcome, GraphProposalState,
    GraphProposalVersionOutcome,
};
use ag_store::Database;

pub(crate) async fn seed(database: &Database) -> Result<(), Box<dyn Error>> {
    let project = database.projects().upsert_project("project", None).await?;
    database
        .sessions()
        .insert_session("session", "gpt-6.1-sol", "main", "Review", project)
        .await?;

    Ok(())
}

/// The outcome generation records for `state` when it proposes `proposal`:
/// the response with the launch its target resolves to.
fn generated(
    state: &GraphProposalState,
    proposal: GraphProposal,
) -> Result<GraphProposalVersionOutcome, String> {
    let launch = state.launch(&state.choice(&proposal)?, &proposal)?;

    Ok(GraphProposalVersionOutcome::Generated {
        launch: Some(Box::new(launch)),
        response: GraphProposalResponse {
            outcome: GraphProposalOutcome::Proposal { proposal },
        },
    })
}

fn resolved(state: &GraphProposalState) -> Result<GraphProposalVersionOutcome, String> {
    generated(state, graph_proposal())
}

/// A proposal capture that shows generation `candidates`, each with the
/// label and status the host read for it.
fn expansion_state(id: &str, candidates: &[(&ExecutionGraph, Option<&str>)]) -> GraphProposalState {
    let mut state = graph_proposal_state(id, "session");
    state.candidates = candidates
        .iter()
        .enumerate()
        .map(|(index, (graph, label))| GraphProposalCandidate {
            graph: (*graph).clone(),
            label: label.map(str::to_string),
            ordinal: Some(index + 1),
            shares_label: false,
            status: ExecutionGraphStatus::Paused,
        })
        .collect();

    state
}

/// A proposal that adds a `follow` node after `inspect`, aimed at `target`.
fn follow_proposal(target: Option<GraphProposalTarget>) -> GraphProposal {
    let mut proposal = graph_proposal();
    proposal.nodes[0].id = "follow".into();
    proposal.nodes[0]
        .dependencies
        .push(ag_protocol::GraphProposalDependency {
            gate: ag_protocol::GraphProposalGate::ExecutionSucceeded {},
            node_id: "inspect".into(),
        });
    proposal.target = target;

    proposal
}

/// The outcome of a proposal that adds a `follow` node after `inspect` to
/// the candidate shown as `graph_id`.
fn resolved_expansion(
    state: &GraphProposalState,
    graph_id: &str,
) -> Result<GraphProposalVersionOutcome, Box<dyn Error>> {
    let candidate = state
        .candidates
        .iter()
        .find(|candidate| candidate.handle() == graph_id)
        .ok_or("candidate handle")?;
    let proposal = follow_proposal(Some(GraphProposalTarget::expansion(
        graph_id,
        candidate.graph.revision.get(),
    )));

    Ok(generated(state, proposal)?)
}

/// Approves a new-graph proposal `id` whose target asks for `label`, and
/// returns the published graph.
pub(crate) async fn approve_new_graph(
    database: &Database,
    id: &str,
    label: &str,
) -> Result<ExecutionGraph, Box<dyn Error>> {
    let state = graph_proposal_state(id, "session");
    database.graph_proposals().create(&state).await?;
    let proposal = GraphProposal {
        target: Some(GraphProposalTarget::new_graph(label)),
        ..graph_proposal()
    };
    database
        .graph_proposals()
        .finish(id, 1, &generated(&state, proposal)?)
        .await?;
    database.graph_proposals().approve(id, 1).await?;

    Ok(database
        .graphs()
        .load_graph(&format!("proposal:{id}:1"), None)
        .await?
        .ok_or("published graph")?)
}

#[tokio::test]
async fn the_first_approved_proposal_switches_orchestration_on_once() -> Result<(), Box<dyn Error>>
{
    // Arrange
    let database = Database::open_in_memory().await?;
    seed(&database).await?;
    let canceled = graph_proposal_state("canceled", "session");
    database.graph_proposals().create(&canceled).await?;
    database
        .graph_proposals()
        .finish("canceled", 1, &resolved(&canceled)?)
        .await?;
    database.graph_proposals().cancel("canceled", 1).await?;
    let orchestration = database.session_orchestration();

    // Act
    let before = orchestration.load_session_orchestration("session").await?;
    let first = approve_new_graph(&database, "first", "research").await?;
    let switched_on = orchestration.load_session_orchestration("session").await?;
    approve_new_graph(&database, "second", "build").await?;
    let after_second = orchestration.load_session_orchestration("session").await?;
    let remaining = database.graphs().budget_remaining(&first.id).await?;
    let (budget, calls) = remaining
        .iter()
        .next()
        .map(|(budget, calls)| (budget.clone(), *calls))
        .ok_or("calls budget")?;
    database
        .graphs()
        .record_budget_spending(&first.id, &budget, 5)
        .await?;
    let spent = database.graphs().budget_remaining(&first.id).await?;
    let unlaunched = database.graphs().budget_remaining("unknown").await?;
    database.sessions().delete_session("session").await?;
    let after_deletion = orchestration.load_session_orchestration("session").await?;

    // Assert
    assert_eq!(before, None);
    let switched_on = switched_on.ok_or("orchestration row")?;
    assert!(switched_on.is_enabled);
    assert_eq!(
        (
            switched_on.provider_call_pool_limit,
            switched_on.provider_call_allotted_count,
            switched_on.automatic_turn_count,
            switched_on.is_automatic_turn_stop_announced,
        ),
        (
            ag_store::SessionOrchestration::DEFAULT_PROVIDER_CALL_POOL,
            0,
            0,
            false
        )
    );
    assert_eq!(after_second, Some(switched_on));
    assert_eq!(remaining.len(), 1);
    assert_eq!(spent.get(&budget).copied(), Some(calls - 5));
    assert!(unlaunched.is_empty());
    assert_eq!(after_deletion, None);

    Ok(())
}

#[tokio::test]
async fn new_graph_approval_stores_its_cleaned_label_beside_the_snapshot()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::in_memory().await?;
    seed(&database).await?;
    let long = format!("{}tail", "x".repeat(ExecutionGraph::MAX_LABEL_CHARS));

    // Act
    let research = approve_new_graph(&database, "research", " re\u{200B}search\u{202E} ").await?;
    let shortened = approve_new_graph(&database, "long", &long).await?;
    let unlabeled = approve_new_graph(&database, "blank", "\u{2060}  ").await?;
    let labels = database.graphs().graph_labels("session").await?;
    let snapshot: String = sqlx::query_scalar(
        "SELECT snapshot FROM execution_graph_revision WHERE execution_graph_id = ?",
    )
    .bind(&research.id)
    .fetch_one(database.pool())
    .await?;
    let tampered = sqlx::query("UPDATE execution_graph SET label = ? WHERE id = ?")
        .bind("x".repeat(ExecutionGraph::MAX_LABEL_CHARS + 1))
        .bind(&research.id)
        .execute(database.pool())
        .await;

    // Assert
    assert_eq!(
        labels,
        BTreeMap::from([
            (research.id.clone(), "research".to_string()),
            (
                shortened.id.clone(),
                format!("{}…", "x".repeat(ExecutionGraph::MAX_LABEL_CHARS - 1))
            ),
        ])
    );
    assert!(!labels.contains_key(&unlabeled.id));
    assert!(!snapshot.contains("label"));
    assert!(tampered.is_err(), "the schema bounds stored labels");
    assert_eq!(
        database.graphs().graph_labels("other").await?,
        BTreeMap::new()
    );

    Ok(())
}

#[tokio::test]
async fn proposals_record_when_they_were_requested() -> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::in_memory().await?;
    seed(&database).await?;
    let state = graph_proposal_state("preview", "session");

    // Act
    database.graph_proposals().create(&state).await?;
    let created_at = database.graph_proposals().created_at("preview").await?;
    let missing = database.graph_proposals().created_at("missing").await?;

    // Assert
    let stored: i64 =
        sqlx::query_scalar("SELECT created_at FROM graph_proposal WHERE id = 'preview'")
            .fetch_one(database.pool())
            .await?;
    assert_eq!(created_at, Some(stored));
    assert_eq!(missing, None);

    Ok(())
}

#[tokio::test]
async fn graph_expansion_approval_appends_to_the_chosen_graph_once() -> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::in_memory().await?;
    seed(&database).await?;
    let research = approve_new_graph(&database, "research", "research").await?;
    let build = approve_new_graph(&database, "build", "build").await?;
    let shown = [(&research, Some("research")), (&build, Some("build"))];
    let expansion = expansion_state("expand", &shown);
    let superseded = expansion_state("stale", &shown);
    let mut foreign = expansion_state("foreign", &shown);
    foreign.input.session_id = "other".into();
    let mut tampered = expansion_state("tampered", &shown);
    tampered.candidates[1].graph.nodes[0].objective = "Something else".into();
    let mut relabeled = expansion_state("relabeled", &shown);
    relabeled.candidates[0].label = Some("other".into());
    for state in [&expansion, &superseded] {
        database.graph_proposals().create(state).await?;
        database
            .graph_proposals()
            .finish(&state.input.id, 1, &resolved_expansion(state, "graph-2")?)
            .await?;
    }

    // Act
    let rejected_captures = [
        database.graph_proposals().create(&foreign).await,
        database.graph_proposals().create(&tampered).await,
        database.graph_proposals().create(&relabeled).await,
    ];
    let approved = database.graph_proposals().approve("expand", 1).await?;
    let repeated = database.graph_proposals().approve("expand", 1).await?;
    let stale_approval = database.graph_proposals().approve("stale", 1).await;

    // Assert
    for rejected in rejected_captures {
        assert!(
            rejected
                .expect_err("capture")
                .to_string()
                .contains("may only extend stored graphs of their session")
        );
    }
    assert!(approved);
    assert!(!repeated);
    assert!(
        stale_approval
            .expect_err("stale base")
            .to_string()
            .contains("must extend the current revision")
    );
    let expanded = database
        .graphs()
        .load_graph(&build.id, None)
        .await?
        .ok_or("expanded graph")?;
    assert_eq!(expanded.revision.get(), 2);
    assert_eq!(
        expanded
            .nodes
            .iter()
            .map(|node| node.id.as_str())
            .collect::<Vec<_>>(),
        ["inspect", "follow"]
    );
    // The other graph and both labels stay as they were.
    assert_eq!(
        database.graphs().load_graph(&research.id, None).await?,
        Some(research.clone())
    );
    assert_eq!(
        database.graphs().graph_labels("session").await?,
        BTreeMap::from([
            (build.id.clone(), "build".to_string()),
            (research.id.clone(), "research".to_string()),
        ])
    );
    assert_eq!(
        database.graphs().budget_limits(&build.id).await?,
        BTreeMap::from([(
            format!("{}:calls", build.id),
            expansion.limits.provider_calls
        )])
    );
    let receipt = database
        .graph_proposals()
        .get("expand", None)
        .await?
        .ok_or("expansion proposal")?
        .version
        .approval
        .ok_or("approval")?;
    assert_eq!(receipt.graph_id, build.id);

    Ok(())
}

#[tokio::test]
async fn pending_expansions_stored_before_candidates_approve_onto_their_base()
-> Result<(), Box<dyn Error>> {
    // Arrange: a capture stored before candidates existed names the graph
    // it extends as `base`, and its proposal, generated before proposals
    // named a target, has none.
    let database = Database::in_memory().await?;
    seed(&database).await?;
    let base = approve_new_graph(&database, "base", "research").await?;
    database
        .graph_proposals()
        .create(&graph_proposal_state("legacy", "session"))
        .await?;
    let mut capture = serde_json::to_value(graph_proposal_state("legacy", "session"))?;
    capture["base"] = serde_json::to_value(&base)?;
    sqlx::query("UPDATE graph_proposal SET capture = ? WHERE id = 'legacy'")
        .bind(capture.to_string())
        .execute(database.pool())
        .await?;
    let loaded = database
        .graph_proposals()
        .get("legacy", None)
        .await?
        .ok_or("legacy proposal")?;
    database
        .graph_proposals()
        .finish("legacy", 1, &generated(&loaded, follow_proposal(None))?)
        .await?;

    // Act
    let approved = database.graph_proposals().approve("legacy", 1).await?;

    // Assert
    assert_eq!(loaded.candidates.len(), 1);
    assert_eq!(loaded.candidates[0].graph, base);
    assert!(approved);
    let expanded = database
        .graphs()
        .load_graph(&base.id, None)
        .await?
        .ok_or("expanded graph")?;
    assert_eq!(expanded.revision.get(), 2);
    assert_eq!(
        expanded
            .nodes
            .iter()
            .map(|node| node.id.as_str())
            .collect::<Vec<_>>(),
        ["inspect", "follow"]
    );
    assert_eq!(
        database.graphs().graph_labels("session").await?,
        BTreeMap::from([(base.id.clone(), "research".to_string())])
    );

    Ok(())
}

#[tokio::test]
async fn canceled_graphs_cannot_be_offered_for_expansion() -> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::in_memory().await?;
    seed(&database).await?;
    let canceled = approve_new_graph(&database, "canceled", "old").await?;
    database
        .graphs()
        .cancel(&GraphControlRequest {
            graph_id: canceled.id.clone(),
            revision: canceled.revision,
        })
        .await?;
    let offered = expansion_state("offered", &[(&canceled, Some("old"))]);

    // Act
    let capture = database.graph_proposals().create(&offered).await;

    // Assert
    assert!(
        capture
            .expect_err("canceled candidate")
            .to_string()
            .contains("may only extend stored graphs")
    );
    assert!(
        database
            .graph_proposals()
            .get("offered", None)
            .await?
            .is_none()
    );

    Ok(())
}

#[tokio::test]
async fn graph_expansion_approval_rejects_a_mismatched_resolution() -> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::in_memory().await?;
    seed(&database).await?;
    let state = graph_proposal_state("preview", "session");
    database.graph_proposals().create(&state).await?;
    database
        .graph_proposals()
        .finish("preview", 1, &resolved(&state)?)
        .await?;
    database.graph_proposals().approve("preview", 1).await?;
    let base = database
        .graphs()
        .load_graph("proposal:preview:1", None)
        .await?
        .ok_or("base graph")?;
    let expansion = expansion_state("expand", &[(&base, None)]);
    let mut outcome = resolved_expansion(&expansion, "graph-1")?;
    if let GraphProposalVersionOutcome::Generated {
        launch: Some(launch),
        ..
    } = &mut outcome
    {
        launch.provider_call_limits = BTreeMap::from([("extra".to_string(), 1)]);
    }
    database.graph_proposals().create(&expansion).await?;
    database
        .graph_proposals()
        .finish("expand", 1, &outcome)
        .await?;
    // A stored version whose target no longer names a captured graph.
    let retargeted = expansion_state("retargeted", &[(&base, None)]);
    let mut outcome = resolved_expansion(&retargeted, "graph-1")?;
    if let GraphProposalVersionOutcome::Generated { response, .. } = &mut outcome
        && let GraphProposalOutcome::Proposal { proposal } = &mut response.outcome
    {
        proposal.target = Some(GraphProposalTarget::expansion("graph-2", 1));
    }
    database.graph_proposals().create(&retargeted).await?;
    database
        .graph_proposals()
        .finish("retargeted", 1, &outcome)
        .await?;

    // Act
    let approval = database.graph_proposals().approve("expand", 1).await;
    let retargeted = database.graph_proposals().approve("retargeted", 1).await;

    // Assert
    assert!(
        approval
            .expect_err("mismatch")
            .to_string()
            .contains("Resolved snapshot or limits do not match")
    );
    assert!(
        retargeted
            .expect_err("unknown target")
            .to_string()
            .contains("not one of this session's graphs")
    );
    assert_eq!(
        database
            .graphs()
            .load_graph(&base.id, None)
            .await?
            .ok_or("graph")?
            .revision,
        base.revision
    );

    Ok(())
}

#[tokio::test]
async fn graph_proposal_approval_publishes_once_and_survives_restart_without_execution()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let directory = tempfile::Builder::new()
        .prefix("proposal-")
        .tempdir_in(".")?;
    let path = directory.path().join("proposal.sqlite");
    let database = Database::open(&path).await?;
    seed(&database).await?;
    let state = graph_proposal_state("preview", "session");
    assert!(database.graph_proposals().create(&state).await?);
    assert!(!database.graph_proposals().create(&state).await?);
    database
        .runs()
        .create(&ag_worker::RunInfo {
            folder: "workspace".into(),
            id: "generator".into(),
            parent_id: Some(state.version.parent_id.clone()),
            project_id: None,
            purpose: "graph-proposal".into(),
            session_id: Some("session".into()),
        })
        .await?;
    database
        .graph_proposals()
        .finish("preview", 1, &resolved(&state)?)
        .await?;
    assert_eq!(database.graphs().list_graphs("session").await?, []);

    // Act
    let (first, second) = tokio::join!(
        database.graph_proposals().approve("preview", 1),
        database.graph_proposals().approve("preview", 1)
    );
    assert_ne!(first?, second?);
    let receipt = database
        .graph_proposals()
        .get("preview", None)
        .await?
        .expect("proposal");
    // A second graph of the same session, with its label.
    let second = approve_new_graph(&database, "second", "second round").await?;
    database.pool().close().await;
    drop(database);
    let reopened = Database::open(&path).await?;

    // Assert
    assert_eq!(
        reopened.graph_proposals().get("preview", Some(1)).await?,
        Some(receipt.clone())
    );
    assert_eq!(receipt.version.utility_run_id.as_deref(), Some("generator"));
    assert_eq!(
        receipt.version.approval.expect("approval").limits,
        state.limits
    );
    assert!(!reopened.graph_proposals().approve("preview", 1).await?);
    assert!(!reopened.graph_proposals().create(&state).await?);
    let restored = reopened.graphs().list_graphs("session").await?;
    assert_eq!(
        restored
            .iter()
            .map(|graph| graph.id.as_str())
            .collect::<Vec<_>>(),
        ["proposal:preview:1", second.id.as_str()]
    );
    assert_eq!(
        reopened.graphs().graph_labels("session").await?,
        BTreeMap::from([(second.id.clone(), "second round".to_string())])
    );
    assert_eq!(
        reopened
            .graphs()
            .budget_limits("proposal:preview:1")
            .await?,
        BTreeMap::from([(
            "proposal:preview:1:calls".to_string(),
            state.limits.provider_calls
        )])
    );
    assert_eq!(
        reopened
            .graphs()
            .list_executions("proposal:preview:1", std::num::NonZeroU64::MIN)
            .await?,
        []
    );
    assert!(
        reopened
            .graph_proposals()
            .reserve("preview", 1, &GraphProposalAction::Regenerate)
            .await
            .is_err()
    );
    assert!(
        reopened
            .graph_proposals()
            .cancel("preview", 1)
            .await
            .is_err()
    );

    Ok(())
}

#[tokio::test]
async fn graph_proposal_clarification_versions_limits_and_cancellation_are_durable()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::in_memory().await?;
    seed(&database).await?;
    let state = graph_proposal_state("preview", "session");
    database.graph_proposals().create(&state).await?;
    let clarification = GraphProposalVersionOutcome::Generated {
        launch: None,
        response: GraphProposalResponse {
            outcome: GraphProposalOutcome::Clarification {
                questions: vec![QuestionItem::new("Which target?")],
            },
        },
    };
    database
        .graph_proposals()
        .finish("preview", 1, &clarification)
        .await?;
    database
        .graph_proposals()
        .finish("preview", 1, &clarification)
        .await?;
    assert!(
        database
            .graph_proposals()
            .approve("preview", 1)
            .await
            .is_err()
    );
    assert_incomplete_answers_rejected(&database).await;

    // Act
    let answered = database
        .graph_proposals()
        .reserve(
            "preview",
            1,
            &GraphProposalAction::Answer(vec!["Local".into()]),
        )
        .await?;
    assert_eq!(answered.version.number, 2);
    assert!(answered.version.answers[0].contains("Which target?"));
    assert!(answered.version.answers[0].contains("Local"));
    database
        .graph_proposals()
        .finish("preview", 2, &resolved(&answered)?)
        .await?;
    let third = database
        .graph_proposals()
        .reserve("preview", 2, &GraphProposalAction::Regenerate)
        .await?;
    database.graph_proposals().cancel("preview", 3).await?;
    database.graph_proposals().cancel("preview", 3).await?;

    // Assert
    assert_eq!(third.version.answers, answered.version.answers);
    assert_eq!(
        database
            .graph_proposals()
            .get("preview", Some(1))
            .await?
            .expect("old version")
            .version
            .outcome,
        clarification
    );
    assert!(
        database
            .graph_proposals()
            .get("preview", None)
            .await?
            .expect("current")
            .version
            .is_cancelled
    );
    assert!(
        database
            .graph_proposals()
            .approve("preview", 2)
            .await
            .is_err()
    );
    assert!(
        database
            .graph_proposals()
            .finish("preview", 3, &resolved(&third)?)
            .await
            .is_err()
    );
    assert!(
        database
            .graph_proposals()
            .reserve("preview", 3, &GraphProposalAction::Regenerate)
            .await
            .is_err()
    );
    assert_eq!(database.graphs().list_graphs("session").await?, []);
    assert_eq!(database.graph_proposals().list("session").await?.len(), 1);
    assert!(
        database
            .graph_proposals()
            .get("missing", None)
            .await?
            .is_none()
    );

    Ok(())
}

#[tokio::test]
async fn graph_proposal_revision_records_feedback_with_open_questions() -> Result<(), Box<dyn Error>>
{
    // Arrange
    let database = Database::in_memory().await?;
    seed(&database).await?;
    let mut state = graph_proposal_state("preview", "session");
    state.limits.generations = 4;
    database.graph_proposals().create(&state).await?;
    let clarification = GraphProposalVersionOutcome::Generated {
        launch: None,
        response: GraphProposalResponse {
            outcome: GraphProposalOutcome::Clarification {
                questions: vec![QuestionItem::new("Which target?")],
            },
        },
    };
    database
        .graph_proposals()
        .finish("preview", 1, &clarification)
        .await?;
    let empty = database
        .graph_proposals()
        .reserve("preview", 1, &GraphProposalAction::Revise(" ".into()))
        .await;

    // Act
    let answered = database
        .graph_proposals()
        .reserve(
            "preview",
            1,
            &GraphProposalAction::Revise("The local one".into()),
        )
        .await?;
    database
        .graph_proposals()
        .finish("preview", 2, &resolved(&answered)?)
        .await?;
    let image = TurnPromptAttachment {
        local_image_path: "sketch.png".into(),
        placeholder: "[Image #1]".into(),
    };
    let mut feedback = TurnPrompt::from_text("Add a test node like [Image #1]".into());
    feedback.attachments.push(image.clone());
    let revised = database
        .graph_proposals()
        .reserve("preview", 2, &GraphProposalAction::Revise(feedback))
        .await?;
    let superseded = database
        .graph_proposals()
        .reserve(
            "preview",
            3,
            &GraphProposalAction::Revise("Also lint".into()),
        )
        .await?;

    // Assert
    assert!(empty.is_err());
    assert_eq!(
        answered.version.answers,
        [r#"{"questions":["Which target?"],"reply":"The local one"}"#]
    );
    assert_eq!(revised.version.number, 3);
    assert_eq!(
        revised.version.answers[1],
        r#"{"feedback":"Add a test node like [Image #1]","images":[{"placeholder":"[Image #1]","task_input_attachment":1}]}"#
    );
    assert_eq!(revised.version.attachments, std::slice::from_ref(&image));
    assert_eq!(superseded.version.answers[2], r#"{"feedback":"Also lint"}"#);
    assert_eq!(superseded.version.attachments, [image]);
    assert_eq!(
        database
            .graph_proposals()
            .get("preview", Some(3))
            .await?
            .map(|stored| stored.version.attachments),
        Some(revised.version.attachments)
    );

    Ok(())
}

async fn assert_incomplete_answers_rejected(database: &Database) {
    for action in [
        GraphProposalAction::Answer(vec![]),
        GraphProposalAction::Answer(vec![" ".into()]),
        GraphProposalAction::Approve,
    ] {
        assert!(
            database
                .graph_proposals()
                .reserve("preview", 1, &action)
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn graph_proposal_rejects_conflicts_and_rolls_back_failed_publication()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::in_memory().await?;
    seed(&database).await?;
    let mut state = graph_proposal_state("preview", "session");
    state.limits.generations = 1;
    database.graph_proposals().create(&state).await?;
    assert!(
        database
            .graph_proposals()
            .finish("preview", 1, &GraphProposalVersionOutcome::Generating)
            .await
            .is_err()
    );
    assert!(
        database
            .graph_proposals()
            .reserve("preview", 1, &GraphProposalAction::Regenerate)
            .await
            .is_err()
    );
    database
        .graph_proposals()
        .finish("preview", 1, &resolved(&state)?)
        .await?;
    assert!(
        database
            .graph_proposals()
            .finish(
                "preview",
                1,
                &GraphProposalVersionOutcome::Failed("conflict".into())
            )
            .await
            .is_err()
    );
    let mut conflict = state.clone();
    conflict.input.request.text = "different".into();
    assert!(database.graph_proposals().create(&conflict).await.is_err());
    sqlx::query(
        "CREATE TRIGGER reject_publication BEFORE INSERT ON execution_graph_revision BEGIN SELECT \
         RAISE(ABORT, 'test publication failure'); END",
    )
    .execute(database.pool())
    .await?;

    // Act
    assert!(
        database
            .graph_proposals()
            .approve("preview", 1)
            .await
            .is_err()
    );

    // Assert
    assert!(
        database
            .graph_proposals()
            .get("preview", None)
            .await?
            .expect("proposal")
            .version
            .approval
            .is_none()
    );
    assert_eq!(database.graphs().list_graphs("session").await?, []);
    sqlx::query("DROP TRIGGER reject_publication")
        .execute(database.pool())
        .await?;
    assert!(database.graph_proposals().approve("preview", 1).await?);
    let mut invalid = graph_proposal_state("", "session");
    assert!(database.graph_proposals().create(&invalid).await.is_err());
    invalid.input.id = "other".into();
    invalid.version.number = 2;
    assert!(database.graph_proposals().create(&invalid).await.is_err());

    Ok(())
}

#[tokio::test]
async fn graph_proposal_rejects_corrupt_persisted_json() -> Result<(), Box<dyn Error>> {
    for column in ["capture", "snapshot", "approval"] {
        // Arrange
        let database = Database::in_memory().await?;
        seed(&database).await?;
        database
            .graph_proposals()
            .create(&graph_proposal_state("preview", "session"))
            .await?;
        let statement = match column {
            "capture" => "UPDATE graph_proposal SET capture = '{' WHERE id = 'preview'",
            "snapshot" => {
                "UPDATE graph_proposal_version SET snapshot = '{' WHERE graph_proposal_id = \
                 'preview'"
            }
            _ => {
                "UPDATE graph_proposal_version SET approval = '{' WHERE graph_proposal_id = \
                 'preview'"
            }
        };
        sqlx::query(statement).execute(database.pool()).await?;

        // Act
        let result = database.graph_proposals().get("preview", None).await;

        // Assert
        assert!(
            matches!(result, Err(ag_store::DbError::InvalidData { .. })),
            "{column}"
        );
    }

    Ok(())
}

#[tokio::test]
async fn graph_proposal_actions_reject_missing_and_incomplete_captures()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::in_memory().await?;
    seed(&database).await?;
    let state = graph_proposal_state("preview", "session");
    database.graph_proposals().create(&state).await?;
    sqlx::query("DELETE FROM graph_proposal_version WHERE graph_proposal_id = 'preview'")
        .execute(database.pool())
        .await?;

    // Act
    let duplicate = database.graph_proposals().create(&state).await;
    let reserve = database
        .graph_proposals()
        .reserve("missing", 1, &GraphProposalAction::Regenerate)
        .await;
    let cancel = database.graph_proposals().cancel("missing", 1).await;

    // Assert
    for (result, expected) in [
        (duplicate.map(|_| ()), "Proposal disappeared"),
        (reserve.map(|_| ()), "Proposal is missing"),
        (cancel, "Proposal is missing"),
    ] {
        assert!(
            result
                .expect_err("invalid capture")
                .to_string()
                .contains(expected)
        );
    }

    Ok(())
}

#[tokio::test]
async fn graph_proposal_latest_loads_only_the_newest_session_proposal() -> Result<(), Box<dyn Error>>
{
    // Arrange
    let database = Database::in_memory().await?;
    seed(&database).await?;
    let first = graph_proposal_state("first", "session");
    let second = graph_proposal_state("second", "session");

    // Act
    let empty = database.graph_proposals().latest("session").await?;
    database.graph_proposals().create(&first).await?;
    database.graph_proposals().create(&second).await?;
    let latest = database.graph_proposals().latest("session").await?;
    let other = database.graph_proposals().latest("other").await?;

    // Assert
    assert!(empty.is_none());
    assert_eq!(latest, Some(second));
    assert!(other.is_none());

    Ok(())
}

#[tokio::test]
async fn graph_proposal_capture_preserves_request_images_through_resolution()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::in_memory().await?;
    seed(&database).await?;
    let mut state = graph_proposal_state("preview", "session");
    state.input.request.text.push_str(" [Image #1]");
    state.input.request.attachments.push(TurnPromptAttachment {
        local_image_path: "design.png".into(),
        placeholder: "[Image #1]".into(),
    });

    // Act
    let created = database.graph_proposals().create(&state).await?;
    database
        .graph_proposals()
        .finish("preview", 1, &resolved(&state)?)
        .await?;
    let stored = database
        .graph_proposals()
        .get("preview", None)
        .await?
        .expect("proposal");

    // Assert
    assert!(created);
    assert_eq!(stored.input, state.input);
    assert_eq!(stored.version.outcome, resolved(&state)?);

    Ok(())
}

#[tokio::test]
async fn proposal_replies_keep_their_first_decision_and_recover_until_settled()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let directory = tempfile::Builder::new()
        .prefix("proposal-reply-")
        .tempdir_in(".")?;
    let path = directory.path().join("reply.sqlite");
    let database = Database::open(&path).await?;
    seed(&database).await?;
    let state = graph_proposal_state("preview", "session");
    database.graph_proposals().create(&state).await?;
    let proposals = database.graph_proposals();

    // Act
    let recorded = proposals
        .record_reply("reply", "preview", 1, "Ship it")
        .await?;
    let redelivered = proposals
        .record_reply("reply", "preview", 1, "Ship it")
        .await?;
    let conflicting = proposals.record_reply("reply", "preview", 1, "Other").await;
    let blank = proposals.record_reply(" ", "preview", 1, "Ship it").await;
    let outdated = proposals.record_reply("stale", "preview", 2, "Later").await;
    database.pool().close().await;
    drop(database);
    let reopened = Database::open(&path).await?;
    let proposals = reopened.graph_proposals();
    let pending = proposals.unsettled_replies("session").await?;
    let decided = proposals
        .decide_reply("reply", GraphProposalReplyOutcome::Approve)
        .await?;
    let redecided = proposals
        .decide_reply("reply", GraphProposalReplyOutcome::Cancel)
        .await?;
    let missing_decision = proposals
        .decide_reply("missing", GraphProposalReplyOutcome::Revise)
        .await;
    proposals.settle_reply("reply").await?;
    let missing_settlement = proposals.settle_reply("missing").await;
    let settled = proposals.unsettled_replies("session").await?;
    proposals
        .record_reply("revise", "preview", 1, "Again")
        .await?;
    proposals
        .decide_reply("revise", GraphProposalReplyOutcome::Revise)
        .await?;
    proposals
        .reserve("preview", 1, &GraphProposalAction::Revise("Again".into()))
        .await?;
    let superseded = proposals.unsettled_replies("session").await?;
    proposals
        .record_reply("cancel", "preview", 2, "Drop it")
        .await?;
    let cancel = proposals
        .decide_reply("cancel", GraphProposalReplyOutcome::Cancel)
        .await?;
    proposals.cancel("preview", 2).await?;
    let after_cancel = proposals.unsettled_replies("session").await?;
    let messages = reopened.sessions().load_session_messages("session").await?;

    // Assert
    assert!(recorded);
    assert!(!redelivered);
    assert!(conflicting.is_err());
    assert!(blank.is_err());
    assert!(outdated.is_err());
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].message, "Ship it");
    assert_eq!(pending[0].session_id, "session");
    assert_eq!(pending[0].outcome, None);
    assert!(!pending[0].is_settled);
    assert_eq!(decided.outcome, Some(GraphProposalReplyOutcome::Approve));
    assert_eq!(redecided.outcome, Some(GraphProposalReplyOutcome::Approve));
    assert!(missing_decision.is_err());
    assert!(missing_settlement.is_err());
    assert_eq!(settled, []);
    assert_eq!(superseded, []);
    assert_eq!(cancel.outcome, Some(GraphProposalReplyOutcome::Cancel));
    assert_eq!(after_cancel, []);
    assert_eq!(
        messages
            .iter()
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>(),
        ["Ship it", "Again", "Drop it"]
    );

    Ok(())
}

#[tokio::test]
async fn approved_proposals_reject_new_replies() -> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::in_memory().await?;
    seed(&database).await?;
    let state = graph_proposal_state("preview", "session");
    database.graph_proposals().create(&state).await?;
    database
        .graph_proposals()
        .finish("preview", 1, &resolved(&state)?)
        .await?;
    database.graph_proposals().approve("preview", 1).await?;

    // Act
    let reply = database
        .graph_proposals()
        .record_reply("late", "preview", 1, "Ship it")
        .await;

    // Assert
    assert!(
        reply
            .expect_err("approved")
            .to_string()
            .contains("Approved proposals")
    );

    Ok(())
}
