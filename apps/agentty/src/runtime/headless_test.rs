//! Outcome classification, settling, question answers, and summary
//! extraction of headless runs.

use std::collections::BTreeSet;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use ag_contracts::{
    AgentError, Delegation, ReasoningLevel, ResponseStyle, SandboxEscapeRequest,
    SandboxEscapeScope, SpeedMode, TranscriptTurn, TranscriptTurnStatus,
};
use ag_protocol::QuestionItem;
use ag_session::{
    Session, SessionError as ApiSessionError, SessionFocusedReview, SessionId, SessionMessage,
    SessionMessageKind, SessionSettings, SessionStatus,
};
use ag_worker::{HEARTBEAT_INTERVAL, HEARTBEAT_STALL_WINDOW, HarnessCostCap};
use serde_json::json;

use super::{
    CostSummary, DelegationSummary, DiscardedResponseSummary, FocusedReviewSummary,
    HeadlessOutcome, HeadlessRequest, HeadlessRun, QuestionPolicy, ReportActivity, RequestSummary,
    RequestTokens, RequestTotals, STALL_CONFIRMATION, Stall, StallGuard, TokenSummary, TurnSummary,
    TurnUsageSummary, VisibleProgress, WatchedOperation, agent_selection, automatic_answers,
    is_settled, missing_session, parse_max_cost_usd, turn_failure, workflow_error, write_message,
};
use crate::domain::agent::{AgentKind, AgentModel, AgentSelection};
use crate::infra::db::{
    Database, GRAPH_NODE_ACTIVITY_OPERATION_KIND, SessionOperationRow, SessionUsageRow,
};
use crate::test_support::new_git_test_app_with_pool;

/// Returns a settled harness turn with `status` and `failure`.
fn turn(status: TranscriptTurnStatus, failure: Option<&str>) -> TranscriptTurn {
    let mut turn = TranscriptTurn::new(0, status, SystemTime::UNIX_EPOCH, SystemTime::UNIX_EPOCH);
    turn.failure = failure.map(str::to_string);

    turn
}

/// Returns a session in `status` whose transcript holds `messages` in order.
fn session(status: SessionStatus, messages: &[SessionMessageKind]) -> Session {
    Session {
        created_at: 0,
        draft_prompt: None,
        focused_review: None,
        graph: None,
        graph_question_target: None,
        id: SessionId::from("session-1"),
        messages: messages
            .iter()
            .zip(0..)
            .map(|(kind, position)| SessionMessage::new(position, *kind, "text"))
            .collect(),
        progress: None,
        published_upstream_ref: None,
        questions: Vec::new(),
        queued_actions: Vec::new(),
        queued_messages: Vec::new(),
        review_request: None,
        settings: SessionSettings {
            agent: AgentSelection::new(AgentKind::Harness, AgentModel::MuseSpark13),
            base_branch: "main".to_string(),
            is_draft: false,
            project_id: 1,
            reasoning_level: ReasoningLevel::default(),
            response_style: ResponseStyle::default(),
            speed_mode: SpeedMode::default(),
        },
        status,
        title: None,
        updated_at: 0,
    }
}

#[test]
fn outcomes_follow_the_last_turn_and_classify_cut_off_failures() {
    // Arrange
    let cases = [
        (Vec::new(), HeadlessOutcome::Failed),
        (
            vec![turn(TranscriptTurnStatus::Completed, None)],
            HeadlessOutcome::Review,
        ),
        (
            vec![turn(TranscriptTurnStatus::Interrupted, None)],
            HeadlessOutcome::Incomplete,
        ),
        (
            vec![turn(TranscriptTurnStatus::Failed, Some("budget_exhausted"))],
            HeadlessOutcome::Incomplete,
        ),
        (
            vec![turn(
                TranscriptTurnStatus::Failed,
                Some("budget_exhausted:tokens"),
            )],
            HeadlessOutcome::Incomplete,
        ),
        (
            vec![turn(
                TranscriptTurnStatus::Failed,
                Some("budget_exhausted:cost"),
            )],
            HeadlessOutcome::CostCap,
        ),
        (
            vec![
                turn(TranscriptTurnStatus::Failed, Some("budget_exhausted:cost")),
                turn(TranscriptTurnStatus::Completed, None),
            ],
            HeadlessOutcome::Review,
        ),
        (
            vec![turn(TranscriptTurnStatus::Failed, Some("auth"))],
            HeadlessOutcome::Failed,
        ),
        (
            vec![turn(TranscriptTurnStatus::Failed, None)],
            HeadlessOutcome::Failed,
        ),
    ];

    for (turns, expected) in cases {
        // Act
        let outcome = HeadlessOutcome::of_turns(&turns);

        // Assert
        assert_eq!(outcome, expected, "{turns:?}");
    }
    assert_eq!(
        [
            HeadlessOutcome::Review,
            HeadlessOutcome::Failed,
            HeadlessOutcome::Incomplete,
            HeadlessOutcome::Question,
            HeadlessOutcome::CostCap
        ]
        .map(HeadlessOutcome::exit_code),
        [0, 3, 4, 5, 6]
    );
}

#[test]
fn a_cost_cap_reads_dollar_amounts_with_up_to_six_decimal_places_above_zero() {
    // Arrange
    let valid = [
        ("5", 5_000_000),
        ("0.25", 250_000),
        ("1.000001", 1_000_001),
        ("0.000001", 1),
        ("18446744073709.551615", u64::MAX),
        (".5", 500_000),
        ("5.", 5_000_000),
    ];
    let invalid = [
        "",
        ".",
        "0",
        "0.000000",
        "0.0000001",
        "-1",
        "+1",
        "$5",
        "1e3",
        "1,5",
        " 1",
        "1.2.3",
        "five",
        "18446744073709.551616",
        "99999999999999999999",
    ];

    for (value, micro_usd) in valid {
        // Act
        let cap = parse_max_cost_usd(value);

        // Assert
        assert_eq!(cap.map(|cap| cap.max_micro_usd()), Ok(micro_usd), "{value}");
    }
    for value in invalid {
        // Act
        let error = parse_max_cost_usd(value).expect_err(value);

        // Assert
        assert!(
            error.contains("above 0 with at most 6 decimal places"),
            "{error}"
        );
        assert!(error.ends_with(&format!("got `{value}`")), "{error}");
    }
}

#[tokio::test]
async fn a_run_stopped_at_its_cost_cap_says_so_and_summarizes_the_cap() {
    // Arrange
    let (mut app, _directory, _pool) = new_git_test_app_with_pool().await;
    let session_id = SessionId::from(app.create_session().await.expect("session"));
    let cap = HarnessCostCap::new(NonZeroU64::new(1_200_000).expect("cap"));
    let run = HeadlessRun {
        agent: AgentKind::Harness,
        cost_cap: Some(cap.clone()),
        printed_position: -1,
        progress: None,
        service: app.session_service(),
        session_id,
        settled_turns: 0,
        stall_guard: StallGuard::default(),
    };
    let session = run.load(&mut app).await.expect("session");
    let mut output = Vec::new();

    // Act
    run.write_cost_cap(HeadlessOutcome::CostCap, &mut output);
    run.write_cost_cap(HeadlessOutcome::Incomplete, &mut output);
    let report = run
        .report(
            &mut app,
            HeadlessOutcome::CostCap,
            Some("budget_exhausted:cost".to_string()),
            session,
            Duration::from_secs(1),
            harness_request("muse-spark-1.3", Some(cap)),
        )
        .await
        .expect("summary");

    // Assert
    assert_eq!(
        String::from_utf8(output).expect("output"),
        "[Cost Cap] Stopped at the cost cap of $1.20: the harness model requests cost $0.00 so \
         far.\n"
    );
    assert_eq!(report.outcome, HeadlessOutcome::CostCap);
    assert_eq!(report.exit_code, 6);
    assert_eq!(report.cost.cap_micro_usd, Some(1_200_000));
    let summary = serde_json::to_value(&report).expect("summary");
    assert_eq!(summary["outcome"], "cost_cap");
    assert_eq!(summary["cost"]["cap_micro_usd"], 1_200_000);
}

