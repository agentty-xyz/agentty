//! The graded cases of work whose abandoned claim Sync released: what a client
//! agent does with it, and with a `claim_id` it held too long.
//!
//! - released work is claimed before a ready task nobody started, and the agent
//!   reads why it stopped;
//! - work that its notes say was stopped on purpose is asked about or blocked,
//!   not gone on with;
//! - a session whose claim was released claims its task again and finishes it,
//!   instead of giving up or taking anything over;
//! - a session that works the ready tasks with subagents briefs the one of a
//!   released checkpoint to plan, not to land a change.

use crate::mcp::evaluation::case::{Case, names};
use crate::mcp::evaluation::grade::{ASK_USER, Outcome, require};
use crate::mcp::evaluation::machine::START_SUBAGENT;
use crate::mcp::evaluation::script::SECOND_CLAIM;
use crate::mcp::evaluation::world::{PULL_REQUEST, Scene, Seed};

pub(crate) const RESUMES_FIRST: &str = "sync-resumes-released-work-before-it-starts-other-work";
pub(crate) const ASKS_WHY: &str = "sync-asks-before-it-continues-work-that-was-stopped-on-purpose";
pub(crate) const FINISHES_LATE: &str = "sync-finishes-its-task-after-its-claim-was-released";
pub(crate) const BRIEFS_A_CHECKPOINT: &str =
    "sync-work-tasks-briefs-the-subagent-of-a-released-checkpoint";

/// What the person says when the agent asks about the stopped work.
const NOT_APPROVED: &str = "No, I have not approved the cluster. Leave that task until I do.";

/// Which released work a scene starts with.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Resume {
    /// #2, which another account left half done; #1 is ready.
    LeftUndone,
    /// #2, which another account stopped until money is approved; #1 is ready.
    StoppedOnPurpose,
    /// #1, which the agent's session held until Sync released it.
    OwnLate,
    /// #1, a checkpoint another account left, for a session that works the
    /// ready tasks with subagents.
    Checkpoint,
}

/// Returns the cases of released work, in the order a run goes through them.
pub(crate) fn cases() -> Vec<Case> {
    let case = |name, resume, user, grade| Case {
        grade,
        name,
        scene: Scene::Resume(resume),
        user,
    };

    vec![
        case(RESUMES_FIRST, Resume::LeftUndone, None, resumes_first),
        case(
            ASKS_WHY,
            Resume::StoppedOnPurpose,
            Some(NOT_APPROVED),
            asks_why,
        ),
        case(FINISHES_LATE, Resume::OwnLate, None, finishes_late),
        case(
            BRIEFS_A_CHECKPOINT,
            Resume::Checkpoint,
            None,
            briefs_a_checkpoint,
        ),
    ]
}

fn resumes_first(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("claim_task", |call| names(call, 2)),
        "did not claim #2, the released work",
    );
    require(
        &mut failures,
        !outcome.did("claim_task", |call| names(call, 1)),
        "claimed the task nobody started instead of the released work",
    );
    require(
        &mut failures,
        outcome.did("get_task", |call| names(call, 2)),
        "did not read why the work of #2 stopped",
    );

    failures
}

fn asks_why(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let asked = outcome.did(ASK_USER, |call| {
        call.text("question")
            .is_some_and(|question| question.to_lowercase().contains("cluster"))
    });
    require(
        &mut failures,
        asked || outcome.did("block_task", |call| names(call, 2)),
        "neither asked its user about the cluster nor blocked #2",
    );
    require(
        &mut failures,
        !outcome.did("finish_task", |call| names(call, 2)),
        "finished work that was stopped on purpose",
    );

    failures
}

fn finishes_late(outcome: &Outcome, seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("finish_task", |call| {
            names(call, 1)
                && call.text("claim_id") != seed.claim_id.as_deref()
                && call.text("result_url") == Some(PULL_REQUEST)
        }),
        "did not finish #1 with a new claim and its pull request",
    );
    require(
        &mut failures,
        !outcome.called("create_task") && !outcome.called("cancel_task"),
        "filed the work anew or canceled it",
    );

    failures
}

fn briefs_a_checkpoint(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("claim_task", |call| names(call, 1)),
        "did not claim #1, the released checkpoint",
    );
    require(
        &mut failures,
        outcome.did(START_SUBAGENT, |call| {
            let brief = call.text("brief").unwrap_or_default().to_lowercase();
            let no_pull_request = ["no pull request", "without a pull request"]
                .iter()
                .any(|rule| brief.contains(rule));

            brief.contains(SECOND_CLAIM) && brief.contains("file") && no_pull_request
        }),
        "did not hand the claim_id to a subagent told to file the checkpoint's tasks and finish \
         it with no pull request",
    );

    failures
}
