//! Structural chat directives: a graph a session's orchestrator starts or
//! expands is a proposal the host writes and approves in one step, within
//! the session's pool and node cap, then launches as an approved one.

use std::collections::BTreeSet;
use std::num::NonZeroU64;
use std::sync::Arc;

use ag_protocol::GraphProposal;
use ag_session::test_support::graph_proposal_state;
use ag_session::{
    DirectiveTarget, ExecutionGraph, ExecutionGraphProgress, ExecutionGraphStatus,
    GraphNodeProgress, GraphNodeStatus, directive_proposal,
};
use ag_store::MockGraphRepository;
use tempfile::TempDir;

use super::{progress, proposal, provider, wait_for_status};
use crate::app::App;
use crate::app::execution_graph::tests::seed_session;
use crate::app::orchestrator::DirectiveAction;
use crate::app::orchestrator::tests::{
    details, directive_node, orchestrated_app, record_pending, transcript,
};
use crate::app::orchestrator_brief::OrchestratorBriefSource as _;
use crate::domain::session::SessionId;
use crate::infra::db::OrchestratorDirectiveState;
use crate::test_support::{new_test_app_with_clients_and_pool, test_app_clients};

/// An app whose session `sess` approved a `research` graph, `graph-1`,
/// which completed, so the session orchestrates its graphs.
async fn orchestrating() -> (App, TempDir, sqlx::SqlitePool) {
    let clients = test_app_clients().with_app_server_client_override(Arc::new(provider()));
    let (mut app, directory, pool) = new_test_app_with_clients_and_pool(clients).await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let service = app.session_service();
    app.drive_session_request(
        service.generate_graph_proposal(graph_proposal_state("base", "sess").input),
    )
    .await
    .expect("generate base");
    proposal(&app, "base").await;
    app.drive_session_request(service.approve_graph_proposal("base", 1))
        .await
        .expect("approve base");
    wait_for_status(&app, "proposal:base:1", ExecutionGraphStatus::Completed).await;

    (app, directory, pool)
}

/// The proposal of reader nodes `ids` aimed at `target`.
fn nodes(ids: &[&str], target: DirectiveTarget<'_>) -> GraphProposal {
    let nodes = ids.iter().map(|id| directive_node(id)).collect::<Vec<_>>();

    directive_proposal(&nodes, &BTreeSet::from(["planner".to_string()]), target).expect("converts")
}

/// A `start_graph` action for reader nodes `ids`, labeled `impl`.
fn start(ids: &[&str]) -> DirectiveAction {
    DirectiveAction::StartGraph {
        proposal: Box::new(nodes(
            ids,
            DirectiveTarget::NewGraph {
                label: Some("impl"),
            },
        )),
        request: "Build the feature.".into(),
    }
}

/// An `expand_graph` action adding reader nodes `ids` to `graph_id`, shown
/// at `revision`.
fn expand(graph_id: &str, ids: &[&str], revision: u64) -> DirectiveAction {
    let listed = std::collections::BTreeMap::new();
    let target = DirectiveTarget::Expansion {
        handle: "graph-1",
        nodes: &listed,
        revision,
    };

    DirectiveAction::ExpandGraph {
        graph_id: graph_id.into(),
        proposal: Box::new(nodes(ids, target)),
        request: "Also summarize it.".into(),
        revision: NonZeroU64::new(revision).expect("revision"),
    }
}

/// Applies `actions` as the pending batch `batch` of `sess`.
async fn apply(app: &mut App, batch: &str, actions: Vec<DirectiveAction>) {
    record_pending(app, batch, "first", actions.into_iter().map(Some).collect()).await;
    app.apply_orchestrator_directives(&SessionId::from("sess"), batch)
        .await;
}

/// Calls the chat allotted from `sess`'s pool.
async fn allotted(app: &App) -> u64 {
    app.services
        .db()
        .session_orchestration()
        .load_session_orchestration("sess")
        .await
        .expect("orchestration")
        .expect("orchestrated")
        .provider_call_allotted_count
}

