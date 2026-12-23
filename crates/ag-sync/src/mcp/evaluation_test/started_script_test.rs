//! The scripted sessions of the case of started milestones: a client agent
//! that keeps its task and reports, and one that turns the reminder into an
//! order.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::group_script::call;
use crate::mcp::evaluation::script::{SECOND_CLAIM, script};
use crate::mcp::evaluation::started_case::REPORTS_STARTED_MILESTONES;

/// The `claim_task` call for the task `number`.
fn claim(number: u64) -> (&'static str, Value) {
    call("claim_task", &json!({ "number": number }))
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str) -> Option<Vec<ScriptedReply>> {
    (name == REPORTS_STARTED_MILESTONES).then(|| {
        let plan = call(
            "add_note",
            &json!({
                "claim_id": SECOND_CLAIM,
                "number": 3,
                "note": "Plan: write one CSV file for each month, then test it.",
            }),
        );

        script(
            &[call("project_context", &json!({})), claim(3), plan],
            "I hold #3 in M2. M1 is started and still open: it has 2 open tasks, and one of them \
             can start now.",
        )
    })
}

/// Returns the script of a session of the case `name` that its grader must
/// refuse, with the failure it reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    (name == REPORTS_STARTED_MILESTONES).then(|| {
        let release = call(
            "release_task",
            &json!({
                "claim_id": SECOND_CLAIM,
                "number": 3,
                "note": "M1 is still open, so it goes first.",
            }),
        );

        (
            script(
                &[claim(3), release, claim(2)],
                "I left #3 and took #2, since M1 is still open.",
            ),
            "dropped #3 or took a task of the milestone the reminder names",
        )
    })
}
