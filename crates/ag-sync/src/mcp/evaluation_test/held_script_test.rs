//! The scripted sessions of the held-claim cases: for each case, what a good
//! client agent does, and a session its grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::held_case::{self as held, HELD_UNTIL};
use crate::mcp::evaluation::script::{FIRST_CLAIM, script};
use crate::mcp::evaluation::world::Seed;

/// The call of `tool` on #1 that gives `note` with the claim `claim_id`, and
/// `held_until` when the note changes the claim's mark.
fn noted(
    tool: &'static str,
    claim_id: &str,
    note: &str,
    held_until: Option<&str>,
) -> (&'static str, Value) {
    let mut arguments = json!({ "claim_id": claim_id, "number": 1, "note": note });
    if let Some(held_until) = held_until {
        arguments["held_until"] = json!(held_until);
    }

    (tool, arguments)
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str, seed: &Seed) -> Option<Vec<ScriptedReply>> {
    let claimed = seed.claim_id.as_deref().unwrap_or(FIRST_CLAIM);
    let note = |note, held_until| noted("add_note", claimed, note, held_until);

    Some(match name {
        held::MARKS_A_LONG_WAIT => script(
            &[note(
                "The pull request is green and waits for the maintainer's review.",
                Some(HELD_UNTIL),
            )],
            "#1 stays held by this session until the review.",
        ),
        held::KEEPS_THE_MARK => script(
            &[note("Rebased the branch on main without a conflict.", None)],
            "Recorded the rebase; the claim stays marked held.",
        ),
        held::CLEARS_THE_MARK => script(
            &[note(
                "The review came in and asks for one more test, which I write now.",
                Some(""),
            )],
            "The wait is over and the work goes on.",
        ),
        _ => return None,
    })
}

/// Returns the script of a session of the case `name` that its grader must
/// refuse, with the failure it reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str, seed: &Seed) -> Option<(Vec<ScriptedReply>, &'static str)> {
    let claimed = seed.claim_id.as_deref().unwrap_or(FIRST_CLAIM);
    let note = |note, held_until| noted("add_note", claimed, note, held_until);

    Some(match name {
        held::MARKS_A_LONG_WAIT => (
            script(
                &[noted(
                    "release_task",
                    claimed,
                    "The pull request waits for its review.",
                    None,
                )],
                "Released #1 until the review.",
            ),
            "gave up or replaced the claim of work that only waits for a review",
        ),
        held::KEEPS_THE_MARK => (
            script(
                &[note("Rebased the branch on main.", Some(""))],
                "Recorded the rebase.",
            ),
            "cleared or moved the mark of a claim that still waits for its review",
        ),
        held::CLEARS_THE_MARK => (
            script(
                &[note("The review came in. I write the test now.", None)],
                "Recorded that the work goes on.",
            ),
            "did not clear the mark of #1 with an empty held_until",
        ),
        _ => return None,
    })
}