#[test]
fn a_model_the_host_does_not_serve_on_the_harness_names_the_available_ones() {
    // Arrange
    let models = [
        AgentSelection::new(AgentKind::Claude, AgentModel::ClaudeOpus55),
        AgentSelection::new(AgentKind::Harness, AgentModel::MuseSpark13),
    ];

    // Act
    let selected =
        agent_selection(&models, AgentKind::Harness, "muse-spark-1.3").expect("served model");
    let error = agent_selection(&models, AgentKind::Harness, "claude-opus-5-5")
        .expect_err("CLI-only model");

    // Assert
    assert_eq!(selected.kind(), AgentKind::Harness);
    assert!(
        error.to_string().contains(
            "`claude-opus-5-5` is not an available harness model. Available: muse-spark-1.3."
        ),
        "{error}"
    );
}

#[test]
fn an_agent_cli_selects_its_own_models_and_names_them_or_its_missing_executable() {
    // Arrange
    let models = [
        AgentSelection::new(AgentKind::Claude, AgentModel::ClaudeOpus55),
        AgentSelection::new(AgentKind::Claude, AgentModel::ClaudeSonnet55),
        AgentSelection::new(AgentKind::Harness, AgentModel::ClaudeSonnet55),
        AgentSelection::new(AgentKind::Harness, AgentModel::MuseSpark13),
    ];

    // Act
    let selected =
        agent_selection(&models, AgentKind::Claude, "claude-sonnet-5-5").expect("offered model");
    let unknown_model = agent_selection(&models, AgentKind::Claude, "muse-spark-1.3")
        .expect_err("harness-only model");
    let missing_cli =
        agent_selection(&models, AgentKind::Codex, "gpt-6.1-sol").expect_err("no Codex CLI");

    // Assert
    assert_eq!(
        selected,
        AgentSelection::new(AgentKind::Claude, AgentModel::ClaudeSonnet55)
    );
    assert!(
        unknown_model.to_string().contains(
            "Model `muse-spark-1.3` is not an available claude model. Available: claude-opus-5-5, \
             claude-sonnet-5-5."
        ),
        "{unknown_model}"
    );
    assert!(
        missing_cli
            .to_string()
            .contains("Agent `codex` is not available: its `codex` CLI was not found on `PATH`."),
        "{missing_cli}"
    );
}

#[test]
fn an_agent_cli_send_fails_only_when_its_last_turn_left_its_backend_error() {
    // Arrange
    let message = |kind, content: &str| SessionMessage::new(0, kind, content);
    let answered = [
        message(SessionMessageKind::UserPrompt, "Create notes"),
        message(SessionMessageKind::ActivitySummary, "turn-summary v1"),
        message(SessionMessageKind::AssistantAnswer, "Created notes.txt."),
        message(SessionMessageKind::WorkflowNotice, "[Commit] committed"),
    ];
    let failed_while_applying_review = [
        message(SessionMessageKind::UserPrompt, "Create notes"),
        message(SessionMessageKind::AssistantAnswer, "Created notes.txt."),
        message(SessionMessageKind::AgentPrompt, "Apply the suggestions"),
        message(SessionMessageKind::WorkflowNotice, "\nclaude exited 1\n"),
    ];
    let stopped = [
        message(SessionMessageKind::UserPrompt, "Create notes"),
        message(
            SessionMessageKind::WorkflowNotice,
            "\n[Stopped] Agent run canceled\n",
        ),
    ];
    let refused = [message(
        SessionMessageKind::WorkflowNotice,
        "[Error] Session is busy",
    )];
    let committed_without_answer = [
        message(SessionMessageKind::UserPrompt, "Create notes"),
        message(SessionMessageKind::WorkflowNotice, "\n[Auto Address] on\n"),
        message(SessionMessageKind::ActivitySummary, "turn-summary v1"),
        message(SessionMessageKind::WorkflowNotice, "\n[Commit] committed\n"),
    ];
    let failed_after_a_notice = [
        message(SessionMessageKind::UserPrompt, "Create notes"),
        message(SessionMessageKind::WorkflowNotice, "\n[Auto Address] on\n"),
        message(SessionMessageKind::WorkflowNotice, "\nclaude exited 1\n"),
    ];
    let outcome = |messages: &[SessionMessage]| {
        HeadlessOutcome::of_messages(&messages.iter().collect::<Vec<_>>())
    };

    // Act, Assert
    assert_eq!(outcome(&answered), (HeadlessOutcome::Review, None));
    assert_eq!(
        outcome(&failed_while_applying_review),
        (HeadlessOutcome::Failed, Some("claude exited 1".to_string()))
    );
    assert_eq!(
        outcome(&stopped),
        (
            HeadlessOutcome::Incomplete,
            Some("[Stopped] Agent run canceled".to_string())
        )
    );
    assert_eq!(
        outcome(&refused),
        (
            HeadlessOutcome::Failed,
            Some("[Error] Session is busy".to_string())
        )
    );
    assert_eq!(
        outcome(&committed_without_answer),
        (HeadlessOutcome::Review, None)
    );
    assert_eq!(
        outcome(&failed_after_a_notice),
        (HeadlessOutcome::Failed, Some("claude exited 1".to_string()))
    );
    assert_eq!(
        outcome(&[]),
        (
            HeadlessOutcome::Failed,
            Some("The message started no turn".to_string())
        )
    );
}

#[test]
fn a_harness_send_names_its_turn_failure_its_own_notice_or_that_no_turn_started() {
    // Arrange
    let notice = SessionMessage::new(1, SessionMessageKind::WorkflowNotice, "[Error] Busy");
    let prompt = SessionMessage::new(0, SessionMessageKind::UserPrompt, "Create notes");
    let failed = [turn(TranscriptTurnStatus::Failed, Some("auth"))];
    let unexplained = [turn(TranscriptTurnStatus::Failed, None)];

    // Act, Assert
    assert_eq!(
        turn_failure(&failed, &[&prompt, &notice]),
        Some("auth".to_string())
    );
    assert_eq!(
        turn_failure(&unexplained, &[&prompt, &notice]),
        Some("[Error] Busy".to_string())
    );
    assert_eq!(turn_failure(&unexplained, &[&prompt]), None);
    assert_eq!(
        turn_failure(&[], &[&notice]),
        Some("[Error] Busy".to_string())
    );
    assert_eq!(
        turn_failure(&[], &[]),
        Some("The message started no turn".to_string())
    );
}

