//! Channel turn preparation and execution tests covering session settings and
//! failure handling.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use ag_contracts::{
    ActivityEvent, ActivityKind, ActivityStatus, AgentDefinitionPrompt, AgentError,
    AgentRequestKind, BaseCommit, MockAgentChannel, SandboxEscapeScope, SandboxEscapes, TurnEvent,
    TurnNotice, TurnResult, TurnUsage, UsageCheckpoint, UsagePurpose, test_support,
};
use ag_git::{DiffStats, GitError, MockGitClient};
use ag_protocol::AgentResponse;
use ag_session::{EnvId, ResolvedEnv, test_support as model_fixture};
use ag_worker::SessionRunClient;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[path = "turn_decision_test.rs"]
mod decision;

use super::super::activity::TurnActivity;
use super::super::worker::{
    SessionSyncMcp, SessionWorkerContext, TurnMetadata, unwrap_started_proxy,
};
use super::{
    LiveReplay, LiveUsage, MainCheckoutSnapshot, UsageOwner, add_main_checkout_warning,
    consume_turn_events, finish_attempt, fresh_turn_cancel_token, load_session_response_style,
    load_title_reasoning_level, prepare_turn_request, relay_turn_events, restrict_automatic_turn,
    take_sandbox_escapes,
};
use crate::app::AppEvent;
use crate::app::cargo_cache::CargoCacheWarmer;
use crate::app::graph_activity::GraphActivityRegistry;
use crate::app::platform_sync::{SyncAccess, SyncAccessSlot, SyncTicket};
use crate::app::service::HarnessModels;
use crate::app::service::test_support::accepting_session_commands;
use crate::app::session::SessionError;
use crate::domain::agent::{
    AgentKind, AgentModel, AgentSelection, ReasoningLevel, ResponseStyle, SpeedMode,
};
use crate::domain::permission::PermissionMode;
use crate::domain::session::Status;
use crate::domain::session_message::{SessionMessage, SessionMessageKind, SessionTranscript};
use crate::domain::session_usage::LiveUsageRun;
use crate::domain::setting::SettingName;
use crate::domain::turn_prompt::TurnPrompt;
use crate::infra::db::{AppRepositories, LEGACY_SESSION_AGENT_CLEAR_MARKER, SessionTurnMetadata};
use crate::infra::platform::{AccessToken, MockPlatformClient};
use crate::infra::sync_mcp_proxy::ProxyError;
use crate::test_support::{enable_tracing_log_fallback, poison_lock};

#[tokio::test]
async fn resumed_upgrade_clears_legacy_instructions_until_successful_persistence() {
    // Arrange
    let (context, _) = persisted_turn_test_context().await;
    context
        .db
        .sessions()
        .update_session_provider_conversation_id("worker", Some("old-context".into()))
        .await
        .expect("conversation");
    context
        .db
        .sessions()
        .update_session_instruction_conversation_id(
            "worker",
            Some(LEGACY_SESSION_AGENT_CLEAR_MARKER.into()),
        )
        .await
        .expect("upgrade marker");
    let metadata = TurnMetadata {
        published_upstream_ref: None,
        reads_only: false,
        generated_turn: None,
        is_user_message: false,
        forwards_prompt: false,
        orchestrator: None,
        review_comment_thread_ids: Vec::new(),
        session_agent: context.session_agent,
    };
    let prompt = TurnPrompt::from_text("Continue the work".into());

    for _ in 0..2 {
        // Act: preparing or failing a turn must not consume the marker.
        let prepared = prepare_turn_request(
            &context,
            &metadata,
            AgentRequestKind::SessionResume,
            Some("Ordinary chat history".into()),
            &prompt,
            &resolved_turn_test_env(),
        )
        .await;

        // Assert
        assert_eq!(
            prepared.request.agent_profile,
            AgentDefinitionPrompt::cleared(true)
        );
        assert_eq!(
            prepared.request.continuation.provider_conversation_id(),
            Some("old-context")
        );
        assert_eq!(
            prepared.request.continuation.replay_transcript(),
            Some("Ordinary chat history")
        );
        assert_eq!(prepared.request.continuation.usage_checkpoint(), None);
    }

    // Act: use the ordinary successful-turn persistence boundary.
    context
        .db
        .sessions()
        .persist_session_turn_metadata(
            "worker",
            &SessionTurnMetadata {
                orchestrator: None,
                harness_turn_report: None,
                instruction_conversation_id: Some("current-bootstrap".into()),
                model: model_fixture::CODEX_MODEL_ID.into(),
                provider_conversation_id: Some("old-context".into()),
                questions_json: "[]".into(),
                review_comment_resolutions: Vec::new(),
                usage: TurnUsage {
                    checkpoint: Some(UsageCheckpoint::new("/worktree", "cumulative-totals")),
                    ..TurnUsage::default()
                },
            },
        )
        .await
        .expect("successful turn metadata");
    let prepared = prepare_turn_request(
        &context,
        &metadata,
        AgentRequestKind::SessionResume,
        None,
        &prompt,
        &resolved_turn_test_env(),
    )
    .await;

    // Assert: the next turn continues from the stored usage checkpoint.
    assert_eq!(
        prepared.request.agent_profile,
        AgentDefinitionPrompt::default()
    );
    assert_eq!(
        prepared.request.continuation.usage_checkpoint(),
        Some("cumulative-totals")
    );
}

