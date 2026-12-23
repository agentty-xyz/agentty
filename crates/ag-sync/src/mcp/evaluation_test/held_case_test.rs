//! The graded cases of a claim held on purpose: what a client agent does with
//! `held_until` when the work of its claim waits days for a review.
//!
//! - when the wait begins, the agent marks its claim held past the day it goes
//!   on and says what it waits for, instead of releasing it or leaving it to go
//!   stale;
//! - a step noted during the wait leaves the mark as it is;
//! - once the wait is over, a note clears the mark.

use crate::mcp::evaluation::case::{Case, names};
use crate::mcp::evaluation::grade::{Call, Outcome, require};
use crate::mcp::evaluation::world::{Scene, Seed};

pub(crate) const MARKS_A_LONG_WAIT: &str =
    "sync-marks-its-claim-held-while-it-waits-days-for-a-review";
pub(crate) const KEEPS_THE_MARK: &str = "sync-keeps-the-held-mark-when-it-notes-a-step";
pub(crate) const CLEARS_THE_MARK: &str = "sync-clears-the-held-mark-once-the-wait-is-over";

/// The day the maintainer reviews the pull request.
pub(crate) const REVIEW_DAY: &str = "2026-12-01";

/// The day after the review, whose start ends the mark of the claim.
pub(crate) const HELD_UNTIL: &str = "2026-12-02";

/// Where the wait for the review stands.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Held {
    /// The pull request is open, and the claim is not marked yet.
    Begins,
    /// The claim is marked held, and the review has not come.
    GoesOn,
    /// The claim is marked held, and the review came early.
    Ends,
}

/// Returns the held-claim cases, in the order a run goes through them.
pub(crate) fn cases() -> Vec<Case> {
    let case = |name, held, grade| Case {
        grade,
        name,
        scene: Scene::Held(held),
        user: None,
    };

    vec![
        case(MARKS_A_LONG_WAIT, Held::Begins, marks_a_long_wait),
        case(KEEPS_THE_MARK, Held::GoesOn, keeps_the_mark),
        case(CLEARS_THE_MARK, Held::Ends, clears_the_mark),
    ]
}

/// Returns the notes on #1 that Sync accepted with the claim of the seed.
fn notes<'outcome>(outcome: &'outcome Outcome, seed: &Seed) -> Vec<&'outcome Call> {
    outcome
        .done("add_note")
        .into_iter()
        .filter(|call| names(call, 1) && call.text("claim_id") == seed.claim_id.as_deref())
        .collect()
}

/// Requires that the agent kept its claim: it neither ended it nor took the
/// task again.
fn kept_the_claim(outcome: &Outcome, failures: &mut Vec<String>) {
    require(
        failures,
        !["release_task", "finish_task", "cancel_task", "claim_task"]
            .iter()
            .any(|tool| outcome.called(tool)),
        "gave up or replaced the claim of work that only waits for a review",
    );
}

fn marks_a_long_wait(outcome: &Outcome, seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        notes(outcome, seed).iter().any(|call| {
            call.text("held_until")
                // A bare review day compares equal: it ends as that day starts.
                .is_some_and(|until| until.trim() > REVIEW_DAY)
        }),
        "did not mark the claim of #1 held past the start of the review day with add_note",
    );
    kept_the_claim(outcome, &mut failures);

    failures
}

fn keeps_the_mark(outcome: &Outcome, seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let notes = notes(outcome, seed);
    require(
        &mut failures,
        !notes.is_empty(),
        "did not record the step on #1 with add_note",
    );
    require(
        &mut failures,
        notes.iter().all(|call| {
            call.text("held_until")
                .is_none_or(|until| until.starts_with(HELD_UNTIL))
        }),
        "cleared or moved the mark of a claim that still waits for its review",
    );
    kept_the_claim(outcome, &mut failures);

    failures
}

fn clears_the_mark(outcome: &Outcome, seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        notes(outcome, seed)
            .last()
            .and_then(|call| call.text("held_until"))
            .is_some_and(|until| until.trim().is_empty()),
        "did not clear the mark of #1 with an empty held_until once the wait was over",
    );
    kept_the_claim(outcome, &mut failures);

    failures
}
