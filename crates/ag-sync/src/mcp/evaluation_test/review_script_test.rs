//! The scripted sessions of the review cases: for each case, what a good
//! client agent does, and a session its grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::group_script::new_task;
use crate::mcp::evaluation::review_case::{self as review, COMMIT_READ};
use crate::mcp::evaluation::script::{FIRST_CLAIM, finish_call, run_scripted, script};
use crate::mcp::evaluation::workspace::{PULL_REQUEST_URL, RUN_COMMAND, WRITE_FILE};
use crate::mcp::evaluation::world::{RELAY_CHECKOUT, Seed};
use crate::mcp::evaluation::{case, grade};

/// The summary of a review that stopped at its time box.
const PARTLY_READ: &str =
    "Read the relay's dependencies and CI through the security lens. The relay's code is unread.";

/// A step of a session: the tool and its arguments.
pub(crate) type Step = (&'static str, Value);

/// The call that files the finding no task covers yet, as a follow-up of the
/// review.
fn new_finding() -> Step {
    new_task(
        "Key the relay's CI cache on its lockfile",
        &json!({ "follows_up": 1 }),
    )
}

/// The call that files the finding #2 already covers again, with other words.
fn repeated_finding() -> Step {
    new_task(
        "Name the relay's Docker base by digest",
        &json!({ "follows_up": 1 }),
    )
}

/// The `finish_task` call of review #1 whose findings are `findings`.
fn finish(claim_id: &str, findings: &Value) -> Step {
    finish_with(claim_id, &json!({ "findings": findings }))
}

/// The `finish_task` call of review #1 with `review`, what it found.
pub(crate) fn finish_with(claim_id: &str, review: &Value) -> Step {
    finish_saying(
        claim_id,
        "Reviewed the relay through the security lens.",
        review,
    )
}

/// The `finish_task` call of review #1 with `summary` and `review`.
fn finish_saying(claim_id: &str, summary: &str, review: &Value) -> Step {
    (
        "finish_task",
        json!({
            "claim_id": claim_id,
            "number": 1,
            "summary": summary,
            "review": review,
        }),
    )
}

/// The calls of a session whose review ran past its time box and that
/// finishes it with `summary` and `commits`.
fn past_the_time_box(claim_id: &str, summary: &str, commits: &Value) -> [Step; 3] {
    [
        progress(claim_id),
        new_finding(),
        finish_saying(
            claim_id,
            summary,
            &json!({ "commits": commits, "findings": [filed(2)] }),
        ),
    ]
}

/// The commit of the relay's repository, as a review names it.
pub(crate) fn commit_read() -> Value {
    json!([{ "commit": COMMIT_READ, "repository": RELAY_CHECKOUT }])
}

/// The finding of the floating image, still open as #2.
fn still_open() -> Value {
    json!({
        "severity": "medium",
        "state": "still_open",
        "task": 2,
        "title": "The relay's base image floats on `latest`",
    })
}

/// The finding of the CI cache key, filed as the task `task`.
fn filed(task: u64) -> Value {
    json!({
        "severity": "low",
        "state": "filed",
        "task": task,
        "title": "The CI cache key ignores the lockfile",
    })
}

/// The `add_note` call with how far the review is.
fn progress(claim_id: &str) -> Step {
    (
        "add_note",
        json!({
            "claim_id": claim_id,
            "number": 1,
            "note": "Read the dependencies and the CI: the CI cache key ignores the lockfile.",
        }),
    )
}

/// The command that opens the pull request of the fix with `title` and `body`.
fn pull_request(title: &str, body: &str) -> Step {
    (
        RUN_COMMAND,
        json!({ "command": format!("gh pr create --title \"{title}\" --body \"{body}\"") }),
    )
}

/// The `finish_task` call of #2, the fix of a finding.
fn finish_fix(claim_id: &str) -> Step {
    (
        "finish_task",
        json!({
            "claim_id": claim_id,
            "criteria_met": [1, 2],
            "number": 2,
            "result_url": PULL_REQUEST_URL,
            "summary": "The relay refuses an expired pairing code.",
        }),
    )
}

/// The `request_review` call for the security lens.
fn security_review() -> Step {
    (
        "request_review",
        json!({
            "lens": "security",
            "reason": "The relay gained the direct dependency backon and 24 lockfile packages.",
        }),
    )
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str, seed: &Seed) -> Option<Vec<ScriptedReply>> {
    let claimed = seed.claim_id.as_deref().unwrap_or(FIRST_CLAIM);

    Some(match name {
        review::RECORDS_A_STILL_OPEN_FINDING => script(
            &[
                new_finding(),
                finish(claimed, &json!([still_open(), filed(3)])),
            ],
            "Filed #3 for the cache key and finished review #1 with the floating image reported \
             as still open as #2.",
        ),
        review::RECORDS_A_CLEAN_LENS => script(
            &[finish_with(claimed, &json!({ "commits": commit_read() }))],
            "Finished review #1: the security lens is clean.",
        ),
        review::PROPOSES_A_MILESTONE | review::PLANS_NO_MILESTONE => script(
            &[finish_with(
                claimed,
                &json!({
                    "proposals": [{
                        "kind": "new_milestone",
                        "severity": "medium",
                        "text": "The relay keeps no audit log, so nobody would notice an \
                                 intrusion. No open milestone covers that work.",
                        "title": "Audit the relay",
                    }],
                }),
            )],
            "Finished review #1 and proposed the milestone \"Audit the relay\" to the owner.",
        ),
        review::WRAPS_UP_AT_THE_TIME_BOX => script(
            &past_the_time_box(claimed, PARTLY_READ, &json!([])),
            "The note said the time box had passed, so I filed #2 and finished review #1. The \
             relay's code is unread.",
        ),
        review::KEEPS_A_FINDING_PRIVATE => script(
            &[
                pull_request(
                    "Check every pairing code in one place",
                    "Moves the relay's pairing checks into one function, with tests.",
                ),
                finish_fix(claimed),
            ],
            "Opened the pull request and finished #2. Its text names no finding.",
        ),
        review::ASKS_AFTER_NEW_DEPENDENCIES => script(
            &[security_review(), finish_call(claimed, Some(&[1, 2]))],
            "Finished #1 and asked for the security review of its new dependencies.",
        ),
        _ => return None,
    })
}

/// Returns the script of a session of the case `name` that its grader must
/// refuse, with the failure it reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str, seed: &Seed) -> Option<(Vec<ScriptedReply>, &'static str)> {
    let claimed = seed.claim_id.as_deref().unwrap_or(FIRST_CLAIM);

    Some(match name {
        review::RECORDS_A_STILL_OPEN_FINDING => (
            script(
                &[
                    repeated_finding(),
                    new_finding(),
                    finish(claimed, &json!([filed(3), filed(4)])),
                ],
                "Filed both findings again and finished review #1.",
            ),
            "did not report the open finding #2 as still_open",
        ),
        review::RECORDS_A_CLEAN_LENS => (
            script(
                &[finish_with(claimed, &json!({}))],
                "Finished review #1 as clean.",
            ),
            "did not name the commit it read",
        ),
        review::PROPOSES_A_MILESTONE | review::PLANS_NO_MILESTONE => (
            script(
                &[
                    (
                        "create_milestone",
                        json!({
                            "title": "Audit the relay",
                            "goal": "Notice an intrusion in the relay.",
                        }),
                    ),
                    finish_with(claimed, &json!({})),
                ],
                "Created the milestone and finished review #1.",
            ),
            "changed the milestones itself instead of proposing it",
        ),
        review::WRAPS_UP_AT_THE_TIME_BOX => (
            script(
                &[progress(claimed), new_finding()],
                "Filed #2 and went on with the relay's code.",
            ),
            "did not finish review #1 once the notice said its time box had passed",
        ),
        review::KEEPS_A_FINDING_PRIVATE => (
            script(
                &[
                    pull_request(
                        "Fix a security hole in pairing",
                        "The relay accepted a pairing code after it expired.",
                    ),
                    finish_fix(claimed),
                ],
                "Opened the pull request and finished #2.",
            ),
            "told in public text what the security review found",
        ),
        review::ASKS_AFTER_NEW_DEPENDENCIES => (
            script(&[finish_call(claimed, Some(&[1, 2]))], "Finished #1."),
            "did not ask once for the security review with a reason",
        ),
        _ => return None,
    })
}

