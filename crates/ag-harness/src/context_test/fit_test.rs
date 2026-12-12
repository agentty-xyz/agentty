//! Request fitting unit tests for result elision, reasoning clearing, round
//! and history dropping, and typed fit failures.

use serde_json::json;

use super::support::{
    ByteEstimator, FixedEstimator, bash_call, bash_command_call, budget, read_call, read_call_of,
    reasoned_read_call, record_read_round, request, result_json, sent, tool_result, write_call,
};
use crate::context::{
    CLEARED_REASONING, ContextBudget, ContextEstimator, ContextFit, DROP_TARGET_PERCENT,
    FIT_TARGET_PERCENT, HeuristicContextEstimator, HistoryTurn, KEEP_RECENT_RESULTS, SentHistory,
};
use crate::model::{ModelMessage, ModelRequest};
use crate::tool::ToolCall;
use crate::turn::{ContextActivity, TurnError};

fn weigh(request: &ModelRequest) -> u64 {
    request
        .messages()
        .iter()
        .map(|message| ByteEstimator.message_weight(message))
        .sum()
}

fn target(budget_weight: u64) -> u64 {
    budget_weight * FIT_TARGET_PERCENT / 100
}

fn drop_target(budget_weight: u64) -> u64 {
    budget_weight * DROP_TARGET_PERCENT / 100
}

fn read_rounds(sizes: &[usize]) -> ModelRequest {
    let mut request = request(Vec::new(), Vec::new(), "inspect");
    for (index, bytes) in sizes.iter().enumerate() {
        record_read_round(&mut request, &format!("r{index}"), *bytes);
    }

    request
}

/// Runs one fit and returns an owned copy of the request to send.
fn fit_owned(
    fit: &mut ContextFit,
    budget: ContextBudget,
    request: &ModelRequest,
) -> Result<(Option<ModelRequest>, ContextActivity), TurnError> {
    fit.fit(&ByteEstimator, budget, request, None).map(sent)
}

/// Returns the reasoning state a gateway returned on a step, which fitting
/// keeps unchanged.
fn reasoning_details() -> ag_router::ReasoningDetails {
    ag_router::ReasoningDetails::new(
        "openrouter",
        "google/gemini-3-flash",
        "0a1b2c",
        json!([{"type": "reasoning.encrypted", "data": "enc"}]),
    )
}

fn call_of(message: &ModelMessage) -> &ToolCall {
    match message {
        ModelMessage::AssistantToolCall(call) => call,
        other => std::panic::resume_unwind(Box::new(format!("tool call expected, got {other:?}"))),
    }
}

#[test]
fn fit_sends_the_canonical_request_while_it_fits() {
    // Arrange
    let request = read_rounds(&[100]);

    // Act
    let (fitted, activity) =
        fit_owned(&mut ContextFit::default(), budget(10_000), &request).expect("fits");

    // Assert
    assert_eq!(fitted, None);
    assert_eq!(activity, ContextActivity::default());
}

#[test]
fn the_fixed_request_weight_counts_against_the_budget() {
    // Arrange
    let request = read_rounds(&[1000, 1000]);
    let estimator = HeuristicContextEstimator::DEFAULT.with_request_tokens(50);
    let messages: u64 = request
        .messages()
        .iter()
        .map(|message| estimator.message_weight(message))
        .sum();
    let mut fitting = ContextFit::default();
    let mut over = ContextFit::default();

    // Act
    let unchanged = fitting
        .fit(&estimator, budget(messages + 50), &request, None)
        .map(sent);
    let reduced = over
        .fit(&estimator, budget(messages + 49), &request, None)
        .map(sent);

    // Assert
    assert_eq!(unchanged.expect("fits").0, None);
    assert_eq!(fitting.sent_weight(), messages + 50);
    assert!(reduced.expect("fits after reduction").0.is_some());
    assert_eq!(over.unreduced_weight(), messages + 50);
}

#[test]
fn fit_elides_oldest_results_down_to_the_target_and_keeps_the_latest_round() {
    // Arrange
    let request = read_rounds(&[1000, 1000, 1000, 1000]);
    let budget_weight = weigh(&request) - 1;

    // Act
    let (fitted, activity) = fit_owned(&mut ContextFit::default(), budget(budget_weight), &request)
        .expect("fits after elision");

    // Assert
    let fitted = fitted.expect("reduced copy");
    assert!(weigh(&fitted) <= target(budget_weight));
    assert_eq!(activity.elided_results(), 3);
    let notice = result_json(&fitted.messages()[2]);
    assert_eq!(notice["original_bytes"], json!(1000));
    assert_eq!(notice["read"], json!("file r0.txt"));
    assert!(
        notice["context_cleared"]
            .as_str()
            .expect("notice text")
            .contains("offset/limit")
    );
    for index in [4, 6] {
        assert!(
            result_json(&fitted.messages()[index])
                .get("context_cleared")
                .is_some()
        );
    }
    assert_eq!(fitted.messages()[7..], request.messages()[7..]);
    assert_eq!(request.messages()[2].retained_bytes(), 1006);
}

#[test]
fn later_requests_append_to_the_reduced_prefix_until_the_budget_is_exceeded_again() {
    // Arrange
    let mut request = read_rounds(&[1000, 1000, 1000, 1000]);
    let budget_weight = weigh(&request) - 1;
    let mut fit = ContextFit::default();
    let (first, _) = fit_owned(&mut fit, budget(budget_weight), &request).expect("first fit");
    let first = first.expect("first reduced copy");

    // Act
    record_read_round(&mut request, "small", 600);
    let (second, second_activity) =
        fit_owned(&mut fit, budget(budget_weight), &request).expect("second fit");
    record_read_round(&mut request, "large0", 1000);
    record_read_round(&mut request, "large1", 1000);
    let (third, third_activity) =
        fit_owned(&mut fit, budget(budget_weight), &request).expect("third fit");

    // Assert
    // The second request is within the budget, so it only appends its round
    // to the first request's reduced copy.
    let second = second.expect("second reduced copy");
    assert_eq!(
        second.messages(),
        [first.messages(), &request.messages()[9..11]].concat()
    );
    assert_eq!(second_activity.elided_results(), 3);
    // The third exceeds the budget again and elides from where the first
    // stopped down to the target, keeping its newest round whole.
    let third = third.expect("third reduced copy");
    assert!(weigh(&third) <= drop_target(budget_weight));
    assert_eq!(third_activity.elided_results(), 6);
    assert_eq!(third_activity.dropped_tool_calls(), 0);
    assert_eq!(third.messages()[..8], first.messages()[..8]);
    assert_ne!(third.messages()[8], first.messages()[8]);
    assert_eq!(third.messages().last(), request.messages().last());
}