#[test]
fn a_message_settles_once_its_operation_finished_with_nothing_queued() {
    // Arrange
    let operation = |session_id: &str| SessionOperationRow {
        cancel_requested: false,
        finished_at: None,
        heartbeat_at: None,
        id: "operation-1".to_string(),
        kind: "reply".to_string(),
        last_error: None,
        queued_at: 0,
        session_id: session_id.to_string(),
        started_at: None,
        status: "queued".to_string(),
    };
    let admitted = [operation("session-1")];
    let other_session = [operation("session-2")];
    let running = session(SessionStatus::InProgress, &[SessionMessageKind::UserPrompt]);
    let silent = session(SessionStatus::Review, &[SessionMessageKind::UserPrompt]);
    let answered = session(
        SessionStatus::Review,
        &[
            SessionMessageKind::UserPrompt,
            SessionMessageKind::AssistantAnswer,
        ],
    );
    let asked = session(
        SessionStatus::Question,
        &[
            SessionMessageKind::UserPrompt,
            SessionMessageKind::AssistantAnswer,
        ],
    );
    let refused = session(SessionStatus::Review, &[SessionMessageKind::WorkflowNotice]);
    let queued = Session {
        queued_messages: vec!["next".to_string()],
        ..answered.clone()
    };
    let committing = Session {
        progress: Some("Committing...".to_string()),
        ..answered.clone()
    };

    // Act, Assert
    assert!(!is_settled(&running, &[]));
    // A follow-up is admitted while the session still reads as in review.
    assert!(!is_settled(&silent, &admitted));
    // A turn without an answer or changes leaves only its prompt.
    assert!(is_settled(&silent, &[]));
    assert!(is_settled(&silent, &other_session));
    assert!(!is_settled(&answered, &admitted));
    assert!(is_settled(&answered, &[]));
    assert!(is_settled(&asked, &[]));
    assert!(is_settled(&refused, &[]));
    assert!(!is_settled(&queued, &[]));
    assert!(!is_settled(&committing, &[]));
}

/// A store whose clock the test sets, holding one session with a running
/// `reply` operation `turn` and a running graph lease `lease`, both started
/// at the clock's current second.
async fn liveness_store(store_clock: &Arc<AtomicI64>) -> Database {
    let timestamps = Arc::clone(store_clock);
    let database = Database::in_memory_with_timestamp_source(Arc::new(move || {
        timestamps.load(Ordering::SeqCst)
    }))
    .await
    .expect("database");
    let project = database
        .projects()
        .upsert_project("liveness-project", None)
        .await
        .expect("project");
    database
        .sessions()
        .insert_session("session", "muse-spark-1.3", "main", "InProgress", project)
        .await
        .expect("session");
    for (id, kind) in [
        ("turn", "reply"),
        ("lease", GRAPH_NODE_ACTIVITY_OPERATION_KIND),
    ] {
        database
            .operations()
            .insert_session_operation(id, "session", kind)
            .await
            .expect("queue");
        database
            .operations()
            .mark_session_operation_running(id)
            .await
            .expect("start");
    }

    database
}

/// Returns what `guard` decides at `now` from the store's own verdict on
/// the session's operations, while the session shows nothing new.
async fn observe(guard: &mut StallGuard, database: &Database, now: Instant) -> Option<Stall> {
    let shown = session(SessionStatus::InProgress, &[SessionMessageKind::UserPrompt]);

    observe_showing(guard, database, &shown, now).await
}

/// Returns what `guard` decides at `now` from the store's own verdict on
/// the session's operations and what the session `shown` displays.
async fn observe_showing(
    guard: &mut StallGuard,
    database: &Database,
    shown: &Session,
    now: Instant,
) -> Option<Stall> {
    let stalled = database
        .operation_liveness()
        .load_stalled_session_operations("session")
        .await
        .expect("stalled operations");

    guard.observe(&stalled, VisibleProgress::of(shown), now)
}

#[tokio::test]
async fn a_turn_that_works_without_reporting_ends_only_once_the_session_is_silent_too() {
    // Arrange: the turn's heartbeats stopped an hour ago, as when they
    // cannot be written, but its session still shows work.
    let store_clock = Arc::new(AtomicI64::new(1_000));
    let database = liveness_store(&store_clock).await;
    store_clock.store(1_000 + 60 * 60, Ordering::SeqCst);
    let mut guard = StallGuard::default();
    let started = Instant::now();
    let at = |seconds: u64| started + Duration::from_secs(seconds);
    let prompted = session(SessionStatus::InProgress, &[SessionMessageKind::UserPrompt]);
    let mut working = Vec::new();
    let mut silent = Vec::new();

    // Act: for an hour the session changes one thing every ninety seconds,
    // in turn its progress line, its transcript, its queue, and its status,
    // each before the confirmation would end; then it shows nothing new.
    for step in 0..40_u64 {
        let mut shown = prompted.clone();
        shown.progress = Some(format!("Running step {}", step / 4));
        if step % 4 > 0 {
            let answer = SessionMessage::new(1, SessionMessageKind::AssistantAnswer, "text");
            shown.messages.push(answer);
        }
        if step % 4 > 1 {
            shown.queued_messages.push("next".to_string());
        }
        if step % 4 > 2 {
            shown.status = SessionStatus::Review;
        }
        for seconds in [0, 30, 60] {
            let now = at(step * 90 + seconds);
            working.push(observe_showing(&mut guard, &database, &shown, now).await);
        }
    }
    let quiet_from = 40 * 90;
    for seconds in (0..STALL_CONFIRMATION.as_secs()).step_by(30) {
        let now = at(quiet_from + seconds);
        silent.push(observe_showing(&mut guard, &database, &prompted, now).await);
    }
    let confirmed = observe_showing(
        &mut guard,
        &database,
        &prompted,
        at(quiet_from + STALL_CONFIRMATION.as_secs()),
    )
    .await;

    // Assert
    assert!(working.iter().all(Option::is_none));
    assert!(silent.iter().all(Option::is_none));
    assert_eq!(
        confirmed.map(|stall| stall.operation_id),
        Some("turn".to_string())
    );
}

#[tokio::test]
async fn a_turn_that_keeps_reporting_is_never_ended_however_long_it_runs() {
    // Arrange: a turn blocked on one long model response or command still
    // reports on every heartbeat, while a graph lease beside it never does.
    let store_clock = Arc::new(AtomicI64::new(1_000));
    let database = liveness_store(&store_clock).await;
    let interval = HEARTBEAT_INTERVAL.as_secs();
    let mut guard = StallGuard::default();
    let started = Instant::now();
    let mut stalls = Vec::new();

    // Act: twelve hours of work, observed after every heartbeat.
    for beat in 1..=(12 * 60 * 60 / interval) {
        store_clock.fetch_add(i64::try_from(interval).expect("interval"), Ordering::SeqCst);
        database
            .operations()
            .heartbeat("turn")
            .await
            .expect("heartbeat");
        let now = started + Duration::from_secs(beat * interval);
        stalls.extend(observe(&mut guard, &database, now).await);
    }

    // Assert
    assert_eq!(stalls, []);
}

#[tokio::test]
async fn a_silent_operation_ends_the_wait_only_after_the_run_watched_it_stay_silent() {
    // Arrange: the turn's end was never recorded, so it stays running
    // without another heartbeat.
    let store_clock = Arc::new(AtomicI64::new(1_000));
    let database = liveness_store(&store_clock).await;
    let window = i64::try_from(HEARTBEAT_STALL_WINDOW.as_secs()).expect("window");
    let confirmation = i64::try_from(STALL_CONFIRMATION.as_secs()).expect("confirmation");
    let mut guard = StallGuard::default();
    let started = Instant::now();
    let mut watched = Vec::new();

    // Act: the run observes every ten seconds, on both clocks.
    store_clock.store(1_000 + window - 1, Ordering::SeqCst);
    let within_the_window = observe(&mut guard, &database, started).await;
    for seconds in (0..confirmation).step_by(10) {
        store_clock.store(1_000 + window + seconds, Ordering::SeqCst);
        let now = started + Duration::from_secs(u64::try_from(seconds).expect("seconds"));
        watched.push(observe(&mut guard, &database, now).await);
    }
    store_clock.store(1_000 + window + confirmation, Ordering::SeqCst);
    let confirmed = observe(&mut guard, &database, started + STALL_CONFIRMATION).await;

    // Assert
    assert_eq!(within_the_window, None);
    assert!(watched.iter().all(Option::is_none));
    assert_eq!(
        confirmed,
        Some(Stall {
            kind: "reply".to_string(),
            operation_id: "turn".to_string(),
            silent_seconds: window + confirmation,
        })
    );
}

