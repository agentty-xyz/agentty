//! Orchestrator brief assembly and directive scope unit tests.

use std::path::Path;

use ag_protocol::{
    GraphDirective, GraphDirectiveItem, GraphDirectiveKind, GraphDirectiveNode,
    OrchestratorBriefCount, OrchestratorBriefNode, OrchestratorBriefWaitingItem,
    OrchestratorBriefWaitingKind,
};
use ag_session::{
    AgentDefinitionSource, AgentDefinitionSummary, EnvId, ExecutionGraphStatus, GraphBlockedReason,
    GraphNodeStatus, GraphProposalCandidate, SessionDocumentAuthor, SessionDocumentEntry,
    SessionDocumentEntryKind, TaskWorktreeId,
};
use ag_worker::GraphWriterUse;
use async_trait::async_trait;

use super::{
    BriefGraph, BriefSources, DirectiveRefusal, OrchestratorBriefSource, OrchestratorTurn,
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
        is_automatic_turn_cap_announced: false,
        is_enabled: true,
        provider_call_allotted_count: 48,
        provider_call_pool_limit: SessionOrchestration::DEFAULT_PROVIDER_CALL_POOL,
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
        calls_left: 12,
        candidate: GraphProposalCandidate {
            graph,
            label: Some(label.into()),
            ordinal: Some(ordinal),
            shares_label: false,
            status,
        },
        progress,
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
            brief_graph("research", 1, "research", ExecutionGraphStatus::Blocked),
            brief_graph("build", 2, "build", ExecutionGraphStatus::Completed),
        ],
        is_partial: false,
        omitted_graphs: 1,
        orchestration: orchestration(),
        waiting: vec![(Some("research".into()), question), (None, proposal)],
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
                status: "failed".into(),
                waiting: None,
            },
            OrchestratorBriefNode {
                agent: Some("planner".into()),
                environment: Some("own worktree".into()),
                error: None,
                id: "second".into(),
                parent: Some("first".into()),
                status: "pending".into(),
                waiting: Some(
                    "Waiting for a worktree (10 of 10 in use); Waiting for build capacity (2 of 2 \
                     writers running)"
                        .into()
                ),
            },
        ]
    );
    // A settled graph lists only its nodes' identifiers and statuses.
    assert_eq!(
        brief.graphs[1].nodes[1],
        OrchestratorBriefNode {
            id: "second".into(),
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
    assert_eq!(brief.directive_kinds, []);
}

#[test]
fn every_handle_a_brief_lists_validates_in_a_directive() {
    // Arrange
    let OrchestratorTurn { brief, mut scope } = sources().into_turn();
    scope.kinds = ALL_KINDS.to_vec();

    // Act, Assert
    for graph in &brief.graphs {
        let scoped = scope.graph(&graph.handle).expect("listed graph");
        assert_eq!(scoped.revision, graph.revision);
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

    // Act, Assert
    assert_eq!(
        scope.check(&directive(
            GraphDirectiveKind::ResumeGraph,
            Some("graph-1"),
            None,
            None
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
        DirectiveRefusal::KindUnavailable,
        DirectiveRefusal::UnknownAgent,
        DirectiveRefusal::UnknownGraph,
        DirectiveRefusal::UnknownNode,
        DirectiveRefusal::UnexpectedGraph,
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
            "cancelled",
            "withdrawn"
        ]
    );
}

#[test]
fn a_flood_of_directives_writes_a_notice_of_bounded_length() {
    // Arrange
    let OrchestratorTurn { scope, .. } = sources().into_turn();
    let resume = GraphDirectiveItem::Directive(directive(
        GraphDirectiveKind::ResumeGraph,
        Some("graph-1"),
        None,
        None,
    ));
    let malformed = GraphDirectiveItem::from_value(serde_json::json!({"kind": "resume_graph"}));
    let mut flood = vec![resume.clone(), malformed, resume];
    flood.extend(std::iter::repeat_n(
        GraphDirectiveItem::from_value(serde_json::json!(1)),
        5000,
    ));

    // Act
    let notice = super::refusal_notice(&scope, &flood);
    let (read, past_bound) = super::turn_directives(&flood);

    // Assert
    assert_eq!((read.len(), past_bound), (8, 4995));
    assert_eq!(
        notice,
        "The host applied none of this turn's 5003 graph directive(s):\n- 2 × `resume_graph`: \
         graph directives are not available yet\n- 6 × a malformed directive\n- 4995 more past \
         the limit of 8 per response"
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