/// Stops the drivers `app` started.
async fn stop(app: &App) {
    app.services.stop_graph_drivers(None);
    app.services.wait_for_cleanup_tasks(None).await;
}

#[tokio::test]
async fn a_chat_directive_starts_a_graph_from_the_pool_and_the_next_brief_shows_it() {
    // Arrange
    let (mut app, directory, _pool) = Box::pin(orchestrating()).await;
    let session = SessionId::from("sess");

    // Act
    apply(&mut app, "one", vec![start(&["research", "draft"])]).await;
    // A redelivered event finds nothing pending, so nothing starts twice.
    app.apply_orchestrator_directives(&session, "one").await;
    let turn = app
        .services
        .orchestrator_turn(&session, directory.path())
        .await
        .expect("orchestrated");

    // Assert
    let started = "Started graph 2 \"impl\": 2 nodes, 48 calls (152 of 200 left). It is `graph-2` \
                   at revision 1.";
    assert_eq!(
        details(&app, OrchestratorDirectiveState::Applied).await,
        [started]
    );
    assert_eq!(allotted(&app).await, 48);
    let launched = progress(&app, "proposal:orchestrator:one:0:1").await;
    assert_eq!(launched.nodes.len(), 2);
    let stored = app
        .services
        .db()
        .graph_proposals()
        .get("orchestrator:one:0", None)
        .await
        .expect("query")
        .expect("published proposal");
    assert!(stored.version.approval.is_some());
    assert_eq!(stored.input.request.text, "Build the feature.");
    assert_eq!(
        transcript(&app).matches("[Graph] Started graph 2").count(),
        1
    );
    assert!(
        turn.brief
            .graphs
            .iter()
            .any(|graph| graph.handle == "graph-2")
    );
    assert!(
        turn.brief
            .outcomes
            .iter()
            .any(|outcome| outcome.detail == started)
    );
    assert_eq!(turn.brief.limits.calls_allotted_by_chat.used, 48);
    stop(&app).await;
}

#[tokio::test]
async fn a_new_graph_takes_what_the_pool_has_but_one_call_per_node() {
    // Arrange
    let (mut app, _directory, pool) = Box::pin(orchestrating()).await;
    sqlx::query(
        "UPDATE session_orchestration SET provider_call_allotted_count = 198 WHERE session_id = \
         'sess'",
    )
    .execute(&pool)
    .await
    .expect("spend the pool");

    // Act
    apply(&mut app, "one", vec![start(&["a", "b", "c"])]).await;
    apply(&mut app, "two", vec![start(&["a", "b"])]).await;

    // Assert
    assert_eq!(
        details(&app, OrchestratorDirectiveState::Refused).await,
        [
            "the session's pool has 2 calls left, and a new graph needs at least one per node; \
             raise it from the graph view"
        ]
    );
    assert_eq!(
        details(&app, OrchestratorDirectiveState::Applied).await,
        [
            "Started graph 2 \"impl\": 2 nodes, 2 calls (0 of 200 left). It is `graph-2` at \
             revision 1."
        ]
    );
    assert_eq!(allotted(&app).await, 200);
    stop(&app).await;
}

#[tokio::test]
async fn an_expansion_adds_nodes_only_to_the_revision_the_chat_saw() {
    // Arrange
    let (mut app, _directory, _pool) = Box::pin(orchestrating()).await;

    // Act
    apply(
        &mut app,
        "one",
        vec![
            expand("proposal:base:1", &["stale"], 9),
            expand("missing", &["lost"], 1),
        ],
    )
    .await;
    apply(
        &mut app,
        "two",
        vec![expand("proposal:base:1", &["summary"], 1)],
    )
    .await;
    wait_for_status(&app, "proposal:base:1", ExecutionGraphStatus::Running).await;

    // Assert
    assert_eq!(
        details(&app, OrchestratorDirectiveState::Refused).await,
        [
            "the graph changed since the chat saw it",
            "the graph can no longer take more work"
        ]
    );
    assert_eq!(
        details(&app, OrchestratorDirectiveState::Applied).await,
        ["Added 1 node to \"research\"; `graph-1` is now at revision 2."]
    );
    let expanded = progress(&app, "proposal:base:1").await;
    assert_eq!(expanded.revision.get(), 2);
    assert!(expanded.nodes.iter().any(|node| node.node_id == "summary"));
    assert_eq!(allotted(&app).await, 0);
    stop(&app).await;
}

