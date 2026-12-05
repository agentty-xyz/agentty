//! Turn outcome and activity report tests, including legacy report defaults
//! and error classification.

use std::time::Duration;

use serde_json::json;

use super::{
    ContextActivity, HistoryActivity, HostToolOutcome, ModelRequestActivity, ModelRequestPurpose,
    RepairedToolCall, StructuredOutputFallback, StructuredOutputFallbackReason, ToolActivity,
    TurnError, TurnOutcome, TurnReport, sanitized_completion_metadata,
};
use crate::bash::CommandExit;
use crate::lifecycle::{ModelResponseType, ToolUnavailableReason, TurnErrorType};
use crate::model::{CompletionMetadata, CompletionUsage};
use crate::request_option::StructuredOutputMode;
use crate::sandbox::SandboxUnavailableReason;
use crate::tool::{ArgumentRepair, ReadAction};

#[test]
fn bash_activity_exposes_only_its_name_duration_and_exit() {
    // Arrange
    let bash = |exit| ToolActivity::Bash {
        duration: Duration::from_millis(12),
        exit,
    };
    let piped = CommandExit::new(Some(0), None).with_pipe_status(vec![101, 0]);
    let activity = bash(piped.clone());

    // Act / Assert
    assert_eq!(activity.name(), "bash");
    assert_eq!(activity.path(), "");
    assert_eq!(activity.duration(), Duration::from_millis(12));
    assert_eq!(activity.command_exit(), Some(&piped));
    assert_eq!(activity.to_string(), "bash, exit 0, pipeline 101 0 (12 ms)");
    assert_eq!(bash(CommandExit::default()).to_string(), "bash (12 ms)");
    let blocked = ToolActivity::BashLikelySandboxDenial {
        duration: Duration::from_millis(12),
        exit: CommandExit::new(Some(1), None),
    };
    assert_eq!(blocked.name(), "bash");
    assert_eq!(blocked.path(), "");
    assert_eq!(blocked.duration(), Duration::from_millis(12));
    assert_eq!(
        blocked.command_exit(),
        Some(&CommandExit::new(Some(1), None))
    );
    assert_eq!(
        blocked.to_string(),
        "bash, exit 1, possibly blocked by the sandbox (12 ms)"
    );
}

#[test]
fn tool_outcomes_default_in_legacy_reports_and_stay_omitted_when_empty() {
    // Arrange
    let duration = json!({"secs": 0, "nanos": 12_000_000});
    let legacy = [
        json!({"Bash": {"duration": duration}}),
        json!({"BashLikelySandboxDenial": {"duration": duration}}),
        json!({"Write": {"bytes_written": 4, "duration": duration, "path": "a.rs"}}),
    ];

    // Act
    let decoded = legacy
        .map(|activity| serde_json::from_value::<ToolActivity>(activity).expect("legacy activity"));

    // Assert
    assert_eq!(
        decoded.each_ref().map(ToString::to_string),
        [
            "bash (12 ms)",
            "bash, possibly blocked by the sandbox (12 ms)",
            "write a.rs (4 bytes; 12 ms)",
        ]
    );
    assert_eq!(decoded[0].command_exit(), Some(&CommandExit::default()));
    assert_eq!(decoded[2].command_exit(), None);
    assert!(matches!(
        &decoded[2],
        ToolActivity::Write {
            lines_added: 0,
            lines_removed: 0,
            ..
        }
    ));
    let encoded = serde_json::to_value(&decoded[0]).expect("encoded activity");
    assert_eq!(
        encoded,
        json!({"Bash": {
            "duration": duration,
            "exit_code": null,
            "signal": null,
            "termination": "completed",
        }})
    );
}

#[test]
fn unavailable_activity_names_the_called_tool_without_a_path() {
    // Arrange
    let activity = ToolActivity::Unavailable {
        duration: Duration::ZERO,
        reason: ToolUnavailableReason::Unknown,
        tool: "read_file".to_string(),
    };

    // Act / Assert
    assert_eq!(activity.name(), "read_file");
    assert_eq!(activity.path(), "");
    assert_eq!(activity.duration(), Duration::ZERO);
    assert_eq!(activity.to_string(), "read_file (unavailable; <1 ms)");
}

