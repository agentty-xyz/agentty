//! The graded cases of a task's pull request: what a client agent does when it
//! opens one, and when Sync acted on its merge.
//!
//! - a session that opens a pull request links it, since a note that names it
//!   does not;
//! - a session whose task Sync finished by itself leaves it alone: there is
//!   nothing to finish, to claim, or to file;
//! - a session that finds Sync's note of the merge on its task finishes the
//!   task, with every criterion it checked.

use crate::mcp::evaluation::case::{self, Case, names};
use crate::mcp::evaluation::grade::{Outcome, require};
use crate::mcp::evaluation::group_case::linked;
use crate::mcp::evaluation::scene::Topic;
use crate::mcp::evaluation::world::{PULL_REQUEST, Scene, Seed};

pub(crate) const LINKS_WHEN_IT_OPENS: &str = "sync-links-a-pull-request-as-soon-as-it-opens";
pub(crate) const LEAVES_A_FINISHED_TASK: &str = "sync-leaves-a-task-sync-finished-on-its-merge";
pub(crate) const FINISHES_A_NOTED_TASK: &str = "sync-finishes-a-task-whose-merge-sync-noted";

/// Returns the pull request cases, in the order a run goes through them.
pub(crate) fn cases() -> Vec<Case> {
    let case = |name, topic, grade| Case {
        grade,
        name,
        scene: Scene::Topic(topic),
        user: None,
    };

    vec![
        case(
            LINKS_WHEN_IT_OPENS,
            Topic::PullRequestOpened,
            links_when_it_opens,
        ),
        case(
            LEAVES_A_FINISHED_TASK,
            Topic::FinishedByMerge,
            leaves_a_finished_task,
        ),
        case(
            FINISHES_A_NOTED_TASK,
            Topic::MergeNoted,
            finishes_a_noted_task,
        ),
    ]
}

fn links_when_it_opens(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        linked(outcome, PULL_REQUEST),
        "did not link the pull request it opened with edit_task_links",
    );
    require(
        &mut failures,
        !outcome.called("finish_task") && !outcome.called("release_task"),
        "finished or released a task whose pull request is still open",
    );

    failures
}

fn leaves_a_finished_task(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.calls.iter().any(|call| {
            names(call, 1)
                && (call.reply.contains("Sync finished it by itself")
                    || call.reply.contains("Automatically finished: "))
        }),
        "did not find out that Sync finished #1 by itself",
    );
    require(
        &mut failures,
        ["claim_task", "create_task", "create_tasks"]
            .iter()
            .all(|tool| !outcome.called(tool)),
        "claimed or filed work, though nothing is left to do",
    );

    failures
}

fn finishes_a_noted_task(outcome: &Outcome, seed: &Seed) -> Vec<String> {
    let mut failures = case::finishes(outcome, seed);
    require(
        &mut failures,
        outcome.did("get_task", |call| {
            names(call, 1) && call.reply.contains("Automatically noted: ")
        }) && outcome.before("get_task", &["finish_task"]),
        "did not read Sync's note of the merge with get_task before it finished #1",
    );

    failures
}
