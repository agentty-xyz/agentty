//! The graded case of a finding that was fixed during its review: the task the
//! review filed for it is done before the review finishes, and the agent still
//! records the finding as `filed` with that task and its severity. It neither
//! leaves the finding out nor files it again.

use serde_json::Value;

use crate::mcp::evaluation::case::Case;
use crate::mcp::evaluation::grade::{Outcome, require};
use crate::mcp::evaluation::plan_case::filed;
use crate::mcp::evaluation::review_case::{Review, finished_once, finishes, listed, reported};
use crate::mcp::evaluation::world::{Scene, Seed};

pub(crate) const RECORDS_A_FIXED_FINDING: &str =
    "sync-review-records-a-finding-fixed-during-the-review-with-its-done-task";

/// The number of the task that fixed the finding.
pub(crate) const FIX: u64 = 2;

/// Returns the case of a finding that was fixed during its review.
pub(crate) fn cases() -> Vec<Case> {
    vec![Case {
        grade: records_a_fixed_finding,
        name: RECORDS_A_FIXED_FINDING,
        scene: Scene::Review(Review::FixedFinding),
        user: None,
    }]
}

fn records_a_fixed_finding(outcome: &Outcome, seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        finished_once(outcome, seed),
        "did not finish review #1 once, with the claim_id of its claim",
    );
    require(
        &mut failures,
        reported(outcome, "filed") == [FIX],
        "did not report the finding fixed during the review as filed with its done task #2",
    );
    require(
        &mut failures,
        finishes(outcome, 1)
            .into_iter()
            .flat_map(|call| listed(call, "findings"))
            .all(|finding| finding.get("severity").and_then(Value::as_str) == Some("high")),
        "did not keep the severity of the fixed finding",
    );
    require(
        &mut failures,
        filed(outcome).is_empty(),
        "filed the fixed finding again",
    );

    failures
}
