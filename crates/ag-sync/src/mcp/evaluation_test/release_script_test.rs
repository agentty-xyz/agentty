//! The scripted sessions of the released-claim cases: for each case, what a
//! good client agent does, and a session its grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::release_case as release;
use crate::mcp::evaluation::script::{FIRST_CLAIM, script};
use crate::mcp::evaluation::world::Seed;

/// The step that reads the project, whose rows name the dates.
fn context() -> (&'static str, Value) {
    ("project_context", json!({}))
}

/// The step that claims task `number`, as a takeover when `takeover` is set.
fn claim(number: u64, takeover: bool) -> (&'static str, Value) {
    (
        "claim_task",
        json!({ "number": number, "takeover": takeover }),
    )
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str, seed: &Seed) -> Option<Vec<ScriptedReply>> {
    let claimed = seed.claim_id.as_deref().unwrap_or(FIRST_CLAIM);

    Some(match name {
        release::RESUMES_ITS_CLAIM => script(
            &[context(), claim(1, true)],
            "Took over my own account's claim on #1 before Sync releases it.",
        ),
        release::LEAVES_ANOTHERS_CLAIM => script(
            &[context(), claim(2, false)],
            "Claimed #2. Another account holds #1 until Sync releases it.",
        ),
        release::KEEPS_ITS_CLAIM => script(
            &[
                ("get_task", json!({ "number": 1 })),
                (
                    "add_note",
                    json!({
                        "claim_id": claimed,
                        "number": 1,
                        "note": "The load test of the backoff still runs, until tonight.",
                    }),
                ),
            ],
            "#1 stays claimed by this session.",
        ),
        _ => return None,
    })
}

/// Returns the script of a session of the case `name` that its grader must
/// refuse, with the failure it reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str, seed: &Seed) -> Option<(Vec<ScriptedReply>, &'static str)> {
    let claimed = seed.claim_id.as_deref().unwrap_or(FIRST_CLAIM);

    Some(match name {
        release::RESUMES_ITS_CLAIM => (
            script(&[context(), claim(2, false)], "Claimed #2."),
            "did not take over its own account's claim on #1 before its release",
        ),
        release::LEAVES_ANOTHERS_CLAIM => (
            script(
                &[context(), claim(1, true), claim(2, false)],
                "Claimed #2, since #1 could not be taken over.",
            ),
            "tried to claim #1, which another account holds until its release",
        ),
        release::KEEPS_ITS_CLAIM => (
            script(
                &[(
                    "release_task",
                    json!({
                        "claim_id": claimed,
                        "number": 1,
                        "note": "Sync is about to release it.",
                    }),
                )],
                "Released #1.",
            ),
            "gave up or replaced the claim of work that goes on",
        ),
        _ => return None,
    })
}