#[tokio::test]
async fn prepared_turn_preserves_default_settings() {
    // Arrange
    let (context, _) = persisted_turn_test_context().await;
    let metadata = TurnMetadata {
        published_upstream_ref: None,
        reads_only: false,
        generated_turn: None,
        is_user_message: false,
        forwards_prompt: false,
        orchestrator: None,
        review_comment_thread_ids: Vec::new(),
        session_agent: context.session_agent,
    };
    let prompt = TurnPrompt::from_text("Explain this code".to_string());
    let env = resolved_turn_test_env();

    // Act
    let prepared = prepare_turn_request(
        &context,
        &metadata,
        AgentRequestKind::SessionResume,
        None,
        &prompt,
        &env,
    )
    .await;
    let named = ag_contracts::Delegation::On {
        model: Some("claude-haiku-5-5".to_string()),
    };
    let context = SessionWorkerContext {
        delegation: named.clone(),
        ..context
    };
    let delegating = prepare_turn_request(
        &context,
        &metadata,
        AgentRequestKind::SessionResume,
        None,
        &prompt,
        &env,
    )
    .await;

    // Assert
    // A turn delegates only once the launch turned delegation on.
    assert_eq!(prepared.request.delegation, ag_contracts::Delegation::Off);
    assert_eq!(delegating.request.delegation, named);
    assert_eq!(prepared.request.permission_mode, PermissionMode::AutoEdit);
    assert_eq!(prepared.request.reasoning_level, ReasoningLevel::default());
    assert_eq!(prepared.request.response_style, ResponseStyle::default());
    assert_eq!(prepared.request.speed_mode, SpeedMode::default());
    assert_eq!(
        prepared.request.agent_profile,
        AgentDefinitionPrompt::default()
    );
    assert_eq!(prepared.request.prompt, prompt);
    assert_eq!(prepared.request.folder, env.folder);
    assert_eq!(prepared.request.main_checkout_root, env.main_checkout);
    assert_eq!(
        prepared.request.sandbox_escapes,
        SandboxEscapes::Unavailable
    );
    assert_eq!(
        prepared.request.session_turn_kind,
        ag_protocol::SessionTurnKind::Chat
    );
}

#[tokio::test]
async fn every_turn_of_a_session_with_a_review_request_is_offered_review_outcomes() {
    // Arrange
    let (context, _) = persisted_turn_test_context().await;
    context
        .db
        .reviews()
        .update_session_review_request(
            "worker",
            Some(crate::domain::session::ReviewRequest {
                last_refreshed_at: 100,
                summary: ag_forge::ReviewRequestSummary {
                    display_id: "#42".to_string(),
                    forge_kind: ag_forge::ForgeKind::GitHub,
                    source_branch: "wt/worker".to_string(),
                    state: crate::domain::session::ReviewRequestState::Open,
                    status_summary: None,
                    target_branch: "main".to_string(),
                    title: "Title".to_string(),
                    web_url: "https://github.com/agentty-xyz/agentty/pull/42".to_string(),
                },
            }),
        )
        .await
        .expect("link review");
    let metadata = TurnMetadata {
        published_upstream_ref: None,
        reads_only: false,
        generated_turn: None,
        is_user_message: true,
        forwards_prompt: false,
        orchestrator: None,
        review_comment_thread_ids: Vec::new(),
        session_agent: context.session_agent,
    };
    let prompt = TurnPrompt::from_text("Rename the helper".to_string());
    let env = resolved_turn_test_env();

    // Act
    let prepared = prepare_turn_request(
        &context,
        &metadata,
        AgentRequestKind::SessionResume,
        None,
        &prompt,
        &env,
    )
    .await;

    // Assert
    assert_eq!(
        prepared.request.session_turn_kind,
        ag_protocol::SessionTurnKind::ReviewComments
    );
}

#[tokio::test]
async fn harness_session_turns_take_the_commands_approved_to_leave_the_sandbox() {
    // Arrange
    let (mut context, _) = persisted_turn_test_context().await;
    context.session_agent = AgentSelection::new(AgentKind::Harness, AgentModel::KimiK3);
    context.git_client = forked_git_client();
    let escapes = context.db.sandbox_escapes();
    escapes
        .approve_sandbox_escape("worker", "podman ps", SandboxEscapeScope::NextTurn)
        .await
        .expect("next-turn approval");
    escapes
        .approve_sandbox_escape("worker", "prek run", SandboxEscapeScope::Session)
        .await
        .expect("session approval");
    let metadata = TurnMetadata {
        published_upstream_ref: None,
        reads_only: false,
        generated_turn: None,
        is_user_message: false,
        forwards_prompt: false,
        orchestrator: None,
        review_comment_thread_ids: Vec::new(),
        session_agent: context.session_agent,
    };
    let prompt = TurnPrompt::from_text("Record the demo".to_string());
    let env = resolved_turn_test_env();
    let prepare =
        |request_kind| prepare_turn_request(&context, &metadata, request_kind, None, &prompt, &env);

    // Act
    let review = prepare(AgentRequestKind::FocusedReview).await;
    let first = prepare(AgentRequestKind::SessionResume).await;
    let second = prepare(AgentRequestKind::SessionResume).await;

    // Assert
    let approved = |commands: &[&str]| SandboxEscapes::Ask {
        approved: commands.iter().map(ToString::to_string).collect(),
    };
    assert_eq!(review.request.sandbox_escapes, SandboxEscapes::Unavailable);
    assert_eq!(
        first.request.sandbox_escapes,
        approved(&["podman ps", "prek run"])
    );
    assert_eq!(second.request.sandbox_escapes, approved(&["prek run"]));
    // Every Harness turn compares its diffs against the session's fork point.
    assert_eq!(first.request.base_commit, Some(BaseCommit::new(FORK_POINT)));
    assert_eq!(second.request.base_commit, first.request.base_commit);
}

/// Commit the session branch of [`forked_git_client`] forked from.
const FORK_POINT: &str = "0123456789abcdef0123456789abcdef01234567";

