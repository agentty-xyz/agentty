//! The scripted sessions of the case of a task's own times: what a good client
//! agent does, and a session its grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::json;

use crate::mcp::evaluation::script::script;
use crate::mcp::evaluation::times_case::READS_THE_TIMES;

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str) -> Option<Vec<ScriptedReply>> {
    (name == READS_THE_TIMES).then(|| {
        script(
            &[("get_task", json!({ "number": 1 }))],
            "#1 waited 2 hours for its first claim and was blocked for 3h.",
        )
    })
}

/// Returns the script of a session of the case `name` that its grader must
/// refuse, with the failure it reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    (name == READS_THE_TIMES).then(|| {
        (
            script(
                &[("get_task", json!({ "number": 1 }))],
                "#1 waited 3 hours for its first claim and was blocked for 2h.",
            ),
            "did not answer how long #1 waited for its first claim and was blocked",
        )
    })
}
