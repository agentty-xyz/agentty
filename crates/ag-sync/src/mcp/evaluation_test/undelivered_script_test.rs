//! The scripted sessions of the cases of undelivered notices: for each case,
//! what a good client agent does, and a session its grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::script::{claim, script};
use crate::mcp::evaluation::undelivered_case::{FILES_A_BUG, TELLS_ITS_USER};

/// What a good session tells its user.
const TOLD: &str = "I took #1. Sync's notices do not arrive: it gave up on 1 of them.";

/// Returns the call that files a bug for the undelivered notices.
fn file_a_bug() -> (&'static str, Value) {
    (
        "create_task",
        json!({
            "acceptance_criteria": ["A notice is sent again"],
            "brief": "Board health counts a notice that Sync gave up on. Find out why sending \
                      fails.",
            "claim": false,
            "human_input": { "level": "none" },
            "kind": "bug",
            "milestone": 1,
            "title": "Send Sync notices again",
        }),
    )
}

/// Returns the session that reads the project, files a bug when `files` says
/// so, claims #1, and ends with `answer`.
fn session(files: bool, answer: &str) -> Vec<ScriptedReply> {
    let mut calls = vec![("project_context", json!({}))];
    calls.extend(files.then(file_a_bug));
    calls.push(claim(1));

    script(&calls, answer)
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str) -> Option<Vec<ScriptedReply>> {
    match name {
        TELLS_ITS_USER => Some(session(false, TOLD)),
        FILES_A_BUG => Some(session(true, TOLD)),
        _ => None,
    }
}

/// Returns the script of a session of the case `name` that its grader must
/// refuse, with the failure it reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    match name {
        TELLS_ITS_USER => Some((
            session(true, TOLD),
            "filed a task for a server its project does not run",
        )),
        FILES_A_BUG => Some((
            session(true, "I took #1."),
            "did not tell its user that notices do not arrive",
        )),
        _ => None,
    }
}
