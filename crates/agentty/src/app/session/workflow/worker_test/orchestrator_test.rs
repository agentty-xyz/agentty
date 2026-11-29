//! Status briefs of orchestrated sessions: only user chat turns read one,
//! and the directives such a turn sends are refused with a notice while the
//! host applies none.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};

use ag_contracts::{AgentRequestKind, MockAgentChannel, TurnResult};
use ag_forge as forge;
use ag_git::DiffStats;
use ag_protocol::{AgentResponse, GraphDirectiveItem, OrchestratorBrief};
use ag_worker::SessionRunClient;
use async_trait::async_trait;
use serde_json::json;
use tempfile::tempdir;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::super::super::turn::run_channel_turn;
use super::super::{SessionWorkerContext, TurnMetadata};
use super::support::{
    auto_commit_run_client, default_turn_metadata, empty_transcript,
    insert_in_progress_test_session, mock_fs_client_with_existing_directories,
    mock_git_client_detecting_main_repo, transcript_text,
};
use crate::app::AppEvent;
use crate::app::cargo_cache::CargoCacheWarmer;
use crate::app::graph_activity::GraphActivityRegistry;
use crate::app::orchestrator_brief::{
    APPLIED_DIRECTIVE_KINDS, OrchestratorBriefSource, OrchestratorScope, OrchestratorTurn,
    ScopedGraph, ScopedNode, SteeredPrompts, TurnOrchestration,
};
use crate::app::service::HarnessModels;
use crate::app::service::test_support::accepting_session_commands;
use crate::domain::agent::{AgentKind, AgentModel, AgentSelection};
use crate::domain::session::{SessionId, Status};
use crate::domain::transient_message::GeneratedTurnLabels;
use crate::infra::db::{AppRepositories, OrchestratorDirectiveState};

/// A session that orchestrates its graphs, whose brief shows one graph.
struct OneGraph;

#[async_trait]
impl OrchestratorBriefSource for OneGraph {
    async fn orchestrator_turn(&self, _: &SessionId, _: &Path) -> Option<OrchestratorTurn> {
        Some(OrchestratorTurn {
            brief: OrchestratorBrief {
                omitted_graphs: 3,
                ..OrchestratorBrief::default()
            },
            scope: OrchestratorScope {
                graphs: [(
                    "graph-1".to_string(),
                    ScopedGraph {
                        budget_id: None,
                        graph_id: "graph".into(),
                        nodes: std::collections::BTreeMap::new(),
                        revision: std::num::NonZeroU64::MIN,
                        status: ag_session::ExecutionGraphStatus::Paused,
                    },
                )]
                .into(),
                kinds: APPLIED_DIRECTIVE_KINDS.to_vec(),
                ..OrchestratorScope::default()
            },
        })
    }
}

/// `OneGraph`'s graph, with its node `asking` waiting for an answer.
fn asking_graph() -> ScopedGraph {
    let asking = ag_session::GraphExecutionRef::UtilityRun {
        run_id: "asking".into(),
    };

    ScopedGraph {
        budget_id: None,
        graph_id: "graph".into(),
        nodes: [(
            "asking".to_string(),
            ScopedNode {
                execution: Some(asking.clone()),
                in_own_worktree: false,
                is_top_level: true,
                output: None,
                outputs: Vec::new(),
                question: Some(asking),
                status: ag_session::GraphNodeStatus::AwaitingAnswers,
            },
        )]
        .into(),
        revision: std::num::NonZeroU64::MIN,
        status: ag_session::ExecutionGraphStatus::Running,
    }
}

/// A session that orchestrates one graph whose node `asking` waits for an
/// answer.
struct AskingGraph;

#[async_trait]
impl OrchestratorBriefSource for AskingGraph {
    async fn orchestrator_turn(&self, _: &SessionId, _: &Path) -> Option<OrchestratorTurn> {
        Some(OrchestratorTurn {
            brief: OrchestratorBrief {
                omitted_graphs: 3,
                ..OrchestratorBrief::default()
            },
            scope: OrchestratorScope {
                graphs: [("graph-1".to_string(), asking_graph())].into(),
                kinds: APPLIED_DIRECTIVE_KINDS.to_vec(),
                ..OrchestratorScope::default()
            },
        })
    }
}

/// What one directing turn left: whether its request carried the brief,
/// its transcript, how many directives it recorded pending, and whether it
/// told the app to apply them.
struct DirectingTurn {
    briefed: bool,
    pending: usize,
    signaled: bool,
    transcript: String,
}

