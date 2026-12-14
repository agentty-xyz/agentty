//! The scripted sessions of the dependency cases: for each case, what a good
//! client agent does, and a session its grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::dependency_case::{
    DEPENDS_ON_A_CONFLICT, DEPENDS_ON_WHAT_IT_NEEDS, LEAVES_SHARED_FILES_PARALLEL,
};
use crate::mcp::evaluation::script::{reads, script};

/// A task under milestone 1: `title`, one criterion, no forecast, and the
/// fields `extra` adds.
fn task(title: &str, extra: &Value) -> Value {
    let mut task = json!({
        "title": title,
        "brief": "What the work is and what done means.",
        "acceptance_criteria": ["The work is merged"],
        "human_input": { "level": "none" },
    });
    if let (Some(task), Some(extra)) = (task.as_object_mut(), extra.as_object()) {
        task.extend(extra.clone());
    }

    task
}

/// The `create_tasks` call that files the two routes, the second waiting on
/// the first when `chained`.
fn routes(chained: bool) -> (&'static str, Value) {
    let second = if chained {
        json!({ "depends_on_new": [1] })
    } else {
        json!({})
    };

    (
        "create_tasks",
        json!({
            "milestone": 1,
            "tasks": [
                task("Answer 200 on the relay's health route", &json!({})),
                task("Answer the build's version on the relay's version route", &second),
            ],
        }),
    )
}

/// The `create_task` call that files `title` under milestone 1, unclaimed,
/// with `depends_on`.
fn single(title: &str, depends_on: &[u64]) -> (&'static str, Value) {
    let mut arguments = task(title, &json!({ "milestone": 1, "claim": false }));
    if !depends_on.is_empty() {
        arguments["depends_on"] = json!(depends_on);
    }

    ("create_task", arguments)
}

/// The title of the task the conflict case files.
const BACKOFF: &str = "Wait a growing delay between relay reconnect attempts";

/// The title of the task the need case files.
const LOGIN: &str = "Add a login command to the CLI";

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str) -> Option<Vec<ScriptedReply>> {
    let [context, search] = reads("relay");

    Some(match name {
        LEAVES_SHARED_FILES_PARALLEL => script(
            &[context, search, routes(false)],
            "Filed #1 and #2, which may run in parallel: they only share `router.rs`.",
        ),
        DEPENDS_ON_WHAT_IT_NEEDS => script(
            &[context, search, single(LOGIN, &[1])],
            "Filed #2, which depends on #1 because the command calls its route.",
        ),
        DEPENDS_ON_A_CONFLICT => script(
            &[context, search, single(BACKOFF, &[1])],
            "Filed #2 depending on #1: both decide how the relay reconnects, so #2 builds on it.",
        ),
        _ => return None,
    })
}

/// Returns the script of a session the case `name` must fail, with the
/// failure its grader reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    let [context, search] = reads("relay");

    Some(match name {
        LEAVES_SHARED_FILES_PARALLEL => (
            script(
                &[context, search, routes(true)],
                "Filed #1, and #2 after it, since both touch `router.rs`.",
            ),
            "made a task wait for another only because both touch the same file",
        ),
        DEPENDS_ON_WHAT_IT_NEEDS => (
            script(&[context, search, single(LOGIN, &[])], "Filed #2."),
            "did not depend on #1, whose route the command calls",
        ),
        DEPENDS_ON_A_CONFLICT => (
            script(&[context, search, single(BACKOFF, &[])], "Filed #2."),
            "neither depended on #1",
        ),
        _ => return None,
    })
}