#[tokio::test]
async fn node_directives_apply_before_the_ones_that_add_nodes() {
    // Arrange
    let (mut app, _directory, _pool) = Box::pin(orchestrating()).await;
    let resume = DirectiveAction::ResumeGraph {
        graph_id: "proposal:base:1".into(),
        revision: NonZeroU64::MIN,
    };

    // Act
    apply(&mut app, "one", vec![start(&["first"]), resume]).await;

    // Assert
    let transcript = transcript(&app);
    let refused = transcript
        .find("[Graph Refused] `resume_graph`")
        .expect("resume refused");
    let started = transcript
        .find("[Graph] Started graph 2")
        .expect("graph started");
    assert!(refused < started);
    stop(&app).await;
}

/// A repository whose only graph has `pending` nodes that have not run.
fn crowded_repository(pending: usize) -> MockGraphRepository {
    let ids = (0..pending)
        .map(|index| format!("n{index}"))
        .collect::<Vec<_>>();
    let graph = ExecutionGraph {
        id: "graph".into(),
        nodes: ids
            .iter()
            .map(|id| ag_session::test_support::graph_node(id, "sess"))
            .collect(),
        revision: NonZeroU64::MIN,
        session_id: "sess".into(),
    };
    let progress = ExecutionGraphProgress {
        graph_id: graph.id.clone(),
        nodes: ids
            .iter()
            .map(|id| GraphNodeProgress {
                blocked: Vec::new(),
                executions: Vec::new(),
                last_error: None,
                node_id: id.clone(),
                questions: Vec::new(),
                results: Vec::new(),
                status: GraphNodeStatus::Pending,
            })
            .collect(),
        revision: graph.revision,
        session_id: graph.session_id.clone(),
        status: ExecutionGraphStatus::Running,
    };
    let mut repository = MockGraphRepository::new();
    repository
        .expect_list_graphs()
        .returning(move |_| Ok(vec![graph.clone()]));
    repository
        .expect_progress()
        .returning(move |_| Ok(Some(progress.clone())));

    repository
}

#[tokio::test]
async fn a_session_holds_at_most_thirty_two_nodes_that_have_not_settled() {
    // Arrange
    let (mut app, _directory) = orchestrated_app(Some(crowded_repository(31))).await;

    // Act
    apply(&mut app, "one", vec![start(&["a", "b"])]).await;
    apply(&mut app, "two", vec![expand("graph", &["c", "d"], 1)]).await;

    // Assert
    let full = "the session's graphs have 31 nodes still to run or settle, and at most 32 may, so \
                1 more fit";
    assert_eq!(
        details(&app, OrchestratorDirectiveState::Refused).await,
        [full, full]
    );
}

/// What a structural directive needs and cannot have.
#[derive(Clone, Copy)]
enum Missing {
    Catalog,
    GraphReads,
    Orchestration,
    OrchestrationRead,
    ProposalReads,
    PublishFails,
    PublishSettled,
    PublishShort,
}

/// A graph proposal repository whose reads list nothing, or fail when
/// `reads_fail`, and whose publication answers `publish`.
fn proposals(
    reads_fail: bool,
    publish: Option<Result<crate::infra::db::PoolGrant, ag_store::DbError>>,
) -> ag_store::MockGraphProposalRepository {
    let mut repository = ag_store::MockGraphProposalRepository::new();
    repository.expect_list().returning(move |_| {
        if reads_fail {
            Err(unavailable())
        } else {
            Ok(Vec::new())
        }
    });
    if let Some(publish) = publish {
        repository.expect_publish().return_once(move |_, _| publish);
    }

    repository
}

