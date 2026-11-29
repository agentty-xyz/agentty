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
use crate::app::cargo_cache::CargoCacheWarmer;
use crate::app::graph_activity::GraphActivityRegistry;
use crate::app::orchestrator_brief::{
    OrchestratorBriefSource, OrchestratorScope, OrchestratorTurn,
};
use crate::app::service::HarnessModels;
use crate::app::service::test_support::accepting_session_commands;
use crate::domain::agent::{AgentKind, AgentModel, AgentSelection};
use crate::domain::session::{SessionId, Status};
use crate::domain::transient_message::GeneratedTurnLabels;
use crate::infra::db::AppRepositories;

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
            scope: OrchestratorScope::default(),
        })
    }
}

/// Runs one turn of `turn_metadata` whose provider returns two graph
/// directives, one of them malformed, and returns whether the request
/// carried the brief and the transcript after the turn.
async fn run_directing_turn(turn_metadata: TurnMetadata) -> (bool, String) {
    let base_dir = tempdir().expect("temporary directory");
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

            Box::pin(async {
                let mut assistant_message = AgentResponse::plain("Graph 1 waits for a worktree.");
                assistant_message.graph_directives = vec![
                    GraphDirectiveItem::from_value(json!({"calls": null, "graph": "graph-1",
                        "kind": "resume_graph", "label": null, "node": null, "nodes": [],
                        "text": null})),
                    GraphDirectiveItem::from_value(json!("resume everything")),
                ];

                Ok(TurnResult {
                    assistant_message,
                    context_reset: false,
                    harness_report: None,
                    provider_conversation_id: None,
                    usage: ag_contracts::TurnUsage::default(),
                })
            })
        });
    let mut git_client = mock_git_client_detecting_main_repo(base_dir.path().join("main"));
    git_client
        .expect_tracked_worktree_status()
        .returning(|_| Box::pin(async { Ok(String::new()) }));
    git_client
        .expect_diff_stats()
        .returning(|_, _| Box::pin(async { Ok(DiffStats::default()) }));
    git_client
        .expect_is_worktree_clean()
        .returning(|_| Box::pin(async { Ok(true) }));
    let transcript = empty_transcript();
    let context = SessionWorkerContext {
        agentty_root: base_dir.path().to_path_buf(),
        app_event_tx: mpsc::unbounded_channel().0,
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
        orchestrator_briefs: Arc::new(OneGraph),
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

    (briefed, transcript_text(&transcript))
}

#[tokio::test]
async fn a_user_chat_turn_reads_the_brief_and_its_directives_are_refused_with_a_notice() {
    // Arrange
    let user = TurnMetadata {
        is_user_message: true,
        ..default_turn_metadata()
    };

    // Act
    let (briefed, transcript) = Box::pin(run_directing_turn(user)).await;

    // Assert
    assert!(briefed);
    assert!(transcript.contains("Graph 1 waits for a worktree."));
    assert!(transcript.contains(
        "[Graph Refused] The host applied none of this turn's 2 graph directive(s):\n- 1 × \
         `resume_graph`: graph directives are not available yet\n- 1 × a malformed directive"
    ));
    assert!(!transcript.contains("resume everything"));
}

#[tokio::test]
async fn a_generated_turn_reads_no_brief_and_its_directives_are_dropped_unseen() {
    // Arrange
    let mut generated = default_turn_metadata();
    generated.generated_turn = Some(GeneratedTurnLabels::review_comments(1));

    // Act
    let (briefed, transcript) = Box::pin(run_directing_turn(generated)).await;

    // Assert
    assert!(!briefed);
    assert!(transcript.contains("Graph 1 waits for a worktree."));
    assert!(!transcript.contains("[Graph Refused]"));
}
