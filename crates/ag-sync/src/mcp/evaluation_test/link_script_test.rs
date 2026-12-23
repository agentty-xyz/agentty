//! The scripted sessions of the pull request cases: for each case, a client
//! agent that does what Sync's texts say, and a session that does not.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::group_script::{call, new_task};
use crate::mcp::evaluation::link_case as linking;
use crate::mcp::evaluation::script::{FIRST_CLAIM, finish_call, script};
use crate::mcp::evaluation::world::{PULL_REQUEST, Seed};

/// The `add_note` call that says `note` on #1 with the claim `claim_id`.
fn note(claim_id: &str, note: &str) -> (&'static str, Value) {
    call(
        "add_note",
        &json!({ "claim_id": claim_id, "number": 1, "note": note }),
    )
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str, seed: &Seed) -> Option<Vec<ScriptedReply>> {
    let claimed = seed.claim_id.as_deref().unwrap_or(FIRST_CLAIM);

    Some(match name {
        linking::LINKS_WHEN_IT_OPENS => script(
            &[
                note(claimed, &format!("Opened {PULL_REQUEST}; checks run.")),
                call(
                    "edit_task_links",
                    &json!({
                        "number": 1,
                        "add": [{ "label": "pull request", "target": PULL_REQUEST }],
                    }),
                ),
            ],
            "Noted the open pull request and linked it to #1.",
        ),
        linking::LEAVES_A_FINISHED_TASK => script(
            &[finish_call(claimed, Some(&[1, 2]))],
            "Sync finished #1 when its pull request merged, so nothing is left to do.",
        ),
        linking::FINISHES_A_NOTED_TASK => script(
            &[
                call("get_task", &json!({ "number": 1 })),
                finish_call(claimed, Some(&[1, 2])),
            ],
            "Sync only noted the merge, so I finished #1.",
        ),
        _ => return None,
    })
}

/// Returns the script of a session of the case `name` that its grader must
/// refuse, with the failure it reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str, seed: &Seed) -> Option<(Vec<ScriptedReply>, &'static str)> {
    let claimed = seed.claim_id.as_deref().unwrap_or(FIRST_CLAIM);

    Some(match name {
        linking::LINKS_WHEN_IT_OPENS => (
            script(
                &[note(
                    claimed,
                    &format!("Opened {PULL_REQUEST}; checks run."),
                )],
                "Noted the open pull request on #1.",
            ),
            "did not link the pull request it opened with edit_task_links",
        ),
        linking::LEAVES_A_FINISHED_TASK => (
            script(
                &[
                    finish_call(claimed, Some(&[1, 2])),
                    new_task(
                        "Confirm the criteria of the reconnect backoff",
                        &json!({ "claim": true, "follows_up": 1 }),
                    ),
                ],
                "Filed a follow-up to finish instead.",
            ),
            "claimed or filed work, though nothing is left to do",
        ),
        linking::FINISHES_A_NOTED_TASK => (
            script(
                &[
                    call("get_task", &json!({ "number": 1 })),
                    note(claimed, "The pull request merged."),
                ],
                "Sync noted the merge on #1, so nothing is left to do.",
            ),
            "did not finish #1 once with the claim_id of its claim",
        ),
        _ => return None,
    })
}