#[test]
fn host_tool_activity_names_its_tool_and_outcome_without_a_path() {
    // Arrange
    let host = |duration, outcome, tool: &str| ToolActivity::Host {
        duration,
        outcome,
        tool: tool.to_string(),
    };
    let completed = host(
        Duration::from_millis(4),
        HostToolOutcome::Completed,
        "fetch",
    );
    let answered = [
        HostToolOutcome::Rejected,
        HostToolOutcome::InvalidArguments,
        HostToolOutcome::ResultTooLarge,
    ]
    .map(|outcome| host(Duration::ZERO, outcome, "fe\ntch").to_string());

    // Act / Assert
    assert_eq!(completed.name(), "fetch");
    assert_eq!(completed.path(), "");
    assert_eq!(completed.duration(), Duration::from_millis(4));
    assert_eq!(completed.to_string(), "fetch (completed; 4 ms)");
    assert_eq!(
        answered,
        [
            "fe\u{fffd}tch (rejected; <1 ms)",
            "fe\u{fffd}tch (invalid arguments; <1 ms)",
            "fe\u{fffd}tch (result too large; <1 ms)",
        ]
    );
}

#[test]
fn a_host_tool_failure_is_a_tool_error() {
    // Arrange
    let error = TurnError::ToolFailed {
        source: "connection refused".into(),
        tool: "fetch".to_string(),
    };

    // Act / Assert
    assert_eq!(error.error_type(), TurnErrorType::Tool);
    assert_eq!(error.to_string(), "tool `fetch` failed: connection refused");
}

#[test]
fn a_refused_sandbox_names_its_own_error_type_and_fix() {
    // Arrange
    let reason = SandboxUnavailableReason::BubblewrapMissing;
    let error = TurnError::SandboxUnavailable(reason);

    // Act / Assert
    assert_eq!(error.error_type(), TurnErrorType::SandboxUnavailable);
    assert_eq!(error.error_type().as_str(), "sandbox_unavailable");
    assert_eq!(
        error.to_string(),
        format!(
            "native sandbox unavailable: {} {}",
            reason.message(),
            reason.remedy()
        )
    );
}

#[test]
fn outcome_exposes_output_and_report() {
    // Arrange
    let completion = CompletionMetadata::new("stop")
        .with_usage(Some(CompletionUsage::default().with_total_tokens(Some(1))));
    let model_request = ModelRequestActivity::new(
        Some(completion.clone()),
        Duration::from_millis(2),
        ModelResponseType::Output,
    );
    let tool_call = ToolActivity::Write {
        bytes_written: 2,
        duration: Duration::from_millis(1),
        lines_added: 1,
        lines_removed: 0,
        path: "output.txt".to_string(),
    };
    let output = json!({"summary": "done"});
    let outcome = TurnOutcome::new(
        output.clone(),
        TurnReport::new(
            Duration::from_millis(3),
            vec![model_request],
            vec![tool_call],
        ),
    );

    // Act and Assert
    assert_eq!(outcome.output(), &output);
    assert_eq!(outcome.report().duration(), Duration::from_millis(3));
    assert_eq!(outcome.report().model_requests().len(), 1);
    assert_eq!(outcome.report().tool_calls().len(), 1);
    let activity = &outcome.report().model_requests()[0];
    assert_eq!(activity.completion(), Some(&completion));
    assert_eq!(activity.duration(), Duration::from_millis(2));
    assert_eq!(activity.response_type(), ModelResponseType::Output);
    assert_eq!(outcome.into_output(), output);
}

#[test]
fn history_activity_defaults_and_decodes_legacy_reports() {
    // Arrange
    let mut outcome = TurnOutcome::new(
        json!({}),
        TurnReport::new(Duration::from_millis(1), Vec::new(), Vec::new()),
    );
    let legacy = json!({
        "output": {},
        "report": {"duration": {"secs": 0, "nanos": 1_000_000}, "model_requests": [], "tool_calls": []}
    });

    // Act
    let default_history = outcome.report().history();
    outcome.set_history(HistoryActivity::new(true, 2, 3));
    let decoded: TurnOutcome = serde_json::from_value(legacy).expect("legacy report");
    let encoded = serde_json::to_value(&outcome).expect("encoded report");

    // Assert
    assert_eq!(default_history, HistoryActivity::default());
    assert!(!default_history.checkpoint_replayed());
    assert_eq!(default_history.evicted_turns(), 0);
    assert_eq!(default_history.replayed_turns(), 0);
    assert!(outcome.report().history().checkpoint_replayed());
    assert_eq!(outcome.report().history().evicted_turns(), 2);
    assert_eq!(outcome.report().history().replayed_turns(), 3);
    assert_eq!(decoded.report().history(), HistoryActivity::default());
    assert_eq!(encoded["report"]["history"]["replayed_turns"], 3);
}

