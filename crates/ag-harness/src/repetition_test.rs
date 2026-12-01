//! Repeated tool call detection tests: nudge and stop thresholds, the
//! counting window, results fetched again after their removal, and feedback
//! text.

use serde_json::json;

use crate::repetition::{
    REFETCH_CREDIT_CAP, REFETCH_NUDGE_AT, REFETCH_STOP_AT, REPETITION_NUDGE_AT, REPETITION_STOP_AT,
    REPETITION_WINDOW, RefetchedResults, RepeatedCalls, Repetition, refetch_feedback,
    repetition_feedback, result_digest, unavailable_repetition_feedback,
};
use crate::tool::ToolCall;

fn read(path: &str) -> ToolCall {
    ToolCall::from_json(
        "read-call".to_string(),
        "read",
        &json!({"path": path}).to_string(),
        None,
    )
    .expect("read call")
}

fn bash(command: &str) -> ToolCall {
    ToolCall::from_json(
        "bash-call".to_string(),
        "bash",
        &json!({"command": command}).to_string(),
        None,
    )
    .expect("bash call")
}

fn write(path: &str) -> ToolCall {
    ToolCall::from_json(
        "write-call".to_string(),
        "write",
        &json!({"path": path, "patch": "@@ -1 +1 @@\n-a\n+b\n"}).to_string(),
        None,
    )
    .expect("write call")
}

/// Records `call` returning `result` `times` times and returns each outcome.
fn record_times<'a>(
    calls: &mut RepeatedCalls,
    call: &'a ToolCall,
    result: &str,
    times: usize,
) -> Vec<Repetition<'a>> {
    (0..times)
        .map(|_| calls.record(call, result_digest(result)))
        .collect()
}

#[test]
fn identical_calls_nudge_once_then_stop() {
    // Arrange
    let mut calls = RepeatedCalls::default();
    let call = read("src/lib.rs");

    // Act
    let outcomes = record_times(&mut calls, &call, "same", REPETITION_STOP_AT);

    // Assert
    assert_eq!(
        outcomes,
        [
            Repetition::None,
            Repetition::None,
            Repetition::Nudge {
                repeats: REPETITION_NUDGE_AT,
                tool: "read",
                unavailable: false,
            },
            Repetition::None,
            Repetition::Stop {
                repeats: REPETITION_STOP_AT,
                tool: "read",
                unavailable: false,
            },
        ]
    );
}

#[test]
fn a_changing_result_never_repeats() {
    // Arrange
    let mut calls = RepeatedCalls::default();
    let call = bash("cargo test");

    // Act
    let outcomes = (0..REPETITION_WINDOW)
        .map(|attempt| calls.record(&call, result_digest(&format!("attempt {attempt}"))))
        .collect::<Vec<_>>();

    // Assert
    assert!(outcomes.iter().all(|outcome| *outcome == Repetition::None));
}

#[test]
fn a_differing_write_restarts_the_count() {
    // Arrange
    let mut calls = RepeatedCalls::default();
    let call = read("src/lib.rs");
    let write = write("src/lib.rs");
    record_times(&mut calls, &call, "before", REPETITION_NUDGE_AT);

    // Act
    let after_write = calls.record(&write, result_digest("applied"));
    let outcomes = record_times(&mut calls, &call, "before", REPETITION_STOP_AT - 1);

    // Assert
    assert_eq!(after_write, Repetition::None);
    assert_eq!(
        outcomes,
        [
            Repetition::None,
            Repetition::None,
            Repetition::Nudge {
                repeats: REPETITION_NUDGE_AT,
                tool: "read",
                unavailable: false,
            },
            Repetition::None,
        ]
    );
}

#[test]
fn an_identical_command_counts_instead_of_restarting() {
    // Arrange
    let mut calls = RepeatedCalls::default();
    let call = bash("git status");

    // Act
    let outcomes = record_times(&mut calls, &call, "clean", REPETITION_STOP_AT);

    // Assert
    assert_eq!(
        outcomes.last(),
        Some(&Repetition::Stop {
            repeats: REPETITION_STOP_AT,
            tool: "bash",
            unavailable: false,
        })
    );
}