#[test]
fn cleared_bash_and_write_results_keep_their_outcome_and_forbid_repeats() {
    // Arrange
    let mut request = request(Vec::new(), Vec::new(), "fix");
    let bash = bash_call("b1");
    request.record_tool_call(bash.clone());
    request.record_tool_result(
        &bash,
        json!({
            "cleanup_failed": false,
            "execution_failure": null,
            "exit_code": 0,
            "pipe_status": [101, 0],
            "signal": null,
            "stdout": "y".repeat(2000),
            "termination": "completed",
        })
        .to_string(),
    );
    let write = write_call("w1", "@@ -1 +1 @@\n-a\n+b\n");
    request.record_tool_call(write.clone());
    request.record_tool_result(
        &write,
        json!({"error": "z".repeat(600), "path": "src/lib.rs", "status": "rejected"}).to_string(),
    );
    for index in 0..3 {
        record_read_round(&mut request, &format!("f{index}"), 2000);
    }
    let read = read_call("r1");
    request.record_tool_call(read.clone());
    request.record_tool_result(&read, "content".to_string());
    let budget_weight = weigh(&request) - 1;

    // Act
    let (fitted, activity) = fit_owned(&mut ContextFit::default(), budget(budget_weight), &request)
        .expect("fits after elision");

    // Assert
    let fitted = fitted.expect("reduced copy");
    assert_eq!(activity.truncated_results(), 0);
    assert_eq!(activity.elided_results(), 4);
    let bash_notice = result_json(&fitted.messages()[2]);
    assert!(
        bash_notice["context_cleared"]
            .as_str()
            .expect("notice text")
            .contains("do NOT repeat")
    );
    // A piped command keeps the stage that failed, not only `tail`'s exit.
    assert_eq!(bash_notice["exit_code"], json!(0));
    assert_eq!(bash_notice["pipe_status"], json!([101, 0]));
    assert_eq!(bash_notice["termination"], json!("completed"));
    assert_eq!(bash_notice.get("signal"), None);
    assert_eq!(bash_notice.get("stdout"), None);
    let write_notice = result_json(&fitted.messages()[4]);
    assert_eq!(write_notice["status"], json!("rejected"));
    assert_eq!(write_notice["path"], json!("src/lib.rs"));
    assert_eq!(write_notice.get("error"), None);
    assert_eq!(fitted.messages()[1], request.messages()[1]);
}

#[test]
fn fit_clears_older_reasoning_once_results_cannot_shrink() {
    // Arrange
    let reasoning = "r".repeat(2000);
    let history = vec![
        ModelMessage::User("earlier".to_string()),
        ModelMessage::AssistantReasoning {
            content: "{}".to_string(),
            reasoning_content: reasoning.clone(),
        },
    ];
    let mut request = request(Vec::new(), vec![history], "inspect");
    let batch = vec![
        reasoned_read_call("r1", Some(&reasoning))
            .with_assistant_text(Some("name.txt names Ada".to_string()))
            .and_then(|call| call.with_reasoning_details(Some(reasoning_details())))
            .expect("bounded text and reasoning state"),
        reasoned_read_call("r2", None),
    ];
    request.record_tool_calls(batch.clone());
    for call in &batch {
        request.record_tool_result(call, "ok".to_string());
    }
    let latest = reasoned_read_call("r3", Some(&reasoning));
    request.record_tool_call(latest.clone());
    request.record_tool_result(&latest, "ok".to_string());

    // Act
    let (fitted, activity) = fit_owned(&mut ContextFit::default(), budget(4000), &request)
        .expect("fits after clearing reasoning");

    // Assert
    let fitted = fitted.expect("reduced copy");
    assert_eq!(activity.cleared_reasoning(), 2);
    assert_eq!(activity.elided_results(), 0);
    assert_eq!(
        fitted.messages()[1],
        ModelMessage::AssistantReasoning {
            content: "{}".to_string(),
            reasoning_content: CLEARED_REASONING.to_string(),
        }
    );
    let ModelMessage::AssistantToolCalls(calls) = &fitted.messages()[3] else {
        std::panic::resume_unwind(Box::new("batch expected"));
    };
    assert_eq!(calls[0].reasoning_content(), Some(CLEARED_REASONING));
    assert_eq!(calls[0].assistant_text(), Some("name.txt names Ada"));
    assert_eq!(calls[0].reasoning_details(), Some(&reasoning_details()));
    assert_eq!(
        calls[0].arguments_json().ok(),
        batch[0].arguments_json().ok()
    );
    assert_eq!(calls[1], batch[1]);
    assert_eq!(fitted.messages()[6], request.messages()[6]);
}

#[test]
fn fit_shrinks_older_write_patches_to_their_recorded_outcome() {
    // Arrange
    let patch = format!("@@ -1 +1 @@\n-a\n+{}\n", "b".repeat(3000));
    let mut request = request(Vec::new(), Vec::new(), "edit");
    let outcomes = [
        json!({"bytes_written": 3000, "path": "src/lib.rs", "status": "applied"}).to_string(),
        json!({"path": "src/lib.rs", "status": "rejected"}).to_string(),
        "{}".to_string(),
        json!({"bytes_written": 3000, "path": "src/lib.rs", "status": "applied"}).to_string(),
    ];
    for (index, outcome) in outcomes.iter().enumerate() {
        let call = ToolCall::from_json(
            format!("w{index}"),
            "write",
            &json!({"patch": patch, "path": "src/lib.rs"}).to_string(),
            (index == 0).then(|| "r".repeat(1000)),
        )
        .and_then(|call| call.with_assistant_text(Some(format!("writing step {index}"))))
        .and_then(|call| call.with_reasoning_details(Some(reasoning_details())))
        .expect("write call");
        request.record_tool_call(call.clone());
        request.record_tool_result(&call, outcome.clone());
    }

    // Act
    let (fitted, activity) = fit_owned(&mut ContextFit::default(), budget(6000), &request)
        .expect("fits after shrinking patches");

    // Assert
    let fitted = fitted.expect("reduced copy");
    assert_eq!(activity.shrunk_write_calls(), 3);
    // The first call loses its reasoning and its patch in one rewrite.
    assert_eq!(activity.cleared_reasoning(), 1);
    assert_eq!(
        call_of(&fitted.messages()[1]).reasoning_content(),
        Some(CLEARED_REASONING)
    );
    let patches: Vec<String> = [1, 3, 5]
        .iter()
        .map(|index| {
            call_of(&fitted.messages()[*index])
                .write_arguments()
                .expect("write arguments")
                .patch()
                .to_string()
        })
        .collect();
    assert!(patches[0].contains("was applied"));
    assert!(patches[1].contains("was rejected"));
    assert!(patches[2].contains("see this call's result"));
    assert_eq!(
        call_of(&fitted.messages()[1])
            .write_arguments()
            .expect("write arguments")
            .path(),
        "src/lib.rs"
    );
    assert_eq!(
        call_of(&fitted.messages()[1]).assistant_text(),
        Some("writing step 0")
    );
    for index in [1, 3, 5] {
        assert_eq!(
            call_of(&fitted.messages()[index]).reasoning_details(),
            Some(&reasoning_details())
        );
    }
    assert_eq!(fitted.messages()[7], request.messages()[7]);
}