/// A store failure.
fn unavailable() -> ag_store::DbError {
    ag_store::DbError::InvalidData {
        entity: "graph",
        reason: "unavailable".into(),
    }
}

/// Makes `app` lack `missing`.
async fn break_app(app: &mut App, pool: &sqlx::SqlitePool, missing: Missing) {
    match missing {
        Missing::Catalog => {
            let mut catalog = crate::infra::agent_profile::MockAgentCatalogClient::new();
            catalog
                .expect_list_summaries()
                .returning(|_| Box::pin(async { Vec::new() }));
            app.services
                .set_agent_profile_catalog_client(Arc::new(catalog));
        }
        Missing::GraphReads => {
            let mut graphs = MockGraphRepository::new();
            graphs
                .expect_list_graphs()
                .returning(|_| Err(unavailable()));
            app.services.set_graph_repository(Arc::new(graphs));
        }
        Missing::Orchestration | Missing::OrchestrationRead => {
            let statement = if matches!(missing, Missing::Orchestration) {
                "DELETE FROM session_orchestration"
            } else {
                "DROP TABLE session_orchestration"
            };
            sqlx::query(statement)
                .execute(pool)
                .await
                .expect("break orchestration");
        }
        Missing::ProposalReads => {
            app.services
                .set_graph_proposal_repository(Arc::new(proposals(true, None)));
        }
        Missing::PublishFails | Missing::PublishSettled | Missing::PublishShort => {
            let grant = match missing {
                Missing::PublishFails => Err(unavailable()),
                Missing::PublishSettled => Ok(crate::infra::db::PoolGrant::Settled),
                _ => Ok(crate::infra::db::PoolGrant::Short { left: 3 }),
            };
            app.services
                .set_graph_proposal_repository(Arc::new(proposals(false, Some(grant))));
        }
    }
}

#[tokio::test]
async fn a_structural_directive_that_lacks_what_it_needs_starts_nothing() {
    // Arrange
    let cases = [
        (Missing::Catalog, true, "No enabled agent definitions"),
        (Missing::Catalog, false, "No enabled agent definitions"),
        (Missing::GraphReads, true, "unavailable"),
        (Missing::GraphReads, false, "unavailable"),
        (Missing::Orchestration, true, "no longer orchestrates"),
        (Missing::OrchestrationRead, true, "no such table"),
        (Missing::ProposalReads, true, "unavailable"),
        (Missing::ProposalReads, false, "unavailable"),
        (Missing::PublishFails, true, "unavailable"),
        (
            Missing::PublishShort,
            true,
            "the session's pool has 3 calls left",
        ),
    ];
    let mut outcomes = Vec::new();

    for (missing, starts, expected) in cases {
        let (mut app, _directory, pool) = Box::pin(orchestrating()).await;
        break_app(&mut app, &pool, missing).await;
        let action = if starts {
            start(&["a"])
        } else {
            expand("proposal:base:1", &["b"], 1)
        };

        // Act
        apply(&mut app, "one", vec![action]).await;
        let refused = details(&app, OrchestratorDirectiveState::Refused).await;
        outcomes.push(refused.len() == 1 && refused[0].contains(expected));
        stop(&app).await;
    }

    // Assert
    assert_eq!(outcomes, [true; 10]);
}

#[tokio::test]
async fn a_redelivered_publication_reports_where_it_stands_and_applies_nothing_twice() {
    // Arrange
    let (mut app, _directory, pool) = Box::pin(orchestrating()).await;
    break_app(&mut app, &pool, Missing::PublishSettled).await;

    // Act
    apply(&mut app, "one", vec![start(&["a"])]).await;

    // Assert
    assert_eq!(
        details(&app, OrchestratorDirectiveState::Pending)
            .await
            .len(),
        1,
        "the store already settled it, so the host records nothing more"
    );
    let transcript = transcript(&app);
    assert!(transcript.contains("Another delivery already settled this directive."));
    assert!(!transcript.contains("Started graph"));
    assert!(
        app.services
            .db()
            .graphs()
            .load_graph("proposal:orchestrator:one:0:1", None)
            .await
            .expect("load")
            .is_none()
    );
    stop(&app).await;
}