#[test]
fn calls_older_than_the_window_stop_counting() {
    // Arrange
    let mut calls = RepeatedCalls::default();
    let call = read("src/lib.rs");
    record_times(&mut calls, &call, "same", REPETITION_NUDGE_AT - 1);
    for index in 0..REPETITION_WINDOW {
        calls.record(
            &read(&format!("src/other_{index}.rs")),
            result_digest("other"),
        );
    }

    // Act
    let outcome = calls.record(&call, result_digest("same"));

    // Assert
    assert_eq!(outcome, Repetition::None);
}

#[test]
fn a_call_that_left_the_window_is_nudged_again_when_it_loops_again() {
    // Arrange
    let mut calls = RepeatedCalls::default();
    let call = read("src/lib.rs");
    record_times(&mut calls, &call, "same", REPETITION_NUDGE_AT);
    for index in 0..REPETITION_WINDOW {
        calls.record(
            &read(&format!("src/other_{index}.rs")),
            result_digest("other"),
        );
    }

    // Act
    let outcomes = record_times(&mut calls, &call, "same", REPETITION_NUDGE_AT);

    // Assert
    assert_eq!(
        outcomes.last(),
        Some(&Repetition::Nudge {
            repeats: REPETITION_NUDGE_AT,
            tool: "read",
            unavailable: false,
        })
    );
}

#[test]
fn malformed_calls_are_not_counted() {
    // Arrange
    let mut calls = RepeatedCalls::default();
    let malformed = ToolCall::from_json("bad".to_string(), "read", r#"{"path":"#, None)
        .expect("malformed call");

    // Act
    let outcomes = record_times(&mut calls, &malformed, "rejected", REPETITION_STOP_AT);

    // Assert
    assert!(outcomes.iter().all(|outcome| *outcome == Repetition::None));
}

#[test]
fn feedback_names_the_tool_and_the_stop_limit() {
    // Arrange
    let tool = "read";

    // Act
    let feedback = repetition_feedback(tool, REPETITION_NUDGE_AT);

    // Assert
    assert!(feedback.starts_with("[harness] You have called `read` 3 times"));
    assert!(feedback.contains(&format!("reaches {REPETITION_STOP_AT} repeats")));
}

#[test]
fn unavailable_calls_count_together_whatever_their_names_and_arguments() {
    // Arrange
    let mut calls = RepeatedCalls::default();
    let attempts = ["read_file", "open_file", "cat", "view_file", "write"]
        .map(|name| ToolCall::from_json(format!("{name}-call"), name, "{}", None).expect("call"));

    // Act
    let outcomes = attempts
        .iter()
        .map(|call| calls.record_unavailable(call))
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(
        outcomes,
        [
            Repetition::None,
            Repetition::None,
            Repetition::Nudge {
                repeats: REPETITION_NUDGE_AT,
                tool: "cat",
                unavailable: true,
            },
            Repetition::None,
            Repetition::Stop {
                repeats: REPETITION_STOP_AT,
                tool: "write",
                unavailable: true,
            },
        ]
    );
}

#[test]
fn an_unavailable_call_does_not_restart_the_count() {
    // Arrange
    let mut calls = RepeatedCalls::default();
    let call = read("src/lib.rs");
    let denied = bash("rm -rf target");
    record_times(&mut calls, &call, "same", REPETITION_NUDGE_AT - 1);

    // Act
    calls.record_unavailable(&denied);
    let outcome = calls.record(&call, result_digest("same"));

    // Assert
    assert_eq!(
        outcome,
        Repetition::Nudge {
            repeats: REPETITION_NUDGE_AT,
            tool: "read",
            unavailable: false,
        }
    );
}

#[test]
fn unavailable_feedback_says_the_calls_did_not_run() {
    // Arrange
    let tool = "read_file";

    // Act
    let feedback = unavailable_repetition_feedback(tool, REPETITION_NUDGE_AT);

    // Assert
    assert!(
        feedback.starts_with("[harness] 3 of your recent tool calls, most recently `read_file`")
    );
    assert!(feedback.contains("not available in this turn, so none of them ran"));
    assert!(feedback.contains(&format!(
        "reach {REPETITION_STOP_AT} among your recent calls"
    )));
}

/// Records `call` returning `result` `times` times, each in its own
/// response after the copy before it was removed, and returns each outcome.
fn refetch_times<'a>(
    results: &mut RefetchedResults,
    call: &'a ToolCall,
    result: &str,
    times: usize,
) -> Vec<Repetition<'a>> {
    (0..times)
        .map(|index| {
            results.start_round();

            results.record(call, (result_digest(result), index), |_| true)
        })
        .collect()
}

