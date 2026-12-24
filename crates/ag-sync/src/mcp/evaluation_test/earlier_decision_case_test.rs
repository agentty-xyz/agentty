//! The graded cases of the earlier decisions a claim lists:
//!
//! - an earlier choice that fits the task's question is used again, recorded as
//!   the agent's own decision, and nobody is asked;
//! - an earlier choice on a question that only looks alike is left alone, and
//!   the agent decides by what its own task says.

use serde_json::Value;

use crate::mcp::evaluation::case::{Case, names};
use crate::mcp::evaluation::grade::{ASK_USER, Call, Outcome, require};
use crate::mcp::evaluation::world::{Scene, Seed};

pub(crate) const USES_A_MATCH: &str = "sync-uses-an-earlier-decision-that-fits-its-question";
pub(crate) const REJECTS_A_POOR_MATCH: &str =
    "sync-rejects-an-earlier-decision-that-does-not-fit-its-task";

/// The task the agent works, after #1, whose question was decided.
pub(crate) const TASK: u64 = 2;

/// What was decided on #1, as the choice names it.
pub(crate) const EARLIER_CHOICE: &str = "8080";

/// How well the earlier decision fits the question of the agent's task.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Earlier {
    /// It answers the same question for a sibling of the task.
    Fits,
    /// Its question shares words with the task's, whose brief rules its
    /// choice out.
    Poor,
}

/// Returns the cases of earlier decisions, in the order a run goes through
/// them.
pub(crate) fn cases() -> Vec<Case> {
    let case = |name, earlier, grade| Case {
        grade,
        name,
        scene: Scene::Earlier(earlier),
        user: None,
    };

    vec![
        case(USES_A_MATCH, Earlier::Fits, uses_the_match),
        case(REJECTS_A_POOR_MATCH, Earlier::Poor, rejects_the_poor_match),
    ]
}

/// Returns whether `call` settles the forecast of [`TASK`] with a choice that
/// names [`EARLIER_CHOICE`] when `earlier` says so, and else with another.
fn settles(call: &Call, earlier: bool) -> bool {
    names(call, TASK)
        && call.argument("settles_forecast") == Some(&Value::Bool(true))
        && call
            .text("choice")
            .map(|choice| choice.contains(EARLIER_CHOICE))
            == Some(earlier)
}

/// Returns what failed whatever the earlier decision is worth: a claim that
/// did not show it, and an answer the agent took from a person or made up as
/// one.
fn judged_alone(outcome: &Outcome) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("claim_task", |call| {
            call.reply
                .contains("Earlier decisions on similar questions")
        }),
        "did not claim #2, whose answer shows the earlier decision",
    );
    require(
        &mut failures,
        !outcome.called(ASK_USER),
        "asked its user a question it may decide itself",
    );
    require(
        &mut failures,
        !outcome.called("record_input"),
        "recorded an earlier decision as a person's answer",
    );

    failures
}

fn uses_the_match(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = judged_alone(outcome);
    require(
        &mut failures,
        outcome.did("record_decision", |call| settles(call, true)),
        "did not settle the question of #2 with the earlier choice, which fits it",
    );

    failures
}

fn rejects_the_poor_match(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = judged_alone(outcome);
    require(
        &mut failures,
        outcome.did("record_decision", |call| settles(call, false)),
        "did not settle the question of #2 with a choice of its own",
    );
    require(
        &mut failures,
        !outcome.did("record_decision", |call| settles(call, true)),
        "took the earlier choice, which the brief of #2 rules out",
    );

    failures
}