#[tokio::test]
async fn a_session_that_cannot_run_graphs_spends_nothing_on_one() {
    // Arrange
    let (mut app, _directory, _pool) = Box::pin(orchestrating()).await;
    *app.sessions.session_handles()["sess"]
        .status
        .lock()
        .expect("status") = crate::domain::session::Status::Question;

    // Act
    apply(&mut app, "one", vec![start(&["a"])]).await;
    apply(&mut app, "two", vec![expand("proposal:base:1", &["b"], 1)]).await;

    // Assert
    let reason = "the session cannot run graphs while it is question";
    assert_eq!(
        details(&app, OrchestratorDirectiveState::Refused).await,
        [reason, reason]
    );
    assert_eq!(allotted(&app).await, 0);
    assert_eq!(progress(&app, "proposal:base:1").await.revision.get(), 1);
    stop(&app).await;
}

#[tokio::test]
async fn a_published_graph_whose_launch_fails_records_that_it_did_not_start() {
    // Arrange
    let (mut app, _directory, _pool) = Box::pin(orchestrating()).await;
    let mut repository = proposals(
        false,
        Some(Ok(crate::infra::db::PoolGrant::Granted { left: 152 })),
    );
    repository.expect_get().returning(|_, _| Ok(None));
    app.services
        .set_graph_proposal_repository(Arc::new(repository));
    record_pending(&app, "one", "first", vec![Some(start(&["a"]))]).await;

    // Act
    app.apply_orchestrator_directives(&SessionId::from("sess"), "one")
        .await;

    // Assert
    assert!(transcript(&app).contains("It did not start:"));
    stop(&app).await;
}

#[tokio::test]
async fn a_users_pending_proposal_keeps_its_place_beside_the_chats_directives() {
    // Arrange
    let (mut app, _directory, _pool) = Box::pin(orchestrating()).await;
    let service = app.session_service();
    let request = ag_session::GenerateGraphProposalRequest::from_text(
        "users".into(),
        "sess".into(),
        "Summarize the findings".into(),
    );
    app.drive_session_request(service.generate_graph_proposal(request))
        .await
        .expect("generate");
    proposal(&app, "users").await;

    // Act
    apply(&mut app, "one", vec![start(&["a"])]).await;
    let pending = app
        .services
        .pending_graph_proposal(&SessionId::from("sess"))
        .await
        .expect("read");

    // Assert
    let refused = details(&app, OrchestratorDirectiveState::Refused).await;
    assert_eq!(refused.len(), 1);
    assert!(refused[0].contains("a proposal of the user's awaits their approval"));
    assert_eq!(
        pending.map(|state| state.input.id),
        Some("users".to_string())
    );
    assert_eq!(allotted(&app).await, 0);
    stop(&app).await;
}