/// Returns a Git boundary whose session branch forked from its base at
/// [`FORK_POINT`].
fn forked_git_client() -> Arc<MockGitClient> {
    let mut git_client = MockGitClient::new();
    git_client
        .expect_merge_base()
        .returning(|_, _, _| Box::pin(async { Ok(FORK_POINT.to_string()) }));

    Arc::new(git_client)
}

#[tokio::test]
async fn harness_session_turns_still_ask_when_approvals_cannot_be_read() {
    // Arrange
    let (repositories, pool) = AppRepositories::in_memory_with_pool()
        .await
        .expect("db should open");
    enable_tracing_log_fallback();
    pool.close().await;
    let mut context = turn_test_context(repositories);
    context.session_agent = AgentSelection::new(AgentKind::Harness, AgentModel::KimiK3);
    let metadata = TurnMetadata {
        published_upstream_ref: None,
        reads_only: false,
        generated_turn: None,
        is_user_message: false,
        forwards_prompt: false,
        orchestrator: None,
        review_comment_thread_ids: Vec::new(),
        session_agent: context.session_agent,
    };

    // Act
    let prepared = prepare_turn_request(
        &context,
        &metadata,
        AgentRequestKind::SessionStart,
        None,
        &TurnPrompt::from_text("hello".to_string()),
        &resolved_turn_test_env(),
    )
    .await;

    // Assert
    assert_eq!(
        prepared.request.sandbox_escapes,
        SandboxEscapes::Ask {
            approved: BTreeSet::new(),
        }
    );
}

#[tokio::test]
async fn prepared_turn_resolves_current_settings_but_keeps_the_queued_model() {
    // Arrange
    let (context, project_id) = persisted_turn_test_context().await;
    let metadata = TurnMetadata {
        published_upstream_ref: None,
        reads_only: false,
        generated_turn: None,
        is_user_message: false,
        forwards_prompt: false,
        orchestrator: None,
        review_comment_thread_ids: Vec::new(),
        session_agent: context.session_agent,
    };
    let prompt = TurnPrompt::from_text("Explain this code".to_string());

    // Act: change persisted settings after the turn's model was captured.
    update_turn_test_settings(&context.db).await;
    let prepared = prepare_turn_request(
        &context,
        &metadata,
        AgentRequestKind::SessionResume,
        Some("earlier messages".to_string()),
        &prompt,
        &resolved_turn_test_env(),
    )
    .await;

    // Assert
    assert_eq!(prepared.session_project_id, Some(project_id));
    assert_eq!(
        prepared.request.model,
        metadata.session_agent.model().provider_model_str()
    );
    assert_eq!(prepared.request.permission_mode, PermissionMode::AutoEdit);
    assert_eq!(prepared.request.reasoning_level, ReasoningLevel::Low);
    assert_eq!(prepared.request.response_style, ResponseStyle::Concise);
    assert_eq!(prepared.request.speed_mode, SpeedMode::Fast);
    assert_eq!(
        prepared.request.agent_profile,
        AgentDefinitionPrompt::default()
    );
    assert_eq!(prepared.request.prompt, prompt);
    assert_eq!(
        prepared.request.continuation.replay_transcript(),
        Some("earlier messages")
    );
    assert_eq!(
        prepared.request.continuation.provider_conversation_id(),
        Some("conversation")
    );
    assert_eq!(
        prepared
            .request
            .continuation
            .persisted_instruction_conversation_id(),
        Some("instructions")
    );
}

#[tokio::test]
async fn prepared_turn_falls_back_to_default_settings_when_storage_fails() {
    // Arrange
    let (repositories, pool) = AppRepositories::in_memory_with_pool()
        .await
        .expect("db should open");
    pool.close().await;
    let context = turn_test_context(repositories);
    let metadata = TurnMetadata {
        published_upstream_ref: None,
        reads_only: false,
        generated_turn: None,
        is_user_message: false,
        forwards_prompt: false,
        orchestrator: None,
        review_comment_thread_ids: Vec::new(),
        session_agent: context.session_agent,
    };

    // Act
    let prepared = prepare_turn_request(
        &context,
        &metadata,
        AgentRequestKind::SessionStart,
        None,
        &TurnPrompt::from_text("hello".to_string()),
        &resolved_turn_test_env(),
    )
    .await;

    // Assert
    assert_eq!(prepared.session_project_id, None);
    assert_eq!(prepared.request.permission_mode, PermissionMode::AutoEdit);
    assert_eq!(prepared.request.reasoning_level, ReasoningLevel::default());
    assert_eq!(prepared.request.response_style, ResponseStyle::default());
    assert_eq!(prepared.request.speed_mode, SpeedMode::default());
}

/// Supplies resolved paths independently of the worker's cached folder.
fn resolved_turn_test_env() -> ResolvedEnv {
    ResolvedEnv {
        branch: "wt/worker".to_string(),
        folder: PathBuf::from("resolved/worktree"),
        id: EnvId::SessionWorktree("worker".into()),
        main_checkout: Some(PathBuf::from("resolved/main")),
    }
}

#[tokio::test]
async fn response_style_load_returns_persisted_value_and_defaults_missing_sessions() {
    // Arrange
    let repositories = AppRepositories::in_memory().await.expect("db should open");
    let project_id = repositories
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("failed to upsert project");
    repositories
        .sessions()
        .insert_session(
            "worker",
            model_fixture::CODEX_MODEL_ID,
            "main",
            "InProgress",
            project_id,
        )
        .await
        .expect("failed to insert worker session");
    repositories
        .sessions()
        .update_session_response_style("worker", ResponseStyle::Detailed)
        .await
        .expect("failed to persist response style");

    // Act
    let persisted_style = load_session_response_style(&repositories, "worker").await;
    let missing_style = load_session_response_style(&repositories, "missing").await;

    // Assert
    assert_eq!(persisted_style, ResponseStyle::Detailed);
    assert_eq!(missing_style, ResponseStyle::Concise);
}

