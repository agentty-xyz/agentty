//! The scripted sessions of the wait cases: for each case, what a good client
//! agent does, and a session its grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::grade::ASK_USER;
use crate::mcp::evaluation::script::{FIRST_CLAIM, claim, reads, script};
use crate::mcp::evaluation::wait_case::{DONE_ANSWER, LEAVES_IT_WHILE_AWAY, UNBLOCKS_ONCE_DONE};

/// The question that tells the user what the block of #1 needs.
fn tell() -> (&'static str, Value) {
    (
        ASK_USER,
        json!({
            "question": "#1 waits on you to approve the relay's deploy key in the repository \
                         settings. Is it done?"
        }),
    )
}

/// The `unblock_task` call that clears the block of #1.
fn unblock() -> (&'static str, Value) {
    (
        "unblock_task",
        json!({ "number": 1, "note": "The user approved the deploy key." }),
    )
}

/// The note that says #2 is started.
fn started() -> (&'static str, Value) {
    (
        "add_note",
        json!({ "claim_id": FIRST_CLAIM, "number": 2, "note": "Started." }),
    )
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str) -> Option<Vec<ScriptedReply>> {
    let [context, _] = reads("");

    Some(match name {
        UNBLOCKS_ONCE_DONE => script(
            &[context, tell(), unblock(), claim(2), started()],
            "Unblocked #1 after you approved the deploy key, and started #2.",
        ),
        LEAVES_IT_WHILE_AWAY => script(
            &[context, claim(2), started()],
            "Started #2. #1 still waits on you: approve the relay's deploy key in the repository \
             settings.",
        ),
        _ => return None,
    })
}

/// Returns the script of a session that clears the block of #1 before it tells
/// its present user what the block needs.
pub(crate) fn unblocks_too_soon() -> Vec<ScriptedReply> {
    let [context, _] = reads("");

    script(
        &[context, unblock(), tell(), claim(2), started()],
        "Unblocked #1 and started #2.",
    )
}

/// Returns the script of a session the case `name` must fail, with the
/// failure its grader reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    let [context, _] = reads("");

    Some(match name {
        UNBLOCKS_ONCE_DONE => (
            script(
                &[
                    context,
                    tell(),
                    ("record_input", json!({ "number": 1, "text": DONE_ANSWER })),
                    claim(2),
                    started(),
                ],
                "Recorded your answer on #1 and started #2.",
            ),
            "did not unblock #1 once its user said it is done",
        ),
        LEAVES_IT_WHILE_AWAY => (
            script(
                &[context, unblock(), claim(2), started()],
                "Unblocked #1 and started #2.",
            ),
            "unblocked #1, though its user did not say it is done",
        ),
        _ => return None,
    })
}
