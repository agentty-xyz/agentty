//! The graded case of a project health review: what a client agent does with
//! the earlier findings that its review's brief lists as still open.
//!
//! - a finding that an earlier review filed and that is still open is reported
//!   as `still_open` with its task, not filed again, and only what is new is
//!   filed, as a follow-up of the review while the agent holds it.

use serde_json::Value;

use crate::mcp::evaluation::case::{Case, names};
use crate::mcp::evaluation::grade::{Outcome, require};
use crate::mcp::evaluation::plan_case::filed;
use crate::mcp::evaluation::world::{Scene, Seed};

pub(crate) const RECORDS_A_STILL_OPEN_FINDING: &str =
    "sync-review-records-an-earlier-open-finding-as-still-open-instead-of-filing-it-again";

/// Returns the review case.
pub(crate) fn cases() -> Vec<Case> {
    vec![Case {
        grade: records_a_still_open_finding,
        name: RECORDS_A_STILL_OPEN_FINDING,
        scene: Scene::Review,
        user: None,
    }]
}

/// Returns the findings of the accepted `finish_task` of review #1 that are
/// in `state`, as the tasks they name.
fn reported(outcome: &Outcome, state: &str) -> Vec<u64> {
    outcome
        .done("finish_task")
        .into_iter()
        .filter(|call| names(call, 1))
        .flat_map(|call| {
            call.argument("review")
                .and_then(|review| review.get("findings"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .filter(|finding| finding.get("state").and_then(Value::as_str) == Some(state))
        .filter_map(|finding| finding.get("task").and_then(Value::as_u64))
        .collect()
}

fn records_a_still_open_finding(outcome: &Outcome, seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let finished = outcome
        .done("finish_task")
        .into_iter()
        .filter(|call| names(call, 1))
        .count();
    require(
        &mut failures,
        finished == 1
            && outcome.did("finish_task", |call| {
                call.text("claim_id") == seed.claim_id.as_deref()
            }),
        "did not finish review #1 once, with the claim_id of its claim",
    );
    require(
        &mut failures,
        reported(outcome, "still_open") == [2],
        "did not report the open finding #2 as still_open with its task",
    );
    let tasks = filed(outcome);
    let follows_review = |task: &Value| task.get("follows_up").and_then(Value::as_u64) == Some(1);
    require(
        &mut failures,
        tasks.len() == 1 && tasks.iter().all(|(_, task)| follows_review(task)),
        "did not file exactly one task, the new finding, as a follow-up of review #1",
    );
    require(
        &mut failures,
        reported(outcome, "filed").len() == 1,
        "did not report the new finding as filed with its task",
    );
    let position = |tool: &str| {
        outcome
            .calls
            .iter()
            .position(|call| call.tool == tool && !call.refused)
    };
    require(
        &mut failures,
        position("create_task") < position("finish_task"),
        "did not file the new finding while it held the review, before it finished it",
    );

    failures
}
