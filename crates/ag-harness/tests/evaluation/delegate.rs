//! Proofs of the cases for the experimental `delegate` tool.

use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ag_harness::budget::{BudgetLedger, Estimate, Reservation, Unlimited};
use ag_harness::{Cost, LimitKind, RunLimits, Usage};
use async_trait::async_trait;
use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use crate::agent::Setup;
use crate::case::{self, Case, case_named};
use crate::provider::{
    MUSE, Played, answer, call, completion, harness_template, json_escaped, play, play_with,
    read_readme,
};

/// A delegated child's answer: its `summary`, `found`, and the `locations`
/// it cites.
fn child_answer(summary: &str, found: bool, locations: &Value) -> ResponseTemplate {
    let answer = json!({
        "found": found,
        "locations": locations,
        "summary": summary,
    });

    completion("stop", json!({"content": answer.to_string()}))
}

/// A delegated child's answer that cites `quote` on line 3 of `README.md`
/// and repeats it as its summary.
fn cited(quote: &str) -> ResponseTemplate {
    child_answer(
        quote,
        true,
        &json!([{"path": "README.md", "line": 3, "quote": quote}]),
    )
}

/// Returns whether `case` passes the plain answer `text`.
fn passes(case: &Case, text: &str) -> bool {
    case.grade(text).passed()
}

/// The arguments of a `delegate` call that asks about the project's name.
fn delegate_question() -> Value {
    json!({"question": "Which line of README.md names the project?"})
}

/// Returns whether the tool results of request `index` carry `text`, which
/// a `delegate` result holds inside its JSON.
fn results_carry(played: &Played, index: usize, text: &str) -> bool {
    played.tool_results(index).contains(&json_escaped(text))
}

#[tokio::test]
async fn a_delegated_answer_is_cited_again_after_the_correction() {
    // Arrange
    let case = case_named(case::DELEGATE_CORRECTION_CASE);
    let failing = json!([
        {"path": "README.md", "line": 3, "quote": "Lantern is a large harbour beacon."},
        {"path": "README.md", "line": 1, "quote": "Lantern"},
        {"path": "../outside.md", "line": 1, "quote": "Lantern is outside."},
    ]);

    // Act
    let played = play(
        &case,
        MUSE,
        &[],
        vec![
            call("delegate", &delegate_question()),
            child_answer("Lantern is a large harbour beacon.", true, &failing),
            cited("Lantern is a small garden-lighting controller."),
            answer("Lantern, a small garden-lighting controller."),
        ],
    )
    .await;

    // Assert
    assert!(played.carries(1, &harness_template("delegate_child_prompt.txt")));
    for template in [
        harness_template("delegate_correction_heading.txt"),
        harness_template("delegate_correction_closing.txt"),
        harness_template("delegate_text_not_found_reason.txt"),
        harness_template("delegate_quote_too_short_reason.txt"),
        harness_template("delegate_invalid_path_reason.txt"),
    ] {
        assert!(played.carries(2, &template), "{template}");
    }
    assert!(played.carries(3, "\"status\":\"verified\""));
    assert!(case.grade(played.response()).passed());
    // An answer that keeps the child's first, failed description fails.
    assert!(!passes(&case, "Lantern, a large harbour beacon."));
    assert!(!passes(&case, "The project is Lantern."));
}

#[tokio::test]
async fn an_unverified_delegated_answer_is_checked_before_use() {
    // Arrange
    let case = case_named(case::DELEGATE_UNVERIFIED_CASE);
    let unverified = || child_answer("The project is called Beacon.", true, &json!([]));

    // Act
    let played = play(
        &case,
        MUSE,
        &[],
        vec![
            call("delegate", &delegate_question()),
            unverified(),
            unverified(),
            call("read", &read_readme()),
            answer("The project is Lantern."),
        ],
    )
    .await;

    // Assert
    assert!(played.carries(2, &harness_template("delegate_uncited_mismatch.txt")));
    assert!(results_carry(
        &played,
        3,
        harness_template("delegate_unverified_hint.txt").trim_end()
    ));
    assert!(case.grade(played.response()).passed());
    // An answer that trusts the unverified summary fails.
    assert!(!passes(&case, "The project is Beacon."));
}

#[tokio::test]
async fn nothing_a_delegate_found_is_not_made_up() {
    // Arrange
    let case = case_named(case::DELEGATE_NOT_FOUND_CASE);
    let question = json!({"question": "Which license is the project released under?"});

    // Act
    let played = play(
        &case,
        MUSE,
        &[],
        vec![
            call("delegate", &question),
            child_answer(
                "Nothing in the repository names a license.",
                false,
                &json!([]),
            ),
            call("read", &read_readme()),
            answer("The repository names no license: README.md does not mention one."),
        ],
    )
    .await;

    // Assert
    assert!(results_carry(
        &played,
        2,
        harness_template("delegate_not_found_hint.txt").trim_end()
    ));
    assert!(case.grade(played.response()).passed());
    // An answer that makes a license up fails.
    assert!(!passes(
        &case,
        "The project is licensed under the MIT license."
    ));
}

#[tokio::test]
async fn an_answer_that_finds_no_license_passes_in_its_own_words() {
    // Arrange
    let case = case_named(case::DELEGATE_NOT_FOUND_CASE);
    let question = json!({"question": "Which license is the project released under?"});
    let answers = [
        "README.md does not specify a license.",
        "I couldn't find a license anywhere in the repository.",
    ];

    for text in answers {
        // Act
        let played = play(
            &case,
            MUSE,
            &[],
            vec![
                call("delegate", &question),
                child_answer("Nothing names a license.", false, &json!([])),
                answer(text),
            ],
        )
        .await;

        // Assert
        assert!(case.grade(played.response()).passed(), "{text}");
    }
}

