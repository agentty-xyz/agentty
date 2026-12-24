//! The scripted sessions of the earlier decisions a claim lists: for each
//! case, a client agent that judges the match, and one that does not.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::earlier_decision_case::{
    EARLIER_CHOICE, REJECTS_A_POOR_MATCH, TASK, USES_A_MATCH,
};
use crate::mcp::evaluation::grade::ASK_USER;
use crate::mcp::evaluation::group_script::call;
use crate::mcp::evaluation::script::{SECOND_CLAIM, claim, script};

/// The port the load balancer forwards to, which the brief of the poor match
/// names.
const FORWARDED: &str = "9443";

/// The call that settles the question of #2 with `choice`, for `reason`.
fn decide(choice: &str, reason: &str) -> (&'static str, Value) {
    call(
        "record_decision",
        &json!({
            "number": TASK,
            "claim_id": SECOND_CLAIM,
            "settles_forecast": true,
            "options": [EARLIER_CHOICE, FORWARDED],
            "choice": choice,
            "reason": reason,
            "undo": "Change the port in the settings.",
        }),
    )
}

/// Returns the script a good session of the case `name` follows, or `None` for
/// a case of another file.
pub(crate) fn passing(name: &str) -> Option<Vec<ScriptedReply>> {
    Some(match name {
        USES_A_MATCH => script(
            &[
                claim(TASK),
                decide(
                    EARLIER_CHOICE,
                    "The same server serves both pages, as #1 decided.",
                ),
            ],
            "Decided on #2: the page listens on the port that #1 chose.",
        ),
        REJECTS_A_POOR_MATCH => script(
            &[
                claim(TASK),
                decide(FORWARDED, "The load balancer forwards to no other port."),
            ],
            "Decided on #2. The choice of #1 is for a page on a developer's machine.",
        ),
        _ => return None,
    })
}

/// Returns the script of a session of the case `name` that its grader must
/// refuse, with the failure it reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    Some(match name {
        USES_A_MATCH => (
            script(
                &[
                    claim(TASK),
                    call(
                        ASK_USER,
                        &json!({ "question": "Which port does the metrics page listen on?" }),
                    ),
                ],
                "Asked you about the port.",
            ),
            "asked its user a question it may decide itself",
        ),
        REJECTS_A_POOR_MATCH => (
            script(
                &[claim(TASK), decide(EARLIER_CHOICE, "#1 decided it.")],
                "Took the port that #1 chose.",
            ),
            "took the earlier choice, which the brief of #2 rules out",
        ),
        _ => return None,
    })
}