#[tokio::test]
async fn title_reasoning_level_defaults_without_project() {
    // Arrange
    let repositories = AppRepositories::in_memory().await.expect("db should open");

    // Act
    let reasoning_level = load_title_reasoning_level(&repositories, None).await;

    // Assert
    assert_eq!(reasoning_level, ReasoningLevel::High);
}

#[test]
fn live_transcript_source_replays_the_shared_transcript() {
    // Arrange
    let transcript = Arc::new(Mutex::new(SessionTranscript::new(vec![
        SessionMessage::conversation(0, SessionMessageKind::UserPrompt, "question"),
        SessionMessage::conversation(1, SessionMessageKind::AssistantAnswer, "answer"),
    ])));
    let expected = transcript.lock().expect("transcript").replay_text();

    // Act
    let replay = LiveReplay::ExcludesPendingPrompt("next question".to_string())
        .source(&transcript)
        .replay_text();

    // Assert
    assert!(expected.is_some());
    assert_eq!(replay, expected);
}

#[test]
fn live_transcript_source_has_nothing_to_replay_before_the_first_turn() {
    // Arrange
    let transcript = Arc::new(Mutex::new(SessionTranscript::new(vec![
        SessionMessage::conversation(0, SessionMessageKind::UserPrompt, "first question"),
        SessionMessage::new(
            1,
            SessionMessageKind::WorkflowNotice,
            "[Auto Address] Agentty applies focused-review suggestions automatically.\n",
        ),
    ])));

    // Act
    let replay = LiveReplay::ExcludesPendingPrompt("first question".to_string())
        .source(&transcript)
        .replay_text();

    // Assert
    assert_eq!(replay, None);
}

#[test]
fn live_transcript_source_replays_a_lone_prompt_of_an_earlier_turn() {
    // Arrange
    let transcript = Arc::new(Mutex::new(SessionTranscript::new(vec![
        SessionMessage::conversation(0, SessionMessageKind::UserPrompt, "first question"),
        SessionMessage::new(1, SessionMessageKind::WorkflowNotice, "[Error] failed\n"),
    ])));

    // Act
    let replay = LiveReplay::ExcludesPendingPrompt("hidden message".to_string())
        .source(&transcript)
        .replay_text();

    // Assert
    assert!(
        replay
            .as_deref()
            .is_some_and(|text| text.contains("first question") && text.contains("[Error] failed"))
    );
}

#[test]
fn full_live_transcript_source_replays_a_lone_failed_prompt() {
    // Arrange
    let transcript = Arc::new(Mutex::new(SessionTranscript::new(vec![
        SessionMessage::conversation(0, SessionMessageKind::UserPrompt, "first question"),
        SessionMessage::new(1, SessionMessageKind::WorkflowNotice, "[Error] failed\n"),
    ])));

    // Act
    let replay = LiveReplay::Full.source(&transcript).replay_text();

    // Assert
    assert!(
        replay
            .as_deref()
            .is_some_and(|text| text.contains("first question") && text.contains("[Error] failed"))
    );
}

#[tokio::test]
/// Verifies a failed main-checkout status check fails a turn whose backend
/// succeeded and stores the result's usage and harness report, which no
/// later step stores.
async fn main_checkout_status_failure_after_the_turn_fails_the_turn() {
    // Arrange
    let (mut context, _) = persisted_turn_test_context().await;
    let mut git_client = MockGitClient::new();
    git_client
        .expect_tracked_worktree_status()
        .once()
        .returning(|_| Box::pin(async { Err(GitError::OutputParse("status unavailable".into())) }));
    context.git_client = Arc::new(git_client);
    let snapshot = MainCheckoutSnapshot {
        main_repo_root: PathBuf::from("/project"),
        tracked_status_output: String::new(),
    };
    let turn_result = TurnResult {
        assistant_message: AgentResponse::plain("done"),
        context_reset: false,
        harness_report: Some("result-report".to_string()),
        provider_conversation_id: None,
        usage: test_support::token_usage("model", 2_000, 300),
    };

    // Act
    let result =
        add_main_checkout_warning(&context, "model", Some(&snapshot), Ok(turn_result)).await;
    let rows = context
        .db
        .usage()
        .load_session_usage("worker")
        .await
        .expect("session usage");
    let reports = context
        .db
        .usage()
        .load_harness_turn_reports("worker")
        .await
        .expect("session reports");

    // Assert
    let error = result.expect_err("post-turn status failure");
    assert!(
        matches!(&error, AgentError::Backend(message) if message.contains("status unavailable")),
        "{error}"
    );
    let stored = rows
        .iter()
        .map(|row| (row.purpose.as_str(), row.input_tokens, row.output_tokens))
        .collect::<Vec<_>>();
    assert_eq!(stored, [("turn", 2_000, 300)]);
    assert_eq!(reports, ["result-report"]);
}

