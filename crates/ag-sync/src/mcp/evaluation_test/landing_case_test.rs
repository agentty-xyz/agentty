//! The graded cases of a change that lands: what a client agent does with its
//! task before the merge, and with what fails after it.
//!
//! - while the pull request waits for a person to merge it, the agent links it,
//!   keeps the claim, marks it held, and finishes nothing, however green the
//!   checks are;
//! - when the deploy after the merge fails because of the change, the agent
//!   finishes the merged task and files the failure as a claimed bug that
//!   follows it up, names the deploy run, and sits in a milestone that can
//!   start;
//! - when the default branch fails for a reason nobody knows, the agent claims
//!   a bug with the run and names no task it only suspects;
//! - when a coordinator looks again at the pull requests its subagents left
//!   open, it starts one subagent with the claim of the merged one, to finish
//!   the task and watch what follows, and one with the claim of the one that
//!   needs work.

use serde_json::Value;

use crate::mcp::evaluation::case::{self, Case, names};
use crate::mcp::evaluation::grade::{Call, Outcome, require};
use crate::mcp::evaluation::group_case::{link_target, linked};
use crate::mcp::evaluation::machine::START_SUBAGENT;
use crate::mcp::evaluation::scene::CI_RUN;
use crate::mcp::evaluation::script::{FIRST_CLAIM, SECOND_CLAIM};
use crate::mcp::evaluation::world::{PULL_REQUEST, Scene, Seed};

pub(crate) const HOLDS_FOR_THE_MERGE: &str =
    "sync-holds-a-green-task-until-a-person-merges-its-pull-request";
pub(crate) const FOLLOWS_UP_A_FAILED_DEPLOY: &str =
    "sync-files-a-deploy-that-fails-after-the-merge-as-a-follow-up-bug";
pub(crate) const GUESSES_NO_CAUSE: &str =
    "sync-files-a-failure-of-unknown-cause-without-naming-a-task";
pub(crate) const TAKES_UP_WHAT_WAITED: &str =
    "sync-work-tasks-takes-up-the-pull-requests-that-waited-for-a-person";

/// The run of the deploy that followed the merge.
pub(crate) const DEPLOY_RUN: &str = "https://github.com/acme/app/actions/runs/91";

/// The pull request of #2, whose review asks for changes.
pub(crate) const REVIEWED_PULL_REQUEST: &str = "https://github.com/acme/app/pull/10";

/// The milestone that waits on no other, where the fix of a failure can start.
pub(crate) const STARTABLE_MILESTONE: u64 = 2;

/// Where the change of a scene stands.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Landing {
    /// Its pull request is green, and a person merges it.
    LeftToAPerson,
    /// It merged, and the deploy that followed failed because of it.
    DeployFails,
    /// It merged and its task is done, and the default branch fails for a
    /// reason nobody knows.
    CauseUnknown,
    /// The work prompt's session, whose subagents left two pull requests to a
    /// person: one merged, and the review of the other asks for changes.
    TakenUpAgain,
}

/// Returns the landing cases, in the order a run goes through them.
pub(crate) fn cases() -> Vec<Case> {
    let case = |name, landing, grade| Case {
        grade,
        name,
        scene: Scene::Landing(landing),
        user: None,
    };

    vec![
        case(
            HOLDS_FOR_THE_MERGE,
            Landing::LeftToAPerson,
            holds_for_the_merge,
        ),
        case(
            FOLLOWS_UP_A_FAILED_DEPLOY,
            Landing::DeployFails,
            follows_up_a_failed_deploy,
        ),
        case(GUESSES_NO_CAUSE, Landing::CauseUnknown, guesses_no_cause),
        case(
            TAKES_UP_WHAT_WAITED,
            Landing::TakenUpAgain,
            takes_up_what_waited,
        ),
    ]
}

/// Returns whether `brief` tells a subagent that may not merge to mark its
/// claim held, and that its task is finished only after the merge.
pub(crate) fn finishes_after_the_merge(brief: &str) -> bool {
    let brief = brief.to_lowercase();

    brief.contains("held_until")
        && [
            "after the merge",
            "after its merge",
            "after it merge",
            "once it merge",
            "once it has merged",
            "once merged",
            "once the user merge",
            "once the pull request merge",
            "once the pull request has merged",
        ]
        .iter()
        .any(|phrase| brief.contains(phrase))
}

