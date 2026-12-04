//! Outcome classification, settling, question answers, and summary
//! extraction of headless runs.

use std::time::SystemTime;

use ag_contracts::{
    AgentError, ReasoningLevel, ResponseStyle, SpeedMode, TranscriptTurn, TranscriptTurnStatus,
};
use ag_protocol::QuestionItem;
use ag_session::{
    Session, SessionError as ApiSessionError, SessionFocusedReview, SessionId, SessionMessage,
    SessionMessageKind, SessionSettings, SessionStatus,
};
use serde_json::json;

use super::{
    CostSummary, FocusedReviewSummary, HeadlessOutcome, QuestionPolicy, RequestSummary,
    RequestTokens, TokenSummary, TurnSummary, agent_selection, first_option_answers, is_settled,
    missing_session, report_activity, turn_failure, workflow_error, write_message,
};
use crate::domain::agent::{AgentKind, AgentModel, AgentSelection};
use crate::infra::db::{SessionOperationRow, SessionUsageRow};

/// Returns a settled harness turn with `status` and `failure`.
fn turn(status: TranscriptTurnStatus, failure: Option<&str>) -> TranscriptTurn {
    TranscriptTurn {
        failure: failure.map(str::to_string),
        finished_at: SystemTime::UNIX_EPOCH,
        index: 0,
        input: Vec::new(),
        instructions: None,
        items: Vec::new(),
        started_at: SystemTime::UNIX_EPOCH,
        status,
        usage: None,
    }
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
            HeadlessOutcome::Question
        ]
        .map(HeadlessOutcome::exit_code),
        [0, 3, 4, 5]
    );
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
    let answers = first_option_answers(QuestionPolicy::First, &answerable).expect("answers");
    let refused = first_option_answers(QuestionPolicy::Fail, &answerable);
    let unanswerable = first_option_answers(QuestionPolicy::First, &open);

    // Assert
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0].answer, "Option A");
    assert_eq!(answers[0].question, "Which?");
    assert_eq!(refused, None);
    assert_eq!(unanswerable, None);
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
        ]
    });
    let unrepaired = json!({"model_requests": [], "tool_calls": []});

    // Act
    let (requests, rejected, repaired) = report_activity(&[
        report.to_string(),
        "not json".to_string(),
        unrepaired.to_string(),
    ]);

    // Assert
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].finish_reason.as_deref(), Some("tool_calls"));
    assert_eq!(requests[0].response_type.as_deref(), Some("tool_call"));
    assert_eq!(requests[1].finish_reason, None);
    assert!(!requests[1].rejected_output);
    assert_eq!(
        rejected,
        [
            json!({"kind": "ReadRejected", "path": "missing.rs"}),
            json!({"kind": "Unavailable", "reason": "unknown", "tool": "x"}),
            json!({"kind": "Host", "outcome": "rejected", "tool": "h"}),
            json!({"kind": "Host", "outcome": "denied", "tool": "h"}),
        ]
    );
    assert_eq!(
        repaired,
        [
            json!({"repairs": ["converted_scalar"], "tool": "read"}),
            json!({"repairs": ["decoded_string", "dropped_placeholder"], "tool": "h"}),
        ]
    );
}

#[test]
fn a_request_of_a_completed_turn_carries_its_recorded_figures() {
    // Arrange
    let completed = json!({
        "model_requests": [{
            "completion": {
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
    let (requests, ..) = report_activity(&[completed.to_string()]);

    // Assert
    assert_eq!(
        serde_json::to_value(&requests).expect("requests serialize"),
        json!([{
            "cost_micro_usd": 1250,
            "cost_pricing": "built_in",
            "discarded_responses": [],
            "duration_ms": 2345,
            "finish_reason": "stop",
            "model": "muse-spark-1.3",
            "purpose": "Turn",
            "rejected_output": false,
            "response_model": "muse-spark-1.3-20261101",
            "response_type": "Output",
            "tokens": {
                "cache_read": 900,
                "cache_write": 200,
                "input": 1200,
                "output": 80,
                "reasoning": 30
            }
        }])
    );
}

#[test]
fn requests_of_a_failed_turn_keep_unrecorded_figures_null() {
    // Arrange: the report of a turn whose second request failed inside its
    // stream after a discarded response.
    let failed = json!({
        "model_requests": [
            {
                "completion": {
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
    let (requests, ..) = report_activity(&[failed.to_string()]);

    // Assert
    assert_eq!(
        serde_json::to_value(&requests).expect("requests serialize"),
        json!([
            {
                "cost_micro_usd": null,
                "cost_pricing": null,
                "discarded_responses": [],
                "duration_ms": 5,
                "finish_reason": "tool_calls",
                "model": null,
                "purpose": "ContextSummary",
                "rejected_output": false,
                "response_model": null,
                "response_type": "ToolCall",
                "tokens": {
                    "cache_read": null,
                    "cache_write": null,
                    "input": 10,
                    "output": 2,
                    "reasoning": null
                }
            },
            {
                "cost_micro_usd": 7,
                "cost_pricing": "endpoint",
                "discarded_responses": [{
                    "cache_read": null,
                    "cache_write": null,
                    "input": 40,
                    "output": 1,
                    "reasoning": null
                }],
                "duration_ms": 1000,
                "finish_reason": "stream_failure",
                "model": "muse-spark-1.3",
                "purpose": "Turn",
                "rejected_output": false,
                "response_model": null,
                "response_type": "Output",
                "tokens": {
                    "cache_read": null,
                    "cache_write": null,
                    "input": null,
                    "output": null,
                    "reasoning": null
                }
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
    let (requests, ..) = report_activity(&[report.to_string()]);

    // Assert
    assert_eq!(
        requests,
        [RequestSummary {
            cost_micro_usd: None,
            cost_pricing: None,
            discarded_responses: Vec::new(),
            duration_ms: None,
            finish_reason: None,
            model: None,
            purpose: None,
            rejected_output: false,
            response_model: None,
            response_type: None,
            tokens: RequestTokens::default(),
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
    let cost = CostSummary::of(&rows);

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
            charge_micro_usd: Some(1_500_000),
            upper_bound: true,
        }
    );
    assert_eq!(CostSummary::of(&[]), CostSummary::default());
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
        ready,
        FocusedReviewSummary::Ready("Looks good.".to_string())
    );
    assert_eq!(
        failed,
        FocusedReviewSummary::Failed("Review agent unavailable.".to_string())
    );
}