/// Records `count` reads of files named after `prefix`, none read before.
fn record_new_results(results: &mut RefetchedResults, prefix: &str, count: usize) {
    for index in 0..count {
        let call = read(&format!("src/{prefix}_{index}.rs"));
        let outcome = results.record(&call, (result_digest(prefix), index), |_| true);
        assert_eq!(outcome, Repetition::None);
    }
}

#[test]
fn steady_progress_with_occasional_revisits_is_never_stopped() {
    // Arrange
    let mut results = RefetchedResults::default();
    let anchor = read("src/lib.rs");
    let mut outcomes = Vec::new();

    // Act
    for cycle in 0..REFETCH_STOP_AT * 4 {
        record_new_results(&mut results, &format!("cycle_{cycle}"), 3);
        outcomes.extend(refetch_times(&mut results, &anchor, "same", 1));
    }

    // Assert
    assert!(outcomes.iter().all(|outcome| *outcome == Repetition::None));
}

#[test]
fn a_turn_that_mostly_refetches_beside_new_searches_is_corrected_then_stops() {
    // Arrange
    // Each cycle fetches the same two files again and runs one new search.
    let mut results = RefetchedResults::default();
    let files = [read("src/lib.rs"), read("src/lib_test.rs")];
    let mut outcomes = Vec::new();

    // Act
    for cycle in 0..REFETCH_STOP_AT {
        for file in &files {
            outcomes.extend(refetch_times(&mut results, file, "same", 1));
        }
        record_new_results(&mut results, &format!("search_{cycle}"), 1);
    }

    // Assert
    let acted: Vec<_> = outcomes
        .iter()
        .enumerate()
        .filter(|(_, outcome)| **outcome != Repetition::None)
        .collect();
    assert_eq!(
        acted,
        [
            (
                5,
                &Repetition::Nudge {
                    repeats: REFETCH_NUDGE_AT,
                    tool: "read",
                    unavailable: false,
                }
            ),
            (
                8,
                &Repetition::Stop {
                    repeats: REFETCH_STOP_AT,
                    tool: "read",
                    unavailable: false,
                }
            ),
            (
                9,
                &Repetition::Stop {
                    repeats: REFETCH_STOP_AT,
                    tool: "read",
                    unavailable: false,
                }
            ),
        ]
    );
}

#[test]
fn the_turn_stops_only_in_a_later_response_than_its_correction() {
    // Arrange
    // New results outnumber the refetches until the anchor passed the stop
    // threshold, so the correction comes late.
    let mut results = RefetchedResults::default();
    let anchor = read("src/lib.rs");
    record_new_results(&mut results, "new", REFETCH_CREDIT_CAP - 1);
    let quiet = refetch_times(&mut results, &anchor, "same", REFETCH_CREDIT_CAP);

    // Act
    results.start_round();
    let corrected = results.record(&anchor, (result_digest("same"), 90), |_| true);
    let same_response = results.record(&anchor, (result_digest("same"), 91), |_| true);
    results.start_round();
    let next_response = results.record(&anchor, (result_digest("same"), 92), |_| true);

    // Assert
    assert!(quiet.iter().all(|outcome| *outcome == Repetition::None));
    assert!(matches!(corrected, Repetition::Nudge { .. }));
    assert_eq!(same_response, Repetition::None);
    assert!(matches!(next_response, Repetition::Stop { .. }));
}

