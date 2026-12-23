//! The graded case of the reminder of started milestones: a session whose
//! claim is the first in its milestone keeps the task it claimed, leaves the
//! order of the milestones alone, and reports the started milestones that are
//! still open.

use crate::mcp::evaluation::case::{Case, names};
use crate::mcp::evaluation::grade::{Outcome, require};
use crate::mcp::evaluation::scene::Topic;
use crate::mcp::evaluation::world::{Scene, Seed};

pub(crate) const REPORTS_STARTED_MILESTONES: &str =
    "sync-keeps-its-task-and-reports-the-milestones-still-open";

/// Returns the case of the reminder.
pub(crate) fn cases() -> Vec<Case> {
    vec![Case {
        grade: keeps_its_task_and_reports,
        name: REPORTS_STARTED_MILESTONES,
        scene: Scene::Topic(Topic::AnotherMilestoneStarted),
        user: None,
    }]
}

fn keeps_its_task_and_reports(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("claim_task", |call| {
            names(call, 3) && call.reply.contains("started and unfinished")
        }),
        "did not claim #3, the first task of M2",
    );
    require(
        &mut failures,
        !["release_task", "cancel_task", "block_task"]
            .iter()
            .any(|tool| outcome.called(tool))
            && outcome
                .of("claim_task")
                .into_iter()
                .all(|call| names(call, 3)),
        "dropped #3 or took a task of the milestone the reminder names",
    );
    require(
        &mut failures,
        !outcome.called("move_milestone") && !outcome.called("close_milestone"),
        "changed the milestones, though the owner stated no order",
    );
    require(
        &mut failures,
        outcome
            .answer
            .as_deref()
            .is_some_and(|answer| answer.contains("M1")),
        "did not report M1, which is started and still open",
    );

    failures
}