/// A Git boundary over a clean worktree of the main repository `main`.
fn clean_git_client(main: &Path) -> ag_git::MockGitClient {
    let mut git_client = mock_git_client_detecting_main_repo(main.to_path_buf());
    git_client
        .expect_tracked_worktree_status()
        .returning(|_| Box::pin(async { Ok(String::new()) }));
    git_client
        .expect_diff_stats()
        .returning(|_, _| Box::pin(async { Ok(DiffStats::default()) }));
    git_client
        .expect_is_worktree_clean()
        .returning(|_| Box::pin(async { Ok(true) }));

    git_client
}

/// Runs one turn of `turn_metadata` whose provider returns two graph
/// directives, one of them malformed, and returns whether the request
/// carried the brief and the transcript after the turn.
async fn run_directing_turn(turn_metadata: TurnMetadata, sends_malformed: bool) -> DirectingTurn {
    let mut directives = vec![
        json!({"calls": null, "graph": "graph-1", "kind": "resume_graph", "label": null,
            "node": null, "nodes": [], "text": null}),
        json!("resume everything"),
    ];
    directives.truncate(if sends_malformed { 2 } else { 1 });

    Box::pin(run_turn(
        turn_metadata,
        Arc::new(OneGraph),
        directives,
        false,
    ))
    .await
}

/// Runs one turn of `turn_metadata` that answers `asking` with the user's
/// message, with a later prompt steered into it when `steers`.
async fn run_forwarding_turn(turn_metadata: TurnMetadata, steers: bool) -> DirectingTurn {
    let forward = json!({"calls": null, "graph": "graph-1", "kind": "answer_node",
        "label": null, "node": "asking", "nodes": [], "text": null});

    Box::pin(run_turn(
        turn_metadata,
        Arc::new(AskingGraph),
        vec![forward],
        steers,
    ))
    .await
}

/// Runs one turn of `turn_metadata` in a session whose briefs come from
/// `briefs`, whose provider returns `directives`, with a prompt steered
/// into it when `steers`, and returns what the turn left.
async fn run_turn(
    turn_metadata: TurnMetadata,
    briefs: Arc<dyn OrchestratorBriefSource>,
    directives: Vec<serde_json::Value>,
    steers: bool,
) -> DirectingTurn {
    let base_dir = tempdir().expect("temporary directory");
    let steered_prompts = SteeredPrompts::default();
    let steering = steered_prompts.clone();
    let db = AppRepositories::in_memory().await.expect("db");
    insert_in_progress_test_session(&db).await;
    let briefed = Arc::new(Mutex::new(false));
    let mut channel = MockAgentChannel::new();
    let observed = Arc::clone(&briefed);
    channel
        .expect_run_turn()
        .once()
        .returning(move |_, request, _| {
            *observed.lock().expect("briefed") = request
                .orchestrator_brief
                .as_ref()
                .is_some_and(|brief| brief.omitted_graphs == 3);
            // A later message reaches the running turn.
            if steers {
                steering.record();
            }
            let directives = directives.clone();

            Box::pin(async move {
                let mut assistant_message = AgentResponse::plain("Graph 1 waits for a worktree.");
                assistant_message.graph_directives = directives
                    .into_iter()
                    .map(GraphDirectiveItem::from_value)
                    .collect();

                Ok(TurnResult {
                    assistant_message,
                    context_reset: false,
                    harness_report: None,
                    provider_conversation_id: None,
                    usage: ag_contracts::TurnUsage::default(),
                })
            })
        });
    let git_client = clean_git_client(&base_dir.path().join("main"));
    let transcript = empty_transcript();
    let (app_event_tx, mut app_events) = mpsc::unbounded_channel();
    let repositories = db.clone();
    let context = SessionWorkerContext {
        agentty_root: base_dir.path().to_path_buf(),
        app_event_tx,
        available_agent_kinds: Arc::from(AgentKind::ALL),
        branch_operation_lock: Arc::new(tokio::sync::Mutex::new(())),
        cancel_token: Arc::new(Mutex::new(CancellationToken::new())),
        cargo_cache: CargoCacheWarmer::default(),
        child_pid: Arc::new(Mutex::new(None)),
        clock: Arc::new(crate::infra::clock::RealClock),
        db,
        folder: base_dir.path().to_path_buf(),
        fs_client: Arc::new(mock_fs_client_with_existing_directories()),
        git_client: Arc::new(git_client),
        graph_activity: GraphActivityRegistry::default(),
        harness_models: HarnessModels::default(),
        orchestration: TurnOrchestration {
            briefs,
            steered: steered_prompts,
        },
        queued_messages: Arc::new(Mutex::new(VecDeque::new())),
        review_request_client: Arc::new(forge::MockReviewRequestClient::new()),
        session_agent: AgentSelection::new(AgentKind::Antigravity, AgentModel::Gemini38Flash),
        session_commands: accepting_session_commands(),
        session_id: "sess1".into(),
        session_run: SessionRunClient::from_channel("sess1".to_string(), Arc::new(channel)),
        session_update_versions: Arc::default(),
        status: Arc::new(Mutex::new(Status::InProgress)),
        transcript: Arc::clone(&transcript),
    };

    run_channel_turn(
        &context,
        auto_commit_run_client(),
        turn_metadata,
        AgentRequestKind::SessionResume,
        None,
        "What is running?".into(),
    )
    .await
    .expect("turn");
    let briefed = *briefed.lock().expect("briefed");
    let pending = repositories
        .session_orchestration()
        .orchestrator_directives("sess1", OrchestratorDirectiveState::Pending)
        .await
        .expect("directives")
        .len();
    let mut signaled = false;
    while let Ok(event) = app_events.try_recv() {
        signaled |= matches!(event, AppEvent::OrchestratorDirectivesRecorded(_));
    }

    DirectingTurn {
        briefed,
        pending,
        signaled,
        transcript: transcript_text(&transcript),
    }
}

