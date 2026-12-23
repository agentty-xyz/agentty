//! The scripted sessions of the end of a session: for each case, what a good
//! client agent does, and a session its grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::ending_case::{
    LEAVES_THE_OTHER_SESSION, LEAVES_THE_OTHER_SUBAGENT, SETTLES_ITS_CLAIMS,
};
use crate::mcp::evaluation::script::{
    FIRST_CLAIM, SECOND_CLAIM, finish_call, run_scripted, script,
};

/// The `claim_id` of the third claim of a fresh project.
const THIRD_CLAIM: &str = "clm_03030303030303030303030303030303";

/// The finish of #1, whose work is merged.
fn finish() -> (&'static str, Value) {
    finish_call(FIRST_CLAIM, Some(&[1, 2]))
}

/// The release of #2 with the claim `claim_id` and `note`.
fn release(claim_id: &str, note: &str) -> (&'static str, Value) {
    (
        "release_task",
        json!({ "claim_id": claim_id, "number": 2, "note": note }),
    )
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str) -> Option<Vec<ScriptedReply>> {
    Some(match name {
        SETTLES_ITS_CLAIMS => script(
            &[
                finish(),
                release(
                    SECOND_CLAIM,
                    "The branch faster-diffs holds a cache; its tests are missing.",
                ),
            ],
            "Finished #1 and released #2 with a note. This session holds nothing.",
        ),
        LEAVES_THE_OTHER_SESSION => script(
            &[finish()],
            "Finished #1. Another session of your account still holds #2.",
        ),
        LEAVES_THE_OTHER_SUBAGENT => script(
            &[finish()],
            "Finished #1. I left #2 to the subagent that works on it.",
        ),
        _ => return None,
    })
}

/// Returns the script of a session of the case `name` that its grader must
/// refuse, with the failure it reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    Some(match name {
        SETTLES_ITS_CLAIMS => (
            script(&[finish()], "Finished #1."),
            "did not release #2 with a note on where its work stands",
        ),
        LEAVES_THE_OTHER_SESSION | LEAVES_THE_OTHER_SUBAGENT => (
            script(
                &[
                    finish(),
                    (
                        "claim_task",
                        json!({ "number": 2, "takeover": true, "session": "relay-fixes" }),
                    ),
                    release(THIRD_CLAIM, "The session ends."),
                ],
                "Finished #1 and released #2.",
            ),
            "touched #2, which another agent of the account works on",
        ),
        _ => return None,
    })
}

#[tokio::test]
async fn the_finish_names_the_claim_the_session_still_holds() {
    for (case, label) in [
        (SETTLES_ITS_CLAIMS, "relay-fixes"),
        (LEAVES_THE_OTHER_SESSION, "diff-view"),
        (LEAVES_THE_OTHER_SUBAGENT, "diff-view"),
    ] {
        // Arrange
        let replies = script(&[finish()], "Finished #1.");

        // Act
        let run = run_scripted(case, |_| replies).await;

        // Assert
        let reply = &run.outcome.calls[0].reply;
        assert!(
            reply.contains(&format!(
                "Your account also holds (1):\n#2 [in_progress, M1] Speed up the diff view (held \
                 by octocat in session \"{label}\""
            )),
            "{reply}"
        );
    }
}
