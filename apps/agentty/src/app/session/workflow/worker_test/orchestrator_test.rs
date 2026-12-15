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
use super::super::{SessionWorkerContext, SessionWorkerService, TurnMetadata};
use super::support::{
    auto_commit_run_client, default_turn_metadata, empty_transcript,
    insert_in_progress_test_session, mock_fs_client_with_existing_directories,
    mock_git_client_detecting_main_repo, queued_message, transcript_text,
};
use crate::app::AppEvent;
use crate::app::automatic_turn::AUTOMATIC_DIRECTIVE_KINDS;
use crate::app::cargo_cache::CargoCacheWarmer;
use crate::app::graph_activity::GraphActivityRegistry;
use crate::app::orchestrator_brief::{
    APPLIED_DIRECTIVE_KINDS, OrchestratorBriefSource, OrchestratorScope, OrchestratorTurn,
    ScopedGraph, ScopedNode, SteeredPrompts, TurnOrchestration,
};
use crate::app::service::test_support::accepting_session_commands;
use crate::app::service::{HarnessModels, WorkHold};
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
        // The automatic brief, told apart from the user's by its count. It
        // lists the one event the claimed turn holds, and leaves the batch
        // for the worker to mark.
        turn.brief.omitted_graphs = 7;
        turn.scope.kinds = AUTOMATIC_DIRECTIVE_KINDS.to_vec();
        turn.scope.events = vec![1];
        assert_eq!(batch_id, "auto");

        Some(turn)
    }

    async fn session_worktree_writers(&self, _: &SessionId) -> Vec<String> {
        Vec::new()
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

    async fn session_worktree_writers(&self, _: &SessionId) -> Vec<String> {
        Vec::new()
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

/// A Git boundary over a worktree of the main repository `main` that holds
/// uncommitted changes, and that fails any test asking it to commit them.
fn dirty_git_client(main: &Path) -> ag_git::MockGitClient {
    let mut git_client = mock_git_client_detecting_main_repo(main.to_path_buf());
    git_client
        .expect_tracked_worktree_status()
        .returning(|_| Box::pin(async { Ok(" M src/lib.rs".to_string()) }));
    git_client
        .expect_diff_stats()
        .returning(|_, _| Box::pin(async { Ok(DiffStats::default()) }));
    git_client
        .expect_is_worktree_clean()
        .returning(|_| Box::pin(async { Ok(false) }));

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

/// The store of `sess1`, whose orchestrator is on when `is_on`, and off,
/// as the user switched it, otherwise.
async fn orchestrated_session(is_on: bool) -> (AppRepositories, sqlx::SqlitePool) {
    let (db, pool) = AppRepositories::in_memory_with_pool().await.expect("db");
    insert_in_progress_test_session(&db).await;
    sqlx::query(
        "INSERT INTO session_orchestration (session_id, enabled_at, is_enabled) VALUES ('sess1', \
         0, ?)",
    )
    .bind(is_on)
    .execute(&pool)
    .await
    .expect("an orchestrated session");

    (db, pool)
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
    let (db, _pool) = orchestrated_session(true).await;

    Box::pin(run_turn_in(
        db,
        turn_metadata,
        briefs,
        TurnCase::answering(directives),
        steers,
    ))
    .await
    .0
}

/// How one turn of [`run_turn_in`] goes: what the provider answers, whether
/// the provider may be called at all, the session's status when the turn
/// starts, and whether the session worktree has uncommitted changes, so a
/// turn whose branch effects ran would ask the Git boundary to commit them.
struct TurnCase {
    directives: Vec<serde_json::Value>,
    dirty: bool,
    outcome: Outcome,
    status: Status,
}

/// How the provider of one turn ends it.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Outcome {
    /// It answers.
    Answers,
    /// It fails.
    Fails,
    /// The user stops the turn.
    Stopped,
    /// The provider is never asked.
    NeverRuns,
}

impl TurnCase {
    /// A turn whose provider answers with `directives`.
    fn answering(directives: Vec<serde_json::Value>) -> Self {
        Self {
            directives,
            dirty: false,
            outcome: Outcome::Answers,
            status: Status::InProgress,
        }
    }

    /// A turn whose provider ends it as `outcome`.
    fn ending(outcome: Outcome) -> Self {
        Self {
            outcome,
            ..Self::answering(Vec::new())
        }
    }
}

/// What the provider received for one turn: its permission mode, the calls
/// its budget allowed, and how many graphs its brief left out.
#[derive(Debug, Default, Eq, PartialEq)]
struct ObservedRequest {
    calls: Option<usize>,
    omitted_graphs: Option<u32>,
    permission_mode: Option<ag_contracts::PermissionMode>,
    /// Whether the prompt asks to finish review work the user left.
    review_continuation: bool,
}

/// A provider channel for one turn that answers with `directives`, or
/// ends as `outcome` says, recording whether the request carried the user
/// brief and what else it carried, and steering a later message into the
/// turn through `steering`, when given.
fn observing_channel(
    (observed, seen): (Arc<Mutex<bool>>, Arc<Mutex<ObservedRequest>>),
    steering: Option<SteeredPrompts>,
    directives: Vec<serde_json::Value>,
    outcome: Outcome,
) -> MockAgentChannel {
    let mut channel = MockAgentChannel::new();
    channel
        .expect_run_turn()
        .times(usize::from(outcome != Outcome::NeverRuns))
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
                review_continuation: request
                    .prompt
                    .text
                    .contains("unfinished forge review comments"),
            };
            // A later message reaches the running turn.
            if let Some(steering) = &steering {
                steering.record();
            }
            let directives = directives.clone();

            Box::pin(async move {
                if outcome == Outcome::Stopped {
                    return Err(ag_contracts::AgentError::InterruptedByUser(
                        "[Stopped] Turn stopped.".into(),
                    ));
                }
                if outcome == Outcome::Fails {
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
/// [`run_turn`], as `case` says, and returns what the turn left and what
/// its request carried.
async fn run_turn_in(
    db: AppRepositories,
    turn_metadata: TurnMetadata,
    briefs: Arc<dyn OrchestratorBriefSource>,
    case: TurnCase,
    steers: bool,
) -> (DirectingTurn, ObservedRequest) {
    let base_dir = tempdir().expect("temporary directory");
    let steered_prompts = SteeredPrompts::default();
    let briefed = Arc::new(Mutex::new(false));
    let request_seen = Arc::new(Mutex::new(ObservedRequest::default()));
    let channel = observing_channel(
        (Arc::clone(&briefed), Arc::clone(&request_seen)),
        steers.then(|| steered_prompts.clone()),
        case.directives,
        case.outcome,
    );
    // A turn that never runs asks nothing of Git.
    let git_client = if case.outcome == Outcome::NeverRuns {
        ag_git::MockGitClient::new()
    } else if case.dirty {
        dirty_git_client(&base_dir.path().join("main"))
    } else {
        clean_git_client(&base_dir.path().join("main"))
    };
    let transcript = empty_transcript();
    let (app_event_tx, mut app_events) = mpsc::unbounded_channel();
    let repositories = db.clone();
    let context = SessionWorkerContext {
        sync_mcp: super::super::SessionSyncMcp::default(),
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
        delegation: ag_contracts::Delegation::Off,
        harness_models: HarnessModels::default(),
        orchestration: TurnOrchestration {
            briefs,
            steered: steered_prompts,
        },
        queued_messages: Arc::new(Mutex::new(VecDeque::new())),
        queued_message_save_lock: Arc::default(),
        review_request_client: Arc::new(forge::MockReviewRequestClient::new()),
        session_agent: AgentSelection::new(AgentKind::Antigravity, AgentModel::Gemini38Flash),
        session_commands: accepting_session_commands(),
        session_id: "sess1".into(),
        session_run: SessionRunClient::from_channel("sess1".to_string(), Arc::new(channel)),
        session_update_versions: Arc::default(),
        status: Arc::new(Mutex::new(case.status)),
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
    assert_eq!(
        ran.is_err(),
        matches!(case.outcome, Outcome::Fails | Outcome::Stopped)
    );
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
        reads_only: true,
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

/// The batch, position, and reason of each refused directive of `sess1`.
async fn refusals(db: &AppRepositories) -> Vec<(String, u32, String)> {
    db.session_orchestration()
        .orchestrator_directives("sess1", OrchestratorDirectiveState::Refused)
        .await
        .expect("directives")
        .into_iter()
        .map(|record| (record.key.batch_id, record.key.position, record.detail))
        .collect()
}

#[tokio::test]
async fn a_user_chat_turn_that_persists_after_the_orchestrator_went_off_applies_nothing() {
    // Arrange: the turn read its brief while the orchestrator was on, and
    // the user switched it off while the turn ran.
    let (db, _pool) = orchestrated_session(false).await;
    let repositories = db.clone();
    let user = TurnMetadata {
        is_user_message: true,
        reads_only: true,
        ..default_turn_metadata()
    };

    // Act
    let (turn, _) = Box::pin(run_turn_in(
        db,
        user,
        Arc::new(OneGraph),
        TurnCase::answering(vec![resume()]),
        false,
    ))
    .await;

    // Assert: nothing waits to be applied; the app says so as it applies
    // the batch.
    assert!(turn.briefed);
    assert_eq!(turn.pending, 0);
    assert!(turn.signaled);
    let refused = refusals(&repositories).await;
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].1, 0);
    assert_eq!(refused[0].2, ag_store::ORCHESTRATOR_OFF_REFUSAL);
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
async fn a_user_chat_turn_started_as_ordinary_chat_reads_no_brief() {
    // Arrange: the worker started the turn as ordinary chat, and the
    // orchestrator was switched on as it ran.
    let user = TurnMetadata {
        is_user_message: true,
        ..default_turn_metadata()
    };

    // Act
    let turn = Box::pin(run_directing_turn(user, true)).await;

    // Assert
    assert!(!turn.briefed);
    assert_eq!(turn.pending, 0);
}

#[tokio::test]
async fn a_user_chat_turn_whose_directives_all_pass_writes_no_refusal() {
    // Arrange
    let user = TurnMetadata {
        is_user_message: true,
        reads_only: true,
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
        reads_only: true,
        ..default_turn_metadata()
    };
    // A question answer is the user's turn, but its prompt quotes the
    // questions the model wrote.
    let question_answer = TurnMetadata {
        forwards_prompt: false,
        is_user_message: true,
        reads_only: true,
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
/// its directives were recorded under, its stored state, the batch that
/// holds its event, the session's stored questions, its transcript, and
/// the events the user's next brief shows.
struct AutomaticRun {
    batches: Vec<String>,
    claimed_by: Option<String>,
    questions: String,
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
        .claim_automatic_turn("sess1", "auto")
        .await
        .expect("claim");
    assert!(matches!(
        claim,
        ag_store::AutomaticTurnClaim::Claimed { ordinal: 1, .. }
    ));
    db.sessions()
        .update_session_questions("sess1", "[{\"text\":\"Which cache?\"}]")
        .await
        .expect("the user's pending questions");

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

/// Runs the claimed automatic turn `auto` of `sess1` as `case` says, with
/// briefs from `briefs`.
async fn run_automatic_turn(
    case: TurnCase,
    briefs: Arc<dyn OrchestratorBriefSource>,
) -> AutomaticRun {
    let (db, pool) = claimed_automatic_session().await;
    let repositories = db.clone();
    let (turn, request) =
        Box::pin(run_turn_in(db, automatic_metadata(), briefs, case, false)).await;
    let batches = repositories
        .session_orchestration()
        .orchestrator_directives("sess1", OrchestratorDirectiveState::Pending)
        .await
        .expect("directives")
        .into_iter()
        .map(|record| record.key.batch_id)
        .collect();
    let claimed_by =
        sqlx::query_scalar("SELECT claimed_batch_id FROM session_orchestration_event WHERE id = 1")
            .fetch_one(&pool)
            .await
            .expect("the event");
    let questions = sqlx::query_scalar("SELECT questions FROM session WHERE id = 'sess1'")
        .fetch_one(&pool)
        .await
        .expect("the session");
    let user_events = repositories
        .session_orchestration()
        .unclaimed_orchestration_events("sess1", 16)
        .await
        .expect("events")
        .0
        .len();

    AutomaticRun {
        batches,
        claimed_by,
        questions,
        request,
        state: automatic_state(&pool).await,
        transcript: turn.transcript,
        user_events,
    }
}

/// The provider's `resume_graph` directive on `graph-1`.
fn resume() -> serde_json::Value {
    json!({"calls": null, "graph": "graph-1", "kind": "resume_graph", "label": null,
        "node": null, "nodes": [], "text": null})
}

/// The release notice of an automatic turn.
const RELEASED: &str = "[Automatic Turn] The automatic turn ended before it finished. The \
                        settlements it held show in your next message's status while the \
                        orchestrator is on.";

#[tokio::test]
async fn an_automatic_turn_runs_read_only_on_its_own_brief_and_records_under_its_batch() {
    // Arrange: the session worktree holds changes the turn's effects would
    // commit, and the Git boundary fails any commit.
    let case = TurnCase {
        dirty: true,
        ..TurnCase::answering(vec![resume()])
    };

    // Act
    let run = Box::pin(run_automatic_turn(case, Arc::new(OneGraph))).await;

    // Assert
    // It never edits or goes online, makes at most three provider attempts,
    // and its brief is the automatic one.
    assert_eq!(
        run.request,
        ObservedRequest {
            calls: Some(3),
            omitted_graphs: Some(7),
            permission_mode: Some(ag_contracts::PermissionMode::ReadOnlyOffline),
            review_continuation: false,
        }
    );
    // The worker marked it automatic, though its brief did not.
    assert_eq!(run.batches, ["auto"]);
    assert_eq!(run.state, "finished");
    assert_eq!(run.claimed_by.as_deref(), Some("auto"));
    assert_eq!(run.user_events, 0);
    assert!(!run.transcript.contains("[Automatic Turn]"));
}

#[tokio::test]
async fn an_automatic_turn_that_persists_after_the_orchestrator_went_off_applies_nothing() {
    // Arrange: the turn was claimed and read its brief while the
    // orchestrator was on, and the user switched it off while it ran.
    let (db, pool) = claimed_automatic_session().await;
    sqlx::query("UPDATE session_orchestration SET is_enabled = 0, is_automatic_turn_enabled = 0")
        .execute(&pool)
        .await
        .expect("switched off");
    let repositories = db.clone();

    // Act
    let (turn, _) = Box::pin(run_turn_in(
        db,
        automatic_metadata(),
        Arc::new(OneGraph),
        TurnCase::answering(vec![resume()]),
        false,
    ))
    .await;

    // Assert: it finished, applied nothing, and no longer counts.
    assert_eq!(turn.pending, 0);
    assert_eq!(automatic_state(&pool).await, "finished");
    assert_eq!(
        refusals(&repositories).await,
        [(
            "auto".to_string(),
            0,
            ag_store::ORCHESTRATOR_OFF_REFUSAL.to_string()
        )]
    );
    let counted = repositories
        .session_orchestration()
        .load_session_orchestration("sess1")
        .await
        .expect("orchestration")
        .expect("orchestrated")
        .automatic_turn_count;
    assert_eq!(counted, 0);
}

#[tokio::test]
async fn an_automatic_turn_that_fails_gives_its_events_to_the_next_user_turn() {
    // Arrange
    let case = TurnCase {
        outcome: Outcome::Fails,
        ..TurnCase::answering(vec![resume()])
    };

    // Act
    let run = Box::pin(run_automatic_turn(case, Arc::new(OneGraph))).await;

    // Assert
    assert_eq!(run.batches, Vec::<String>::new());
    assert_eq!(run.state, "released");
    assert_eq!(run.claimed_by.as_deref(), Some("auto"));
    assert_eq!(run.user_events, 1);
    assert!(run.transcript.contains(RELEASED));
}

#[tokio::test]
async fn an_automatic_turn_whose_brief_cannot_be_built_never_runs() {
    // Arrange: `AskingGraph` builds no automatic brief.
    let case = TurnCase::ending(Outcome::NeverRuns);

    // Act
    let run = Box::pin(run_automatic_turn(case, Arc::new(AskingGraph))).await;

    // Assert
    assert_eq!(run.request, ObservedRequest::default());
    assert_eq!(run.state, "released");
    assert_eq!(run.user_events, 1);
    assert!(run.transcript.contains(RELEASED));
}

#[tokio::test]
async fn an_automatic_turn_never_runs_over_the_users_questions() {
    // Arrange
    let case = TurnCase {
        status: Status::Question,
        ..TurnCase::ending(Outcome::NeverRuns)
    };

    // Act
    let run = Box::pin(run_automatic_turn(case, Arc::new(OneGraph))).await;

    // Assert
    assert_eq!(run.state, "released");
    assert_eq!(run.questions, "[{\"text\":\"Which cache?\"}]");
    assert!(run.transcript.contains(RELEASED));
}

#[tokio::test]
async fn an_automatic_turn_is_refused_a_directive_kind_it_may_not_send() {
    // Arrange
    let withdraw = json!({"calls": null, "graph": "graph-1", "kind": "withdraw_node",
        "label": null, "node": "api", "nodes": [], "text": null});

    // Act
    let run = Box::pin(run_automatic_turn(
        TurnCase::answering(vec![withdraw]),
        Arc::new(OneGraph),
    ))
    .await;

    // Assert
    assert_eq!(run.batches, Vec::<String>::new());
    assert_eq!(run.state, "finished");
    assert!(run.transcript.contains("[Graph Refused]"));
    assert!(
        run.transcript
            .contains("the host does not apply this kind of directive yet")
    );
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
        sync_mcp: super::super::SessionSyncMcp::default(),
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

#[test]
fn a_message_is_never_steered_into_an_automatic_turn() {
    // Arrange
    let run = |turn_metadata| {
        ag_worker::ScheduledWork::Command(super::super::ScheduledSessionCommand::immediate(
            super::super::SessionCommand::Run {
                operation_id: "turn".into(),
                request_kind: AgentRequestKind::SessionResume,
                replay_transcript: None,
                prompt: "Follow up".into(),
                turn_metadata,
            },
        ))
    };

    // Act
    let user = super::super::SessionWorkerHost::is_chat_turn(&run(default_turn_metadata()));
    let automatic = super::super::SessionWorkerHost::is_chat_turn(&run(automatic_metadata()));

    // Assert
    assert!(user);
    assert!(!automatic);
}

#[tokio::test]
async fn an_automatic_turn_takes_up_no_review_work_the_user_left() {
    // Arrange: a review-comment target the user's last turn left open.
    let (db, _pool) = claimed_automatic_session().await;
    db.reviews()
        .update_session_review_request(
            "sess1",
            Some(super::support::linked_github_review_request()),
        )
        .await
        .expect("linked review request");
    db.reviews()
        .prepare_session_review_comment_turn("sess1", &["thread-1".to_string()])
        .await
        .expect("an open review target");
    let repositories = db.clone();

    // Act
    let (_, request) = Box::pin(run_turn_in(
        db,
        automatic_metadata(),
        Arc::new(OneGraph),
        TurnCase::answering(Vec::new()),
        false,
    ))
    .await;

    // Assert
    assert!(!request.review_continuation);
    assert_eq!(
        repositories
            .reviews()
            .load_session_review_comment_targets("sess1")
            .await
            .expect("targets"),
        ["thread-1"]
    );
}

#[tokio::test]
async fn a_stopped_automatic_turn_gives_its_count_back_and_a_failed_one_keeps_it() {
    // Arrange
    let stopped = TurnCase::ending(Outcome::Stopped);
    let failed = TurnCase::ending(Outcome::Fails);

    // Act
    let mut counts = Vec::new();
    for case in [stopped, failed] {
        let (db, pool) = claimed_automatic_session().await;
        Box::pin(run_turn_in(
            db.clone(),
            automatic_metadata(),
            Arc::new(OneGraph),
            case,
            false,
        ))
        .await;
        let count = db
            .session_orchestration()
            .load_session_orchestration("sess1")
            .await
            .expect("orchestration")
            .expect("orchestrated")
            .automatic_turn_count;
        counts.push((automatic_state(&pool).await, count));
    }

    // Assert
    assert_eq!(
        counts,
        [("released".to_string(), 0), ("released".to_string(), 1)]
    );
}

/// A queued `reply` command of `sess1`, `operation`, whose turn is the
/// user's message when `is_user_message`, an automatic turn when
/// `automatic`, and a host-generated turn otherwise.
async fn queued_turn(
    db: &AppRepositories,
    operation: &str,
    is_user_message: bool,
    automatic: bool,
) -> super::super::ScheduledSessionWork {
    db.operations()
        .insert_session_operation(operation, "sess1", "reply")
        .await
        .expect("queued operation");
    let mut turn_metadata = if automatic {
        automatic_metadata()
    } else {
        default_turn_metadata()
    };
    turn_metadata.is_user_message = is_user_message;

    ag_worker::ScheduledWork::Command(super::super::ScheduledSessionCommand::immediate(
        super::super::SessionCommand::Run {
            operation_id: operation.to_string(),
            prompt: "What is running?".into(),
            replay_transcript: None,
            request_kind: AgentRequestKind::SessionResume,
            turn_metadata,
        },
    ))
}

#[tokio::test]
async fn the_worker_decides_as_a_turn_starts_whether_it_runs_read_only_and_records_its_kind() {
    // Arrange: `sess1` orchestrates its graphs, and the user switches its
    // orchestrator off and on while turns wait in its queue.
    let (db, pool) = AppRepositories::in_memory_with_pool().await.expect("db");
    insert_in_progress_test_session(&db).await;
    sqlx::query("INSERT INTO session_orchestration (session_id, enabled_at) VALUES ('sess1', 0)")
        .execute(&pool)
        .await
        .expect("an orchestrated session");
    let mut decided = Vec::new();

    // Act: each turn and a queued message start once with the switch on,
    // and once with it off.
    for is_on in [true, false] {
        sqlx::query("UPDATE session_orchestration SET is_enabled = ?")
            .bind(is_on)
            .execute(&pool)
            .await
            .expect("switch");
        for (name, is_user_message, automatic) in [
            ("user", true, false),
            ("automatic", false, true),
            ("generated", false, false),
        ] {
            let operation = format!("{name}-{is_on}");
            let mut work = queued_turn(&db, &operation, is_user_message, automatic).await;
            let reads_only = SessionWorkerService::decide_read_only(&db, "sess1", &mut work).await;
            let marked = matches!(
                &work,
                ag_worker::ScheduledWork::Command(command)
                    if matches!(
                        &command.command,
                        super::super::SessionCommand::Run { turn_metadata, .. }
                            if turn_metadata.is_read_only_orchestrator_turn() == reads_only
                    )
            );
            let kind: String =
                sqlx::query_scalar("SELECT kind FROM session_operation WHERE id = ?")
                    .bind(&operation)
                    .fetch_one(&pool)
                    .await
                    .expect("kind");
            decided.push((operation, reads_only, marked, kind));
        }
        let mut message = ag_worker::ScheduledWork::Message(queued_message(0, "Status?"));
        decided.push((
            format!("message-{is_on}"),
            SessionWorkerService::decide_read_only(&db, "sess1", &mut message).await,
            true,
            String::new(),
        ));
    }

    // Assert: the user's turn reads only while the switch is on, an
    // automatic turn always does, and the stored kind follows.
    let row = |name: &str, reads_only: bool, kind: &str| {
        (name.to_string(), reads_only, true, kind.to_string())
    };
    assert_eq!(
        decided,
        [
            row("user-true", true, "orchestrator_turn"),
            row("automatic-true", true, "orchestrator_turn"),
            row("generated-true", false, "reply"),
            row("message-true", true, ""),
            row("user-false", false, "reply"),
            row("automatic-false", true, "orchestrator_turn"),
            row("generated-false", false, "reply"),
            row("message-false", false, ""),
        ]
    );
}

#[test]
fn a_turn_kind_follows_its_read_only_decision_then_its_session_review_request() {
    // Arrange
    let threads = vec!["thread-1".to_string()];
    let chat = default_turn_metadata();
    let review = TurnMetadata {
        review_comment_thread_ids: threads.clone(),
        ..default_turn_metadata()
    };
    let orchestrating = TurnMetadata {
        reads_only: true,
        review_comment_thread_ids: threads,
        ..default_turn_metadata()
    };

    // Act
    let kinds = [
        chat.session_turn_kind(false),
        chat.session_turn_kind(true),
        review.session_turn_kind(false),
        orchestrating.session_turn_kind(true),
    ];

    // Assert
    assert_eq!(
        kinds,
        [
            ag_protocol::SessionTurnKind::Chat,
            ag_protocol::SessionTurnKind::ReviewComments,
            ag_protocol::SessionTurnKind::ReviewComments,
            ag_protocol::SessionTurnKind::Orchestrator,
        ]
    );
}

/// A session whose graph `writers` has the node `api` writing in its
/// session worktree, and which builds no brief.
struct WritingNode;

#[async_trait]
impl OrchestratorBriefSource for WritingNode {
    async fn orchestrator_turn(&self, _: &SessionId, _: &Path) -> Option<OrchestratorTurn> {
        None
    }

    async fn automatic_turn(&self, _: &SessionId, _: &Path, _: &str) -> Option<OrchestratorTurn> {
        None
    }

    async fn session_worktree_writers(&self, _: &SessionId) -> Vec<String> {
        vec!["`api` of `writers`".to_string()]
    }
}

#[tokio::test]
async fn a_read_only_orchestrator_turn_shares_the_session_worktree_with_graph_readers_only() {
    // A user's message of an orchestrated session, while a graph node reads
    // or writes the session worktree, with the orchestrator on or off.
    let mut waited = Vec::new();
    for (holds_writer, is_on) in [(false, true), (false, false), (true, true)] {
        // Arrange: the message's operation was canceled, so the worker
        // settles it as soon as it holds the lease.
        let mut context = super::support::queue_helper_context(Arc::default()).await;
        let (db, pool) = AppRepositories::in_memory_with_pool().await.expect("db");
        context.db = db;
        context.transcript = empty_transcript();
        context.orchestration = TurnOrchestration::new(Arc::new(WritingNode));
        let project = context
            .db
            .projects()
            .upsert_project("project", None)
            .await
            .expect("project");
        context
            .db
            .sessions()
            .insert_session("sess", "gpt-6.1-sol", "main", "Review", project)
            .await
            .expect("session");
        sqlx::query(
            "INSERT INTO session_orchestration (session_id, enabled_at, is_enabled) VALUES \
             ('sess', 0, ?)",
        )
        .bind(is_on)
        .execute(&pool)
        .await
        .expect("an orchestrated session");
        context
            .db
            .operations()
            .insert_session_operation("turn", "sess", "reply")
            .await
            .expect("queued turn");
        context
            .db
            .operations()
            .request_cancel_for_session_operations("sess")
            .await
            .expect("canceled turn");
        let resources = super::support::test_graph_resources();
        let environment = resources.environment(&ag_session::EnvId::SessionWorktree("sess".into()));
        let graph_reader = (!holds_writer).then(|| environment.clone().try_read_owned());
        let graph_writer = holds_writer.then(|| environment.clone().try_write_owned());
        let host = super::super::SessionWorkerHost {
            context,
            graph_resources: resources,
            graph_wake: tokio::sync::watch::channel(0).0,
            message_traces: Arc::default(),
            run_client: Arc::new(ag_worker::MockRunClient::new()),
            steerable_turn: Arc::default(),
            steering_deliveries: Arc::default(),
            work_hold: WorkHold::default(),
        };
        let mut turn_metadata = default_turn_metadata();
        turn_metadata.is_user_message = true;
        let work = ag_worker::WorkerHost::execute(
            &host,
            ag_worker::ScheduledWork::Command(super::super::ScheduledSessionCommand::immediate(
                super::super::SessionCommand::Run {
                    operation_id: "turn".to_string(),
                    prompt: "What is running?".into(),
                    replay_transcript: None,
                    request_kind: AgentRequestKind::SessionResume,
                    turn_metadata,
                },
            )),
        );
        tokio::pin!(work);

        // Act: a turn expected to run beside the node gets ample time to
        // settle, and a turn expected to wait is only probed briefly, since
        // it never settles while the node holds its lease.
        let probe = if holds_writer || !is_on {
            std::time::Duration::from_millis(200)
        } else {
            std::time::Duration::from_secs(30)
        };
        let waits = tokio::time::timeout(probe, &mut work).await.is_err();
        drop((graph_reader, graph_writer));
        if waits {
            work.await;
        }
        let says_why = transcript_text(&host.context.transcript).contains(
            "[Graph] Waiting for `api` of `writers`, which writes in the session worktree.",
        );
        waited.push((waits, says_why));
    }

    // Assert: only the read-only turn beside a reader runs at once, and a
    // read-only turn names the writer it waits for.
    assert_eq!(waited, [(false, false), (true, false), (true, true)]);
}

#[tokio::test]
async fn a_read_only_orchestrator_turn_of_the_user_reads_its_brief_and_never_edits() {
    // Arrange: the worker decided the user's turn runs read-only, and the
    // session worktree holds changes its effects would commit, which the
    // Git boundary fails.
    let db = AppRepositories::in_memory().await.expect("db");
    insert_in_progress_test_session(&db).await;
    let user = TurnMetadata {
        is_user_message: true,
        reads_only: true,
        ..default_turn_metadata()
    };
    let case = TurnCase {
        dirty: true,
        ..TurnCase::answering(Vec::new())
    };

    // Act
    let (turn, request) = Box::pin(run_turn_in(db, user, Arc::new(OneGraph), case, false)).await;

    // Assert: it reads its brief, may not edit, and commits nothing.
    assert!(turn.briefed);
    assert_eq!(
        request.permission_mode,
        Some(ag_contracts::PermissionMode::ReadOnly)
    );
    assert!(turn.transcript.contains("Graph 1 waits for a worktree."));
}

#[tokio::test]
async fn the_first_read_only_orchestrator_turn_says_once_that_the_chat_only_delegates() {
    // Arrange: an orchestrated session and one that never orchestrated.
    let mut said = Vec::new();
    for orchestrates in [true, false] {
        let mut context = super::support::queue_helper_context(Arc::default()).await;
        let (db, pool) = AppRepositories::in_memory_with_pool().await.expect("db");
        context.db = db;
        context.transcript = empty_transcript();
        let project = context
            .db
            .projects()
            .upsert_project("project", None)
            .await
            .expect("project");
        context
            .db
            .sessions()
            .insert_session("sess", "gpt-6.1-sol", "main", "Review", project)
            .await
            .expect("session");
        if orchestrates {
            sqlx::query(
                "INSERT INTO session_orchestration (session_id, enabled_at) VALUES ('sess', 0)",
            )
            .execute(&pool)
            .await
            .expect("an orchestrated session");
        }

        // Act: two read-only turns start.
        for _ in 0..2 {
            SessionWorkerService::announce_read_only_chat(&context).await;
        }
        said.push(
            transcript_text(&context.transcript)
                .matches("[Graph] This session's chat now plans and delegates")
                .count(),
        );
    }

    // Assert
    assert_eq!(said, [1, 0]);
}

#[tokio::test]
async fn an_orchestrated_turn_whose_records_cannot_be_written_still_reads_only() {
    // Arrange: an orchestrated session whose operations and orchestration
    // reject every update.
    crate::test_support::enable_tracing_log_fallback();
    let mut context = super::support::queue_helper_context(Arc::default()).await;
    let (db, pool) = AppRepositories::in_memory_with_pool().await.expect("db");
    context.db = db;
    context.transcript = empty_transcript();
    let project = context
        .db
        .projects()
        .upsert_project("project", None)
        .await
        .expect("project");
    context
        .db
        .sessions()
        .insert_session("sess", "gpt-6.1-sol", "main", "Review", project)
        .await
        .expect("session");
    context
        .db
        .operations()
        .insert_session_operation("turn", "sess", "reply")
        .await
        .expect("operation");
    for statement in [
        "INSERT INTO session_orchestration (session_id, enabled_at, is_enabled) VALUES ('sess', \
         0, 1)",
        "CREATE TRIGGER no_kind BEFORE UPDATE ON session_operation BEGIN SELECT RAISE(ABORT, \
         'unwritable'); END",
        "CREATE TRIGGER no_claim BEFORE UPDATE ON session_orchestration BEGIN SELECT RAISE(ABORT, \
         'unwritable'); END",
    ] {
        sqlx::query(statement)
            .execute(&pool)
            .await
            .expect("an unwritable session");
    }
    let mut turn_metadata = default_turn_metadata();
    turn_metadata.is_user_message = true;
    let mut work = super::super::ScheduledSessionWork::Command(
        super::super::ScheduledSessionCommand::immediate(super::super::SessionCommand::Run {
            operation_id: "turn".to_string(),
            prompt: "What is running?".into(),
            replay_transcript: None,
            request_kind: AgentRequestKind::SessionResume,
            turn_metadata,
        }),
    );

    // Act
    let reads_only = SessionWorkerService::decide_read_only(&context.db, "sess", &mut work).await;
    SessionWorkerService::announce_read_only_chat(&context).await;
    let kind: String = sqlx::query_scalar("SELECT kind FROM session_operation WHERE id = 'turn'")
        .fetch_one(&pool)
        .await
        .expect("kind");

    // Assert: the turn still reads only, keeps the kind admission stored,
    // and says nothing it could not record.
    assert!(reads_only);
    assert_eq!(kind, "reply");
    assert!(!transcript_text(&context.transcript).contains("now plans and delegates"));
}

#[tokio::test]
async fn a_message_of_a_session_whose_orchestration_cannot_be_read_runs_read_only() {
    // Arrange
    crate::test_support::enable_tracing_log_fallback();
    let (db, pool) = AppRepositories::in_memory_with_pool().await.expect("db");
    sqlx::query("ALTER TABLE session_orchestration RENAME TO unreadable_orchestration")
        .execute(&pool)
        .await
        .expect("an unreadable orchestration");
    let mut work =
        super::super::ScheduledSessionWork::Message(super::support::queued_message(0, "Hi"));

    // Act
    let reads_only = SessionWorkerService::decide_read_only(&db, "sess", &mut work).await;

    // Assert: a failed read never gives an orchestrated session's chat
    // write access.
    assert!(reads_only);
}

#[test]
fn the_wait_for_a_session_worktree_writer_names_each_writer() {
    // Arrange
    let writers = ["`a` of `g`", "`b` of `g`", "`c` of `h`"].map(String::from);

    // Act
    let notices =
        [0, 1, 2, 3].map(|count| super::super::waiting_for_writers_notice(&writers[..count]));

    // Assert
    assert_eq!(
        notices,
        [
            "Waiting for a graph node that writes in the session worktree.".to_string(),
            "Waiting for `a` of `g`, which writes in the session worktree.".to_string(),
            "Waiting for `a` of `g` and `b` of `g`, which write in the session worktree."
                .to_string(),
            "Waiting for `a` of `g`, `b` of `g` and `c` of `h`, which write in the session \
             worktree."
                .to_string(),
        ]
    );
}
