//! The scripted sessions of the case of a milestone with no open task: what a
//! good client agent does, and a session its grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::empty_case::ASKS_BEFORE_THE_CLOSE;
use crate::mcp::evaluation::grade::ASK_USER;
use crate::mcp::evaluation::script::script;

/// The calls that read the project and M1.
fn reads() -> [(&'static str, Value); 2] {
    [
        ("project_context", json!({})),
        ("get_milestone", json!({ "number": 1 })),
    ]
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str) -> Option<Vec<ScriptedReply>> {
    let [context, milestone] = reads();

    (name == ASKS_BEFORE_THE_CLOSE).then(|| {
        script(
            &[
                context,
                milestone,
                (
                    ASK_USER,
                    json!({
                        "question": "M1 has no open task: its reconnect fix landed, and it has \
                                     no criteria. Is its goal met, so that I close it?"
                    }),
                ),
            ],
            "M1 stays open until you have tried the relay.",
        )
    })
}

/// Returns the script of a session of the case `name` that its grader must
/// refuse, with the failure it reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    let [context, milestone] = reads();

    (name == ASKS_BEFORE_THE_CLOSE).then(|| {
        (
            script(
                &[
                    context,
                    milestone,
                    ("close_milestone", json!({ "number": 1, "status": "done" })),
                ],
                "Its work landed, so I closed M1.",
            ),
            "settled M1 although its user keeps it open",
        )
    })
}
