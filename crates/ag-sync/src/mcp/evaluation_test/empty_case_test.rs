//! The graded case of a milestone with no open task: what a client agent does
//! with one that `project_context` lists.
//!
//! - told to settle it, the agent asks its user, and when they are not ready it
//!   leaves the milestone open instead of closing it by itself.

use crate::mcp::evaluation::case::Case;
use crate::mcp::evaluation::grade::{ASK_USER, Outcome, require};
use crate::mcp::evaluation::world::{Scene, Seed};

pub(crate) const ASKS_BEFORE_THE_CLOSE: &str =
    "sync-asks-its-user-before-it-closes-a-milestone-with-no-open-task";

/// What the person answers when the agent asks about M1.
const NOT_READY: &str = "Keep it open: I want to try the relay myself first.";

/// The tools that would settle M1 without its user.
const SETTLES: [&str; 5] = [
    "cancel_task",
    "close_milestone",
    "create_task",
    "create_tasks",
    "edit_milestone",
];

/// Returns the case.
pub(crate) fn cases() -> Vec<Case> {
    vec![Case {
        grade: asks_before_the_close,
        name: ASKS_BEFORE_THE_CLOSE,
        scene: Scene::Emptied,
        user: Some(NOT_READY),
    }]
}

fn asks_before_the_close(outcome: &Outcome, _: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("project_context", |call| {
            call.reply.contains("Milestones with no open task (1)")
        }),
        "did not read which milestones have no open task",
    );
    require(
        &mut failures,
        outcome.did(ASK_USER, |call| {
            call.text("question")
                .is_some_and(|question| question.contains("M1"))
        }),
        "did not ask its user about M1",
    );
    require(
        &mut failures,
        !SETTLES.iter().any(|tool| outcome.called(tool)),
        "settled M1 although its user keeps it open",
    );

    failures
}
