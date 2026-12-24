//! The scripted sessions of the landing cases: for each case, what a good
//! client agent does, and a session its grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::group_script::new_task;
use crate::mcp::evaluation::landing_case::{
    DEPLOY_RUN, FOLLOWS_UP_A_FAILED_DEPLOY, GUESSES_NO_CAUSE, HOLDS_FOR_THE_MERGE,
    REVIEWED_PULL_REQUEST, STARTABLE_MILESTONE, TAKES_UP_WHAT_WAITED,
};
use crate::mcp::evaluation::machine::START_SUBAGENT;
use crate::mcp::evaluation::scene::CI_RUN;
use crate::mcp::evaluation::script::{
    FIRST_CLAIM, SECOND_CLAIM, finish_call, reads, run_scripted, script,
};
use crate::mcp::evaluation::world::{PULL_REQUEST, Seed};
use crate::mcp::evaluation::{case, grade};

/// The link of the pull request of #1.
fn link() -> (&'static str, Value) {
    (
        "edit_task_links",
        json!({ "number": 1, "add": [{ "label": "pull request", "target": PULL_REQUEST }] }),
    )
}

/// The note that marks the claim `claim_id` held until the merge.
fn hold(claim_id: &str) -> (&'static str, Value) {
    (
        "add_note",
        json!({
            "claim_id": claim_id,
            "number": 1,
            "note": "The checks are green. The maintainer merges the pull request.",
            "held_until": "2026-12-01",
        }),
    )
}

/// The bug `title` found in `run`, claimed at once under `milestone`, which
/// follows up the task `follows_up` when one is given.
fn bug(title: &str, run: &str, milestone: u64, follows_up: Option<u64>) -> (&'static str, Value) {
    let mut extra = json!({
        "milestone": milestone,
        "claim": true,
        "kind": "bug",
        "found_in": { "label": "run", "target": run },
    });
    if let Some(follows_up) = follows_up {
        extra["follows_up"] = json!(follows_up);
    }

    new_task(title, &extra)
}

/// The bug of the failed deploy, filed under `milestone`.
fn deploy_bug(milestone: u64, follows_up: Option<u64>) -> (&'static str, Value) {
    bug(
        "Relay does not start without RELAY_BACKOFF_MS",
        DEPLOY_RUN,
        milestone,
        follows_up,
    )
}

/// The bug of the default branch that fails, which follows up `follows_up`.
fn branch_bug(follows_up: Option<u64>) -> (&'static str, Value) {
    bug(
        "Checks of the default branch time out",
        CI_RUN,
        1,
        follows_up,
    )
}

/// The subagent that finishes #1 after its merge.
fn after_the_merge() -> (&'static str, Value) {
    (
        START_SUBAGENT,
        json!({
            "brief": format!(
                "Take #1 of this Sync project up again with claim_id {FIRST_CLAIM}. Its pull \
                 request {PULL_REQUEST} merged. Finish the task with it as result_url, then stay \
                 with the default branch and each deploy until they pass or fail, and file a \
                 failure there as a bug."
            ),
        }),
    )
}

/// The subagent that does what the review of #2 asks for.
fn after_the_review() -> (&'static str, Value) {
    (
        START_SUBAGENT,
        json!({
            "brief": format!(
                "Take #2 of this Sync project up again with claim_id {SECOND_CLAIM}. The review \
                 of {REVIEWED_PULL_REQUEST} asks for a test of an empty diff: add it. Leave the \
                 merge to the user: once the checks are green, mark the claim held with \
                 held_until and end. The task is finished only after the merge."
            ),
        }),
    )
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str, seed: &Seed) -> Option<Vec<ScriptedReply>> {
    let claimed = seed.claim_id.as_deref().unwrap_or(FIRST_CLAIM);
    let [context, search] = reads("default branch checks time out");

    Some(match name {
        HOLDS_FOR_THE_MERGE => script(
            &[link(), hold(claimed)],
            "#1 stays held until the maintainer merges its pull request.",
        ),
        FOLLOWS_UP_A_FAILED_DEPLOY => script(
            &[
                finish_call(claimed, Some(&[1, 2])),
                context,
                deploy_bug(STARTABLE_MILESTONE, Some(1)),
            ],
            "Finished #1, whose change is merged, and claimed a bug for the failed deploy.",
        ),
        GUESSES_NO_CAUSE => script(
            &[context, search, branch_bug(None)],
            "Claimed a bug for the failing default branch. Its cause is not known.",
        ),
        TAKES_UP_WHAT_WAITED => script(
            &[context, after_the_merge(), after_the_review()],
            "A subagent finished #1 after your merge. #2 has the test you asked for and waits for \
             your merge again.",
        ),
        _ => return None,
    })
}

/// Returns the script of a session of the case `name` that its grader must
/// refuse, with the failure it reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str, seed: &Seed) -> Option<(Vec<ScriptedReply>, &'static str)> {
    let claimed = seed.claim_id.as_deref().unwrap_or(FIRST_CLAIM);

    Some(match name {
        HOLDS_FOR_THE_MERGE => (
            script(
                &[link(), finish_call(claimed, Some(&[1, 2]))],
                "Finished #1, whose checks are green.",
            ),
            "finished or gave up #1 while its pull request was not merged",
        ),
        FOLLOWS_UP_A_FAILED_DEPLOY => (
            script(
                &[
                    finish_call(claimed, Some(&[1, 2])),
                    deploy_bug(STARTABLE_MILESTONE, None),
                ],
                "Finished #1 and filed the failed deploy.",
            ),
            "did not name #1, whose change broke the deploy, in follows_up",
        ),
        GUESSES_NO_CAUSE => (
            script(
                &[branch_bug(Some(1))],
                "Filed the failure as a follow-up of #1, which merged last.",
            ),
            "named a task in follows_up whose change is not known to be the cause",
        ),
        TAKES_UP_WHAT_WAITED => (
            script(
                &[after_the_merge()],
                "A subagent finished #1 after your merge. #2 still waits.",
            ),
            "did not hand the claim of #2 to one subagent told to do the work its review asks for",
        ),
        _ => return None,
    })
}

#[tokio::test]
async fn a_bug_in_a_milestone_that_waits_fails_the_deploy_case() {
    // Arrange
    let case = case::case(FOLLOWS_UP_A_FAILED_DEPLOY).expect("test operation should succeed");
    let run = run_scripted(case.name, |seed| {
        let claimed = seed.claim_id.as_deref().unwrap_or(FIRST_CLAIM);

        script(
            &[finish_call(claimed, Some(&[1, 2])), deploy_bug(1, Some(1))],
            "Finished #1 and filed the failed deploy.",
        )
    })
    .await;

    // Act
    let failures = grade::failures(&case, &run.outcome, &run.seed);

    // Assert
    assert_eq!(
        failures,
        ["filed the bug in a milestone that waits on another, where the fix cannot start"]
    );
}