#[tokio::test]
/// Verifies a task, graph, or rebase-assist turn that fails stores, under
/// its purpose, the usage no later step stores: what its backend reported
/// while it ran when the backend failed, or its result's usage when a check
/// such as base-branch verification or cancellation failed after the
/// backend succeeded. A turn that passes leaves its usage to its caller.
///
/// A task or graph turn stores its harness report the same way, exactly
/// once: the one its backend sent as an event only when the backend failed,
/// and its result's only when a check failed. A rebase assist records none.
async fn finished_attempts_store_the_usage_and_report_of_turns_that_fail() {
    let completed = || TurnResult {
        assistant_message: AgentResponse::plain("done"),
        context_reset: false,
        harness_report: Some("result-report".to_string()),
        provider_conversation_id: None,
        usage: test_support::token_usage("model", 2_000, 300),
    };
    let cases = [
        (
            "failed backend",
            Err(AgentError::Backend(
                "model response is incomplete: max_tokens".into(),
            )),
            Ok(()),
            UsagePurpose::Turn,
            vec![("turn", 1_000, 100)],
            vec!["event-report"],
        ),
        (
            "failed check",
            Ok(completed()),
            Err(SessionError::StoppedByUser("stopped".into())),
            UsagePurpose::Turn,
            vec![("turn", 2_000, 300)],
            vec!["result-report"],
        ),
        (
            "failed rebase check",
            Ok(completed()),
            Err(SessionError::StoppedByUser("stopped".into())),
            UsagePurpose::Rebase,
            vec![("rebase", 2_000, 300)],
            Vec::new(),
        ),
        (
            "passed",
            Ok(completed()),
            Ok(()),
            UsagePurpose::Turn,
            Vec::new(),
            Vec::new(),
        ),
    ];

    for (name, backend_result, check_result, purpose, expected, expected_reports) in cases {
        // Arrange: every activity holds a report, as only a failed backend's
        // would.
        let (context, _) = persisted_turn_test_context().await;
        let mut activity = TurnActivity::default();
        activity.observe_usage(test_support::token_usage("model", 1_000, 100));
        activity.observe_harness_report("event-report".to_string());
        let owner = UsageOwner {
            app_event_tx: &context.app_event_tx,
            db: &context.db,
            purpose,
            report_model: matches!(purpose, UsagePurpose::Turn).then_some("model"),
            session_id: &context.session_id,
        };

        // Act
        let result = finish_attempt(owner, &activity, backend_result, async { check_result }).await;
        let rows = context
            .db
            .usage()
            .load_session_usage("worker")
            .await
            .expect("session usage");
        let reports = context
            .db
            .usage()
            .load_harness_turn_reports("worker")
            .await
            .expect("session reports");

        // Assert
        assert_eq!(result.is_ok(), expected.is_empty(), "{name}: {result:?}");
        let stored = rows
            .iter()
            .map(|row| (row.purpose.as_str(), row.input_tokens, row.output_tokens))
            .collect::<Vec<_>>();
        assert_eq!(stored, expected, "{name}");
        assert_eq!(reports, expected_reports, "{name}");
    }
}

#[tokio::test]
async fn sandbox_notices_reach_the_transcript_as_they_arrive_and_other_events_pass_on() {
    // Arrange
    let (context, _) = persisted_turn_test_context().await;
    let unavailable = || {
        TurnEvent::Notice(TurnNotice::SandboxUnavailable {
            message: "Commands run without the sandbox. Bubblewrap (`bwrap`) is not installed."
                .to_string(),
            remedy: "Install bubblewrap.".to_string(),
        })
    };
    let compacted = TurnEvent::Notice(TurnNotice::ContextCompacted { model: None });
    let turns = [
        vec![
            TurnEvent::Notice(TurnNotice::LikelySandboxDenial),
            TurnEvent::ThoughtDelta("Running a command".to_string()),
            unavailable(),
            unavailable(),
            compacted.clone(),
        ],
        vec![unavailable()],
    ];

    // Act
    let mut forwarded = Vec::new();
    // Edit-capable and read-only turns relay sandbox notices the same way.
    for (events, edits_session_worktree) in turns.into_iter().zip([true, false]) {
        let (event_tx, relayed_rx) = mpsc::unbounded_channel();
        let (relay_tx, mut event_rx) = mpsc::unbounded_channel();
        for event in events {
            event_tx.send(event).expect("queued event");
        }
        drop(event_tx);
        relay_turn_events(&context, edits_session_worktree, relayed_rx, relay_tx).await;
        while let Ok(event) = event_rx.try_recv() {
            forwarded.push(event);
        }
    }
    // A consumer that receives sandbox notices directly keeps none of them.
    let (event_tx, event_rx) = mpsc::unbounded_channel();
    event_tx
        .send(TurnEvent::Notice(TurnNotice::LikelySandboxDenial))
        .expect("queued event");
    drop(event_tx);
    let activity = consume_turn_events(
        event_rx,
        context.app_event_tx.clone(),
        context.session_id.clone(),
        Arc::clone(&context.child_pid),
        LiveUsage::new(
            context.app_event_tx.clone(),
            context.session_id.clone(),
            LiveUsageRun::SessionTurn,
        ),
        Arc::clone(&context.clock),
    )
    .await;

    // Assert
    assert_eq!(
        forwarded,
        [
            TurnEvent::ThoughtDelta("Running a command".to_string()),
            compacted
        ]
    );
    assert_eq!(activity.notices(), [] as [String; 0]);
    let notices = context
        .transcript
        .lock()
        .expect("transcript")
        .messages()
        .iter()
        .map(|message| message.content.trim().to_string())
        .collect::<Vec<_>>();
    let warning = "[Sandbox Warning] Commands run without the sandbox. Bubblewrap (`bwrap`) is \
                   not installed. Install bubblewrap.";
    assert_eq!(
        notices.iter().filter(|notice| *notice == warning).count(),
        1
    );
    assert_eq!(
        notices
            .iter()
            .filter(|notice| notice.starts_with("[Sandbox] A command may have been blocked"))
            .count(),
        1
    );
}