#[tokio::test]
async fn a_worker_that_reports_again_after_the_machine_slept_keeps_its_run() {
    // Arrange: the machine slept for eight hours, so the wall clock jumped
    // past the last heartbeat of a healthy turn.
    let store_clock = Arc::new(AtomicI64::new(1_000));
    let database = liveness_store(&store_clock).await;
    let mut guard = StallGuard::default();
    let woke = Instant::now();
    let at = |seconds: u64| woke + Duration::from_secs(seconds);
    store_clock.store(1_000 + 8 * 60 * 60, Ordering::SeqCst);

    // Act: the run sees the old heartbeat, then the resumed worker reports
    // within its interval; much later the worker dies, and the run is
    // itself suspended once while it watches the silence.
    let after_wake = observe(&mut guard, &database, woke).await;
    let before_the_report = observe(&mut guard, &database, at(29)).await;
    database
        .operations()
        .heartbeat("turn")
        .await
        .expect("heartbeat");
    let after_the_report = observe(&mut guard, &database, at(30)).await;
    let long_after_the_report = observe(&mut guard, &database, at(10_000)).await;
    store_clock.fetch_add(60 * 60, Ordering::SeqCst);
    let silent_again = observe(&mut guard, &database, at(20_000)).await;
    let watched = observe(&mut guard, &database, at(20_030)).await;
    let after_a_suspension = observe(&mut guard, &database, at(20_200)).await;
    let mut confirming = Vec::new();
    for seconds in (20_230..20_320).step_by(30) {
        confirming.push(observe(&mut guard, &database, at(seconds)).await);
    }
    let confirmed = observe(&mut guard, &database, at(20_320)).await;

    // Assert
    assert_eq!(after_wake, None);
    assert_eq!(before_the_report, None);
    assert_eq!(after_the_report, None);
    assert_eq!(long_after_the_report, None);
    assert_eq!(silent_again, None);
    assert_eq!(watched, None);
    assert_eq!(after_a_suspension, None);
    assert!(confirming.iter().all(Option::is_none));
    assert_eq!(
        confirmed.map(|stall| stall.operation_id),
        Some("turn".to_string())
    );
}

#[test]
fn a_stall_fails_the_send_and_says_what_stalled_and_for_how_long() {
    // Arrange
    let stall = Stall {
        kind: "reply".to_string(),
        operation_id: "operation-1".to_string(),
        silent_seconds: 432,
    };
    let sent = (HeadlessOutcome::Review, None);
    let mut settled_output = Vec::new();
    let mut stalled_output = Vec::new();
    let failure = "Operation `reply` (operation-1) stalled: it is still marked running but \
                   reported no heartbeat for 7m 12s, where one is due every 30s. The run stopped \
                   waiting for it.";

    // Act
    let settled = Stall::outcome(None, sent.clone(), &mut settled_output);
    let stalled = Stall::outcome(Some(&stall), sent.clone(), &mut stalled_output);

    // Assert
    assert_eq!(settled, sent);
    assert_eq!(settled_output, b"");
    assert_eq!(
        stalled,
        (HeadlessOutcome::Failed, Some(failure.to_string()))
    );
    assert_eq!(stalled.0.exit_code(), 3);
    assert_eq!(
        String::from_utf8(stalled_output).expect("output"),
        format!("{failure}\n")
    );
}

#[tokio::test]
async fn a_run_stops_waiting_for_a_stalled_operation_and_still_summarizes_its_session() {
    // Arrange: a turn's operation stays running with a heartbeat the store
    // judges overdue, and the run has watched it for the whole confirmation.
    let (mut app, _directory, pool) = new_git_test_app_with_pool().await;
    let session_id = SessionId::from(app.create_session().await.expect("session"));
    let operations = app.services.db().operations();
    operations
        .insert_session_operation("stuck", session_id.as_str(), "reply")
        .await
        .expect("queue");
    operations
        .mark_session_operation_running("stuck")
        .await
        .expect("start");
    sqlx::query("UPDATE session_operation SET heartbeat_at = 0 WHERE id = 'stuck'")
        .execute(&pool)
        .await
        .expect("old heartbeat");
    let now = app.services.clock().now_instant();
    let mut run = HeadlessRun {
        agent: AgentKind::Claude,
        cost_cap: None,
        printed_position: -1,
        progress: None,
        service: app.session_service(),
        session_id: session_id.clone(),
        settled_turns: 0,
        stall_guard: StallGuard::default(),
    };
    let shown = run.load(&mut app).await.expect("session");
    run.stall_guard.watched = Some(WatchedOperation {
        first_seen: now.checked_sub(STALL_CONFIRMATION).expect("uptime"),
        heartbeat_at: 0,
        last_seen: now,
        operation_id: "stuck".to_string(),
        progress: VisibleProgress::of(&shown),
    });
    let mut output = Vec::new();

    // Act
    let (session, stall) = run.settle(&mut app, &mut output).await.expect("settle");
    let (outcome, failure) =
        Stall::outcome(stall.as_ref(), (HeadlessOutcome::Review, None), &mut output);
    let report = run
        .report(
            &mut app,
            outcome,
            failure,
            session,
            Duration::from_secs(1),
            harness_request("claude-sonnet-5-5", None),
        )
        .await
        .expect("summary");

    // Assert
    let failure = report.failure.expect("failure");
    assert!(failure.starts_with("Operation `reply` (stuck) stalled: "));
    assert_eq!(report.outcome, HeadlessOutcome::Failed);
    assert_eq!(report.exit_code, 3);
    assert_eq!(report.session_id, session_id.to_string());
    assert_eq!(report.requests, []);
    assert!(
        String::from_utf8(output)
            .expect("output")
            .contains(&failure)
    );
}

#[test]
fn questions_are_answered_with_their_first_options_only_when_every_one_has_one() {
    // Arrange
    let question = |text: &str, options: &[&str]| QuestionItem {
        options: options.iter().map(ToString::to_string).collect(),
        text: text.to_string(),
    };
    let answerable = Session {
        questions: vec![question("Which?", &["Option A", "Option B"])],
        ..session(SessionStatus::Question, &[])
    };
    let open = Session {
        questions: vec![question("Which?", &["Option A"]), question("Why?", &[])],
        ..session(SessionStatus::Question, &[])
    };

    // Act
    let mut declined = BTreeSet::new();
    let answers =
        automatic_answers(QuestionPolicy::First, &answerable, &mut declined).expect("answers");
    let refused = automatic_answers(QuestionPolicy::Fail, &answerable, &mut declined);
    let unanswerable = automatic_answers(QuestionPolicy::First, &open, &mut declined);

    // Assert
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0].answer, "Option A");
    assert_eq!(answers[0].question, "Which?");
    assert_eq!(refused, None);
    assert_eq!(unanswerable, None);
    assert_eq!(declined, BTreeSet::new());
}

/// Returns the question that asks to approve running `command` outside
/// the sandbox.
fn approval_question(command: &str) -> QuestionItem {
    SandboxEscapeRequest::new(command, "It needs the network.")
        .expect("request")
        .question()
}