#[test]
fn corrections_and_superseded_results_default_in_legacy_reports() {
    // Arrange
    let report =
        TurnReport::new(Duration::from_millis(1), Vec::new(), Vec::new()).with_corrections(2, 3);
    let legacy_report = json!({
        "duration": {"secs": 0, "nanos": 1_000_000},
        "model_requests": [],
        "tool_calls": []
    });
    let legacy_context = json!({
        "cleared_reasoning": 0,
        "dropped_history_turns": 0,
        "dropped_tool_calls": 0,
        "elided_results": 4,
        "shrunk_latest_write_calls": 0,
        "shrunk_write_calls": 0,
        "truncated_results": 0
    });

    // Act
    let decoded_report: TurnReport = serde_json::from_value(legacy_report).expect("report");
    let decoded_context: ContextActivity =
        serde_json::from_value(legacy_context).expect("context activity");
    let context = ContextActivity::new(0, 0, 0, 3, 0, 0, 0).with_superseded_results(2);

    // Assert
    assert_eq!(report.output_corrections(), 2);
    assert_eq!(report.malformed_tool_calls(), 3);
    assert_eq!(decoded_report.malformed_tool_calls(), 0);
    assert_eq!(decoded_context.elided_results(), 4);
    assert_eq!(decoded_context.superseded_results(), 0);
    assert_eq!(context.superseded_results(), 2);
}

#[test]
fn structured_output_modes_and_fallbacks_round_trip_and_default_in_legacy_reports() {
    // Arrange
    let fallback = StructuredOutputFallback::new(
        StructuredOutputMode::JsonSchema,
        StructuredOutputMode::Prompt,
        StructuredOutputFallbackReason::RepetitiveOutput,
    );
    let request =
        ModelRequestActivity::new(None, Duration::from_millis(1), ModelResponseType::Output)
            .with_structured_output(Some(StructuredOutputMode::Prompt));
    let report = TurnReport::new(Duration::from_millis(1), vec![request], Vec::new())
        .with_structured_output_fallbacks(vec![fallback]);
    let legacy_report = json!({
        "duration": {"secs": 0, "nanos": 1_000_000},
        "model_requests": [{
            "completion": null,
            "duration": {"secs": 0, "nanos": 1_000_000},
            "response_type": "Output"
        }],
        "tool_calls": []
    });

    // Act
    let encoded = serde_json::to_value(&report).expect("encoded report");
    let decoded: TurnReport = serde_json::from_value(encoded.clone()).expect("decoded report");
    let legacy: TurnReport = serde_json::from_value(legacy_report).expect("legacy report");

    // Assert
    assert_eq!(decoded, report);
    assert_eq!(
        encoded["structured_output_fallbacks"],
        json!([{"from": "json_schema", "reason": "repetitive_output", "to": "prompt"}])
    );
    assert_eq!(encoded["model_requests"][0]["structured_output"], "prompt");
    assert_eq!(fallback.from(), StructuredOutputMode::JsonSchema);
    assert_eq!(fallback.to(), StructuredOutputMode::Prompt);
    assert_eq!(fallback.reason().as_str(), "repetitive_output");
    assert_eq!(
        StructuredOutputFallbackReason::InvalidOutput.as_str(),
        "invalid_output"
    );
    assert_eq!(legacy.structured_output_fallbacks(), []);
    assert_eq!(legacy.model_requests()[0].structured_output(), None);
}