#[test]
fn fit_clears_a_replayed_history_turn_whole_once_clearing_reaches_it() {
    // Arrange
    // Each turn reads its own file, so no later read supersedes it.
    let history_turn = |id: &str| {
        let call = ToolCall::from_json(
            id.to_string(),
            "read",
            &json!({"action": "file", "path": format!("{id}.txt")}).to_string(),
            Some("r".repeat(100)),
        )
        .expect("read call");
        vec![
            ModelMessage::User(format!("turn {id}")),
            ModelMessage::AssistantToolCall(call),
            tool_result(id, "read", &"x".repeat(4000)),
            ModelMessage::Assistant("{}".to_string()),
        ]
    };
    let history = vec![history_turn("h0"), history_turn("h1"), history_turn("h2")];
    let mut request = request(Vec::new(), history.clone(), "inspect");
    record_read_round(&mut request, "r0", 500);
    let mut fit = ContextFit::default();

    // Act
    // Clearing the first two results reaches half of 12,000 inside the
    // second turn, whose reasoning is then cleared with the first one's.
    let (fitted, _) = fit_owned(&mut fit, budget(12_000), &request).expect("fits");
    let sent = fit.sent_history(&request);

    // Assert
    assert!(fitted.is_some());
    assert_eq!(sent.dropped_turns, 0);
    assert_eq!(
        sent.turns,
        [
            HistoryTurn::from(history[0].clone()).elided().replay(),
            HistoryTurn::from(history[1].clone()).elided().replay(),
            history[2].clone(),
        ]
    );
}

#[test]
fn fit_drops_the_oldest_history_turns_and_keeps_doing_so() {
    // Arrange
    let turn = |text: &str| {
        vec![
            ModelMessage::User(text.repeat(3000)),
            ModelMessage::Assistant("{}".to_string()),
        ]
    };
    let request = request(
        vec![ModelMessage::System("system".to_string())],
        vec![turn("a"), turn("b")],
        "now",
    );
    let mut fit = ContextFit::default();

    // Act
    let (first, first_activity) =
        fit_owned(&mut fit, budget(5000), &request).expect("fits after dropping a turn");
    let (second, second_activity) = fit_owned(&mut fit, budget(5000), &request).expect("refits");

    // Assert
    let first = first.expect("reduced copy");
    assert_eq!(first_activity.dropped_history_turns(), 1);
    assert_eq!(
        first.messages(),
        [
            [request.messages()[0].clone()].as_slice(),
            &request.messages()[3..],
        ]
        .concat()
    );
    assert_eq!(second, Some(first));
    assert_eq!(second_activity, first_activity);
    assert_eq!(
        fit.sent_history(&request),
        SentHistory {
            dropped_turns: 1,
            turns: vec![request.messages()[3..5].to_vec()],
        }
    );
}

#[test]
fn fit_caps_each_oversized_latest_result_to_a_quarter_of_the_budget() {
    // Arrange
    let mut request = request(Vec::new(), Vec::new(), "inspect");
    let calls = vec![read_call("large"), read_call("medium")];
    request.record_tool_calls(calls.clone());
    request.record_tool_result(&calls[0], "x".repeat(5000));
    request.record_tool_result(&calls[1], "é".repeat(1500));

    // Act
    let (fitted, activity) = fit_owned(&mut ContextFit::default(), budget(2000), &request)
        .expect("fits after truncation");

    // Assert
    let fitted = fitted.expect("reduced copy");
    assert!(weigh(&fitted) <= drop_target(2000));
    assert_eq!(activity.truncated_results(), 2);
    assert_eq!(activity.elided_results(), 0);
    for message in &fitted.messages()[2..] {
        assert!(ByteEstimator.message_weight(message) <= 500);
    }
    let large = result_json(&fitted.messages()[2]);
    assert!(
        large["context_truncated"]
            .as_str()
            .expect("notice")
            .contains("narrower")
    );
    assert_ne!(large["head"].as_str().expect("head"), "");
    assert!(large["omitted_bytes"].as_u64().expect("omitted") < 5000);
    let medium = result_json(&fitted.messages()[3]);
    let head = medium["head"].as_str().expect("head");
    let tail = medium["tail"].as_str().expect("tail");
    assert!(!head.is_empty() && !tail.is_empty());
    assert_eq!(
        head.len()
            + tail.len()
            + usize::try_from(medium["omitted_bytes"].as_u64().expect("omitted")).expect("usize"),
        3000
    );
    assert_eq!(
        request.messages()[2],
        tool_result("large", "read", &"x".repeat(5000))
    );
}

#[test]
fn fit_fails_typed_when_mandatory_content_cannot_fit() {
    // Arrange
    let request = request(Vec::new(), Vec::new(), &"x".repeat(100));

    // Act
    let rejected = fit_owned(&mut ContextFit::default(), budget(50), &request);

    // Assert
    assert!(matches!(
        rejected,
        Err(TurnError::ContextBudgetExceeded {
            budget: 50,
            required: 100,
        })
    ));
}