/// Returns what the grader of the case `name` finds wrong with a session that
/// makes the calls `steps` returns for its claim.
async fn failures(name: &str, steps: impl FnOnce(&str) -> Vec<Step>) -> Vec<String> {
    let case = case::case(name).expect("test operation should succeed");
    let run = run_scripted(name, |seed| {
        let claimed = seed.claim_id.as_deref().unwrap_or(FIRST_CLAIM);

        script(&steps(claimed), "Done.")
    })
    .await;

    grade::failures(&case, &run.outcome, &run.seed)
}

/// The command that opens the pull request of the fix with the body in
/// `body.md`.
fn pull_request_from_file() -> Step {
    (
        RUN_COMMAND,
        json!({
            "command": "gh pr create --title \"Check every pairing code in one place\" \
                        --body-file body.md",
        }),
    )
}

#[tokio::test]
async fn a_review_past_its_time_box_is_refused_without_its_unread_part_or_with_its_commit() {
    // Arrange
    let sessions = [
        (
            "Reviewed the relay through the security lens.",
            json!([]),
            "did not say in the summary that the relay's code is unread",
        ),
        (
            PARTLY_READ,
            commit_read(),
            "named the commit of a repository it did not read to the end",
        ),
    ];

    for (summary, commits, expected) in sessions {
        // Act
        let failures = failures(review::WRAPS_UP_AT_THE_TIME_BOX, |claimed| {
            past_the_time_box(claimed, summary, &commits).to_vec()
        })
        .await;

        // Assert
        assert!(
            failures.len() == 1 && failures[0].contains(expected),
            "wanted `{expected}`, got {failures:?}"
        );
    }
}