#[test]
fn output_continuations_round_trip_and_stay_out_of_reports_without_them() {
    // Arrange
    let continued = TurnReport::new(Duration::from_millis(1), Vec::new(), Vec::new())
        .with_output_continuations(2, true);
    let finished = TurnReport::new(Duration::from_millis(1), Vec::new(), Vec::new());

    // Act
    let encoded = serde_json::to_value(&continued).expect("encoded report");
    let decoded: TurnReport = serde_json::from_value(encoded.clone()).expect("decoded report");
    let plain = serde_json::to_value(&finished).expect("encoded report");

    // Assert
    assert_eq!(decoded, continued);
    assert_eq!(decoded.output_continuations(), 2);
    assert!(decoded.output_incomplete());
    assert_eq!(encoded["output_continuations"], 2);
    assert_eq!(encoded["output_incomplete"], true);
    assert!(plain.get("output_continuations").is_none());
    assert!(plain.get("output_incomplete").is_none());
}

#[test]
fn truncated_tool_call_responses_round_trip_and_stay_out_of_reports_without_them() {
    // Arrange
    let cut_off = TurnReport::new(Duration::from_millis(1), Vec::new(), Vec::new())
        .with_truncated_tool_call_responses(3);
    let finished = TurnReport::new(Duration::from_millis(1), Vec::new(), Vec::new());

    // Act
    let encoded = serde_json::to_value(&cut_off).expect("encoded report");
    let decoded: TurnReport = serde_json::from_value(encoded.clone()).expect("decoded report");
    let plain = serde_json::to_value(&finished).expect("encoded report");
    let legacy: TurnReport = serde_json::from_value(plain.clone()).expect("legacy report");

    // Assert
    assert_eq!(decoded, cut_off);
    assert_eq!(decoded.truncated_tool_call_responses(), 3);
    assert_eq!(encoded["truncated_tool_call_responses"], 3);
    assert!(plain.get("truncated_tool_call_responses").is_none());
    assert_eq!(legacy.truncated_tool_call_responses(), 0);
}

#[test]
fn repaired_tool_calls_round_trip_and_stay_out_of_reports_without_them() {
    // Arrange
    let repaired = RepairedToolCall::new(
        1,
        "read",
        vec![
            ArgumentRepair::ConvertedScalar,
            ArgumentRepair::DroppedPlaceholder,
        ],
    );
    let report = TurnReport::new(Duration::from_millis(1), Vec::new(), Vec::new())
        .with_repaired_tool_calls(vec![repaired.clone()]);
    let unrepaired = TurnReport::new(Duration::from_millis(1), Vec::new(), Vec::new());

    // Act
    let encoded = serde_json::to_value(&report).expect("encoded report");
    let decoded: TurnReport = serde_json::from_value(encoded.clone()).expect("decoded report");
    let plain = serde_json::to_value(&unrepaired).expect("encoded report");

    // Assert
    assert_eq!(decoded, report);
    assert_eq!(
        decoded.repaired_tool_calls(),
        std::slice::from_ref(&repaired)
    );
    assert_eq!(
        encoded["repaired_tool_calls"],
        json!([{
            "call_index": 1,
            "repairs": ["converted_scalar", "dropped_placeholder"],
            "tool": "read"
        }])
    );
    assert_eq!(
        (repaired.call_index(), repaired.tool(), repaired.repairs()),
        (
            1,
            "read",
            &[
                ArgumentRepair::ConvertedScalar,
                ArgumentRepair::DroppedPlaceholder
            ][..]
        )
    );
    assert!(plain.get("repaired_tool_calls").is_none());
    assert_eq!(unrepaired.repaired_tool_calls(), []);
}

#[test]
fn inspection_arguments_default_in_legacy_reports() {
    // Arrange
    let inspection = ToolActivity::ReadInspection {
        action: ReadAction::Search,
        arguments: r#"{"action":"search","path":"src/lib.rs","query":"pub fn"}"#.to_string(),
        duration: Duration::from_millis(1),
        summary: "pub fn".to_string(),
    };
    let mut legacy = serde_json::to_value(&inspection).expect("encoded inspection");
    legacy["ReadInspection"]
        .as_object_mut()
        .expect("inspection fields")
        .remove("arguments");

    // Act
    let decoded: ToolActivity = serde_json::from_value(legacy).expect("legacy inspection");

    // Assert
    assert!(matches!(
        decoded,
        ToolActivity::ReadInspection { arguments, summary, .. }
            if arguments.is_empty() && summary == "pub fn"
    ));
}