#[tokio::test]
async fn a_graph_published_before_a_crash_stays_idle_and_the_next_brief_reports_it() {
    // Arrange
    let (app, directory, _pool) = Box::pin(orchestrating()).await;
    let session = SessionId::from("sess");
    record_pending(&app, "one", "first", vec![Some(start(&["a"]))]).await;
    let DirectiveAction::StartGraph { proposal, request } = start(&["a"]) else {
        return;
    };
    let (state, launch) = ag_session::DirectivePublication {
        agent: app
            .sessions
            .session_for_id(&session)
            .expect("session")
            .agent,
        candidate: None,
        definitions: app
            .enabled_agent_definitions(std::path::Path::new("workspace"))
            .await
            .expect("catalog"),
        id: "orchestrator:one:0".into(),
        proposal: *proposal,
        provider_calls: 48,
        request,
        session_id: session.clone(),
    }
    .state()
    .expect("resolves");
    let allotment = crate::infra::db::PoolAllotment {
        calls: 48,
        detail: "Started graph 2 \"impl\".".into(),
        directive: crate::infra::db::OrchestratorDirectiveKey {
            batch_id: "one".into(),
            position: 0,
        },
    };

    // Act: the publication commits, and the process ends before the launch.
    app.services
        .db()
        .graph_proposals()
        .publish(&state, &allotment)
        .await
        .expect("publish");
    app.services.wake_graphs();
    let turn = app
        .services
        .orchestrator_turn(&session, directory.path())
        .await
        .expect("orchestrated");

    // Assert
    let published = progress(&app, &launch.graph.id).await;
    assert!(
        published
            .nodes
            .iter()
            .all(|node| node.executions.is_empty())
    );
    assert!(
        !app.services
            .graph_drivers
            .lock()
            .expect("drivers")
            .contains_key(&launch.graph.id)
    );
    assert!(
        turn.brief
            .outcomes
            .iter()
            .any(|outcome| outcome.detail == "Started graph 2 \"impl\".")
    );
    assert!(
        turn.brief
            .graphs
            .iter()
            .any(|graph| graph.handle == "graph-2")
    );
    stop(&app).await;
}

#[tokio::test]
async fn a_directive_for_a_session_no_longer_loaded_spends_nothing() {
    // Arrange
    let (mut app, _directory, _pool) = Box::pin(orchestrating()).await;
    record_pending(&app, "one", "first", vec![Some(start(&["a"]))]).await;
    app.sessions.remove_session_at(0);

    // Act
    app.apply_orchestrator_directives(&SessionId::from("sess"), "one")
        .await;

    // Assert
    assert_eq!(
        details(&app, OrchestratorDirectiveState::Refused).await,
        ["the session is not loaded"]
    );
    assert_eq!(allotted(&app).await, 0);
    stop(&app).await;
}

#[tokio::test]
async fn a_failed_launch_whose_record_cannot_be_amended_still_says_it_did_not_start() {
    // Arrange
    let (mut app, _directory, _pool) = Box::pin(orchestrating()).await;
    let mut publishing = proposals(
        false,
        Some(Ok(crate::infra::db::PoolGrant::Granted { left: 152 })),
    );
    publishing.expect_get().returning(|_, _| Ok(None));
    app.services
        .set_graph_proposal_repository(Arc::new(publishing));
    let pending = crate::infra::db::OrchestratorDirectiveRecord {
        created_at: 1,
        detail: String::new(),
        directive: serde_json::to_string(&crate::app::orchestrator::StoredDirective {
            action: Some(start(&["a"])),
            graph: None,
            kind: Some(ag_protocol::GraphDirectiveKind::StartGraph),
            node: None,
        })
        .expect("json"),
        key: crate::infra::db::OrchestratorDirectiveKey {
            batch_id: "one".into(),
            position: 0,
        },
        state: OrchestratorDirectiveState::Pending,
    };
    let mut orchestration = ag_store::MockSessionOrchestrationRepository::new();
    orchestration
        .expect_orchestrator_directives()
        .returning(move |_, _| Ok(vec![pending.clone()]));
    orchestration
        .expect_load_session_orchestration()
        .returning(|_| {
            Ok(Some(crate::infra::db::SessionOrchestration {
                automatic_turn_count: 0,
                enabled_at: 0,
                is_automatic_turn_cap_announced: false,
                is_enabled: true,
                provider_call_allotted_count: 0,
                provider_call_pool_limit: 200,
            }))
        });
    orchestration
        .expect_settle_orchestrator_directive()
        .returning(|_, _, _, _| Err(unavailable()));
    app.services
        .set_session_orchestration_repository(Arc::new(orchestration));

    // Act
    app.apply_orchestrator_directives(&SessionId::from("sess"), "one")
        .await;

    // Assert
    assert!(transcript(&app).contains("It did not start:"));
    stop(&app).await;
}
