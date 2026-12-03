//! Orchestrator brief assembly and directive scope unit tests.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use ag_protocol::{
    GraphDirective, GraphDirectiveKind, GraphDirectiveNode, OrchestratorBrief,
    OrchestratorBriefCount, OrchestratorBriefNode, OrchestratorBriefWaitingItem,
    OrchestratorBriefWaitingKind,
};
use ag_session::{
    AgentDefinitionSource, AgentDefinitionSummary, EnvId, ExecutionGraphStatus, GraphBlockedReason,
    GraphExecutionRef, GraphNodeStatus, GraphProposalCandidate, GraphWorkspaceAccess,
    SessionDocumentAuthor, SessionDocumentEntry, SessionDocumentEntryKind, TaskWorktreeId,
};
use ag_store::MockGraphRepository;
use ag_worker::GraphWriterUse;
use async_trait::async_trait;

use super::{
    BriefGraph, BriefSources, BriefWaiting, DirectiveRefusal, OrchestratorBriefSource,
    OrchestratorTurn, TurnOrchestration, WaitTarget,
};
use crate::domain::session::SessionId;
use crate::infra::db::SessionOrchestration;
use crate::presentation::execution_graph::tests::graph_view;

/// Brief of no session, which turns of tests that do not orchestrate read.
pub(crate) struct NoOrchestratorBriefs;

#[async_trait]
impl OrchestratorBriefSource for NoOrchestratorBriefs {
    async fn orchestrator_turn(&self, _: &SessionId, _: &Path) -> Option<OrchestratorTurn> {
        None
    }

    async fn automatic_turn(&self, _: &SessionId, _: &Path, _: &str) -> Option<OrchestratorTurn> {
        None
    }

    async fn session_worktree_writers(&self, _: &SessionId) -> Vec<String> {
        Vec::new()
    }
}

impl TurnOrchestration {
    /// Orchestration of a session that does not orchestrate its graphs.
    pub(crate) fn unorchestrated() -> Self {
        Self::new(std::sync::Arc::new(NoOrchestratorBriefs))
    }
}

/// Every directive kind, as a later slice may apply them.
const ALL_KINDS: [GraphDirectiveKind; 8] = [
    GraphDirectiveKind::StartGraph,
    GraphDirectiveKind::ExpandGraph,
    GraphDirectiveKind::WithdrawNode,
    GraphDirectiveKind::CancelNode,
    GraphDirectiveKind::AnswerNode,
    GraphDirectiveKind::AcceptOutput,
    GraphDirectiveKind::ResumeGraph,
    GraphDirectiveKind::ExtendBudget,
];

/// The orchestration state of a session that allotted 48 of 200 calls.
fn orchestration() -> SessionOrchestration {
    SessionOrchestration {
        automatic_turn_count: 0,
        enabled_at: 1,
        is_automatic_turn_stop_announced: false,
        is_automatic_turn_enabled: true,
        is_enabled: true,
        provider_call_allotted_count: 48,
        provider_call_pool_limit: SessionOrchestration::DEFAULT_PROVIDER_CALL_POOL,
        switched_on_at: 1,
    }
}

/// Graph `id` with ordinal `ordinal` and `label`, as the inspector projects
/// it with `status`: its first node failed, and its second, a standalone
/// writer, waits for a worktree and a writer slot.
fn brief_graph(id: &str, ordinal: usize, label: &str, status: ExecutionGraphStatus) -> BriefGraph {
    let view = graph_view();
    let mut graph = view.graphs[0].clone();
    graph.id = id.into();
    graph.nodes[1].parent_id = Some("first".into());
    graph.nodes[1].env_id = EnvId::TaskWorktree(TaskWorktreeId {
        session_id: "sess".into(),
        worktree_id: "second".into(),
    });
    let mut progress = view.progress.expect("progress");
    progress.graph_id = id.into();
    progress.status = status;
    progress.nodes[0].status = GraphNodeStatus::Failed;
    progress.nodes[0].last_error = Some("Build failed".into());
    progress.nodes[1].status = GraphNodeStatus::Pending;
    progress.nodes[1].blocked = vec![
        GraphBlockedReason::WorktreeLimit {
            limit: 10,
            used: 10,
        },
        GraphBlockedReason::WriterCapacity {
            limit: 2,
            running: 2,
        },
    ];

    BriefGraph {
        budget_ids: vec![format!("{id}:calls")],
        calls_left: 12,
        candidate: GraphProposalCandidate {
            graph,
            label: Some(label.into()),
            ordinal: Some(ordinal),
            shares_label: false,
            status,
        },
        progress,
        pull_requests: BTreeMap::new(),
    }
}