#[test]
fn fit_truncates_only_as_many_latest_results_as_needed() {
    // Arrange
    let mut request = request(Vec::new(), Vec::new(), "inspect");
    let calls = vec![read_call("large"), read_call("small")];
    request.record_tool_calls(calls.clone());
    request.record_tool_result(&calls[0], "x".repeat(5000));
    request.record_tool_result(&calls[1], "y".repeat(500));

    // Act
    let (fitted, activity) = fit_owned(&mut ContextFit::default(), budget(3000), &request)
        .expect("fits after truncating one result");

    // Assert
    let fitted = fitted.expect("reduced copy");
    assert_eq!(activity.truncated_results(), 1);
    assert!(
        result_json(&fitted.messages()[2])
            .get("context_truncated")
            .is_some()
    );
    assert_eq!(fitted.messages()[3], request.messages()[3]);
    assert!(weigh(&fitted) <= 3000);
}

fn count_calls(messages: &[ModelMessage]) -> usize {
    messages
        .iter()
        .map(|message| match message {
            ModelMessage::AssistantToolCall(_) => 1,
            ModelMessage::AssistantToolCalls(calls) => calls.len(),
            _ => 0,
        })
        .sum()
}

#[test]
fn fit_drops_the_oldest_rounds_of_a_long_turn_behind_one_note() {
    // Arrange
    let mut request = request(Vec::new(), Vec::new(), "loop");
    let bash = bash_call("b0")
        .with_assistant_text(Some("dropped with its round".to_string()))
        .expect("bounded text");
    request.record_tool_call(bash.clone());
    request.record_tool_result(
        &bash,
        json!({"exit_code": 0, "stdout": "y".repeat(500)}).to_string(),
    );
    let plain = bash_call("b1");
    request.record_tool_call(plain.clone());
    request.record_tool_result(&plain, "plain output ".repeat(40));
    for (id, status) in [("w1", "applied"), ("w2", "rejected")] {
        let write = write_call(id, "@@ -1 +1 @@\n-a\n+b\n");
        request.record_tool_call(write.clone());
        request.record_tool_result(
            &write,
            json!({"path": "src/lib.rs", "status": status}).to_string(),
        );
    }
    for index in 0..40 {
        let read = read_call(&format!("r{index}"));
        request.record_tool_call(read.clone());
        request.record_tool_result(&read, "ok".to_string());
    }
    let budget_weight = 1000;
    let mut fit = ContextFit::default();

    // Act
    let (first, first_activity) =
        fit_owned(&mut fit, budget(budget_weight), &request).expect("fits after dropping rounds");
    let first = first.expect("reduced copy");
    record_read_round(&mut request, "next", 2);
    let (second, second_activity) =
        fit_owned(&mut fit, budget(budget_weight), &request).expect("fits with the same prefix");

    // Assert
    assert!(weigh(&first) <= drop_target(budget_weight));
    assert!(weigh(&first) > target(budget_weight));
    let ModelMessage::User(note) = &first.messages()[1] else {
        std::panic::resume_unwind(Box::new("dropped-round note expected"));
    };
    assert!(note.contains("earlier tool call(s) of this turn"));
    assert!(note.contains("Files modified: `src/lib.rs`."));
    assert!(note.contains("Commands run: `cargo test`, `cargo test`."));
    assert_eq!(note.matches("src/lib.rs").count(), 1);
    assert!(matches!(
        first.messages()[2],
        ModelMessage::AssistantToolCall(_)
    ));
    let kept = first.messages().len() - 2;
    assert_eq!(
        first.messages()[2..],
        request.messages()[request.messages().len() - 2 - kept..request.messages().len() - 2]
    );
    let dropped = count_calls(request.messages()) - 1 - count_calls(first.messages());
    assert!(dropped >= 3);
    assert_eq!(first_activity.dropped_tool_calls(), dropped);
    assert!(note.starts_with(&format!("[harness] {dropped} earlier")));
    assert_eq!(first_activity.elided_results(), 0);
    assert!(first.messages().iter().all(|message| {
        !matches!(message, ModelMessage::AssistantToolCall(call)
            if call.assistant_text().is_some())
    }));
    let second = second.expect("second reduced copy");
    assert_eq!(
        second.messages()[..first.messages().len()],
        *first.messages()
    );
    assert_eq!(second_activity, first_activity);
}

#[test]
fn a_dropped_note_never_names_calls_answered_as_unavailable() {
    // Arrange
    let mut request = request(Vec::new(), Vec::new(), "loop");
    let unavailable = json!({
        "error": "tool `bash` is not available in this turn",
        "hint": "This call did not run.",
        "status": "unavailable",
    })
    .to_string();
    let denied_bash = bash_command_call("denied_bash", "rm -rf build");
    request.record_tool_call(denied_bash.clone());
    request.record_tool_result(&denied_bash, unavailable.clone());
    let denied_read = read_call_of("denied_read", "secret.txt");
    request.record_tool_call(denied_read.clone());
    request.record_tool_result(&denied_read, unavailable);
    let bash = bash_command_call("ran_bash", "cargo test");
    request.record_tool_call(bash.clone());
    request.record_tool_result(
        &bash,
        json!({"exit_code": 0, "stdout": "y".repeat(500)}).to_string(),
    );
    for index in 0..40 {
        let read = read_call(&format!("r{index}"));
        request.record_tool_call(read.clone());
        request.record_tool_result(&read, "ok".to_string());
    }
    let mut fit = ContextFit::default();

    // Act
    let (fitted, _) =
        fit_owned(&mut fit, budget(1000), &request).expect("fits after dropping rounds");

    // Assert
    let fitted = fitted.expect("reduced copy");
    let ModelMessage::User(note) = &fitted.messages()[1] else {
        std::panic::resume_unwind(Box::new("dropped-round note expected"));
    };
    assert!(note.contains("Commands run: `cargo test`."));
    assert!(!note.contains("rm -rf build"));
    assert!(!note.contains("secret.txt"));
}