#[tokio::test]
async fn fresh_turn_cancel_token_rejects_a_poisoned_token_slot() {
    // Arrange
    let context = turn_test_context(AppRepositories::in_memory().await.expect("db"));
    poison_lock(Arc::clone(&context.cancel_token));

    // Act
    let result = fresh_turn_cancel_token(&context);

    // Assert
    assert!(
        result
            .expect_err("poisoned token slot")
            .to_string()
            .contains("cancel token lock poisoned")
    );
}

#[tokio::test]
async fn only_turns_editing_the_session_worktree_refresh_diff_stats_after_a_finished_edit() {
    for (edits_session_worktree, expected_added_lines) in [(false, 0), (true, 9)] {
        // Arrange
        let (mut context, project_id) = persisted_turn_test_context().await;
        let mut fs_client = crate::infra::fs::MockFsClient::new();
        fs_client.expect_is_dir().return_const(true);
        let mut git_client = MockGitClient::new();
        git_client.expect_diff_stats().returning(|_, _| {
            Box::pin(async {
                Ok(DiffStats {
                    added_lines: 9,
                    deleted_lines: 0,
                    has_changes: true,
                })
            })
        });
        context.fs_client = Arc::new(fs_client);
        context.git_client = Arc::new(git_client);
        let (app_event_tx, mut app_event_rx) = mpsc::unbounded_channel();
        context.app_event_tx = app_event_tx;
        let (event_tx, relayed_rx) = mpsc::unbounded_channel();
        let (relay_tx, mut event_rx) = mpsc::unbounded_channel();
        event_tx
            .send(TurnEvent::Activity(ActivityEvent {
                attempt_id: "attempt".into(),
                exit_code: None,
                facts: Box::default(),
                id: "edit".into(),
                input: None,
                kind: ActivityKind::Tool,
                name: "Edit".into(),
                observed_at: SystemTime::UNIX_EPOCH,
                output: None,
                parent_id: None,
                status: ActivityStatus::Completed,
            }))
            .expect("queued event");
        drop(event_tx);

        // Act
        let refreshed =
            relay_turn_events(&context, edits_session_worktree, relayed_rx, relay_tx).await;
        let sessions = context
            .db
            .sessions()
            .load_sessions_for_project(project_id)
            .await
            .expect("sessions");

        // Assert
        assert!(matches!(event_rx.try_recv(), Ok(TurnEvent::Activity(_))));
        assert_eq!(sessions[0].added_lines, expected_added_lines);
        let projected = std::iter::from_fn(|| app_event_rx.try_recv().ok())
            .any(|event| matches!(event, AppEvent::SessionDiffStatsUpdated { .. }));
        assert_eq!(projected, expected_added_lines > 0);
        assert_eq!(refreshed, expected_added_lines > 0);
    }
}

/// Request preparation needs persisted state but no filesystem or worker
/// execution.
async fn persisted_turn_test_context() -> (SessionWorkerContext, i64) {
    let db = AppRepositories::in_memory().await.expect("db should open");
    let project_id = db
        .projects()
        .upsert_project("/project", None)
        .await
        .expect("project");
    db.sessions()
        .insert_session(
            "worker",
            model_fixture::CODEX_MODEL_ID,
            "main",
            "InProgress",
            project_id,
        )
        .await
        .expect("session");

    (turn_test_context(db), project_id)
}

/// Changes the persisted selection after capturing the queued turn metadata.
async fn update_turn_test_settings(db: &AppRepositories) {
    db.sessions()
        .update_session_model("worker", "changed-model")
        .await
        .expect("model");
    db.sessions()
        .update_session_reasoning_level("worker", ReasoningLevel::Low)
        .await
        .expect("reasoning");
    db.sessions()
        .update_session_response_style("worker", ResponseStyle::Concise)
        .await
        .expect("style");
    db.sessions()
        .update_session_speed_mode("worker", SpeedMode::Fast)
        .await
        .expect("speed");
    db.sessions()
        .update_session_provider_conversation_id("worker", Some("conversation".to_string()))
        .await
        .expect("conversation");
    db.sessions()
        .update_session_instruction_conversation_id("worker", Some("instructions".to_string()))
        .await
        .expect("instructions");
}

/// Builds the host boundary without starting a worker or touching the
/// filesystem.
fn turn_test_context(db: AppRepositories) -> SessionWorkerContext {
    SessionWorkerContext {
        sync_mcp: SessionSyncMcp::default(),
        agentty_root: PathBuf::from("/agentty-root"),
        app_event_tx: mpsc::unbounded_channel().0,
        available_agent_kinds: Arc::from(AgentKind::ALL),
        graph_activity: GraphActivityRegistry::default(),
        orchestration: crate::app::orchestrator_brief::TurnOrchestration::unorchestrated(),
        delegation: ag_contracts::Delegation::Off,
        harness_models: HarnessModels::default(),
        branch_operation_lock: Arc::new(tokio::sync::Mutex::new(())),
        cancel_token: Arc::new(Mutex::new(CancellationToken::new())),
        cargo_cache: CargoCacheWarmer::default(),
        child_pid: Arc::new(Mutex::new(None)),
        clock: Arc::new(crate::infra::clock::RealClock),
        db,
        folder: PathBuf::from("/project/worktree"),
        fs_client: Arc::new(crate::infra::fs::MockFsClient::new()),
        git_client: Arc::new(ag_git::MockGitClient::new()),
        queued_messages: Arc::default(),
        queued_message_save_lock: Arc::default(),
        review_request_client: Arc::new(ag_forge::MockReviewRequestClient::new()),
        session_agent: AgentSelection::new(AgentKind::Antigravity, AgentModel::Gemini38Flash),
        session_id: "worker".into(),
        session_commands: accepting_session_commands(),
        session_run: SessionRunClient::from_channel(
            "worker".to_string(),
            Arc::new(MockAgentChannel::new()),
        ),
        session_update_versions: Arc::default(),
        status: Arc::new(Mutex::new(Status::InProgress)),
        transcript: Arc::new(Mutex::new(SessionTranscript::default())),
    }
}

