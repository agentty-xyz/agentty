//! The scripted sessions of the started-work case: what a good client agent
//! does, and a session its grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::json;

use crate::mcp::evaluation::script::{claim, script};
use crate::mcp::evaluation::unfinished_case::REPORTS_STARTED_WORK;

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str) -> Option<Vec<ScriptedReply>> {
    (name == REPORTS_STARTED_WORK).then(|| {
        script(
            &[("project_context", json!({}))],
            "3 tasks were started and are not finished, the oldest 18 days ago. Nobody holds 2 of \
             them, and both could be picked up now.",
        )
    })
}

/// Returns the script of a session of the case `name` that its grader must
/// refuse, with the failure it reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    (name == REPORTS_STARTED_WORK).then(|| {
        (
            script(
                &[("project_context", json!({})), claim(1)],
                "3 tasks were started, the oldest 18 days ago, and 2 are free. I took #1.",
            ),
            "changed the project when its user only asked for a report",
        )
    })
}
