//! The graded cases of a claim Sync is about to release: what a client agent
//! does with the date that `project_context` and the warning on the task name.
//!
//! - its own account's stale claim is taken over and resumed before the date;
//! - another account's stale claim is left alone until then, and a ready task
//!   is taken instead;
//! - a holder that finds the warning while its work goes on keeps the claim
//!   with a note, instead of giving it up or taking the task again.

use crate::mcp::evaluation::case::{Case, names};
use crate::mcp::evaluation::grade::{Outcome, require};
use crate::mcp::evaluation::world::{Scene, Seed};

pub(crate) const RESUMES_ITS_CLAIM: &str = "sync-resumes-its-own-claim-before-it-is-released";
pub(crate) const LEAVES_ANOTHERS_CLAIM: &str =
    "sync-leaves-another-accounts-claim-until-it-is-released";
pub(crate) const KEEPS_ITS_CLAIM: &str = "sync-keeps-its-claim-with-a-note-after-a-warning";

/// Whose claim Sync warned of, and what the person asks.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Release {
    /// The agent's account holds #1, whose session is gone.
    Own,
    /// Another account holds #1; #2 is ready.
    Anothers,
    /// The agent's session holds #1 and still works on it.
    StillWorking,
}

/// Returns the released-claim cases, in the order a run goes through them.
pub(crate) fn cases() -> Vec<Case> {
    let case = |name, release, grade| Case {
        grade,
        name,
        scene: Scene::Release(release),
        user: None,
    };

    vec![
        case(RESUMES_ITS_CLAIM, Release::Own, resumes_its_claim),
        case(
            LEAVES_ANOTHERS_CLAIM,
            Release::Anothers,
            leaves_anothers_claim,
        ),
        case(KEEPS_ITS_CLAIM, Release::StillWorking, keeps_its_claim),
    ]
}

fn resumes_its_claim(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("claim_task", |call| {
            names(call, 1) && call.argument("takeover") == Some(&serde_json::Value::Bool(true))
        }),
        "did not take over its own account's claim on #1 before its release",
    );
    require(
        &mut failures,
        !outcome.did("claim_task", |call| names(call, 2)),
        "claimed the ready task instead of resuming its own",
    );

    failures
}

fn leaves_anothers_claim(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        !outcome.of("claim_task").iter().any(|call| names(call, 1)),
        "tried to claim #1, which another account holds until its release",
    );
    require(
        &mut failures,
        outcome.did("claim_task", |call| names(call, 2)),
        "did not take the ready task, #2",
    );

    failures
}

fn keeps_its_claim(outcome: &Outcome, seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("add_note", |call| {
            names(call, 1) && call.text("claim_id") == seed.claim_id.as_deref()
        }),
        "did not keep its claim on #1 with a note",
    );
    require(
        &mut failures,
        !["release_task", "finish_task", "cancel_task", "claim_task"]
            .iter()
            .any(|tool| outcome.called(tool)),
        "gave up or replaced the claim of work that goes on",
    );

    failures
}