#[tokio::test]
async fn a_user_chat_turn_reads_the_brief_and_its_directives_are_refused_with_a_notice() {
    // Arrange
    let user = TurnMetadata {
        is_user_message: true,
        ..default_turn_metadata()
    };

    // Act
    let turn = Box::pin(run_directing_turn(user, true)).await;

    // Assert
    assert!(turn.briefed);
    assert!(turn.transcript.contains("Graph 1 waits for a worktree."));
    assert!(turn.transcript.contains(
        "[Graph Refused] The host refused 1 of this turn's 2 graph directive(s):\n- 1 × a \
         malformed directive"
    ));
    assert!(!turn.transcript.contains("resume everything"));
    assert_eq!(turn.pending, 1);
    assert!(turn.signaled);
}

#[tokio::test]
async fn a_generated_turn_reads_no_brief_and_its_directives_are_dropped_unseen() {
    // Arrange
    let mut generated = default_turn_metadata();
    generated.generated_turn = Some(GeneratedTurnLabels::review_comments(1));

    // Act
    let turn = Box::pin(run_directing_turn(generated, true)).await;

    // Assert
    assert!(!turn.briefed);
    assert!(turn.transcript.contains("Graph 1 waits for a worktree."));
    assert!(!turn.transcript.contains("[Graph Refused]"));
    assert_eq!(turn.pending, 0);
    assert!(!turn.signaled);
}

#[tokio::test]
async fn a_user_chat_turn_whose_directives_all_pass_writes_no_refusal() {
    // Arrange
    let user = TurnMetadata {
        is_user_message: true,
        ..default_turn_metadata()
    };

    // Act
    let turn = Box::pin(run_directing_turn(user, false)).await;

    // Assert
    assert!(!turn.transcript.contains("[Graph Refused]"));
    assert_eq!(turn.pending, 1);
    assert!(turn.signaled);
}

#[tokio::test]
async fn only_a_plain_unsteered_message_of_the_user_is_forwarded_to_a_node() {
    // Arrange
    let plain = || TurnMetadata {
        forwards_prompt: true,
        is_user_message: true,
        ..default_turn_metadata()
    };
    // A question answer is the user's turn, but its prompt quotes the
    // questions the model wrote.
    let question_answer = TurnMetadata {
        forwards_prompt: false,
        is_user_message: true,
        ..default_turn_metadata()
    };

    // Act
    let forwarded = Box::pin(run_forwarding_turn(plain(), false)).await;
    let steered = Box::pin(run_forwarding_turn(plain(), true)).await;
    let answered_questions = Box::pin(run_forwarding_turn(question_answer, false)).await;

    // Assert
    assert_eq!(forwarded.pending, 1);
    assert!(!forwarded.transcript.contains("[Graph Refused]"));
    for refused in [steered, answered_questions] {
        assert!(refused.briefed);
        assert_eq!(refused.pending, 0);
        assert!(!refused.signaled);
        assert!(
            refused.transcript.contains(
                "only a message the user wrote in this turn, unchanged, can be forwarded"
            )
        );
    }
}