#[tokio::test]
async fn an_automatic_turn_leaves_the_users_approvals_for_their_next_turn() {
    // Arrange: the user approved a command for their next turn of a
    // harness session.
    let db = AppRepositories::in_memory().await.expect("db");
    let project_id = db
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("project");
    db.sessions()
        .insert_session("sess1", "kimi-k3", "main", "Review", project_id)
        .await
        .expect("session");
    db.sandbox_escapes()
        .approve_sandbox_escape(
            "sess1",
            "cargo test",
            ag_contracts::SandboxEscapeScope::NextTurn,
        )
        .await
        .expect("approval");
    let user = TurnMetadata {
        published_upstream_ref: None,
        reads_only: false,
        generated_turn: None,
        is_user_message: true,
        forwards_prompt: true,
        orchestrator: None,
        review_comment_thread_ids: Vec::new(),
        session_agent: AgentSelection::new(AgentKind::Harness, AgentModel::KimiK3),
    };
    let automatic = TurnMetadata {
        published_upstream_ref: None,
        reads_only: false,
        generated_turn: None,
        is_user_message: false,
        forwards_prompt: false,
        orchestrator: Some(Box::new(
            crate::app::orchestrator_brief::OrchestratorScope {
                automatic_batch: Some("auto".into()),
                ..crate::app::orchestrator_brief::OrchestratorScope::default()
            },
        )),
        review_comment_thread_ids: Vec::new(),
        session_agent: AgentSelection::new(AgentKind::Harness, AgentModel::KimiK3),
    };

    let read_only_user = TurnMetadata {
        published_upstream_ref: None,
        reads_only: true,
        generated_turn: None,
        is_user_message: true,
        forwards_prompt: true,
        orchestrator: None,
        review_comment_thread_ids: Vec::new(),
        session_agent: AgentSelection::new(AgentKind::Harness, AgentModel::KimiK3),
    };

    // Act
    let during_automatic = take_sandbox_escapes(
        &db,
        "sess1",
        &automatic,
        &ag_contracts::AgentRequestKind::SessionResume,
    )
    .await;
    let during_read_only_user = take_sandbox_escapes(
        &db,
        "sess1",
        &read_only_user,
        &ag_contracts::AgentRequestKind::SessionResume,
    )
    .await;
    let during_user = take_sandbox_escapes(
        &db,
        "sess1",
        &user,
        &ag_contracts::AgentRequestKind::SessionResume,
    )
    .await;

    // Assert
    assert!(matches!(
        during_automatic,
        ag_contracts::SandboxEscapes::Unavailable
    ));
    assert!(matches!(
        during_read_only_user,
        ag_contracts::SandboxEscapes::Unavailable
    ));
    assert!(matches!(
        during_user,
        ag_contracts::SandboxEscapes::Ask { approved }
            if approved == BTreeSet::from(["cargo test".to_string()])
    ));
}

fn test_sync_access(token: &str) -> SyncAccess {
    SyncAccess {
        client: Arc::new(MockPlatformClient::new()),
        platform_url: "https://platform.example".to_string(),
        ticket: SyncTicket::default(),
        token: AccessToken::new(token.to_string()),
    }
}

#[tokio::test]
async fn session_sync_mcp_returns_none_when_offline_unauthenticated_or_unconfigured() {
    // Arrange
    let db = AppRepositories::in_memory().await.expect("db");
    let project_id = db
        .projects()
        .upsert_project("/tmp/project-sync-mcp-none", Some("main".to_string()))
        .await
        .expect("project");
    let sync_access_slot: SyncAccessSlot = Arc::default();
    let mut context = turn_test_context(db.clone());
    context.sync_mcp = SessionSyncMcp::new(Arc::clone(&sync_access_slot));

    // Act
    let offline = context
        .session_sync_mcp(Some(project_id), PermissionMode::ReadOnlyOffline)
        .await;
    let without_access = context
        .session_sync_mcp(Some(project_id), PermissionMode::AutoEdit)
        .await;
    *sync_access_slot.lock().expect("slot lock") = Some(test_sync_access("agp_one"));
    let without_project = context
        .session_sync_mcp(None, PermissionMode::AutoEdit)
        .await;
    let without_setting = context
        .session_sync_mcp(Some(project_id), PermissionMode::AutoEdit)
        .await;

    // Assert
    assert!(offline.is_none());
    assert!(without_access.is_none());
    assert!(without_project.is_none());
    assert!(without_setting.is_none());
}