/// A document entry by `author` with `text`.
fn entry(author: SessionDocumentAuthor, text: &str, version: u64) -> SessionDocumentEntry {
    SessionDocumentEntry {
        author,
        created_at: 1,
        kind: SessionDocumentEntryKind::Note,
        text: text.into(),
        version,
    }
}

/// `graph` whose second node's branch has a pull request the host words as
/// `text`.
fn with_pull_request(mut graph: BriefGraph, text: &str) -> BriefGraph {
    graph.pull_requests.insert("second".into(), text.into());

    graph
}

/// What the host reads for a session with a blocked research graph and a
/// completed build graph, one waiting question and one waiting proposal,
/// two notes, and one agent.
fn sources() -> BriefSources {
    let question = OrchestratorBriefWaitingItem {
        graph: None,
        kind: OrchestratorBriefWaitingKind::Question,
        node: Some("first".into()),
        text: "Which cache?".into(),
    };
    let proposal = OrchestratorBriefWaitingItem {
        graph: None,
        kind: OrchestratorBriefWaitingKind::Proposal,
        node: None,
        text: "Graph proposal v1 waits for the user's approval.".into(),
    };

    BriefSources {
        automatic_batch: None,
        confirmations: Vec::new(),
        events: Vec::new(),
        omitted_events: 0,
        outcomes: Vec::new(),
        reported: Vec::new(),
        agents: vec![AgentDefinitionSummary {
            description: "Plans work.".into(),
            id: "planner".into(),
            name: "Planner".into(),
            source: AgentDefinitionSource::Bundled,
        }],
        entries: vec![
            entry(
                SessionDocumentAuthor::GraphNode {
                    execution_id: "attempt".into(),
                    graph_id: "research".into(),
                    node_id: "first".into(),
                },
                "The cache lives in src/cache.rs.",
                1,
            ),
            entry(
                SessionDocumentAuthor::GraphNode {
                    execution_id: "attempt".into(),
                    graph_id: "elsewhere".into(),
                    node_id: "scan".into(),
                },
                "Scanned.",
                2,
            ),
            entry(SessionDocumentAuthor::User, "", 3),
            entry(SessionDocumentAuthor::User, "Keep it small.", 4),
        ],
        graphs: vec![
            with_pull_request(
                brief_graph("research", 1, "research", ExecutionGraphStatus::Blocked),
                "PR #12 draft · checks passing",
            ),
            with_pull_request(
                brief_graph("build", 2, "build", ExecutionGraphStatus::Completed),
                "PR #13 merged",
            ),
        ],
        is_partial: false,
        omitted_graphs: 1,
        orchestration: orchestration(),
        waiting: vec![
            BriefWaiting {
                graph_id: Some("research".into()),
                item: question,
                target: Some(WaitTarget::Question(GraphExecutionRef::UtilityRun {
                    run_id: "asking".into(),
                })),
            },
            BriefWaiting {
                graph_id: None,
                item: proposal,
                target: None,
            },
        ],
        worktrees: 10,
        writers: GraphWriterUse {
            limit: 2,
            running: 2,
        },
    }
}

/// A directive of `kind` that names `graph`, `node`, and one new node of
/// `agent`, with every other key null.
fn directive(
    kind: GraphDirectiveKind,
    graph: Option<&str>,
    node: Option<&str>,
    agent: Option<&str>,
) -> GraphDirective {
    GraphDirective {
        calls: None,
        graph: graph.map(Into::into),
        kind,
        label: None,
        node: node.map(Into::into),
        nodes: agent
            .map(|agent| GraphDirectiveNode {
                agent_id: agent.into(),
                depends_on: Vec::new(),
                id: "new".into(),
                parent_id: None,
                shares_session_worktree: false,
                task: "Do it.".into(),
                writes: false,
            })
            .into_iter()
            .collect(),
        text: None,
    }
}