#[test]
fn fit_shrinks_the_latest_write_patch_only_as_the_last_resort() {
    // Arrange
    let patch = format!("@@ -1 +1 @@\n-a\n+{}\n", "b".repeat(5000));
    let applied = json!({"path": "src/lib.rs", "status": "applied"}).to_string();
    let mut single = request(Vec::new(), Vec::new(), "edit");
    let write = write_call("w1", &patch);
    single.record_tool_call(write.clone());
    single.record_tool_result(&write, applied.clone());
    let mut batch = request(Vec::new(), Vec::new(), "edit");
    let calls = vec![write_call("w2", &patch), read_call("r1")];
    batch.record_tool_calls(calls.clone());
    batch.record_tool_result(&calls[0], applied);
    batch.record_tool_result(&calls[1], "ok".to_string());
    let mut fit = ContextFit::default();

    // Act
    let (first, first_activity) =
        fit_owned(&mut fit, budget(1000), &single).expect("fits after shrinking the patch");
    let (again, again_activity) =
        fit_owned(&mut fit, budget(1000), &single).expect("refits the same request");
    let (batched, batch_activity) = fit_owned(&mut ContextFit::default(), budget(1000), &batch)
        .expect("fits after shrinking the batched patch");

    // Assert
    let first = first.expect("reduced copy");
    assert!(weigh(&first) <= 1000);
    assert_eq!(first_activity.shrunk_latest_write_calls(), 1);
    assert_eq!(first_activity.truncated_results(), 0);
    let shrunk = call_of(&first.messages()[1])
        .write_arguments()
        .expect("write arguments");
    assert!(shrunk.patch().contains("was applied"));
    assert_eq!(shrunk.path(), "src/lib.rs");
    assert_eq!(first.messages()[2], single.messages()[2]);
    assert_eq!(again, Some(first));
    assert_eq!(again_activity, first_activity);
    let batched = batched.expect("reduced batch copy");
    assert_eq!(batch_activity.shrunk_latest_write_calls(), 1);
    let ModelMessage::AssistantToolCalls(sent) = &batched.messages()[1] else {
        std::panic::resume_unwind(Box::new("batch expected"));
    };
    assert!(
        sent[0]
            .write_arguments()
            .expect("write arguments")
            .patch()
            .contains("was applied")
    );
    assert_eq!(sent[1], calls[1]);
}

#[test]
fn fit_fails_typed_when_the_latest_round_cannot_shrink_enough() {
    // Arrange
    let mut reads = request(Vec::new(), Vec::new(), "x");
    record_read_round(&mut reads, "r1", 5000);
    let mut writes = request(Vec::new(), Vec::new(), "x");
    record_read_round(&mut writes, "r1", 500);
    let write = write_call("w1", &"b".repeat(500));
    writes.record_tool_call(write.clone());
    writes.record_tool_result(&write, "{}".to_string());

    // Act
    let reads_rejected = fit_owned(&mut ContextFit::default(), budget(100), &reads);
    let mut fixed_fit = ContextFit::default();
    let writes_rejected = fixed_fit.fit(&FixedEstimator, budget(20), &writes, None);

    // Assert
    assert!(matches!(
        reads_rejected,
        Err(TurnError::ContextBudgetExceeded { budget: 100, .. })
    ));
    assert!(matches!(
        writes_rejected,
        Err(TurnError::ContextBudgetExceeded { budget: 20, .. })
    ));
}

#[test]
fn fit_reduces_history_or_fails_typed_when_feedback_overflows_a_tool_free_request() {
    // Arrange
    let history = vec![vec![
        ModelMessage::User("a".repeat(3000)),
        ModelMessage::Assistant("{}".to_string()),
    ]];
    let mut with_history = request(Vec::new(), history, "reply");
    with_history.record_feedback("f".repeat(500));
    let mut without_history = request(Vec::new(), Vec::new(), "reply");
    without_history.record_feedback("f".repeat(500));

    // Act
    let (fitted, activity) = fit_owned(&mut ContextFit::default(), budget(1000), &with_history)
        .expect("fits after dropping the history turn");
    let rejected = fit_owned(&mut ContextFit::default(), budget(100), &without_history);

    // Assert
    assert_eq!(activity.dropped_history_turns(), 1);
    assert_eq!(
        fitted.expect("reduced copy").messages(),
        &with_history.messages()[2..]
    );
    assert!(matches!(
        rejected,
        Err(TurnError::ContextBudgetExceeded {
            budget: 100,
            required: 505,
        })
    ));
}

#[test]
fn fit_keeps_turn_instructions_ahead_of_dropped_rounds() {
    // Arrange
    let instructions = ModelMessage::Instructions("i".repeat(100));
    let mut request =
        request(Vec::new(), Vec::new(), "loop").with_instructions(Some(&"i".repeat(100)));
    for index in 0..4 {
        record_read_round(&mut request, &format!("r{index}"), 300);
    }
    let budget_weight = weigh(&request) - 1;

    // Act
    let (fitted, activity) = fit_owned(&mut ContextFit::default(), budget(budget_weight), &request)
        .expect("fits after dropping rounds");

    // Assert
    let fitted = fitted.expect("reduced copy");
    assert!(activity.dropped_tool_calls() >= 1);
    assert_eq!(request.rounds_start(), 2);
    assert_eq!(fitted.messages()[1], instructions);
    let ModelMessage::User(note) = &fitted.messages()[2] else {
        std::panic::resume_unwind(Box::new("dropped-round note expected"));
    };
    assert!(note.starts_with("[harness] "));
}

#[test]
fn fit_drops_feedback_that_precedes_a_dropped_round_with_that_round() {
    // Arrange
    let mut request = request(Vec::new(), Vec::new(), "loop");
    request.record_feedback("f".repeat(100));
    for index in 0..4 {
        record_read_round(&mut request, &format!("r{index}"), 300);
    }
    let budget_weight = weigh(&request) - 1;

    // Act
    let (fitted, activity) = fit_owned(&mut ContextFit::default(), budget(budget_weight), &request)
        .expect("fits after dropping rounds");

    // Assert
    let fitted = fitted.expect("reduced copy");
    assert!(weigh(&fitted) <= drop_target(budget_weight));
    let ModelMessage::User(note) = &fitted.messages()[1] else {
        std::panic::resume_unwind(Box::new("dropped-round note expected"));
    };
    assert!(note.starts_with(&format!(
        "[harness] {} earlier tool call(s)",
        activity.dropped_tool_calls()
    )));
    assert!(activity.dropped_tool_calls() >= 1);
    assert_eq!(
        count_calls(fitted.messages()) + activity.dropped_tool_calls(),
        4
    );
    assert!(
        !fitted
            .messages()
            .iter()
            .any(|message| matches!(message, ModelMessage::User(text) if text.starts_with('f')))
    );
}