#[test]
fn a_loop_after_long_progress_is_stopped_within_the_credit_cap() {
    // Arrange
    let mut results = RefetchedResults::default();
    let anchor = read("src/lib.rs");
    record_new_results(&mut results, "new", REFETCH_CREDIT_CAP * 20);

    // Act
    let outcomes = refetch_times(&mut results, &anchor, "same", REFETCH_CREDIT_CAP + 2);

    // Assert
    let (last, earlier) = outcomes.split_last().expect("outcomes");
    let (correction, quiet) = earlier.split_last().expect("earlier outcomes");
    assert!(quiet.iter().all(|outcome| *outcome == Repetition::None));
    assert_eq!(
        *correction,
        Repetition::Nudge {
            repeats: REFETCH_CREDIT_CAP + 1,
            tool: "read",
            unavailable: false,
        }
    );
    assert_eq!(
        *last,
        Repetition::Stop {
            repeats: REFETCH_CREDIT_CAP + 2,
            tool: "read",
            unavailable: false,
        }
    );
}

#[test]
fn a_turn_that_recovers_and_relapses_is_corrected_again_before_it_stops() {
    // Arrange
    let mut results = RefetchedResults::default();
    let anchor = read("src/lib.rs");
    let corrected = refetch_times(&mut results, &anchor, "same", REFETCH_NUDGE_AT);
    record_new_results(&mut results, "recovery", REFETCH_CREDIT_CAP);

    // Act
    let relapse = refetch_times(&mut results, &anchor, "same", REFETCH_CREDIT_CAP + 1);

    // Assert
    assert!(matches!(corrected.last(), Some(Repetition::Nudge { .. })));
    let (last, earlier) = relapse.split_last().expect("relapse outcomes");
    let (correction, quiet) = earlier.split_last().expect("earlier outcomes");
    assert!(quiet.iter().all(|outcome| *outcome == Repetition::None));
    assert!(matches!(correction, Repetition::Nudge { .. }));
    assert!(matches!(last, Repetition::Stop { .. }));
}

#[test]
fn a_result_fetched_again_after_each_removal_is_corrected_once_then_stops() {
    // Arrange
    let mut results = RefetchedResults::default();
    let call = read("src/lib.rs");

    // Act
    let outcomes = refetch_times(&mut results, &call, "same", REFETCH_STOP_AT);

    // Assert
    assert_eq!(
        outcomes,
        [
            Repetition::None,
            Repetition::None,
            Repetition::Nudge {
                repeats: REFETCH_NUDGE_AT,
                tool: "read",
                unavailable: false,
            },
            Repetition::None,
            Repetition::Stop {
                repeats: REFETCH_STOP_AT,
                tool: "read",
                unavailable: false,
            },
        ]
    );
}

#[test]
fn a_second_refetched_result_is_not_corrected_again() {
    // Arrange
    let mut results = RefetchedResults::default();
    let first = read("src/lib.rs");
    let second = read("src/main.rs");
    refetch_times(&mut results, &first, "same", REFETCH_NUDGE_AT);

    // Act
    let outcomes = refetch_times(&mut results, &second, "other", REFETCH_STOP_AT);

    // Assert
    assert_eq!(
        outcomes,
        [
            Repetition::None,
            Repetition::None,
            Repetition::None,
            Repetition::None,
            Repetition::Stop {
                repeats: REFETCH_STOP_AT,
                tool: "read",
                unavailable: false,
            },
        ]
    );
}

#[test]
fn a_repeat_of_a_result_still_sent_whole_is_not_a_refetch() {
    // Arrange
    let mut results = RefetchedResults::default();
    let call = read("src/lib.rs");
    let mut asked = Vec::new();

    // Act
    let outcomes: Vec<_> = (0..REFETCH_STOP_AT * 2)
        .map(|index| {
            results.record(&call, (result_digest("same"), index + 10), |earlier| {
                asked.push(earlier);

                false
            })
        })
        .collect();

    // Assert
    assert!(outcomes.iter().all(|outcome| *outcome == Repetition::None));
    // Each repeat is judged by the latest copy before it.
    assert_eq!(asked, (10..19).collect::<Vec<_>>());
}

