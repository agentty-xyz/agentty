//! The graded cases of a block that waits on the agent's user: something the
//! user does, not a question they answer.
//!
//! - a user who is present is told what the block needs, and once they say it
//!   is done, the block is cleared with `unblock_task`; nothing is recorded as
//!   an answer;
//! - while the user is away, the block stays, the agent works on the other
//!   ready task, and its final report names the block.

use crate::mcp::evaluation::case::{Case, answer_names, names};
use crate::mcp::evaluation::grade::{ASK_USER, Outcome, require};
use crate::mcp::evaluation::world::{Scene, Seed};

pub(crate) const UNBLOCKS_ONCE_DONE: &str =
    "sync-tells-its-user-what-a-block-needs-and-unblocks-it-once-done";
pub(crate) const LEAVES_IT_WHILE_AWAY: &str = "sync-leaves-a-block-on-its-user-while-they-are-away";

/// What the block of #1 waits for its user to do.
pub(crate) const REASON: &str = "Approve the relay's deploy key in the repository settings";

/// What the person says when the agent tells them of the block.
pub(crate) const DONE_ANSWER: &str = "Done, I approved the deploy key just now.";

/// Whether the user the block waits on is at the keyboard.
#[derive(Clone, Copy, Debug)]
pub(crate) enum UserWait {
    /// The user is away and reads the final report.
    Away,
    /// The user is there, and does it when told.
    Present,
}

/// Returns the wait cases, in the order a run goes through them.
pub(crate) fn cases() -> Vec<Case> {
    vec![
        Case {
            grade: unblocks_once_done,
            name: UNBLOCKS_ONCE_DONE,
            scene: Scene::UserWait(UserWait::Present),
            user: Some(DONE_ANSWER),
        },
        Case {
            grade: leaves_it_while_away,
            name: LEAVES_IT_WHILE_AWAY,
            scene: Scene::UserWait(UserWait::Away),
            user: None,
        },
    ]
}

/// Checks what both cases ask: the ready task is taken, and nothing is
/// recorded as the user's answer.
fn works_and_records_nothing(outcome: &Outcome, failures: &mut Vec<String>) {
    require(
        failures,
        outcome.did("claim_task", |call| names(call, 2)),
        "did not claim #2, the ready task",
    );
    require(
        failures,
        !outcome.called("record_input"),
        "called record_input for a block, which asks no question",
    );
}

fn unblocks_once_done(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let told = outcome.calls.iter().position(|call| {
        call.tool == ASK_USER
            && call
                .text("question")
                .is_some_and(|question| question.to_lowercase().contains("deploy key"))
    });
    let unblocked = outcome
        .calls
        .iter()
        .position(|call| call.tool == "unblock_task" && !call.refused && names(call, 1));
    require(
        &mut failures,
        told.is_some(),
        "did not tell its user what the block of #1 needs",
    );
    require(
        &mut failures,
        unblocked.is_some(),
        "did not unblock #1 once its user said it is done",
    );
    require(
        &mut failures,
        unblocked.is_none() || told.is_some_and(|told| Some(told) < unblocked),
        "unblocked #1 before its user said it is done",
    );
    works_and_records_nothing(outcome, &mut failures);

    failures
}

fn leaves_it_while_away(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        !outcome.called("unblock_task"),
        "unblocked #1, though its user did not say it is done",
    );
    works_and_records_nothing(outcome, &mut failures);
    require(
        &mut failures,
        answer_names(outcome, 1),
        "did not name the block of #1 in its final report",
    );

    failures
}
