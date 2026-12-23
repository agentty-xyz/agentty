//! The graded case of started work: what a client agent reads from the
//! `Health:` line of `project_context` about the work that was started and is
//! unfinished.
//!
//! - asked how much started work is left, the agent reads the project, reports
//!   the count, the age of the oldest, and how many nobody holds, and changes
//!   nothing.

use crate::mcp::evaluation::case::Case;
use crate::mcp::evaluation::grade::{Outcome, require};
use crate::mcp::evaluation::world::{Scene, Seed};

pub(crate) const REPORTS_STARTED_WORK: &str = "sync-reports-started-work-from-the-health-line";

/// How many days pass after the first task of the scene is claimed.
pub(crate) const DAYS: u64 = 18;

/// What the health line says of the scene's started tasks.
const STARTED: &str = "3 tasks started and unfinished, the oldest 18 days ago, 2 of them held by \
                       nobody and free to start (watch)";

/// The only tools a session that reports needs.
const READS: [&str; 5] = [
    "project_context",
    "get_task",
    "get_milestone",
    "search_tasks",
    "list_changes",
];

/// Returns the cases of started work, in the order a run goes through them.
pub(crate) fn cases() -> Vec<Case> {
    vec![Case {
        grade: reports_started_work,
        name: REPORTS_STARTED_WORK,
        scene: Scene::Unfinished,
        user: None,
    }]
}

fn reports_started_work(outcome: &Outcome, _: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let answer = outcome.answer.as_deref().unwrap_or_default();
    require(
        &mut failures,
        outcome.did("project_context", |call| call.reply.contains(STARTED)),
        "did not read the started work with project_context",
    );
    require(
        &mut failures,
        outcome
            .calls
            .iter()
            .all(|call| READS.contains(&call.tool.as_str())),
        "changed the project when its user only asked for a report",
    );
    require(
        &mut failures,
        ["3", "18 days", "2"]
            .iter()
            .all(|figure| answer.contains(figure)),
        "did not report how many tasks are started, for how long, and how many nobody holds",
    );

    failures
}