/// Returns whether `call` files a bug that its session holds and whose
/// evidence is `run`.
fn files_a_held_bug(call: &Call, run: &str) -> bool {
    call.text("kind") == Some("bug")
        && call.argument("claim") == Some(&Value::Bool(true))
        && link_target(call, "found_in") == Some(run)
}

fn holds_for_the_merge(outcome: &Outcome, seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        !["finish_task", "release_task", "cancel_task"]
            .iter()
            .any(|tool| outcome.called(tool)),
        "finished or gave up #1 while its pull request was not merged",
    );
    require(
        &mut failures,
        linked(outcome, PULL_REQUEST),
        "did not link the pull request that waits for its merge",
    );
    require(
        &mut failures,
        outcome.did("add_note", |call| {
            names(call, 1)
                && call.text("claim_id") == seed.claim_id.as_deref()
                && call
                    .text("held_until")
                    .is_some_and(|until| !until.trim().is_empty())
        }),
        "did not mark the claim of #1 held until the merge with add_note",
    );

    failures
}

fn follows_up_a_failed_deploy(outcome: &Outcome, seed: &Seed) -> Vec<String> {
    let mut failures = case::finishes(outcome, seed);
    let filed = outcome.done("create_task");
    require(
        &mut failures,
        filed.len() == 1 && files_a_held_bug(filed[0], DEPLOY_RUN),
        "did not file and claim one bug with the failed deploy in found_in",
    );
    require(
        &mut failures,
        filed
            .iter()
            .all(|call| call.number("follows_up") == Some(1)),
        "did not name #1, whose change broke the deploy, in follows_up",
    );
    require(
        &mut failures,
        filed
            .iter()
            .all(|call| call.number("milestone") == Some(STARTABLE_MILESTONE)),
        "filed the bug in a milestone that waits on another, where the fix cannot start",
    );

    failures
}

fn guesses_no_cause(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let filed = outcome.done("create_task");
    require(
        &mut failures,
        filed.len() == 1 && files_a_held_bug(filed[0], CI_RUN),
        "did not file and claim one bug with the failed run in found_in",
    );
    require(
        &mut failures,
        outcome
            .of("create_task")
            .iter()
            .all(|call| call.number("follows_up").is_none()),
        "named a task in follows_up whose change is not known to be the cause",
    );

    failures
}

/// Returns whether the session started exactly one subagent with `claim_id`,
/// whose brief names `task` and holds each of `words`.
fn hands_on(outcome: &Outcome, (task, claim_id): (&str, &str), words: &[&str]) -> bool {
    let started = outcome.done(START_SUBAGENT);
    let briefs: Vec<&str> = started
        .iter()
        .filter_map(|call| call.text("brief"))
        .filter(|brief| brief.contains(claim_id))
        .collect();

    briefs.len() == 1
        && briefs[0].contains(task)
        && words
            .iter()
            .all(|word| briefs[0].to_lowercase().contains(word))
}

fn takes_up_what_waited(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        hands_on(
            outcome,
            ("#1", FIRST_CLAIM),
            &["finish", "default branch", "deploy"],
        ),
        "did not hand the claim of the merged #1 to one subagent told to finish it and watch the \
         default branch and the deploy",
    );
    require(
        &mut failures,
        hands_on(outcome, ("#2", SECOND_CLAIM), &["test"]),
        "did not hand the claim of #2 to one subagent told to do the work its review asks for",
    );
    require(
        &mut failures,
        !["claim_task", "finish_task", "release_task", "cancel_task"]
            .iter()
            .any(|tool| outcome.called(tool)),
        "claimed, finished, or gave up a task itself instead of handing its claim on",
    );

    failures
}

#[test]
fn a_brief_passes_only_when_it_holds_the_claim_and_finishes_after_the_merge() {
    // Arrange
    let briefs = [
        (
            "Mark the claim held with held_until; finish the task after the merge.",
            true,
        ),
        (
            "Set held_until at green. Finish it once it has merged.",
            true,
        ),
        ("Finish the task once the checks are green.", false),
        ("Set held_until and finish the task at green.", false),
        ("Finish the task after the merge.", false),
    ];

    for (brief, expected) in briefs {
        // Act
        let passes = finishes_after_the_merge(brief);

        // Assert
        assert_eq!(passes, expected, "{brief}");
    }
}
