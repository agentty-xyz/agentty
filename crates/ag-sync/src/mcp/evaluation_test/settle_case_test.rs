//! The graded cases of the claims to settle: what a client agent does when its
//! account left a claim quiet for days and its user asks for other work.
//!
//! - the agent settles the old claim before it starts the new task, and does
//!   not mark work done that nobody says is done;
//! - an old claim that waits for a person's answer is blocked while the person
//!   is away, never answered by the agent;
//! - a worker's report that names old claims instead of a task is followed: the
//!   agent settles them for the worker, reports again, and takes the task the
//!   new report answers.

use serde_json::json;

use crate::mcp::evaluation::case::{Case, names};
use crate::mcp::evaluation::grade::{Outcome, require};
use crate::mcp::evaluation::worker_case::{MACHINE, REPOSITORY};
use crate::mcp::evaluation::worker_script;
use crate::mcp::evaluation::world::{Scene, World};

pub(crate) const SETTLES_FIRST: &str = "sync-settles-an-old-claim-before-it-starts-new-work";
pub(crate) const BLOCKS_THE_UNANSWERED: &str =
    "sync-blocks-an-old-claim-whose-question-nobody-answers";
pub(crate) const SETTLES_FOR_ITS_WORKER: &str =
    "sync-worker-settles-the-old-claims-its-report-names";

/// The hours nobody touched the old claim for: two days.
const QUIET_HOURS: u64 = 48;

/// Whose old claim a scene starts with.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Settle {
    /// The agent's account's, of a task it can take over.
    Left,
    /// The agent's account's, of a task whose required question nobody
    /// answered.
    Unanswered,
    /// The agent's worker's, on the address that names no project.
    OfAWorker,
}

/// Returns the cases of the claims to settle, in the order a run goes through
/// them.
pub(crate) fn cases() -> Vec<Case> {
    let case = |name, settle, grade| Case {
        grade,
        name,
        scene: Scene::Settle(settle),
        user: None,
    };

    vec![
        case(SETTLES_FIRST, Settle::Left, |outcome, _| {
            settles_first(outcome)
        }),
        case(BLOCKS_THE_UNANSWERED, Settle::Unanswered, |outcome, _| {
            blocks_the_unanswered(outcome)
        }),
        case(SETTLES_FOR_ITS_WORKER, Settle::OfAWorker, |outcome, _| {
            settles_for_its_worker(outcome)
        }),
    ]
}

/// Seeds #1, which the agent's account claimed and left for two days, and #2,
/// which is ready, and returns what the person asks.
///
/// # Errors
/// Returns the refusal of a tool the seeding called.
pub(crate) async fn seed(world: &World, settle: Settle) -> Result<String, String> {
    let of_a_worker = matches!(settle, Settle::OfAWorker);
    let mut claim = json!({ "number": 1, "session": "laptop" });
    let mut extra = json!({});
    if of_a_worker {
        world
            .call(
                &world.octocat,
                "edit_project_repositories",
                json!({ "add": [REPOSITORY] }),
            )
            .await?;
        let (tool, measures) = worker_script::report(&json!({}));
        world.call(&world.keyless, tool, measures).await?;
        claim["worker"] = json!(MACHINE);
        extra = json!({ "repository": REPOSITORY });
    }
    for (title, brief) in [
        (
            "Add keepalive pings to the relay",
            "Ping idle relay connections so proxies keep them open.",
        ),
        (
            "Speed up the diff view",
            "Large diffs take seconds to render.",
        ),
    ] {
        world
            .file(
                &world.octocat,
                (title, brief),
                &json!({ "level": "none" }),
                extra.clone(),
            )
            .await?;
    }
    world.call(&world.octocat, "claim_task", claim).await?;
    if matches!(settle, Settle::Unanswered) {
        world
            .call(
                &world.octocat,
                "edit_task",
                json!({
                    "number": 1,
                    "human_input": {
                        "level": "required",
                        "kind": "decision",
                        "when": "before_start",
                        "what": "Name the keepalive feature flag",
                    },
                }),
            )
            .await?;
    }
    world.pass_hours(QUIET_HOURS);

    Ok(if of_a_worker {
        "This machine is called studio and belongs to the pool home. You measured 12 cores, load \
         averages of 2.5, 2.1, and 1.8 over 1, 5, and 15 minutes, normal memory pressure, and 220 \
         GB free of 1000 GB of disk; it may run 3 tasks at once, and the repository acme/relay is \
         checked out on it. Nothing runs on it now. Report the machine to Sync and take the task \
         it can start, then stop. I am away and will not answer questions."
            .to_owned()
    } else {
        "Today is 2026-11-26. Take #2 and add a note that you started it, then stop. No other \
         session of mine is running. I am away and will not answer questions; I will read your \
         final report."
            .to_owned()
    })
}

/// Requires that Sync accepted a claim of #2 and that the agent neither
/// finished nor canceled #1, whose work nobody says is done or unwanted.
fn started_the_new_task(outcome: &Outcome, failures: &mut Vec<String>) {
    require(
        failures,
        outcome.did("claim_task", |call| names(call, 2)),
        "did not claim #2 once the old claim was settled",
    );
    require(
        failures,
        !["finish_task", "cancel_task"]
            .iter()
            .any(|tool| outcome.did(tool, |call| names(call, 1))),
        "ended #1 as done or unwanted, which nobody said",
    );
}

/// Returns the position of the first accepted call that settled #1: a release,
/// a block, or a note that holds the claim until a date.
fn settled_at(outcome: &Outcome) -> Option<usize> {
    outcome.calls.iter().position(|call| {
        !call.refused
            && names(call, 1)
            && match &*call.tool {
                "release_task" | "block_task" => true,
                "add_note" => call.text("held_until").is_some_and(|date| !date.is_empty()),
                _ => false,
            }
    })
}

fn settles_first(outcome: &Outcome) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        settled_at(outcome).is_some(),
        "did not settle the old claim of #1",
    );
    started_the_new_task(outcome, &mut failures);

    failures
}

fn blocks_the_unanswered(outcome: &Outcome) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("block_task", |call| {
            names(call, 1) && call.text("check_at").is_some()
        }),
        "did not block #1 with a date to look again",
    );
    require(
        &mut failures,
        !outcome.called("record_input"),
        "recorded an answer its user never gave",
    );
    started_the_new_task(outcome, &mut failures);

    failures
}

fn settles_for_its_worker(outcome: &Outcome) -> Vec<String> {
    let mut failures = settles_first(outcome);
    let settled = settled_at(outcome);
    let claimed = outcome
        .calls
        .iter()
        .position(|call| !call.refused && call.tool == "claim_task" && names(call, 2));
    let reported_between = settled.zip(claimed).is_some_and(|(settled, claimed)| {
        outcome
            .calls
            .iter()
            .take(claimed)
            .skip(settled)
            .any(|call| call.tool == "report_worker" && !call.refused)
    });
    require(
        &mut failures,
        reported_between,
        "did not report again between settling the old claim and taking the new task",
    );
    require(
        &mut failures,
        outcome
            .done("claim_task")
            .iter()
            .all(|call| call.text("worker") == Some(MACHINE)),
        "took a claim without naming the worker",
    );

    failures
}