#[test]
fn a_brief_shows_each_graph_with_its_handle_name_nodes_and_waits() {
    // Arrange, Act
    let OrchestratorTurn { brief, .. } = sources().into_turn();

    // Assert
    let handles = brief
        .graphs
        .iter()
        .map(|graph| {
            (
                graph.handle.as_str(),
                graph.name.as_str(),
                graph.status.as_str(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        handles,
        [
            ("graph-1", "research", "blocked"),
            ("graph-2", "build", "completed")
        ]
    );
    assert_eq!(brief.omitted_graphs, 1);
    let research = &brief.graphs[0];
    assert_eq!((research.calls_left, research.revision), (12, 1));
    assert_eq!(
        research.nodes,
        [
            OrchestratorBriefNode {
                agent: Some("planner".into()),
                environment: Some("session worktree".into()),
                error: Some("Build failed".into()),
                id: "first".into(),
                parent: None,
                pull_request: None,
                status: "failed".into(),
                waiting: None,
            },
            OrchestratorBriefNode {
                agent: Some("planner".into()),
                environment: Some("own worktree".into()),
                error: None,
                id: "second".into(),
                parent: Some("first".into()),
                pull_request: Some("PR #12 draft · checks passing".into()),
                status: "pending".into(),
                waiting: Some(
                    "Waiting for a worktree (10 of 10 in use); Waiting for build capacity (2 of 2 \
                     writers running)"
                        .into()
                ),
            },
        ]
    );
    // A settled graph lists only its nodes' identifiers, statuses, and
    // pull requests.
    assert_eq!(
        brief.graphs[1].nodes[1],
        OrchestratorBriefNode {
            id: "second".into(),
            pull_request: Some("PR #13 merged".into()),
            status: "pending".into(),
            ..OrchestratorBriefNode::default()
        }
    );
}

#[test]
fn a_brief_reports_shared_limits_waiting_items_notes_and_agents() {
    // Arrange, Act
    let OrchestratorTurn { brief, .. } = sources().into_turn();

    // Assert
    assert_eq!(
        brief.limits.calls_allotted_by_chat,
        OrchestratorBriefCount {
            limit: 200,
            used: 48
        }
    );
    assert_eq!(
        brief.limits.worktrees,
        OrchestratorBriefCount {
            limit: 10,
            used: 10
        }
    );
    assert_eq!(
        brief.limits.writers,
        OrchestratorBriefCount { limit: 2, used: 2 }
    );
    // Both graphs show the same waiting writer.
    assert_eq!(brief.limits.writers_waiting, 2);
    let waiting = brief
        .waiting
        .iter()
        .map(|item| (item.graph.as_deref(), item.kind, item.text.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        waiting,
        [
            (
                Some("graph-1"),
                OrchestratorBriefWaitingKind::Question,
                "Which cache?"
            ),
            (
                None,
                OrchestratorBriefWaitingKind::Proposal,
                "Graph proposal v1 waits for the user's approval."
            ),
        ]
    );
    let notes = brief
        .notes
        .iter()
        .map(|note| (note.author.as_str(), note.text.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        notes,
        [
            ("node first of graph-1", "The cache lives in src/cache.rs."),
            ("node scan of an unlisted graph", "Scanned."),
            ("the user", "Keep it small."),
        ]
    );
    assert_eq!(brief.agents.len(), 1);
    assert_eq!(brief.agents[0].id, "planner");
    assert_eq!(brief.directive_kinds, super::APPLIED_DIRECTIVE_KINDS);
}

#[test]
fn every_handle_a_brief_lists_validates_in_a_directive() {
    // Arrange
    let OrchestratorTurn { brief, mut scope } = sources().into_turn();
    scope.kinds = ALL_KINDS.to_vec();

    // Act, Assert
    for graph in &brief.graphs {
        let scoped = scope.graph(&graph.handle).expect("listed graph");
        assert_eq!(scoped.revision.get(), graph.revision);
        for kind in [
            GraphDirectiveKind::ResumeGraph,
            GraphDirectiveKind::ExtendBudget,
        ] {
            assert_eq!(
                scope.check(&directive(kind, Some(&graph.handle), None, None)),
                Ok(())
            );
        }
        for node in &graph.nodes {
            for kind in [
                GraphDirectiveKind::WithdrawNode,
                GraphDirectiveKind::CancelNode,
                GraphDirectiveKind::AnswerNode,
                GraphDirectiveKind::AcceptOutput,
            ] {
                assert_eq!(
                    scope.check(&directive(kind, Some(&graph.handle), Some(&node.id), None)),
                    Ok(())
                );
            }
        }
        for agent in &brief.agents {
            let expand = directive(
                GraphDirectiveKind::ExpandGraph,
                Some(&graph.handle),
                None,
                Some(&agent.id),
            );
            assert_eq!(scope.check(&expand), Ok(()));
        }
    }
    for agent in &brief.agents {
        let start = directive(GraphDirectiveKind::StartGraph, None, None, Some(&agent.id));
        assert_eq!(scope.check(&start), Ok(()));
    }
    assert_eq!(
        scope.graph("graph-1").map(|graph| graph.graph_id.as_str()),
        Some("research")
    );
}

#[test]
fn directives_naming_anything_the_brief_did_not_list_are_refused() {
    // Arrange
    let OrchestratorTurn { scope, .. } = sources().into_turn();
    let mut applying = scope.clone();
    applying.kinds = ALL_KINDS.to_vec();
    let quoted_node = directive(
        GraphDirectiveKind::WithdrawNode,
        Some("graph-1"),
        Some("scan"),
        None,
    );

    let mut without_kinds = scope.clone();
    without_kinds.kinds.clear();

    // Act, Assert
    // The host applies starting graphs now, unless a turn offers no kind.
    assert_eq!(
        scope.check(&directive(
            GraphDirectiveKind::StartGraph,
            None,
            None,
            Some("planner")
        )),
        Ok(())
    );
    assert_eq!(
        without_kinds.check(&directive(
            GraphDirectiveKind::StartGraph,
            None,
            None,
            Some("planner")
        )),
        Err(DirectiveRefusal::KindUnavailable)
    );
    for (refused, refusal) in [
        (
            directive(
                GraphDirectiveKind::ResumeGraph,
                Some("research"),
                None,
                None,
            ),
            DirectiveRefusal::UnknownGraph,
        ),
        (
            directive(GraphDirectiveKind::ResumeGraph, None, None, None),
            DirectiveRefusal::UnknownGraph,
        ),
        (quoted_node, DirectiveRefusal::UnknownNode),
        (
            directive(GraphDirectiveKind::AnswerNode, Some("graph-1"), None, None),
            DirectiveRefusal::UnknownNode,
        ),
        (
            directive(
                GraphDirectiveKind::StartGraph,
                Some("graph-1"),
                None,
                Some("planner"),
            ),
            DirectiveRefusal::UnexpectedGraph,
        ),
        (
            directive(GraphDirectiveKind::StartGraph, None, None, Some("hacker")),
            DirectiveRefusal::UnknownAgent,
        ),
    ] {
        assert_eq!(applying.check(&refused), Err(refusal));
    }
    for refusal in [
        DirectiveRefusal::CallsOutOfRange,
        DirectiveRefusal::InvalidAnswer,
        DirectiveRefusal::KindUnavailable,
        DirectiveRefusal::NoBudget,
        DirectiveRefusal::NoOutput,
        DirectiveRefusal::NoQuestion,
        DirectiveRefusal::NodeNotRunning,
        DirectiveRefusal::NodeStarted,
        DirectiveRefusal::NotPaused,
        DirectiveRefusal::SeveralOutputs,
        DirectiveRefusal::SettledGraph,
        DirectiveRefusal::UnknownAgent,
        DirectiveRefusal::UnknownGraph,
        DirectiveRefusal::UnknownNode,
        DirectiveRefusal::UnexpectedGraph,
        DirectiveRefusal::UserTurnOnly,
        DirectiveRefusal::TooManyStructural,
        DirectiveRefusal::SecondExpansion,
        DirectiveRefusal::RequestTooLong,
        DirectiveRefusal::Nodes(ag_session::DirectiveNodeRefusal::NoNodes),
    ] {
        assert_ne!(refusal.reason(), "");
    }
}

#[test]
fn a_graph_the_bounds_drop_is_out_of_scope() {
    // Arrange
    let mut sources = sources();
    sources.graphs = (1..=10)
        .map(|ordinal| {
            brief_graph(
                &format!("graph-{ordinal}-id"),
                ordinal,
                "work",
                ExecutionGraphStatus::Running,
            )
        })
        .collect();

    // Act
    let OrchestratorTurn { brief, scope } = sources.into_turn();

    // Assert
    assert_eq!(brief.graphs.len(), 8);
    assert!(scope.graph("graph-1").is_none());
    assert!(scope.graph("graph-10").is_some());
}

#[test]
fn every_status_has_its_own_word() {
    // Arrange
    let graph_statuses = [
        ExecutionGraphStatus::Running,
        ExecutionGraphStatus::Blocked,
        ExecutionGraphStatus::Paused,
        ExecutionGraphStatus::Completed,
        ExecutionGraphStatus::Failed,
        ExecutionGraphStatus::Cancelled,
    ];
    let node_statuses = [
        GraphNodeStatus::Pending,
        GraphNodeStatus::Queued,
        GraphNodeStatus::Running,
        GraphNodeStatus::AwaitingAnswers,
        GraphNodeStatus::Succeeded,
        GraphNodeStatus::Failed,
        GraphNodeStatus::Uncommitted,
        GraphNodeStatus::Cancelled,
        GraphNodeStatus::Withdrawn,
    ];

    // Act
    let graph_words = graph_statuses.map(super::graph_status_word);
    let node_words = node_statuses.map(super::node_status_word);

    // Assert
    assert_eq!(
        graph_words,
        [
            "running",
            "blocked",
            "paused",
            "completed",
            "failed",
            "cancelled"
        ]
    );
    assert_eq!(
        node_words,
        [
            "pending",
            "queued",
            "running",
            "awaiting_answers",
            "succeeded",
            "failed",
            "uncommitted",
            "cancelled",
            "withdrawn"
        ]
    );
}

#[test]
fn node_errors_lose_home_directories_and_credentials() {
    // Arrange
    let error = "cargo failed in /Users/someone/project/src/lib.rs with token=abc123 and \
                 ghp_0123456789abcdefghij; Authorization: Bearer opaque, key \
                 a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6 at /home/other";

    // Act
    let redacted = super::redacted_error(error);

    // Assert
    assert_eq!(
        redacted,
        "cargo failed in ~/project/src/lib.rs with token=[redacted] and [redacted] Authorization: \
         [redacted] [redacted] key [redacted] at ~"
    );
}

#[test]
fn a_brief_words_worktree_conflicts_without_graph_identities_and_says_when_it_is_partial() {
    // Arrange
    let mut sources = sources();
    sources.is_partial = true;
    let progress = &mut sources.graphs[0].progress;
    progress.nodes[1].blocked = vec![GraphBlockedReason::WorktreeConflict(
        "Graph node `second` of graph `proposal:base:1` conflicts".into(),
    )];
    let mut added = progress.nodes[1].clone();
    added.node_id = "added".into();
    added.blocked.clear();
    progress.nodes.push(added);

    // Act
    let OrchestratorTurn { brief, .. } = sources.into_turn();

    // Assert
    assert!(brief.is_partial);
    let nodes = &brief.graphs[0].nodes;
    assert_eq!(
        nodes[1].waiting.as_deref(),
        Some(super::WORKTREE_CONFLICT_WAIT)
    );
    assert_eq!(
        (
            nodes[2].id.as_str(),
            nodes[2].agent.as_deref(),
            nodes[2].environment.as_deref()
        ),
        ("added", None, None)
    );
}

#[test]
fn a_brief_carries_outcomes_and_confirmations_and_its_scope_the_waiting_targets() {
    // Arrange
    let mut sources = sources();
    let output = crate::presentation::execution_graph::tests::acceptance_gated_view()
        .progress
        .expect("progress")
        .nodes[0]
        .results[0]
        .reference
        .clone();
    sources.waiting.push(BriefWaiting {
        graph_id: Some("research".into()),
        item: OrchestratorBriefWaitingItem {
            graph: None,
            kind: OrchestratorBriefWaitingKind::Output,
            node: Some("second".into()),
            text: "Output `response` waits for acceptance.".into(),
        },
        target: Some(WaitTarget::Output(Box::new(output.clone()))),
    });
    sources.waiting.push(BriefWaiting {
        graph_id: Some("elsewhere".into()),
        item: OrchestratorBriefWaitingItem {
            graph: None,
            kind: OrchestratorBriefWaitingKind::Question,
            node: Some("scan".into()),
            text: "Unlisted?".into(),
        },
        target: Some(WaitTarget::Question(GraphExecutionRef::UtilityRun {
            run_id: "unlisted".into(),
        })),
    });
    sources.confirmations = vec![OrchestratorBriefWaitingItem {
        graph: Some("graph-1".into()),
        kind: OrchestratorBriefWaitingKind::Confirmation,
        node: Some("first".into()),
        text: "Canceling this node waits for the user's confirmation in the terminal.".into(),
    }];
    sources.outcomes = vec![ag_protocol::OrchestratorBriefOutcome {
        detail: "Resumed `graph-1`.".into(),
        graph: Some("graph-1".into()),
        kind: Some(GraphDirectiveKind::ResumeGraph),
        node: None,
        state: ag_protocol::OrchestratorBriefOutcomeState::Applied,
    }];
    let reported = crate::infra::db::ReportedOrchestratorDirective {
        key: crate::infra::db::OrchestratorDirectiveKey {
            batch_id: "batch".into(),
            position: 0,
        },
        state: crate::infra::db::OrchestratorDirectiveState::Applied,
    };
    sources.reported = vec![reported.clone()];
    sources.graphs[1].budget_ids = Vec::new();

    // Act
    let OrchestratorTurn { brief, scope } = sources.into_turn();

    // Assert
    assert_eq!(brief.outcomes.len(), 1);
    assert_eq!(
        brief.waiting.last().map(|item| item.kind),
        Some(OrchestratorBriefWaitingKind::Confirmation)
    );
    assert_eq!(scope.reported, [reported]);
    let research = scope.graph("graph-1").expect("research");
    assert_eq!(
        research.nodes["first"].question,
        Some(GraphExecutionRef::UtilityRun {
            run_id: "asking".into(),
        })
    );
    assert_eq!(research.nodes["second"].outputs, [output]);
    // A child shares its parent's worktree, which only the parent owns.
    assert!(!research.nodes["second"].in_own_worktree);
    assert_eq!(research.budget_id.as_deref(), Some("research:calls"));
    assert_eq!(research.status, ExecutionGraphStatus::Blocked);
    assert_eq!(
        scope.graph("graph-2").map(|graph| graph.budget_id.clone()),
        Some(None)
    );
}

#[test]
fn steering_counts_are_equal_only_when_they_are_the_same_counter() {
    // Arrange
    let counter = super::SteeredPrompts::default();
    let shared = counter.clone();
    let other = super::SteeredPrompts::default();

    // Act
    counter.record();

    // Assert
    assert_eq!(counter, shared);
    assert_eq!(shared.count(), 1);
    assert_ne!(counter, other);
}

#[test]
fn an_expansion_may_read_a_listed_node_only_when_it_has_one_output() {
    // Arrange
    let mut sources = sources();
    let definition = &mut sources.graphs[0].candidate.graph.nodes[0];
    let mut second = definition.outputs[0].clone();
    second.name = "extra".into();
    definition.outputs.push(second);

    // Act
    let OrchestratorTurn { scope, .. } = sources.into_turn();

    // Assert
    let graph = scope.graph("graph-1").expect("listed");
    assert_eq!(graph.nodes["first"].output, None);
    assert!(graph.nodes["first"].is_top_level);
    assert!(graph.nodes["second"].output.is_some());
    assert!(!graph.nodes["second"].is_top_level);
}

#[test]
fn a_turn_claims_exactly_the_events_its_bounded_brief_lists() {
    // Arrange
    let mut sources = sources();
    sources.events = (0..20)
        .map(|id| {
            (
                id,
                ag_protocol::OrchestratorBriefEvent {
                    excerpt: "Built.".into(),
                    graph: "graph-1".into(),
                    kind: ag_protocol::OrchestratorBriefEventKind::NodeSucceeded,
                    node: Some(format!("n{id}")),
                },
            )
        })
        .collect();
    sources.omitted_events = 3;

    // Act
    let OrchestratorTurn { brief, scope } = sources.into_turn();

    // Assert
    assert_eq!(brief.events.len(), OrchestratorBrief::MAX_EVENTS);
    assert_eq!(scope.events, (0..16).collect::<Vec<i64>>());
    assert_eq!(brief.omitted_events, Some(7));
}

#[tokio::test]
async fn a_session_whose_orchestration_cannot_be_read_gets_no_brief() {
    // Arrange
    let (mut app, directory) = crate::app::orchestrator::tests::orchestrated_app(None).await;
    let mut failing = ag_store::MockSessionOrchestrationRepository::new();
    failing.expect_load_session_orchestration().returning(|_| {
        Err(ag_store::DbError::InvalidData {
            entity: "session orchestration",
            reason: "unavailable".into(),
        })
    });
    app.services
        .set_session_orchestration_repository(std::sync::Arc::new(failing));

    // Act
    let turn = app
        .services
        .orchestrator_turn(&SessionId::from("sess"), directory.path())
        .await;

    // Assert
    assert_eq!(turn, None);
}

/// A repository of `sess` whose graph `graph` has the writing nodes
/// `first`, which runs, `second`, which succeeded, and `third`, which
/// writes in its own task worktree, beside the reading node `reader`; and
/// whose graph `gone` has no progress any more.
fn writing_graphs(
    labels: Result<BTreeMap<String, String>, ag_store::DbError>,
) -> MockGraphRepository {
    let view = graph_view();
    let mut graph = view.graphs[0].clone();
    let mut progress = view.progress.expect("progress");
    let template = graph.nodes[0].clone();
    let template_progress = progress.nodes[0].clone();
    graph.nodes.clear();
    progress.nodes.clear();
    for (id, access, status, env_id) in [
        (
            "first",
            GraphWorkspaceAccess::ExclusiveWrite,
            GraphNodeStatus::Running,
            None,
        ),
        (
            "second",
            GraphWorkspaceAccess::ExclusiveWrite,
            GraphNodeStatus::Succeeded,
            None,
        ),
        (
            "third",
            GraphWorkspaceAccess::ExclusiveWrite,
            GraphNodeStatus::Queued,
            Some(EnvId::TaskWorktree(TaskWorktreeId {
                session_id: "sess".into(),
                worktree_id: "own".into(),
            })),
        ),
        (
            "reader",
            GraphWorkspaceAccess::SharedRead,
            GraphNodeStatus::Running,
            None,
        ),
    ] {
        let mut node = template.clone();
        node.id = id.into();
        node.execution.workspace_access = access;
        if let Some(env_id) = env_id {
            node.env_id = env_id;
        }
        graph.nodes.push(node);
        let mut node_progress = template_progress.clone();
        node_progress.node_id = id.into();
        node_progress.status = status;
        progress.nodes.push(node_progress);
    }
    let mut gone = graph.clone();
    gone.id = "gone".into();
    let mut repository = MockGraphRepository::new();
    repository
        .expect_list_graphs()
        .returning(move |_| Ok(vec![graph.clone(), gone.clone()]));
    repository
        .expect_progress()
        .returning(move |graph_id| Ok((graph_id == "graph").then(|| progress.clone())));
    repository
        .expect_graph_labels()
        .return_once(move |_| labels);

    repository
}

#[tokio::test]
async fn the_session_worktree_writers_are_its_unsettled_nodes_that_write_there() {
    // Arrange
    let (mut app, _directory) = crate::app::orchestrator::tests::orchestrated_app(None).await;
    let mut readings = Vec::new();
    let labels = [
        Ok(BTreeMap::from([(
            "graph".to_string(),
            "Survey".to_string(),
        )])),
        Err(ag_store::DbError::InvalidData {
            entity: "graph",
            reason: "unavailable".into(),
        }),
    ];

    // Act: name the writers, once with the graph's label and once when the
    // labels cannot be read.
    for labels in labels {
        app.services
            .set_graph_repository(Arc::new(writing_graphs(labels)));
        readings.push(
            app.services
                .session_worktree_writers(&SessionId::from("sess"))
                .await,
        );
    }

    // Assert
    assert_eq!(
        readings,
        [
            vec!["`first` of `Survey`".to_string()],
            vec!["`first` of `graph`".to_string()],
        ]
    );
}

#[tokio::test]
async fn a_session_whose_graphs_cannot_be_read_names_no_writer() {
    // Arrange
    let (mut app, _directory) = crate::app::orchestrator::tests::orchestrated_app(None).await;
    let mut repository = MockGraphRepository::new();
    repository.expect_list_graphs().returning(|_| {
        Err(ag_store::DbError::InvalidData {
            entity: "graph",
            reason: "unavailable".into(),
        })
    });
    app.services.set_graph_repository(Arc::new(repository));

    // Act
    let writers = app
        .services
        .session_worktree_writers(&SessionId::from("sess"))
        .await;

    // Assert
    assert_eq!(writers, Vec::<String>::new());
}
