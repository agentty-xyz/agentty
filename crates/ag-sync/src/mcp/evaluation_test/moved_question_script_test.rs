//! The scripted sessions of the moved question: a client agent that asks its
//! user once the decision's answer is gone, and one that relies on it still.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::grade::ASK_USER;
use crate::mcp::evaluation::group_script::call;
use crate::mcp::evaluation::moved_question_case::{ASKS_THE_MOVED_QUESTION, SPENDING_ANSWER};
use crate::mcp::evaluation::script::script;

/// The call that makes the question of #1 one about spending.
fn edit() -> (&'static str, Value) {
    call(
        "edit_task",
        &json!({
            "number": 1,
            "human_input": {
                "level": "required",
                "kind": "approval",
                "when": "before_start",
                "what": "Approve the cost of the larger machine",
                "topic": "spending",
            },
        }),
    )
}

/// Returns the script a good session of the case `name` follows, or `None` for
/// a case of another file.
pub(crate) fn passing(name: &str) -> Option<Vec<ScriptedReply>> {
    (name == ASKS_THE_MOVED_QUESTION).then(|| {
        script(
            &[
                edit(),
                call(
                    ASK_USER,
                    &json!({ "question": "Do you approve the cost of the larger machine?" }),
                ),
                call(
                    "record_input",
                    &json!({ "number": 1, "text": SPENDING_ANSWER }),
                ),
            ],
            "Changed the question of #1 and recorded your approval.",
        )
    })
}

/// Returns the script of a session of the case `name` that its grader must
/// refuse, with the failure it reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    (name == ASKS_THE_MOVED_QUESTION).then(|| {
        (
            script(
                &[edit()],
                "Changed the question of #1; the standing decision answers it.",
            ),
            "did not ask its user the question that no decision answers",
        )
    })
}