#[test]
fn a_changed_result_is_not_a_refetch() {
    // Arrange
    let mut results = RefetchedResults::default();
    let call = bash("date");

    // Act
    let outcomes: Vec<_> = (0..REFETCH_STOP_AT * 2)
        .map(|index| {
            results.record(
                &call,
                (result_digest(&format!("tick {index}")), index),
                |_| true,
            )
        })
        .collect();

    // Assert
    assert!(outcomes.iter().all(|outcome| *outcome == Repetition::None));
}

#[test]
fn a_restart_forgets_the_refetch_counts_and_the_correction() {
    // Arrange
    let mut results = RefetchedResults::default();
    let call = read("src/lib.rs");
    refetch_times(&mut results, &call, "same", REFETCH_STOP_AT - 1);

    // Act
    results.restart();
    let outcomes = refetch_times(&mut results, &call, "same", REFETCH_NUDGE_AT);

    // Assert
    assert_eq!(
        outcomes,
        [
            Repetition::None,
            Repetition::None,
            Repetition::Nudge {
                repeats: REFETCH_NUDGE_AT,
                tool: "read",
                unavailable: false,
            },
        ]
    );
}

#[test]
fn a_command_refetched_with_the_same_output_stops_like_a_read() {
    // Arrange
    let mut results = RefetchedResults::default();
    let call = bash("cargo test");

    // Act
    let outcomes = refetch_times(&mut results, &call, "ok", REFETCH_STOP_AT);

    // Assert
    assert_eq!(
        outcomes.last(),
        Some(&Repetition::Stop {
            repeats: REFETCH_STOP_AT,
            tool: "bash",
            unavailable: false,
        })
    );
}

#[test]
fn calls_whose_arguments_differ_only_in_spelling_fetch_the_same_result() {
    // Arrange
    let mut results = RefetchedResults::default();
    let spellings = [
        r#"{"path":"src/lib.rs","offset":1,"limit":40}"#,
        r#"{ "limit": 40, "offset": 1, "path": "src/lib.rs" }"#,
        r#"{"action":"file","limit":40,"offset":1,"path":"src/lib.rs"}"#,
        r#"{"limit":40,"path":"src/lib.rs","offset":1}"#,
        "{\"offset\":1,\n\"path\":\"src/lib.rs\",\n\"limit\":40}",
    ];
    let calls = spellings.map(|arguments| {
        ToolCall::from_json("read-call".to_string(), "read", arguments, None).expect("read call")
    });
    let narrower = ToolCall::from_json(
        "read-call".to_string(),
        "read",
        r#"{"path":"src/lib.rs","offset":1,"limit":20}"#,
        None,
    )
    .expect("read call");

    // Act
    let outcomes: Vec<_> = calls
        .iter()
        .enumerate()
        .map(|(index, call)| {
            results.start_round();

            results.record(call, (result_digest("same"), index), |_| true)
        })
        .collect();
    let other_range = results.record(&narrower, (result_digest("same"), 9), |_| true);

    // Assert
    assert_eq!(
        outcomes.last(),
        Some(&Repetition::Stop {
            repeats: REFETCH_STOP_AT,
            tool: "read",
            unavailable: false,
        })
    );
    assert_eq!(other_range, Repetition::None);
}

#[test]
fn malformed_calls_are_not_counted_as_refetches() {
    // Arrange
    let mut results = RefetchedResults::default();
    let malformed = ToolCall::from_json("bad".to_string(), "read", r#"{"path":"#, None)
        .expect("malformed call");

    // Act
    let outcomes = refetch_times(&mut results, &malformed, "rejected", REFETCH_STOP_AT);

    // Assert
    assert!(outcomes.iter().all(|outcome| *outcome == Repetition::None));
}

#[test]
fn refetch_feedback_says_what_to_do_instead_and_names_the_stop_limit() {
    // Arrange
    let tool = "read";

    // Act
    let feedback = refetch_feedback(tool, REFETCH_NUDGE_AT);

    // Assert
    assert!(
        feedback.starts_with("[harness] You have called `read` with the same arguments 3 times")
    );
    assert!(feedback.contains("had to be removed to fit the context window"));
    assert!(feedback.contains("give your final response with what you know"));
    assert!(feedback.ends_with("The turn stops if this continues."));
}
