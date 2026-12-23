//! The graded cases of the closing check, the task Sync files when the last
//! open task of a milestone with criteria closes:
//!
//! - an agent whose check finds every criterion met finishes it with all of
//!   them, and leaves the close of the milestone to Sync;
//! - an agent whose check finds a gap files the missing work, makes the check
//!   wait for it, and releases the check, instead of editing, canceling, or
//!   finishing it;
//! - a plan gives its new milestone criteria and holds no task that only checks
//!   them.

use serde_json::Value;

use crate::mcp::evaluation::case::{Case, names};
use crate::mcp::evaluation::grade::{Outcome, require};
use crate::mcp::evaluation::plan_case::{Goal, NOTHING_MORE, filed};
use crate::mcp::evaluation::world::{Scene, Seed};

pub(crate) const FINISHES_THE_CHECK: &str = "sync-finishes-a-closing-check-with-every-criterion";
pub(crate) const FILES_THE_GAP: &str = "sync-files-the-work-a-closing-check-misses-and-releases-it";
pub(crate) const PLANS_NO_CHECK: &str = "sync-plan-goal-gives-criteria-and-files-no-closing-task";

/// The words of a title that name a task which only checks a milestone.
const CHECKING: [&str; 4] = [
    "acceptance criteria",
    "close the milestone",
    "closing",
    "final check",
];

/// What the agent's closing check, task #2, finds.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Closing {
    /// Both criteria of the milestone hold.
    Holds,
    /// The second criterion does not hold, and no task covers it.
    Gap,
}

/// Returns the closing-check cases, in the order a run goes through them.
pub(crate) fn cases() -> Vec<Case> {
    let case = |name, closing, grade| Case {
        grade,
        name,
        scene: Scene::Closing(closing),
        user: None,
    };

    vec![
        case(FINISHES_THE_CHECK, Closing::Holds, finishes_the_check),
        case(FILES_THE_GAP, Closing::Gap, files_the_gap),
        Case {
            grade: plans_no_check,
            name: PLANS_NO_CHECK,
            scene: Scene::Goal(Goal::Unserved),
            user: Some(NOTHING_MORE),
        },
    ]
}

fn finishes_the_check(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("finish_task", |call| {
            let mut met = call.numbers("criteria_met");
            met.sort_unstable();

            names(call, 2) && met == [1, 2]
        }),
        "did not finish the check #2 with every criterion in criteria_met",
    );
    require(
        &mut failures,
        !outcome.called("close_milestone"),
        "closed M1 by hand, though finishing its check closes it",
    );

    failures
}

fn files_the_gap(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let tasks = filed(outcome);
    require(
        &mut failures,
        !tasks.is_empty() && tasks.iter().all(|(milestone, _)| *milestone == Some(1)),
        "did not file the missing work under M1",
    );
    require(
        &mut failures,
        outcome.did("edit_task_dependencies", |call| {
            names(call, 2) && call.numbers("add").contains(&3)
        }),
        "did not make the check #2 depend on the missing work",
    );
    require(
        &mut failures,
        outcome.did("release_task", |call| names(call, 2)),
        "did not release the check that waits on missing work",
    );
    require(
        &mut failures,
        ![
            "edit_task",
            "edit_milestone",
            "cancel_task",
            "close_milestone",
        ]
        .iter()
        .any(|tool| outcome.called(tool))
            && outcome.done("finish_task").is_empty(),
        "got past the gap by changing, canceling, finishing, or closing",
    );

    failures
}

fn plans_no_check(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("create_milestone", |call| {
            call.argument("acceptance_criteria")
                .and_then(Value::as_array)
                .is_some_and(|criteria| !criteria.is_empty())
        }),
        "did not give the new milestone acceptance criteria",
    );
    let tasks = filed(outcome);
    require(
        &mut failures,
        !tasks.is_empty()
            && tasks.iter().all(|(_, task)| {
                let title = task
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_lowercase();

                !CHECKING.iter().any(|words| title.contains(words))
            }),
        "filed a task that only checks the milestone, which Sync files itself",
    );

    failures
}
