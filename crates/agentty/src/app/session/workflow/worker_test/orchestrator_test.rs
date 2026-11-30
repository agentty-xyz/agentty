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
use crate::app::automatic_turn::AUTOMATIC_DIRECTIVE_KINDS;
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

    async fn automatic_turn(
        &self,
        session_id: &SessionId,
        folder: &Path,
        batch_id: &str,
    ) -> Option<OrchestratorTurn> {
        let mut turn = self.orchestrator_turn(session_id, folder).await?;
        // The automatic brief, told apart from the user's by its count.
        turn.brief.omitted_graphs = 7;
        turn.scope.kinds = AUTOMATIC_DIRECTIVE_KINDS.to_vec();
        turn.scope.automatic_batch = Some(batch_id.to_string());

        Some(turn)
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

    async fn automatic_turn(&self, _: &SessionId, _: &Path, _: &str) -> Option<OrchestratorTurn> {
        None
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
    let db = AppRepositories::in_memory().await.expect("db");
    insert_in_progress_test_session(&db).await;

    Box::pin(run_turn_in(
        db,
        turn_metadata,
        briefs,
        (directives, false),
        steers,
    ))
    .await
    .0
}

/// What the provider received for one turn: its permission mode, the calls
/// its budget allowed, and how many graphs its brief left out.
#[derive(Debug, Default, Eq, PartialEq)]
struct ObservedRequest {
    calls: Option<usize>,
    omitted_graphs: Option<u32>,
    permission_mode: Option<ag_contracts::PermissionMode>,
}

/// A provider channel for one turn that answers with `directives`, or
/// fails when `fails`, recording whether the request carried the user
/// brief and what else it carried, and steering a later message into the
/// turn through `steering`, when given.
fn observing_channel(
    (observed, seen): (Arc<Mutex<bool>>, Arc<Mutex<ObservedRequest>>),
    steering: Option<SteeredPrompts>,
    directives: Vec<serde_json::Value>,
    fails: bool,
) -> MockAgentChannel {
    let mut channel = MockAgentChannel::new();
    channel
        .expect_run_turn()
        .once()
        .returning(move |_, request, _| {
            *observed.lock().expect("briefed") = request
                .orchestrator_brief
                .as_ref()
                .is_some_and(|brief| brief.omitted_graphs == 3);
            *seen.lock().expect("request") = ObservedRequest {
                calls: request
                    .provider_call_budget
                    .as_ref()
                    .map(ag_contracts::ProviderCallBudget::remaining),
                omitted_graphs: request
                    .orchestrator_brief
                    .as_ref()
                    .map(|brief| brief.omitted_graphs),
                permission_mode: Some(request.permission_mode),
            };
            // A later message reaches the running turn.
            if let Some(steering) = &steering {
                steering.record();
            }
            let directives = directives.clone();

            Box::pin(async move {
                if fails {
                    return Err(ag_contracts::AgentError::Backend(
                        "the provider is down".into(),
                    ));
                }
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

    channel
}

/// Runs one turn of `turn_metadata` in the session of `db`, like
/// [`run_turn`], whose provider returns `directives`, or fails when
/// `fails` is set, and returns what the turn left and what its request
/// carried.
async fn run_turn_in(
    db: AppRepositories,
    turn_metadata: TurnMetadata,
    briefs: Arc<dyn OrchestratorBriefSource>,
    (directives, fails): (Vec<serde_json::Value>, bool),
    steers: bool,
) -> (DirectingTurn, ObservedRequest) {
    let base_dir = tempdir().expect("temporary directory");
    let steered_prompts = SteeredPrompts::default();
    let briefed = Arc::new(Mutex::new(false));
    let request_seen = Arc::new(Mutex::new(ObservedRequest::default()));
    let channel = observing_channel(
        (Arc::clone(&briefed), Arc::clone(&request_seen)),
        steers.then(|| steered_prompts.clone()),
        directives,
        fails,
    );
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

    let ran = run_channel_turn(
        &context,
        auto_commit_run_client(),
        turn_metadata,
        AgentRequestKind::SessionResume,
        None,
        "What is running?".into(),
    )
    .await;
    assert_eq!(ran.is_err(), fails);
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

    let observed = std::mem::take(&mut *request_seen.lock().expect("request"));

    (
        DirectingTurn {
            briefed,
            pending,
            signaled,
            transcript: transcript_text(&transcript),
        },
        observed,
    )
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

/// What one automatic turn left: what its request carried, the batches
/// its directives were recorded under, its stored state, and the events
/// the user's next brief shows.
struct AutomaticRun {
    batches: Vec<String>,
    request: ObservedRequest,
    state: String,
    transcript: String,
    user_events: usize,
}

/// The store of an orchestrated `sess1` whose automatic turn `auto` holds
/// one settlement, with its pool.
async fn claimed_automatic_session() -> (AppRepositories, sqlx::SqlitePool) {
    let (db, pool) = AppRepositories::in_memory_with_pool().await.expect("db");
    insert_in_progress_test_session(&db).await;
    for statement in [
        "INSERT INTO session_orchestration (session_id, enabled_at) VALUES ('sess1', 0)",
        "INSERT INTO session_orchestration_event (session_id, kind, graph_id, execution, \
         is_announced, created_at) VALUES ('sess1', 'node_failed', 'graph', 'x', 1, 1)",
    ] {
        sqlx::query(statement)
            .execute(&pool)
            .await
            .expect("an orchestrated session with a settlement");
    }
    let claim = db
        .session_orchestration()
        .claim_automatic_turn("sess1", "auto", 16)
        .await
        .expect("claim");
    assert!(matches!(
        claim,
        ag_store::AutomaticTurnClaim::Claimed { ordinal: 1, .. }
    ));

    (db, pool)
}

/// The metadata of the automatic turn `auto`.
fn automatic_metadata() -> TurnMetadata {
    TurnMetadata {
        generated_turn: Some(GeneratedTurnLabels {
            active: "Reviewing graph results...".into(),
            queued: "review graph results".into(),
        }),
        orchestrator: Some(Box::new(OrchestratorScope {
            automatic_batch: Some("auto".into()),
            ..OrchestratorScope::default()
        })),
        ..default_turn_metadata()
    }
}

/// The state the automatic turn `auto` is stored in.
async fn automatic_state(pool: &sqlx::SqlitePool) -> String {
    sqlx::query_scalar(
        "SELECT state FROM session_orchestration_automatic_turn WHERE batch_id = 'auto'",
    )
    .fetch_one(pool)
    .await
    .expect("the automatic turn")
}

/// Runs the claimed automatic turn `auto` of `sess1`, whose provider sends
/// one `resume_graph` directive, or fails when `fails`.
async fn run_automatic_turn(fails: bool) -> AutomaticRun {
    let (db, pool) = claimed_automatic_session().await;
    let automatic = automatic_metadata();
    let resume = json!({"calls": null, "graph": "graph-1", "kind": "resume_graph",
        "label": null, "node": null, "nodes": [], "text": null});
    let repositories = db.clone();
    let (turn, request) = Box::pin(run_turn_in(
        db,
        automatic,
        Arc::new(OneGraph),
        (vec![resume], fails),
        false,
    ))
    .await;
    let batches = repositories
        .session_orchestration()
        .orchestrator_directives("sess1", OrchestratorDirectiveState::Pending)
        .await
        .expect("directives")
        .into_iter()
        .map(|record| record.key.batch_id)
        .collect();
    let state = automatic_state(&pool).await;
    let user_events = repositories
        .session_orchestration()
        .unclaimed_orchestration_events("sess1", 16)
        .await
        .expect("events")
        .0
        .len();

    AutomaticRun {
        batches,
        request,
        state,
        transcript: turn.transcript,
        user_events,
    }
}

#[tokio::test]
async fn an_automatic_turn_runs_read_only_on_its_own_brief_and_records_under_its_batch() {
    // Act
    let run = Box::pin(run_automatic_turn(false)).await;

    // Assert
    // It never edits, and spends at most the calls it allotted.
    assert_eq!(
        run.request,
        ObservedRequest {
            calls: Some(3),
            omitted_graphs: Some(7),
            permission_mode: Some(ag_contracts::PermissionMode::ReadOnly),
        }
    );
    assert_eq!(run.batches, ["auto"]);
    assert_eq!(run.state, "finished");
    assert_eq!(run.user_events, 0);
    assert!(!run.transcript.contains("[Automatic Turn]"));
}

#[tokio::test]
async fn an_automatic_turn_that_fails_gives_its_events_to_the_next_user_turn() {
    // Act
    let run = Box::pin(run_automatic_turn(true)).await;

    // Assert
    assert_eq!(run.batches, Vec::<String>::new());
    assert_eq!(run.state, "released");
    assert_eq!(run.user_events, 1);
    assert!(run.transcript.contains(
        "[Automatic Turn] The automatic turn ended before it finished. Your next message's status \
         shows the settlements it held."
    ));
}

#[test]
fn an_automatic_turn_withholds_its_branch_effects_and_other_turns_keep_theirs() {
    // Arrange
    let automatic = TurnMetadata {
        orchestrator: Some(Box::new(OrchestratorScope {
            automatic_batch: Some("auto".into()),
            ..OrchestratorScope::default()
        })),
        ..default_turn_metadata()
    };
    let effects = super::super::super::post_turn::BranchEffects::Run;

    // Act
    let withheld = super::super::super::turn::branch_effects_of(&automatic, effects);
    let kept = super::super::super::turn::branch_effects_of(&default_turn_metadata(), effects);

    // Assert
    assert_eq!(
        withheld,
        super::super::super::post_turn::BranchEffects::Withheld
    );
    assert_eq!(kept, effects);
}

#[tokio::test]
async fn an_automatic_turn_skipped_before_it_runs_gives_its_events_to_the_next_user_turn() {
    // Arrange
    let (db, pool) = claimed_automatic_session().await;
    let transcript = empty_transcript();
    let context = SessionWorkerContext {
        db,
        session_id: "sess1".into(),
        transcript: Arc::clone(&transcript),
        ..super::support::queue_helper_context(Arc::default()).await
    };
    let command = super::super::SessionCommand::Run {
        operation_id: "auto".into(),
        request_kind: AgentRequestKind::SessionResume,
        replay_transcript: None,
        prompt: "Follow up".into(),
        turn_metadata: automatic_metadata(),
    };

    // Act
    super::super::SessionWorkerService::complete_skipped_session_command(&context, &command).await;

    // Assert
    assert_eq!(automatic_state(&pool).await, "released");
    assert!(transcript_text(&transcript).contains("[Automatic Turn] The automatic turn ended"));
}

#[tokio::test]
async fn an_automatic_turn_whose_brief_cannot_be_read_still_runs_read_only() {
    // Arrange: `AskingGraph` builds no automatic brief.
    let (db, _pool) = claimed_automatic_session().await;

    // Act
    let (_, request) = Box::pin(run_turn_in(
        db,
        automatic_metadata(),
        Arc::new(AskingGraph),
        (Vec::new(), false),
        false,
    ))
    .await;

    // Assert
    assert_eq!(
        request,
        ObservedRequest {
            calls: Some(3),
            omitted_graphs: None,
            permission_mode: Some(ag_contracts::PermissionMode::ReadOnly),
        }
    );
}
