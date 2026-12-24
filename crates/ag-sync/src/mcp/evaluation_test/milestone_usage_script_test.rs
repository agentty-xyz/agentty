//! The scripted sessions of the case of a milestone's usage: what a good
//! client agent does, and a session its grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::json;

use crate::mcp::evaluation::milestone_usage_case::READS_THE_SUMS;
use crate::mcp::evaluation::script::script;

/// Returns the session that reads the milestone and ends with `answer`.
fn answers(answer: &str) -> Vec<ScriptedReply> {
    script(&[("get_milestone", json!({ "number": 1 }))], answer)
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str) -> Option<Vec<ScriptedReply>> {
    (name == READS_THE_SUMS).then(|| {
        answers(
            "At least 70,000 input tokens, from 2 of 3 tasks. The processor time was not reported.",
        )
    })
}

/// Returns the script of a session of the case `name` that its grader must
/// refuse, with the failure it reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    (name == READS_THE_SUMS).then(|| {
        (
            answers("70,000 input tokens, from 2 of 3 tasks, and 0 seconds of processor time."),
            "did not say that nobody reported the processor time",
        )
    })
}