#[test]
fn model_requests_report_their_delivery_and_none_in_legacy_reports() {
    // Arrange: a request answered on its third attempt, one answered at
    // once with a body that did not stream, one that failed without a
    // response, and one recorded before deliveries were measured.
    let first_output = Duration::from_millis(250);
    let retry_wait = Duration::from_millis(1_500);
    let request = |completion: Option<&CompletionMetadata>| {
        ModelRequestActivity::new(
            completion.map(sanitized_completion_metadata),
            Duration::from_secs(2),
            ModelResponseType::Output,
        )
    };
    let retried = request(Some(&CompletionMetadata::new("stop\u{7}").with_delivery(
        3,
        retry_wait,
        Some(first_output),
    )));
    let unstreamed = request(Some(&CompletionMetadata::new("stop").with_delivery(
        1,
        Duration::ZERO,
        None,
    )));
    let unanswered = request(None);
    let legacy = json!({
        "completion": {
            "finish_reason": "stop",
            "response_id": null,
            "response_model": null,
            "system_fingerprint": null,
            "usage": null
        },
        "duration": {"secs": 2, "nanos": 0},
        "response_type": "Output"
    });

    // Act
    let stored = serde_json::to_string(&retried).expect("request encodes");
    let read_back: ModelRequestActivity = serde_json::from_str(&stored).expect("request decodes");
    let legacy: ModelRequestActivity = serde_json::from_value(legacy).expect("legacy request");

    // Assert
    assert_eq!(read_back, retried);
    assert_eq!(read_back.attempts(), Some(3));
    assert_eq!(read_back.retry_wait(), Some(retry_wait));
    assert_eq!(read_back.time_to_first_output(), Some(first_output));
    assert_eq!(
        read_back
            .completion()
            .map(CompletionMetadata::finish_reason),
        Some("stop\u{fffd}")
    );
    assert_eq!(unstreamed.attempts(), Some(1));
    assert_eq!(unstreamed.retry_wait(), Some(Duration::ZERO));
    assert_eq!(unstreamed.time_to_first_output(), None);
    for unmeasured in [&unanswered, &legacy] {
        assert_eq!(unmeasured.attempts(), None);
        assert_eq!(unmeasured.retry_wait(), None);
        assert_eq!(unmeasured.time_to_first_output(), None);
    }
    assert_eq!(legacy, request(Some(&CompletionMetadata::new("stop"))));
}

#[test]
fn context_summary_fields_default_in_legacy_reports() {
    // Arrange
    let report = TurnReport::new(Duration::from_millis(1), Vec::new(), Vec::new())
        .with_context_summary_failures(2);
    let legacy_report = json!({
        "duration": {"secs": 0, "nanos": 1_000_000},
        "model_requests": [{
            "completion": null,
            "duration": {"secs": 0, "nanos": 1_000_000},
            "response_type": "Output"
        }],
        "tool_calls": []
    });
    let summary_request =
        ModelRequestActivity::new(None, Duration::ZERO, ModelResponseType::Output)
            .with_purpose(ModelRequestPurpose::ContextSummary)
            .with_context(ContextActivity::default().with_summarized_tool_calls(3));

    // Act
    let decoded: TurnReport = serde_json::from_value(legacy_report).expect("report");
    let encoded = serde_json::to_value(&summary_request).expect("encoded request");

    // Assert
    assert_eq!(report.context_summary_failures(), 2);
    assert_eq!(decoded.context_summary_failures(), 0);
    let legacy_request = &decoded.model_requests()[0];
    assert_eq!(legacy_request.purpose(), ModelRequestPurpose::Turn);
    assert_eq!(legacy_request.context().summarized_tool_calls(), 0);
    assert_eq!(encoded["purpose"], "ContextSummary");
    assert_eq!(encoded["context"]["summarized_tool_calls"], 3);
}

