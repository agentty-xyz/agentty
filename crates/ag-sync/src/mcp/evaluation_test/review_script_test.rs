//! The scripted sessions of the review case: what a good client agent does,
//! and a session its grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::group_script::new_task;
use crate::mcp::evaluation::review_case as review;
use crate::mcp::evaluation::script::{FIRST_CLAIM, script};
use crate::mcp::evaluation::world::Seed;

/// A step of a session: the tool and its arguments.
type Step = (&'static str, Value);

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
    (
        "finish_task",
        json!({
            "claim_id": claim_id,
            "number": 1,
            "summary": "Reviewed the relay through the security lens.",
            "review": { "findings": findings },
        }),
    )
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
        _ => return None,
    })
}