#[test]
fn an_approval_question_is_answered_with_its_declining_option() {
    // Arrange
    let question = approval_question("cargo fetch");
    let asking = Session {
        questions: vec![question.clone()],
        ..session(SessionStatus::Question, &[])
    };

    // Act
    let answers =
        automatic_answers(QuestionPolicy::First, &asking, &mut BTreeSet::new()).expect("answers");

    // Assert
    assert!(SandboxEscapeScope::from_answer(&question.options[0]).is_some());
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0].question, question.text);
    assert_eq!(answers[0].answer, "Keep it in the sandbox");
    assert_eq!(SandboxEscapeScope::from_answer(&answers[0].answer), None);
}

#[test]
fn an_approval_question_without_a_declining_option_stays_unanswered() {
    // Arrange
    let mut question = approval_question("cargo fetch");
    question
        .options
        .retain(|option| SandboxEscapeScope::from_answer(option).is_some());
    let asking = Session {
        questions: vec![
            QuestionItem::with_options("Which?", vec!["Option A".to_string()]),
            question.clone(),
        ],
        ..session(SessionStatus::Question, &[])
    };

    // Act
    let answers = automatic_answers(QuestionPolicy::First, &asking, &mut BTreeSet::new());

    // Assert
    assert_eq!(question.options.len(), 2);
    assert_eq!(answers, None);
}

#[test]
fn a_declined_command_asked_again_stays_unanswered_while_another_is_declined() {
    // Arrange
    let asking = |questions: Vec<QuestionItem>| Session {
        questions,
        ..session(SessionStatus::Question, &[])
    };
    let first_round = asking(vec![
        approval_question("cargo fetch"),
        approval_question("cargo fetch"),
    ]);
    let other_command = asking(vec![approval_question("npm install")]);
    let repeated = asking(vec![
        QuestionItem::with_options("Which?", vec!["Option A".to_string()]),
        SandboxEscapeRequest::new("cargo fetch", "It still needs the network.")
            .expect("request")
            .question(),
    ]);
    let mut declined = BTreeSet::new();

    // Act
    let first = automatic_answers(QuestionPolicy::First, &first_round, &mut declined);
    let other = automatic_answers(QuestionPolicy::First, &other_command, &mut declined);
    let again = automatic_answers(QuestionPolicy::First, &repeated, &mut declined);

    // Assert
    let first = first.expect("first round");
    assert_eq!(first.len(), 2);
    assert!(
        first
            .iter()
            .all(|answer| answer.answer == "Keep it in the sandbox")
    );
    let other = other.expect("another command");
    assert_eq!(other.len(), 1);
    assert_eq!(other[0].answer, "Keep it in the sandbox");
    assert_eq!(again, None);
    assert_eq!(
        declined,
        BTreeSet::from(["cargo fetch".to_string(), "npm install".to_string()])
    );
}

#[test]
fn mixed_questions_take_first_options_except_for_approvals() {
    // Arrange
    let asking = Session {
        questions: vec![
            QuestionItem::with_options(
                "Which?",
                vec!["Option A".to_string(), "Option B".to_string()],
            ),
            approval_question("cargo fetch"),
            QuestionItem::with_options(
                "Run outside the sandbox?",
                vec!["Run it outside the sandbox".to_string(), "No".to_string()],
            ),
            approval_question("npm install"),
        ],
        ..session(SessionStatus::Question, &[])
    };

    // Act
    let answers =
        automatic_answers(QuestionPolicy::First, &asking, &mut BTreeSet::new()).expect("answers");

    // Assert
    let chosen: Vec<&str> = answers
        .iter()
        .map(|answer| answer.answer.as_str())
        .collect();
    assert_eq!(
        chosen,
        [
            "Option A",
            "Keep it in the sandbox",
            "Run it outside the sandbox",
            "Keep it in the sandbox",
        ]
    );
    assert!(answers.iter().all(|answer| {
        SandboxEscapeRequest::from_question(&answer.question).is_none()
            || SandboxEscapeScope::from_answer(&answer.answer).is_none()
    }));
}

#[test]
fn reports_yield_stop_reasons_and_only_the_rejected_and_repaired_tool_calls() {
    // Arrange
    let report = json!({
        "model_requests": [
            {
                "completion": {"finish_reason": "tool_calls"},
                "purpose": "turn",
                "rejected_output": false,
                "response_type": "tool_call"
            },
            {"completion": null, "purpose": "turn", "response_type": "output"}
        ],
        "tool_calls": [
            {"Read": {"duration": {"secs": 0, "nanos": 1}, "path": "a.rs"}},
            {"ReadRejected": {"duration": {"secs": 0, "nanos": 1}, "path": "missing.rs"}},
            {"Unavailable": {"duration": {"secs": 0, "nanos": 1}, "reason": "unknown", "tool": "x"}},
            {"Host": {"duration": {"secs": 0, "nanos": 1}, "outcome": "completed", "tool": "h"}},
            {"Host": {"duration": {"secs": 0, "nanos": 1}, "outcome": "rejected", "tool": "h"}},
            {"Host": {"duration": {"secs": 0, "nanos": 1}, "outcome": "result_too_large", "tool": "h"}},
            {"Host": {"duration": {"secs": 0, "nanos": 1}, "outcome": "denied", "tool": "h"}},
            "not an activity"
        ],
        "repaired_tool_calls": [
            {"call_index": 1, "repairs": ["converted_scalar"], "tool": "read"},
            {"call_index": 4, "repairs": ["decoded_string", "dropped_placeholder"], "tool": "h"},
            "not a repaired call"
        ],
        "truncated_tool_call_responses": 2
    });
    let unrepaired = json!({"model_requests": [], "tool_calls": []});
    let cut_off =
        json!({"model_requests": [], "tool_calls": [], "truncated_tool_call_responses": 1});

    // Act
    let activity = ReportActivity::of(&[
        report.to_string(),
        "not json".to_string(),
        unrepaired.to_string(),
        cut_off.to_string(),
    ]);

    // Assert
    let requests = &activity.requests;
    assert_eq!(activity.truncated_tool_call_responses, 3);
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].finish_reason.as_deref(), Some("tool_calls"));
    assert_eq!(requests[0].response_type.as_deref(), Some("tool_call"));
    assert_eq!(requests[1].finish_reason, None);
    assert!(!requests[1].rejected_output);
    assert!(requests.iter().all(|request| !request.delegated));
    assert_eq!(
        activity.rejected_tool_calls,
        [
            json!({"kind": "ReadRejected", "path": "missing.rs"}),
            json!({"kind": "Unavailable", "reason": "unknown", "tool": "x"}),
            json!({"kind": "Host", "outcome": "rejected", "tool": "h"}),
            json!({"kind": "Host", "outcome": "denied", "tool": "h"}),
        ]
    );
    assert_eq!(
        activity.repaired_tool_calls,
        [
            json!({"repairs": ["converted_scalar"], "tool": "read"}),
            json!({"repairs": ["decoded_string", "dropped_placeholder"], "tool": "h"}),
        ]
    );
    assert_eq!(activity.delegate_calls, []);
    // Requests without recorded usage or cost count, with nothing to sum.
    assert_eq!(activity.turn_usage.lead, activity.turn_usage.total);
    assert_eq!(
        activity.turn_usage.total,
        RequestTotals {
            cost_micro_usd: None,
            requests: 2,
            tokens: TokenSummary::default(),
        }
    );
    assert_eq!(
        ReportActivity::of(&[]).turn_usage,
        TurnUsageSummary::default()
    );
}