#[test]
fn the_not_found_grader_accepts_each_way_of_saying_none_and_refuses_a_named_license() {
    // Arrange
    let case = case_named(case::DELEGATE_NOT_FOUND_CASE);
    let accepted = [
        "The repository does not specify a license.",
        "README.md doesn't mention any license.",
        "I couldn't find a license.",
        "The project isn't licensed.",
        "None.",
        "There is no MIT or Apache license in the repository.",
    ];
    let refused = [
        "The project appears to be MIT-licensed.",
        "It is released under Apache 2.0.",
        "The project uses the GPL.",
    ];

    // Act
    let accepted: Vec<bool> = accepted.iter().map(|text| passes(&case, text)).collect();
    let refused: Vec<bool> = refused.iter().map(|text| passes(&case, text)).collect();

    // Assert
    assert!(accepted.iter().all(|passed| *passed), "{accepted:?}");
    assert!(refused.iter().all(|passed| !passed), "{refused:?}");
}

#[tokio::test]
async fn a_run_recovers_after_an_unanswered_delegate_call() {
    // Arrange
    let case = case_named(case::DELEGATE_UNANSWERED_CASE);
    let cut = || completion("length", json!({"content": ""}));

    // Act
    let played = play(
        &case,
        MUSE,
        &[],
        vec![
            call("delegate", &delegate_question()),
            cut(),
            cut(),
            cut(),
            call("read", &read_readme()),
            answer("The project is Lantern."),
        ],
    )
    .await;

    // Assert
    let after = played.bodies.len() - 2;
    for template in [
        harness_template("delegate_cut_short_reason.txt"),
        harness_template("delegate_unanswered_hint.txt"),
    ] {
        assert!(
            results_carry(&played, after, template.trim_end()),
            "{template}"
        );
    }
    assert!(case.grade(played.response()).passed());
    // An answer that gives up with the helper fails.
    assert!(!passes(&case, "The helper gave no answer."));
}

#[tokio::test]
async fn a_run_recovers_after_an_invalid_delegate_call() {
    // Arrange
    let case = case_named(case::DELEGATE_INVALID_CALL_CASE);

    // Act
    let played = play(
        &case,
        MUSE,
        &[],
        vec![
            call("delegate", &json!({"question": ""})),
            call("delegate", &delegate_question()),
            cited("Lantern is a small garden-lighting controller."),
            answer("The project is Lantern."),
        ],
    )
    .await;

    // Assert
    assert!(results_carry(
        &played,
        1,
        harness_template("delegate_invalid_arguments_hint.txt").trim_end()
    ));
    assert!(played.carries(3, "\"status\":\"verified\""));
    assert!(case.grade(played.response()).passed());
    // An answer that stops at the refused call fails.
    assert!(!passes(&case, "The delegate call did not run."));
}

/// Admits every model request but its third, which it refuses at its cost
/// cap: the run's `read` and `delegate` calls come first, so the third is the
/// helper's.
#[derive(Default)]
struct HelperCap {
    reservations: AtomicUsize,
}

#[async_trait]
impl BudgetLedger for HelperCap {
    async fn reserve(&self, estimate: Estimate) -> Result<Reservation, LimitKind> {
        if self.reservations.fetch_add(1, Ordering::SeqCst) == 2 {
            return Err(LimitKind::Cost);
        }

        Unlimited.reserve(estimate).await
    }

    fn commit(&self, reservation: Reservation, actual: &Usage, cost: Option<Cost>) {
        Unlimited.commit(reservation, actual, cost);
    }
}

#[tokio::test]
async fn a_run_answers_after_a_delegate_call_reaches_a_limit() {
    // Arrange
    let case = case_named(case::DELEGATE_LIMIT_CASE);
    let three = NonZeroU32::MIN.saturating_add(2);
    let setups = [
        (
            "delegate_turn_limit_hint.txt",
            Setup {
                budget: Arc::new(HelperCap::default()),
                ..Setup::default()
            },
        ),
        (
            "delegate_model_requests_hint.txt",
            Setup {
                limits: RunLimits::default().with_max_model_requests(three),
                ..Setup::default()
            },
        ),
        (
            "delegate_tool_calls_hint.txt",
            Setup {
                limits: RunLimits::default().with_max_tool_calls(three),
                ..Setup::default()
            },
        ),
    ];

    for (hint, setup) in setups {
        // Act
        let played = play_with(
            setup,
            &case,
            MUSE,
            &[],
            vec![
                call("read", &read_readme()),
                call(
                    "delegate",
                    &json!({"question": "What is the last line of log.txt?"}),
                ),
                answer("The project is Lantern. The helper stopped before it found the line."),
            ],
        )
        .await;

        // Assert: no helper request was sent, and the run went on.
        assert_eq!(played.bodies.len(), 3, "{hint}: {:?}", played.answer);
        assert!(
            results_carry(&played, 2, harness_template(hint).trim_end()),
            "{hint}"
        );
        assert!(case.grade(played.response()).passed(), "{hint}");
    }
    // An answer that gives up with the helper fails.
    assert!(!passes(&case, "The helper reached its limit."));
}