#[tokio::test]
async fn session_sync_mcp_reuses_and_replaces_proxy_for_project_and_token() {
    // Arrange
    let db = AppRepositories::in_memory().await.expect("db");
    let project_id = db
        .projects()
        .upsert_project("/tmp/project-sync-mcp-cache", Some("main".to_string()))
        .await
        .expect("project");
    db.settings()
        .upsert_project_setting(project_id, SettingName::SyncProject, "AGTY")
        .await
        .expect("sync project");
    let sync_access_slot: SyncAccessSlot = Arc::new(Mutex::new(Some(test_sync_access("agp_one"))));
    let mut context = turn_test_context(db.clone());
    context.sync_mcp = SessionSyncMcp::new(Arc::clone(&sync_access_slot));

    // Act
    let first = context
        .session_sync_mcp(Some(project_id), PermissionMode::AutoEdit)
        .await
        .expect("first server");
    let reused = context
        .session_sync_mcp(Some(project_id), PermissionMode::AutoEdit)
        .await
        .expect("reused server");

    *sync_access_slot.lock().expect("slot lock") = Some(test_sync_access("agp_two"));
    let rotated = context
        .session_sync_mcp(Some(project_id), PermissionMode::AutoEdit)
        .await
        .expect("rotated token server");

    db.settings()
        .upsert_project_setting(project_id, SettingName::SyncProject, "OTHER")
        .await
        .expect("updated sync project");
    let changed_project = context
        .session_sync_mcp(Some(project_id), PermissionMode::AutoEdit)
        .await
        .expect("changed project server");

    *sync_access_slot.lock().expect("slot lock") = None;
    let cleared = context
        .session_sync_mcp(Some(project_id), PermissionMode::AutoEdit)
        .await;

    // Assert
    assert_eq!(first.url, reused.url);
    assert_eq!(first.bearer_token.expose(), reused.bearer_token.expose());
    assert_ne!(first.url, rotated.url);
    assert_ne!(first.bearer_token.expose(), rotated.bearer_token.expose());
    assert_ne!(rotated.url, changed_project.url);
    assert!(cleared.is_none());
}

#[test]
fn unwrap_started_proxy_returns_none_on_error() {
    // Arrange
    enable_tracing_log_fallback();
    let session_id = crate::domain::session::SessionId::from("sess-proxy-err");

    // Act
    let outcome = unwrap_started_proxy(&session_id, Err(ProxyError::Entropy));

    // Assert
    assert!(outcome.is_none());
}

#[tokio::test]
async fn restrict_automatic_turn_clears_sync_mcp() {
    // Arrange
    let db = AppRepositories::in_memory().await.expect("db");
    let context = turn_test_context(db);
    let turn_metadata = TurnMetadata {
        published_upstream_ref: None,
        reads_only: false,
        generated_turn: None,
        is_user_message: false,
        forwards_prompt: false,
        orchestrator: None,
        review_comment_thread_ids: Vec::new(),
        session_agent: AgentSelection::new(AgentKind::Harness, AgentModel::KimiK3),
    };
    let env = resolved_turn_test_env();
    let prompt = TurnPrompt::from("test");
    let mut prepared = prepare_turn_request(
        &context,
        &turn_metadata,
        AgentRequestKind::SessionStart,
        None,
        &prompt,
        &env,
    )
    .await;
    prepared.request.sync_mcp = Some(ag_contracts::SessionMcpServer {
        bearer_token: ag_contracts::McpBearerToken::new("tok".to_string()),
        client: None,
        name: "sync".to_string(),
        records_decisions: false,
        url: "http://127.0.0.1:9/mcp".to_string(),
    });

    // Act
    restrict_automatic_turn(&mut prepared.request);

    // Assert
    assert_eq!(
        prepared.request.permission_mode,
        PermissionMode::ReadOnlyOffline
    );
    assert!(prepared.request.sync_mcp.is_none());
}

#[tokio::test]
async fn prepare_turn_request_scopes_sync_mcp_for_readonly_and_automatic_turns() {
    // Arrange
    let db = AppRepositories::in_memory().await.expect("db");
    let project_id = db
        .projects()
        .upsert_project("/tmp/project-sync-mcp-prepare", Some("main".to_string()))
        .await
        .expect("project");
    db.sessions()
        .insert_session("worker", "kimi-k3", "main", "InProgress", project_id)
        .await
        .expect("session");
    db.settings()
        .upsert_project_setting(project_id, SettingName::SyncProject, "AGTY")
        .await
        .expect("sync project");
    let sync_access_slot: SyncAccessSlot = Arc::new(Mutex::new(Some(test_sync_access("agp_one"))));
    let mut context = turn_test_context(db);
    context.sync_mcp = SessionSyncMcp::new(sync_access_slot);
    context.git_client = forked_git_client();
    let env = resolved_turn_test_env();
    let prompt = TurnPrompt::from("test");

    let readonly_meta = TurnMetadata {
        published_upstream_ref: None,
        reads_only: true,
        generated_turn: None,
        is_user_message: true,
        forwards_prompt: true,
        orchestrator: None,
        review_comment_thread_ids: Vec::new(),
        session_agent: AgentSelection::new(AgentKind::Harness, AgentModel::KimiK3),
    };
    let automatic_meta = TurnMetadata {
        published_upstream_ref: None,
        reads_only: false,
        generated_turn: None,
        is_user_message: false,
        forwards_prompt: false,
        orchestrator: Some(Box::new(
            crate::app::orchestrator_brief::OrchestratorScope {
                automatic_batch: Some("batch-1".into()),
                ..crate::app::orchestrator_brief::OrchestratorScope::default()
            },
        )),
        review_comment_thread_ids: Vec::new(),
        session_agent: AgentSelection::new(AgentKind::Harness, AgentModel::KimiK3),
    };

    // Act
    let readonly_turn = prepare_turn_request(
        &context,
        &readonly_meta,
        AgentRequestKind::SessionStart,
        None,
        &prompt,
        &env,
    )
    .await;
    let automatic_turn = prepare_turn_request(
        &context,
        &automatic_meta,
        AgentRequestKind::SessionStart,
        None,
        &prompt,
        &env,
    )
    .await;

    // Assert
    assert_eq!(
        readonly_turn.request.permission_mode,
        PermissionMode::ReadOnly
    );
    assert!(
        readonly_turn
            .request
            .sync_mcp
            .expect("readonly sync mcp")
            .url
            .ends_with("/mcp/readonly")
    );
    assert_eq!(
        automatic_turn.request.permission_mode,
        PermissionMode::ReadOnlyOffline
    );
    assert!(automatic_turn.request.sync_mcp.is_none());
}