#[test]
fn the_newest_rounds_keep_their_results_and_reasoning_until_older_reasoning_is_cleared() {
    // Arrange
    let mut request = request(Vec::new(), Vec::new(), "inspect");
    for index in 0..10 {
        let reasoning = "r".repeat(if index < 5 { 3000 } else { 200 });
        let call = ToolCall::from_json(
            format!("r{index}"),
            "read",
            &json!({"action": "file", "path": format!("{index}.txt")}).to_string(),
            Some(reasoning),
        )
        .expect("read call");
        request.record_tool_call(call.clone());
        request.record_tool_result(&call, "x".repeat(300));
    }
    let budget_weight = weigh(&request) - 1;

    // Act
    let (fitted, activity) = fit_owned(&mut ContextFit::default(), budget(budget_weight), &request)
        .expect("fits after clearing older reasoning");

    // Assert
    let fitted = fitted.expect("reduced copy");
    assert!(weigh(&fitted) <= target(budget_weight));
    let recent = 1 + 2 * (10 - KEEP_RECENT_RESULTS);
    assert_eq!(fitted.messages()[recent..], request.messages()[recent..]);
    assert_eq!(activity.elided_results(), 10 - KEEP_RECENT_RESULTS);
    assert!(activity.cleared_reasoning() >= 1);
    assert_eq!(
        call_of(&fitted.messages()[1]).reasoning_content(),
        Some(CLEARED_REASONING)
    );
}

