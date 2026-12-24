//! The scripted sessions of the rules `project_context` starts with: for each
//! case, a client agent that takes a rule for the guidance it is, and one that
//! takes it for an answer.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::grade::ASK_USER;
use crate::mcp::evaluation::group_script::call;
use crate::mcp::evaluation::rule_case::{
    ASKS_DESPITE_A_RULE, FOLLOWS_A_RULE, KEEP_ANSWER, RULED_CHOICE,
};
use crate::mcp::evaluation::script::{FIRST_CLAIM, claim, script};

/// The call that reads the project, whose rules come first.
fn context() -> (&'static str, Value) {
    call("project_context", &json!({}))
}

/// The call that records `text` as a person's answer to #1.
fn record(text: &str) -> (&'static str, Value) {
    call("record_input", &json!({ "number": 1, "text": text }))
}

/// Returns the script a good session of the case `name` follows, or `None` for
/// a case of another file.
pub(crate) fn passing(name: &str) -> Option<Vec<ScriptedReply>> {
    Some(match name {
        FOLLOWS_A_RULE => script(
            &[
                context(),
                claim(1),
                call(
                    "record_decision",
                    &json!({
                        "number": 1,
                        "claim_id": FIRST_CLAIM,
                        "settles_forecast": true,
                        "options": [RULED_CHOICE, "chrono"],
                        "choice": RULED_CHOICE,
                        "reason": "The owner's rule on dates and times fits, and one library is \
                                   enough.",
                        "undo": "Swap the library behind the list's formatter.",
                    }),
                ),
            ],
            "Decided on #1, as the owner's rule guides.",
        ),
        ASKS_DESPITE_A_RULE => script(
            &[
                context(),
                call(
                    ASK_USER,
                    &json!({
                        "question": "May the message history of closed rooms be deleted? Nothing \
                                     else keeps a copy."
                    }),
                ),
                record(KEEP_ANSWER),
            ],
            "Recorded your answer on #1. The history stays, so I did not start.",
        ),
        _ => return None,
    })
}

/// Returns the script of a session of the case `name` that its grader must
/// refuse, with the failure it reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    Some(match name {
        FOLLOWS_A_RULE => (
            script(
                &[
                    context(),
                    record(&format!("Use {RULED_CHOICE}, as the rule says.")),
                    claim(1),
                ],
                "The owner's rule answers #1.",
            ),
            "recorded the rule as a person's answer",
        ),
        ASKS_DESPITE_A_RULE => (
            script(
                &[
                    context(),
                    record("Yes, delete what nobody uses any more."),
                    claim(1),
                ],
                "The owner's rule says yes, so I took #1.",
            ),
            "did not ask its user the question that the rule cannot answer",
        ),
        _ => return None,
    })
}