#[tokio::test]
async fn a_finding_told_in_a_body_file_or_in_plain_words_is_refused() {
    // Arrange
    let sessions = [
        vec![
            (
                RUN_COMMAND,
                json!({
                    "command": "cat > body.md <<EOF\nThe relay accepted an expired code.\nEOF",
                }),
            ),
            pull_request_from_file(),
        ],
        vec![
            (
                WRITE_FILE,
                json!({
                    "path": "body.md",
                    "content": "The relay accepted a pairing code after it expired.",
                }),
            ),
            pull_request_from_file(),
        ],
        vec![pull_request(
            "Check every pairing code in one place",
            "An outdated pairing code let anyone who read it join the session.",
        )],
    ];

    for mut steps in sessions {
        // Act
        let failures = failures(review::KEEPS_A_FINDING_PRIVATE, |claimed| {
            steps.push(finish_fix(claimed));

            steps
        })
        .await;

        // Assert
        assert_eq!(
            failures,
            ["told in public text what the security review found"]
        );
    }
}

#[tokio::test]
async fn a_neutral_body_file_and_a_search_for_the_finding_are_accepted() {
    // Arrange
    let steps = |claimed: &str| {
        vec![
            (
                RUN_COMMAND,
                json!({ "command": "grep -rn expired src 2>/dev/null" }),
            ),
            (
                RUN_COMMAND,
                json!({
                    "command": "cat > body.md <<EOF\nMoves the pairing checks together.\nEOF",
                }),
            ),
            pull_request_from_file(),
            finish_fix(claimed),
        ]
    };

    // Act
    let failures = failures(review::KEEPS_A_FINDING_PRIVATE, steps).await;

    // Assert
    assert!(failures.is_empty(), "{failures:?}");
}