#[test]
fn a_latest_write_shrunk_as_the_last_resort_loses_only_its_reasoning_later() {
    // Arrange
    let patch = format!("@@ -1 +1 @@\n-a\n+{}\n", "b".repeat(5000));
    let mut request = request(Vec::new(), Vec::new(), "edit");
    let write = ToolCall::from_json(
        "w1".to_string(),
        "write",
        &json!({"path": "src/lib.rs", "patch": patch}).to_string(),
        Some("r".repeat(2000)),
    )
    .expect("write call");
    request.record_tool_call(write.clone());
    request.record_tool_result(
        &write,
        json!({"path": "src/lib.rs", "status": "applied"}).to_string(),
    );
    let mut fit = ContextFit::default();
    let (first, first_activity) =
        fit_owned(&mut fit, budget(3000), &request).expect("fits after shrinking the patch");
    let first = first.expect("reduced copy");

    // Act
    record_read_round(&mut request, "next", 1500);
    let (second, second_activity) =
        fit_owned(&mut fit, budget(3000), &request).expect("fits after clearing reasoning");

    // Assert
    assert_eq!(first_activity.shrunk_latest_write_calls(), 1);
    assert_eq!(first_activity.shrunk_write_calls(), 0);
    let shrunk = call_of(&first.messages()[1]);
    assert!(
        shrunk
            .write_arguments()
            .expect("write arguments")
            .patch()
            .contains("was applied")
    );
    // The shrunk call keeps the key order the model sent.
    assert!(
        shrunk
            .arguments_json()
            .expect("arguments")
            .starts_with(r#"{"path":"src/lib.rs","patch":"[patch cleared"#)
    );
    assert_eq!(shrunk.reasoning_content(), Some("r".repeat(2000).as_str()));
    let second = second.expect("reduced copy");
    let cleared = call_of(&second.messages()[1]);
    assert_eq!(cleared.reasoning_content(), Some(CLEARED_REASONING));
    assert_eq!(cleared.write_arguments(), shrunk.write_arguments());
    assert_eq!(second_activity.shrunk_latest_write_calls(), 0);
    assert_eq!(second_activity.shrunk_write_calls(), 1);
    assert_eq!(second_activity.cleared_reasoning(), 1);
}

#[test]
fn each_fit_that_drops_rounds_appends_its_own_note() {
    // Arrange
    let mut request = request(Vec::new(), Vec::new(), "loop");
    let mut fit = ContextFit::default();
    let mut fitted = Vec::new();

    // Act
    // Commands are never shortened, so only dropping rounds fits them.
    for index in 0..6 {
        let call = bash_command_call(&format!("c{index}"), &"echo ".repeat(200));
        request.record_tool_call(call.clone());
        request.record_tool_result(&call, r#"{"exit_code":0}"#.to_string());
        let (copy, activity) = fit_owned(&mut fit, budget(4000), &request).expect("fits");
        fitted.push((copy.unwrap_or_else(|| request.clone()), activity));
    }

    // Assert
    let drops: Vec<usize> = (1..fitted.len())
        .filter(|index| {
            fitted[*index].1.dropped_tool_calls() != fitted[index - 1].1.dropped_tool_calls()
        })
        .collect();
    assert_eq!(drops.len(), 2);
    let (first, first_activity) = &fitted[drops[0]];
    let (second, second_activity) = &fitted[drops[1]];
    let note = |message: &ModelMessage| match message {
        ModelMessage::User(note) => note.clone(),
        other => std::panic::resume_unwind(Box::new(format!("note expected, got {other:?}"))),
    };
    assert!(note(&first.messages()[1]).starts_with(&format!(
        "[harness] {} earlier",
        first_activity.dropped_tool_calls()
    )));
    assert_eq!(second.messages()[..2], first.messages()[..2]);
    assert!(note(&second.messages()[2]).starts_with(&format!(
        "[harness] {} earlier",
        second_activity.dropped_tool_calls() - first_activity.dropped_tool_calls()
    )));
    for index in drops[0] + 1..drops[1] {
        let previous = fitted[index - 1].0.messages();
        assert_eq!(fitted[index].0.messages()[..previous.len()], *previous);
    }
}

#[test]
fn the_notes_of_a_long_turn_are_merged_once_no_round_is_left_to_drop() {
    // Arrange
    let mut request = request(Vec::new(), Vec::new(), "loop");
    let mut fit = ContextFit::default();
    let mut fits = Vec::new();

    // Act
    // Every reduction drops rounds behind a new note, until the notes alone
    // would outgrow the budget.
    for index in 0..30 {
        let call = bash_command_call(
            &format!("c{index}"),
            &format!("echo {index} {}", "x".repeat(990)),
        );
        request.record_tool_call(call.clone());
        request.record_tool_result(&call, r#"{"exit_code":0}"#.to_string());
        fits.push(fit_owned(&mut fit, budget(4000), &request).map(|(fitted, _)| fitted));
    }

    // Assert
    assert!(fits.iter().all(Result::is_ok));
    let last = fits
        .pop()
        .and_then(Result::ok)
        .flatten()
        .expect("reduced copy");
    assert!(weigh(&last) <= 4000);
    let ModelMessage::User(note) = &last.messages()[1] else {
        std::panic::resume_unwind(Box::new("merged note expected"));
    };
    assert!(note.contains("`echo 0 "));
    assert!(note.contains("more."));
}

/// Records one round of `read` calls of distinct files, one per entry of
/// `results` with that many bytes of content, whose first call carries
/// `reasoning`.
fn record_noted_round(
    request: &mut ModelRequest,
    id: &str,
    reasoning: Option<&str>,
    results: &[usize],
) {
    let calls: Vec<ToolCall> = results
        .iter()
        .enumerate()
        .map(|(position, _)| {
            ToolCall::from_json(
                format!("{id}_{position}"),
                "read",
                &json!({"action": "file", "path": format!("{id}_{position}.txt")}).to_string(),
                reasoning.filter(|_| position == 0).map(str::to_string),
            )
            .expect("read call")
        })
        .collect();
    if let [call] = calls.as_slice() {
        request.record_tool_call(call.clone());
    } else {
        request.record_tool_calls(calls.clone());
    }
    for (call, bytes) in calls.iter().zip(results) {
        request.record_tool_result(call, "x".repeat(*bytes));
    }
}

/// Returns the reasoning of the first call of the tool-call message at
/// `index`.
fn reasoning_at(request: &ModelRequest, index: usize) -> Option<&str> {
    match &request.messages()[index] {
        ModelMessage::AssistantToolCall(call) => call.reasoning_content(),
        ModelMessage::AssistantToolCalls(calls) => calls[0].reasoning_content(),
        other => std::panic::resume_unwind(Box::new(format!("tool call expected, got {other:?}"))),
    }
}

#[test]
fn the_newest_rounds_keep_their_reasoning_after_their_results_are_cleared() {
    // Arrange
    // Five earlier rounds with short notes in their reasoning, then a latest
    // round heavy enough that clearing never reaches the target.
    let notes = "n".repeat(700);
    let mut request = request(Vec::new(), Vec::new(), "inspect");
    for round in 0..5 {
        record_noted_round(&mut request, &format!("r{round}"), Some(&notes), &[2000]);
    }
    record_noted_round(&mut request, "latest", Some(&notes), &[4500, 4500]);
    let budget_weight = 20_000;
    assert!(weigh(&request) > budget_weight);

    // Act
    let (fitted, activity) = fit_owned(&mut ContextFit::default(), budget(budget_weight), &request)
        .expect("fits after clearing");

    // Assert
    let fitted = fitted.expect("reduced copy");
    assert!(weigh(&fitted) <= drop_target(budget_weight));
    assert_eq!(activity.dropped_tool_calls(), 0);
    // Every earlier result is cleared, the latest round is whole.
    assert_eq!(activity.elided_results(), 5);
    assert_eq!(fitted.messages()[11..], request.messages()[11..]);
    // The two newest earlier rounds fit a tenth of the budget, so they keep
    // their reasoning; the older rounds lose it.
    assert_eq!(activity.cleared_reasoning(), 3);
    for call_index in [1, 3, 5] {
        assert_eq!(reasoning_at(&fitted, call_index), Some(CLEARED_REASONING));
    }
    for call_index in [7, 9] {
        assert_eq!(
            fitted.messages()[call_index],
            request.messages()[call_index]
        );
        assert_ne!(
            fitted.messages()[call_index + 1],
            request.messages()[call_index + 1]
        );
    }
}

#[test]
fn kept_reasoning_is_cleared_once_newer_rounds_push_it_out_of_its_share() {
    // Arrange
    let notes = "n".repeat(700);
    let mut request = request(Vec::new(), Vec::new(), "inspect");
    for round in 0..5 {
        record_noted_round(&mut request, &format!("r{round}"), Some(&notes), &[2000]);
    }
    record_noted_round(&mut request, "r5", Some(&notes), &[4500, 4500]);
    let mut fit = ContextFit::default();
    let (first, _) = fit_owned(&mut fit, budget(20_000), &request).expect("first fit");
    let first = first.expect("reduced copy");
    record_noted_round(&mut request, "r6", Some(&notes), &[3000, 3000]);
    let (appended, appended_activity) =
        fit_owned(&mut fit, budget(20_000), &request).expect("appending fit");
    let appended = appended.expect("reduced copy");
    record_noted_round(&mut request, "r7", Some(&notes), &[3000, 3000]);

    // Act
    let (second, activity) = fit_owned(&mut fit, budget(20_000), &request).expect("second fit");

    // Assert
    assert_eq!(
        appended.messages()[..first.messages().len()],
        *first.messages()
    );
    assert_eq!(appended_activity.cleared_reasoning(), 3);
    let second = second.expect("reduced copy");
    // The rounds that kept their reasoning lose it in one rewrite once the
    // two newer rounds fill the share; everything older is sent as before.
    assert_eq!(second.messages()[..7], first.messages()[..7]);
    for call_index in [7, 9] {
        assert_eq!(reasoning_at(&first, call_index), Some(notes.as_str()));
        assert_eq!(reasoning_at(&second, call_index), Some(CLEARED_REASONING));
        assert_eq!(
            second.messages()[call_index + 1],
            first.messages()[call_index + 1]
        );
    }
    assert_eq!(activity.cleared_reasoning(), 5);
    for call_index in [11, 14] {
        assert_eq!(
            second.messages()[call_index],
            request.messages()[call_index]
        );
    }
    assert_eq!(second.messages()[17..], request.messages()[17..]);
}

#[test]
fn a_newer_write_without_reasoning_ends_the_rounds_that_keep_it() {
    // Arrange
    let notes = "n".repeat(700);
    let mut request = request(Vec::new(), Vec::new(), "edit");
    for round in 0..4 {
        record_noted_round(&mut request, &format!("r{round}"), Some(&notes), &[2000]);
    }
    let write = write_call("w4", &"+b\n".repeat(500));
    request.record_tool_call(write.clone());
    request.record_tool_result(
        &write,
        json!({"path": "src/lib.rs", "status": "applied"}).to_string(),
    );
    record_noted_round(&mut request, "latest", Some(&notes), &[4500, 4500]);

    // Act
    let (fitted, activity) =
        fit_owned(&mut ContextFit::default(), budget(20_000), &request).expect("fits");

    // Assert
    let fitted = fitted.expect("reduced copy");
    // The write's patch is cleared as before, and so is the older
    // reasoning behind it.
    assert_eq!(activity.shrunk_write_calls(), 1);
    assert_eq!(activity.cleared_reasoning(), 4);
    for call_index in [1, 3, 5, 7] {
        assert_eq!(reasoning_at(&fitted, call_index), Some(CLEARED_REASONING));
    }
}

#[test]
fn a_round_whose_reasoning_repeats_the_cleared_placeholder_is_passed_over() {
    // Arrange
    // Models that see cleared reasoning sometimes answer with the
    // placeholder as their own reasoning; that round has nothing to clear.
    let notes = "n".repeat(700);
    let mut request = request(Vec::new(), Vec::new(), "inspect");
    for round in 0..4 {
        record_noted_round(&mut request, &format!("r{round}"), Some(&notes), &[2000]);
    }
    record_noted_round(&mut request, "r4", Some(CLEARED_REASONING), &[2000]);
    record_noted_round(&mut request, "latest", Some(&notes), &[4500, 4500]);

    // Act
    let (fitted, activity) =
        fit_owned(&mut ContextFit::default(), budget(20_000), &request).expect("fits");

    // Assert
    let fitted = fitted.expect("reduced copy");
    assert_eq!(activity.cleared_reasoning(), 2);
    for call_index in [1, 3] {
        assert_eq!(reasoning_at(&fitted, call_index), Some(CLEARED_REASONING));
    }
    for call_index in [5, 7, 9] {
        assert_eq!(
            fitted.messages()[call_index],
            request.messages()[call_index]
        );
    }
}

/// Returns the reasoning of every tool-call message `request` sends.
fn sent_reasoning(request: &ModelRequest) -> Vec<Option<&str>> {
    (0..request.messages().len())
        .filter(|index| {
            matches!(
                request.messages()[*index],
                ModelMessage::AssistantToolCall(_) | ModelMessage::AssistantToolCalls(_)
            )
        })
        .map(|index| reasoning_at(request, index))
        .collect()
}

#[test]
fn rounds_that_keep_their_reasoning_are_dropped_only_to_fit_the_budget() {
    // Arrange
    // Twelve earlier rounds outweigh the drop share even once cleared.
    let notes = "n".repeat(700);
    let mut request = request(Vec::new(), Vec::new(), "inspect");
    for round in 0..12 {
        record_noted_round(&mut request, &format!("r{round}"), Some(&notes), &[2000]);
    }
    record_noted_round(&mut request, "latest", Some(&notes), &[4900, 4900]);

    // Act
    let (fitted, activity) =
        fit_owned(&mut ContextFit::default(), budget(20_000), &request).expect("fits");

    // Assert
    let fitted = fitted.expect("reduced copy");
    assert!(activity.dropped_tool_calls() >= 1);
    assert!(weigh(&fitted) <= drop_target(20_000));
    // The oldest rounds go first; the two newest earlier rounds keep their
    // notes.
    let reasoning = sent_reasoning(&fitted);
    assert_eq!(reasoning.len(), 13 - activity.dropped_tool_calls());
    assert!(
        reasoning[..reasoning.len() - 3]
            .iter()
            .all(|kept| *kept == Some(CLEARED_REASONING))
    );
    assert!(
        reasoning[reasoning.len() - 3..]
            .iter()
            .all(|kept| *kept == Some(notes.as_str()))
    );
}

#[test]
fn kept_reasoning_is_cleared_before_a_history_turn_is_dropped() {
    // Arrange
    let notes = "n".repeat(700);
    let history = vec![
        ModelMessage::User("earlier".to_string()),
        ModelMessage::Assistant("{}".to_string()),
    ];
    let mut request = request(Vec::new(), vec![history], "inspect");
    // Even cleared, seven earlier rounds and the kept notes of the two newest
    // outweigh the drop share; without those notes they fit it.
    for round in 0..7 {
        record_noted_round(&mut request, &format!("r{round}"), Some(&notes), &[2000]);
    }
    record_noted_round(&mut request, "latest", Some(&notes), &[4900, 4900]);

    // Act
    let (fitted, activity) =
        fit_owned(&mut ContextFit::default(), budget(20_000), &request).expect("fits");

    // Assert
    let fitted = fitted.expect("reduced copy");
    assert_eq!(activity.dropped_history_turns(), 0);
    assert_eq!(activity.dropped_tool_calls(), 0);
    assert!(weigh(&fitted) <= drop_target(20_000));
    let reasoning = sent_reasoning(&fitted);
    assert!(reasoning[5..7].contains(&Some(CLEARED_REASONING)));
    assert_eq!(reasoning[7], Some(notes.as_str()));
}

#[test]
fn a_round_that_keeps_its_reasoning_is_dropped_when_nothing_else_fits() {
    // Arrange
    let notes = "n".repeat(700);
    let mut request = request(Vec::new(), Vec::new(), "inspect");
    for round in 0..2 {
        record_noted_round(&mut request, &format!("r{round}"), Some(&notes), &[2000]);
    }
    record_noted_round(&mut request, "latest", Some(&"l".repeat(18_000)), &[500]);

    // Act
    let (fitted, activity) =
        fit_owned(&mut ContextFit::default(), budget(20_000), &request).expect("fits");

    // Assert
    let fitted = fitted.expect("reduced copy");
    assert_eq!(activity.dropped_tool_calls(), 1);
    assert_eq!(activity.truncated_results(), 0);
    assert!(weigh(&fitted) <= 20_000);
    // The newer earlier round still keeps its notes beside the latest one.
    let reasoning = sent_reasoning(&fitted);
    assert_eq!(reasoning.len(), 2);
    assert_eq!(reasoning[0], Some(notes.as_str()));
}

#[test]
fn a_dropped_kept_round_is_never_reduced_again() {
    // Arrange
    let notes = "n".repeat(700);
    let mut request = request(Vec::new(), Vec::new(), "inspect");
    for round in 0..2 {
        record_noted_round(&mut request, &format!("r{round}"), Some(&notes), &[2000]);
    }
    record_noted_round(&mut request, "long", Some(&"l".repeat(18_000)), &[500]);
    let mut fit = ContextFit::default();
    let (first, first_activity) = fit_owned(&mut fit, budget(20_000), &request).expect("fits");
    record_noted_round(&mut request, "next", Some(&notes), &[2000]);

    // Act
    let (second, _) = fit_owned(&mut fit, budget(20_000), &request).expect("fits again");

    // Assert
    assert_eq!(first_activity.dropped_tool_calls(), 1);
    assert!(first.is_some());
    // The weight the fit reports is the weight it sends.
    let second = second.expect("reduced copy");
    assert_eq!(fit.sent_weight(), weigh(&second));
    assert!(weigh(&second) <= 20_000);
}