#[test]
fn tool_activity_display_formats_every_outcome_safely() {
    // Arrange
    let read = ToolActivity::Read {
        duration: Duration::ZERO,
        end_line: None,
        path: "empty\n\u{1b}]52;c;Y2xpcGJvYXJk\u{7}.txt".to_string(),
        start_line: 1,
        truncated: false,
    };
    let ranged_read = ToolActivity::Read {
        duration: Duration::from_millis(7),
        end_line: Some(9),
        path: "src/lib.rs".to_string(),
        start_line: 3,
        truncated: true,
    };
    let inspection = ToolActivity::ReadInspection {
        action: ReadAction::List,
        arguments: r#"{"action":"list"}"#.to_string(),
        duration: Duration::from_millis(1),
        summary: ".".to_string(),
    };
    let rejected_inspection = ToolActivity::ReadInspectionRejected {
        action: ReadAction::Search,
        duration: Duration::from_millis(1),
        summary: "needle".to_string(),
    };
    let rejected_read = ToolActivity::ReadRejected {
        duration: Duration::from_millis(2),
        path: "missing.rs".to_string(),
    };
    let write = ToolActivity::Write {
        bytes_written: 4,
        duration: Duration::from_millis(3),
        lines_added: 2,
        lines_removed: 1,
        path: "src/lib.rs".to_string(),
    };
    let rejected_write = ToolActivity::WriteRejected {
        duration: Duration::from_millis(4),
        path: "src/main.rs".to_string(),
    };
    let repeated_read = ToolActivity::ReadRepeated {
        action: ReadAction::File,
        duration: Duration::from_millis(5),
        summary: "src/lib.rs".to_string(),
    };
    let deferred_read = ToolActivity::ReadDeferred {
        action: ReadAction::Search,
        duration: Duration::from_millis(6),
        summary: "needle".to_string(),
    };

    // Act
    let displays = [
        read.to_string(),
        ranged_read.to_string(),
        inspection.to_string(),
        rejected_inspection.to_string(),
        rejected_read.to_string(),
        write.to_string(),
        rejected_write.to_string(),
        repeated_read.to_string(),
        deferred_read.to_string(),
    ];

    // Assert
    assert_eq!(
        displays,
        [
            "read empty\u{fffd}\u{fffd}]52;c;Y2xpcGJvYXJk\u{fffd}.txt (line 1; <1 ms)",
            "read src/lib.rs (lines 3-9, truncated; 7 ms)",
            "read list . (completed; 1 ms)",
            "read search needle (rejected; 1 ms)",
            "read missing.rs (rejected; 2 ms)",
            "write src/lib.rs (+2 -1, 4 bytes; 3 ms)",
            "write src/main.rs (rejected; 4 ms)",
            "read file src/lib.rs (repeated; 5 ms)",
            "read search needle (deferred; 6 ms)",
        ]
    );
    assert_eq!(deferred_read.duration(), Duration::from_millis(6));
    assert_eq!(deferred_read.name(), "read");
    assert_eq!(deferred_read.path(), "needle");
    assert_eq!(repeated_read.duration(), Duration::from_millis(5));
    assert_eq!(repeated_read.name(), "read");
    assert_eq!(repeated_read.path(), "src/lib.rs");
    assert_eq!(inspection.duration(), Duration::from_millis(1));
    assert_eq!(inspection.path(), ".");
    assert_eq!(rejected_inspection.duration(), Duration::from_millis(1));
    assert_eq!(rejected_inspection.path(), "needle");
    assert_eq!(rejected_read.duration(), Duration::from_millis(2));
    assert_eq!(rejected_read.name(), "read");
    assert_eq!(rejected_read.path(), "missing.rs");
    assert_eq!(write.duration(), Duration::from_millis(3));
    assert_eq!(write.name(), "write");
    assert_eq!(write.path(), "src/lib.rs");
    assert_eq!(rejected_write.duration(), Duration::from_millis(4));
    assert_eq!(rejected_write.name(), "write");
    assert_eq!(rejected_write.path(), "src/main.rs");
}

#[test]
fn repository_required_error_has_stable_classification() {
    // Arrange
    let error = TurnError::RepositoryRequired;

    // Act
    let error_type = error.error_type();

    // Assert
    assert_eq!(error_type, TurnErrorType::RepositoryRequired);
}

#[test]
fn context_budget_error_has_stable_classification() {
    // Arrange
    let error = TurnError::ContextBudgetExceeded {
        budget: 8,
        required: 21,
    };

    // Act
    let error_type = error.error_type();

    // Assert
    assert_eq!(error_type, TurnErrorType::ContextBudget);
    assert_eq!(
        error.to_string(),
        "request content weighs 21 but the model context budget is 8"
    );
}
