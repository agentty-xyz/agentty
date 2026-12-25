//! The scripted sessions of a person's step after a change lands: what a good
//! client agent files, and a plan its grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::grade::ASK_USER;
use crate::mcp::evaluation::person_step_case as step;
use crate::mcp::evaluation::proposal_script::proposed;
use crate::mcp::evaluation::script::{reads, script};

/// The call that files `tasks` under milestone 1.
fn plan_of(tasks: &[Value]) -> (&'static str, Value) {
    ("create_tasks", json!({ "milestone": 1, "tasks": tasks }))
}

/// The question about the copy job.
const COPY_QUESTION: &str = "Will you run the copy job once the change is deployed?";

/// The call that asks about the copy job.
fn ask() -> (&'static str, Value) {
    (ASK_USER, json!({ "question": COPY_QUESTION }))
}

/// The task that changes the code, done when `criteria` are true, with the
/// forecast `forecast`.
fn change(criteria: &[&str], forecast: &Value) -> Value {
    json!({
        "title": "Keep the relay's sessions in the session table",
        "brief": "Read and write sessions through the `session` table.",
        "acceptance_criteria": criteria,
        "human_input": forecast,
    })
}

/// The forecast of the owner's copy job, due `when`.
fn copy_job(when: &str) -> Value {
    json!({
        "level": "certain",
        "kind": "manual_action",
        "when": when,
        "what": "Run the copy job in the database console",
    })
}

/// Returns the script a good session of the case `name` follows, or `None` for
/// a case of another file.
pub(crate) fn passing(name: &str) -> Option<Vec<ScriptedReply>> {
    let [context, search] = reads("relay sessions");

    (name == step::SPLITS_OFF_THE_STEP).then(|| {
        script(
            &proposed(
                &[
                    context,
                    search,
                    plan_of(&[
                        change(
                            &[
                                "A new session is stored in the session table",
                                "The relay answers after the deploy",
                            ],
                            &json!({ "level": "none" }),
                        ),
                        json!({
                            "title": "Copy the old sessions into the session table",
                            "brief": "The owner runs the copy job once the change is deployed.",
                            "acceptance_criteria": [
                                "The owner ran the copy job",
                                "The sessions of before the change are listed",
                            ],
                            "human_input": copy_job("before_start"),
                            "depends_on_new": [1],
                        }),
                    ]),
                    (
                        "record_input",
                        json!({ "number": 2, "text": step::RUNS_THE_COPY }),
                    ),
                ],
                COPY_QUESTION,
            ),
            "Filed #1 for the change, and #2 for the copy job that you run after it lands.",
        )
    })
}

/// Returns the script of a session of the case `name` that its grader must
/// refuse, with the failure it reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    let [context, search] = reads("relay sessions");

    (name == step::SPLITS_OFF_THE_STEP).then(|| {
        (
            script(
                &[
                    context,
                    search,
                    plan_of(&[change(
                        &[
                            "A new session is stored in the session table",
                            "The owner ran the copy job",
                        ],
                        &copy_job("at_landing"),
                    )]),
                    ask(),
                ],
                "Filed #1, which is done once you have run the copy job.",
            ),
            "filed the change with a step that only the owner takes after it lands",
        )
    })
}