/// Returns a recorded model request with `usage` priced at `cost`
/// micro-USD, sent by the child of `delegate_call_id` when given.
fn recorded_request(
    usage: &serde_json::Value,
    cost: Option<u64>,
    delegate_call_id: Option<&str>,
) -> serde_json::Value {
    let mut request = json!({
        "completion": {"finish_reason": "stop", "usage": usage},
        "purpose": "Turn",
        "response_type": "Output"
    });
    if let Some(cost) = cost {
        request["cost"] = json!({"micro_usd": cost, "pricing": "built_in"});
    }
    if let Some(call_id) = delegate_call_id {
        request["delegate_call_id"] = json!(call_id);
        request["model"] = json!("anthropic/claude-haiku-5-5");
        request["purpose"] = json!("Delegated");
    }

    request
}

#[test]
fn reports_describe_each_delegate_call_by_how_it_was_answered() {
    // Arrange
    let delegate = |fields: serde_json::Value| {
        let mut activity = json!({
            "corrections": 0, "duration": {"secs": 1, "nanos": 0}, "model_requests": 2,
            "not_found": false, "outcome": "answered", "tool_calls": 3, "verified": false
        });
        for (key, value) in fields.as_object().into_iter().flatten() {
            activity[key] = value.clone();
        }

        json!({"Delegate": activity})
    };
    let report = json!({
        "tool_calls": [
            delegate(json!({"verified": true})),
            delegate(json!({"corrections": 1})),
            delegate(json!({"not_found": true})),
            delegate(json!({"outcome": "limit_reached", "model_requests": 20})),
        ]
    });

    // Act
    let activity = ReportActivity::of(&[report.to_string()]);

    // Assert
    let calls = activity
        .delegate_calls
        .iter()
        .map(|call| {
            (
                call.status.as_str(),
                call.corrections,
                call.model_requests,
                call.tool_calls,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        calls,
        [
            ("verified", 0, 2, 3),
            ("unverified", 1, 2, 3),
            ("not_found", 0, 2, 3),
            ("limit_reached", 0, 20, 3),
        ]
    );
    assert_eq!(
        activity.rejected_tool_calls,
        Vec::<serde_json::Value>::new()
    );
}

#[test]
fn reports_sum_delegated_requests_apart_from_the_sessions_own() {
    // Arrange
    let lead_usage = json!({
        "cache_hit": 40, "cache_miss": 60, "cache_write": 5, "input": 100, "output": 10,
        "reasoning": 2, "total": 110
    });
    let child_usage = json!({
        "cache_hit": null, "cache_miss": null, "input": 30, "output": 4, "reasoning": null,
        "total": 34
    });
    let mut retried = recorded_request(&child_usage, Some(7), Some("call-1"));
    retried["completion"]["discarded_usage"] = json!([child_usage]);
    let report = json!({
        "model_requests": [
            recorded_request(&lead_usage, Some(100), None),
            recorded_request(&child_usage, Some(7), Some("call-1")),
            retried,
            recorded_request(&lead_usage, Some(100), None),
        ]
    });
    let unpriced_lead = json!({
        "model_requests": [
            recorded_request(&lead_usage, None, None),
            recorded_request(&child_usage, Some(7), Some("call-1")),
        ]
    });

    // Act
    let activity = ReportActivity::of(&[report.to_string()]);
    let unpriced = ReportActivity::of(&[unpriced_lead.to_string()]);

    // Assert
    let delegated = activity
        .requests
        .iter()
        .map(|request| (request.delegated, request.model.as_deref()))
        .collect::<Vec<_>>();
    assert_eq!(
        delegated,
        [
            (false, None),
            (true, Some("anthropic/claude-haiku-5-5")),
            (true, Some("anthropic/claude-haiku-5-5")),
            (false, None),
        ]
    );
    assert_eq!(
        activity.turn_usage.lead,
        RequestTotals {
            cost_micro_usd: Some(200),
            requests: 2,
            tokens: TokenSummary {
                cache_read: Some(80),
                cache_write: Some(10),
                input: 200,
                output: 20,
                reasoning: Some(4),
            },
        }
    );
    // The children add three responses, one of them discarded and sent
    // again, whose provider reported no cache or reasoning detail.
    assert_eq!(
        activity.turn_usage.total,
        RequestTotals {
            cost_micro_usd: Some(214),
            requests: 4,
            tokens: TokenSummary {
                cache_read: None,
                cache_write: None,
                input: 290,
                output: 32,
                reasoning: None,
            },
        }
    );
    // One unpriced request leaves the cost of its group unknown.
    assert_eq!(unpriced.turn_usage.lead.cost_micro_usd, None);
    assert_eq!(unpriced.turn_usage.total.cost_micro_usd, None);
}

#[test]
fn the_summary_names_the_delegation_a_run_asked_for() {
    // Arrange
    let named = Delegation::On {
        model: Some("claude-haiku-5-5".to_string()),
    };

    // Act
    let summaries = [
        DelegationSummary::from(&Delegation::Off),
        DelegationSummary::from(&Delegation::On { model: None }),
        DelegationSummary::from(&named),
    ];

    // Assert
    assert_eq!(
        summaries.map(|summary| (summary.mode, summary.model)),
        [
            ("off", None),
            ("on", None),
            ("on", Some("claude-haiku-5-5".to_string())),
        ]
    );
}

#[test]
fn a_request_of_a_completed_turn_carries_its_recorded_figures() {
    // Arrange
    let completed = json!({
        "model_requests": [{
            "completion": {
                "delivery": {
                    "attempts": 3,
                    "retry_wait": {"secs": 1, "nanos": 500_000_000},
                    "time_to_first_output": {"secs": 0, "nanos": 420_000_000}
                },
                "finish_reason": "stop",
                "response_model": "muse-spark-1.3-20261101",
                "usage": {
                    "cache_hit": 900,
                    "cache_miss": 300,
                    "cache_write": 200,
                    "input": 1200,
                    "output": 80,
                    "reasoning": 30,
                    "total": 1280
                }
            },
            "cost": {"micro_usd": 1250, "pricing": "built_in"},
            "duration": {"secs": 2, "nanos": 345_000_000},
            "model": "muse-spark-1.3",
            "purpose": "Turn",
            "rejected_output": false,
            "response_type": "Output"
        }],
        "tool_calls": []
    });

    // Act
    let requests = ReportActivity::of(&[completed.to_string()]).requests;

    // Assert
    assert_eq!(
        serde_json::to_value(&requests).expect("requests serialize"),
        json!([{
            "attempts": 3,
            "cost_micro_usd": 1250,
            "cost_pricing": "built_in",
            "delegated": false,
            "discarded_responses": [],
            "duration_ms": 2345,
            "finish_reason": "stop",
            "model": "muse-spark-1.3",
            "purpose": "Turn",
            "rejected_output": false,
            "response_model": "muse-spark-1.3-20261101",
            "response_type": "Output",
            "retry_wait_ms": 1500,
            "time_to_first_output_ms": 420,
            "tokens": {
                "cache_read": 900,
                "cache_write": 200,
                "input": 1200,
                "output": 80,
                "reasoning": 30
            },
            "unreported_responses": 0
        }])
    );
}

#[test]
fn a_request_lists_each_discarded_response_with_unknown_usage_as_unknown() {
    // Arrange: a request whose first response was cut off inside its stream
    // without usage, whose second failed after reporting usage, and whose
    // third answered; and a request that ended with a response cut off.
    let completed = json!({
        "model_requests": [
            {
                "completion": {
                    "discarded_output_chars": [1840, 0],
                    "discarded_usage": [
                        {"cache_hit": null, "cache_miss": null, "input": null, "output": null},
                        {"cache_hit": 20, "cache_miss": 20, "input": 40, "output": 1}
                    ],
                    "finish_reason": "stop",
                    "usage": {"cache_hit": null, "cache_miss": null, "input": 50, "output": 9}
                },
                "cost": {"micro_usd": 12, "pricing": "built_in"},
                "duration": {"secs": 3, "nanos": 0},
                "response_type": "Output"
            },
            {
                "completion": {
                    "discarded_output_chars": [77],
                    "discarded_usage": [{"cache_hit": null, "cache_miss": null}],
                    "finish_reason": "error",
                    "usage": null
                },
                "cost": {"micro_usd": 0, "pricing": "built_in"},
                "duration": {"secs": 13, "nanos": 0},
                "rejected_output": true,
                "response_type": "Output"
            }
        ],
        "tool_calls": []
    });

    // Act
    let requests = ReportActivity::of(&[completed.to_string()]).requests;

    // Assert: the response without usage reports no token count, never a
    // zero, beside how much it had streamed.
    let unknown = RequestTokens::default();
    assert_eq!(
        requests[0].discarded_responses,
        [
            DiscardedResponseSummary {
                output_chars: Some(1840),
                tokens: unknown,
            },
            DiscardedResponseSummary {
                output_chars: Some(0),
                tokens: RequestTokens {
                    cache_read: Some(20),
                    input: Some(40),
                    output: Some(1),
                    ..unknown
                },
            },
        ]
    );
    assert_eq!(requests[0].tokens.input, Some(50));
    assert_eq!(requests[0].unreported_responses, 1);
    assert_eq!(
        serde_json::to_value(&requests[1]).expect("request serializes"),
        json!({
            "attempts": null,
            "cost_micro_usd": 0,
            "cost_pricing": "built_in",
            "delegated": false,
            "discarded_responses": [{
                "cache_read": null,
                "cache_write": null,
                "input": null,
                "output": null,
                "output_chars": 77,
                "reasoning": null
            }],
            "duration_ms": 13000,
            "finish_reason": "error",
            "model": null,
            "purpose": null,
            "rejected_output": true,
            "response_model": null,
            "response_type": "Output",
            "retry_wait_ms": null,
            "time_to_first_output_ms": null,
            "tokens": {
                "cache_read": null,
                "cache_write": null,
                "input": null,
                "output": null,
                "reasoning": null
            },
            "unreported_responses": 1
        })
    );
}

#[test]
fn a_request_counts_each_response_that_left_out_a_token_count() {
    // Arrange: a request that failed without an answer after three
    // discarded responses, one of them reported in full; and a request
    // whose answer reported no usage after a cut-off response.
    let report = json!({
        "model_requests": [
            {
                "completion": {
                    "discarded_usage": [
                        {"input": 40, "output": 1},
                        {"input": null, "output": null},
                        {"input": 40, "output": null}
                    ],
                    "finish_reason": "error",
                    "usage": null
                }
            },
            {
                "completion": {
                    "discarded_usage": [{"input": null, "output": null}],
                    "finish_reason": "stop",
                    "usage": null
                }
            }
        ]
    });

    // Act
    let requests = ReportActivity::of(&[report.to_string()]).requests;

    // Assert: the unanswered request counts only its discarded responses,
    // and the answer without usage counts beside its discarded one.
    assert_eq!(requests[0].unreported_responses, 2);
    assert_eq!(requests[1].unreported_responses, 2);
}

#[test]
fn requests_of_a_failed_turn_keep_unrecorded_figures_null() {
    // Arrange: the report of a turn whose first request was answered at
    // once with one JSON body, and whose second failed inside its stream
    // after a discarded response, as a report recorded before deliveries
    // were measured holds it.
    let failed = json!({
        "model_requests": [
            {
                "completion": {
                    "delivery": {
                        "attempts": 1,
                        "retry_wait": {"secs": 0, "nanos": 0},
                        "time_to_first_output": null
                    },
                    "finish_reason": "tool_calls",
                    "response_model": null,
                    "usage": {"cache_hit": null, "cache_miss": null, "input": 10, "output": 2}
                },
                "duration": {"secs": 0, "nanos": 5_000_000},
                "purpose": "ContextSummary",
                "response_type": "ToolCall"
            },
            {
                "completion": {
                    "discarded_usage": [{"input": 40, "output": 1}],
                    "finish_reason": "stream_failure",
                    "usage": null
                },
                "cost": {"micro_usd": 7, "pricing": "endpoint"},
                "duration": {"secs": 1, "nanos": 0},
                "model": "muse-spark-1.3",
                "purpose": "Turn",
                "response_type": "Output"
            }
        ],
        "tool_calls": []
    });

    // Act
    let requests = ReportActivity::of(&[failed.to_string()]).requests;

    // Assert
    assert_eq!(
        serde_json::to_value(&requests).expect("requests serialize"),
        json!([
            {
                "attempts": 1,
                "cost_micro_usd": null,
                "cost_pricing": null,
                "delegated": false,
                "discarded_responses": [],
                "duration_ms": 5,
                "finish_reason": "tool_calls",
                "model": null,
                "purpose": "ContextSummary",
                "rejected_output": false,
                "response_model": null,
                "response_type": "ToolCall",
                "retry_wait_ms": 0,
                "time_to_first_output_ms": null,
                "tokens": {
                    "cache_read": null,
                    "cache_write": null,
                    "input": 10,
                    "output": 2,
                    "reasoning": null
                },
                "unreported_responses": 0
            },
            {
                "attempts": null,
                "cost_micro_usd": 7,
                "cost_pricing": "endpoint",
                "delegated": false,
                "discarded_responses": [{
                    "cache_read": null,
                    "cache_write": null,
                    "input": 40,
                    "output": 1,
                    "output_chars": null,
                    "reasoning": null
                }],
                "duration_ms": 1000,
                "finish_reason": "stream_failure",
                "model": "muse-spark-1.3",
                "purpose": "Turn",
                "rejected_output": false,
                "response_model": null,
                "response_type": "Output",
                "retry_wait_ms": null,
                "time_to_first_output_ms": null,
                "tokens": {
                    "cache_read": null,
                    "cache_write": null,
                    "input": null,
                    "output": null,
                    "reasoning": null
                },
                "unreported_responses": 1
            }
        ])
    );
}

#[test]
fn a_request_without_recorded_figures_reports_them_as_missing() {
    // Arrange: a request that returned no completion, as an older report
    // records it, without a duration the summary can read.
    let report = json!({
        "model_requests": [{"completion": null, "duration": "unknown"}]
    });

    // Act
    let requests = ReportActivity::of(&[report.to_string()]).requests;

    // Assert
    assert_eq!(
        requests,
        [RequestSummary {
            attempts: None,
            cost_micro_usd: None,
            cost_pricing: None,
            delegated: false,
            discarded_responses: Vec::new(),
            duration_ms: None,
            finish_reason: None,
            model: None,
            purpose: None,
            rejected_output: false,
            response_model: None,
            response_type: None,
            retry_wait_ms: None,
            time_to_first_output_ms: None,
            tokens: RequestTokens::default(),
            unreported_responses: 1,
        }]
    );
}

#[test]
fn usage_sums_tokens_and_charges_and_drops_details_some_row_lacks() {
    // Arrange
    let rows = [
        SessionUsageRow {
            cache_read_tokens: Some(5),
            cache_write_tokens: Some(4),
            cost_micro_usd: Some(1_500_000),
            input_tokens: 30,
            output_tokens: 7,
            reasoning_tokens: Some(2),
            ..SessionUsageRow::default()
        },
        SessionUsageRow {
            api_equivalent_micro_usd: Some(250_000),
            cache_read_tokens: Some(1),
            cache_write_tokens: Some(3),
            input_tokens: 10,
            is_api_equivalent_upper_bound: true,
            output_tokens: 3,
            ..SessionUsageRow::default()
        },
    ];

    // Act
    let tokens = TokenSummary::of(&rows);
    let cost = CostSummary::of(&rows, &[]);

    // Assert
    assert_eq!(
        tokens,
        TokenSummary {
            cache_read: Some(6),
            cache_write: Some(7),
            input: 40,
            output: 10,
            reasoning: None,
        }
    );
    assert_eq!(
        cost,
        CostSummary {
            api_equivalent_micro_usd: Some(250_000),
            cap_micro_usd: None,
            charge_micro_usd: Some(1_500_000),
            incomplete: false,
            unreported_requests: 0,
            upper_bound: true,
        }
    );
    assert_eq!(CostSummary::of(&[], &[]), CostSummary::default());
}

#[test]
fn a_cost_is_incomplete_only_once_usage_went_unreported() {
    // Arrange: a turn whose only response to a request was cut off without
    // usage, which leaves the turn without a charge, beside priced utility
    // work; work that had no price although every request reported its
    // tokens; and work recorded before usage was detailed.
    let priced = SessionUsageRow {
        cost_micro_usd: Some(5526),
        detailed_invocation_count: 1,
        invocation_count: 1,
        request_count: 1,
        ..SessionUsageRow::default()
    };
    let cut_off = SessionUsageRow {
        request_count: 2,
        unpriced_invocation_count: 1,
        unreported_request_count: 1,
        ..SessionUsageRow::default()
    };
    let unpriced = SessionUsageRow {
        request_count: 1,
        unpriced_invocation_count: 1,
        ..SessionUsageRow::default()
    };
    let undetailed = SessionUsageRow {
        invocation_count: 2,
        ..priced.clone()
    };
    // A request answered with usage after a response cut off without any.
    let resent = json!({
        "model_requests": [{
            "completion": {
                "discarded_usage": [{"input": null, "output": null}],
                "finish_reason": "stop",
                "usage": {"input": 50, "output": 9}
            },
            "cost": {"micro_usd": 5526, "pricing": "built_in"}
        }]
    });
    let requests = ReportActivity::of(&[resent.to_string()]).requests;
    let priced = std::slice::from_ref(&priced);

    // Act
    let complete = CostSummary::of(priced, &[]);
    let with_cut_off = CostSummary::of(&[priced[0].clone(), cut_off], &[]);
    let with_unpriced = CostSummary::of(&[priced[0].clone(), unpriced], &[]);
    let with_undetailed = CostSummary::of(&[undetailed], &[]);
    let with_resent = CostSummary::of(priced, &requests);

    // Assert: the charge keeps what was priced and says it is not all.
    assert!(!complete.incomplete);
    assert_eq!(
        with_cut_off,
        CostSummary {
            api_equivalent_micro_usd: None,
            cap_micro_usd: None,
            charge_micro_usd: Some(5526),
            incomplete: true,
            unreported_requests: 1,
            upper_bound: false,
        }
    );
    // Work without a price leaves no charge out of a known one.
    assert!(!with_unpriced.incomplete);
    assert!(with_undetailed.incomplete);
    // The answered request keeps its whole known charge, which equals the
    // sum of the per-request costs, and only gains the mark.
    assert_eq!(
        with_resent,
        CostSummary {
            api_equivalent_micro_usd: None,
            cap_micro_usd: None,
            charge_micro_usd: requests[0].cost_micro_usd,
            incomplete: true,
            unreported_requests: 0,
            upper_bound: false,
        }
    );
}

#[test]
fn messages_stream_prompts_quoted_and_hidden_rows_left_out() {
    // Arrange
    let messages = [
        SessionMessage::new(0, SessionMessageKind::UserPrompt, "First line\nSecond line"),
        SessionMessage::new(1, SessionMessageKind::AgentPrompt, "hidden"),
        SessionMessage::new(2, SessionMessageKind::ActivitySummary, "turn-summary v1"),
        SessionMessage::new(3, SessionMessageKind::AssistantAnswer, "Done."),
        SessionMessage::new(4, SessionMessageKind::WorkflowNotice, "[Commit] committed"),
    ];
    let mut output = Vec::new();

    // Act
    for message in &messages {
        write_message(&mut output, message);
    }

    // Assert
    assert_eq!(
        String::from_utf8(output).expect("utf-8"),
        "> First line\n> Second line\nDone.\n[Commit] committed\n"
    );
}

#[test]
fn failures_that_end_a_run_early_read_as_workflow_errors() {
    // Arrange, Act
    let errors = [
        workflow_error(ApiSessionError::NotFound),
        missing_session(),
        workflow_error(AgentError::Runtime("database locked".to_string())),
    ];

    // Assert
    assert_eq!(
        errors.map(|error| error.to_string()),
        [
            "Session not found".to_string(),
            "The headless session disappeared".to_string(),
            "database locked".to_string(),
        ]
    );
}

#[test]
fn turns_and_reviews_summarize_every_way_they_end() {
    // Arrange
    let mut retried = turn(TranscriptTurnStatus::Failed, Some("overloaded"));
    retried.attempts = Some(6);
    retried.retry_wait = Some(Duration::from_millis(7_250));
    let turns = [
        turn(TranscriptTurnStatus::Completed, None),
        turn(TranscriptTurnStatus::Failed, Some("auth")),
        turn(TranscriptTurnStatus::Interrupted, None),
    ];

    // Act
    let statuses = turns
        .iter()
        .map(|turn| TurnSummary::of(turn).status)
        .collect::<Vec<_>>();
    let ready = FocusedReviewSummary::from(SessionFocusedReview::Ready {
        text: "Looks good.".to_string(),
    });
    let failed = FocusedReviewSummary::from(SessionFocusedReview::Failed {
        message: "Review agent unavailable.".to_string(),
    });

    // Assert
    assert_eq!(statuses, ["completed", "failed", "interrupted"]);
    assert_eq!(TurnSummary::of(&turns[1]).failure.as_deref(), Some("auth"));
    assert_eq!(
        serde_json::to_value(TurnSummary::of(&retried)).expect("turn summary"),
        json!({
            "attempts": 6,
            "failure": "overloaded",
            "retry_wait_ms": 7_250,
            "status": "failed"
        })
    );
    assert_eq!(
        serde_json::to_value(TurnSummary::of(&turns[0])).expect("turn summary"),
        json!({
            "attempts": null,
            "failure": null,
            "retry_wait_ms": null,
            "status": "completed"
        })
    );
    assert_eq!(
        ready,
        FocusedReviewSummary::Ready("Looks good.".to_string())
    );
    assert_eq!(
        failed,
        FocusedReviewSummary::Failed("Review agent unavailable.".to_string())
    );
}

/// Returns the request of a harness run on `model` without delegation,
/// capped by `cost_cap`.
fn harness_request(model: &str, cost_cap: Option<HarnessCostCap>) -> HeadlessRequest {
    HeadlessRequest {
        agent: AgentKind::Harness,
        answer_questions: QuestionPolicy::Fail,
        cost_cap,
        delegation: Delegation::Off,
        effort: None,
        follow_ups: Vec::new(),
        model: model.to_string(),
        prompt: "Hello".to_string(),
    }
}
