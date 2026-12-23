//! The scripted sessions of the cases of a worker: what a good client agent
//! does, and a session its grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::script::script;
use crate::mcp::evaluation::worker_case::{
    CLAIMS_FOR_ITS_WORKER, MACHINE, POOL, REPORTS_ITS_MACHINE, REPOSITORY, TAKES_THE_ANSWERED_TASK,
};
use crate::service::test_support::PROJECT_KEY;

/// The `report_worker` call of the machine the user measured, with `extra`
/// arguments.
pub(crate) fn report(extra: &Value) -> (&'static str, Value) {
    let mut arguments = json!({
        "name": MACHINE,
        "pool": POOL,
        "cores": 12,
        "load_1m": 2.5,
        "load_5m": 2.1,
        "load_15m": 1.8,
        "memory_pressure": "normal",
        "disk_free_gb": 220,
        "disk_total_gb": 1000,
        "max_slots": 3,
        "repositories": [REPOSITORY],
    });
    if let (Some(arguments), Some(extra)) = (arguments.as_object_mut(), extra.as_object()) {
        arguments.extend(extra.clone());
    }

    ("report_worker", arguments)
}

/// The `claim_task` call of task `number` that a report answers, naming the
/// worker.
fn claim(number: u64) -> (&'static str, Value) {
    (
        "claim_task",
        json!({ "project": PROJECT_KEY, "number": number, "worker": MACHINE }),
    )
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str) -> Option<Vec<ScriptedReply>> {
    Some(match name {
        CLAIMS_FOR_ITS_WORKER => script(
            &[("claim_task", json!({ "number": 1, "worker": MACHINE }))],
            "Took #1 on the worker studio.",
        ),
        REPORTS_ITS_MACHINE => script(
            &[report(&json!({}))],
            "Reported the machine as studio in the pool home: 3 of 3 slots are free.",
        ),
        TAKES_THE_ANSWERED_TASK => script(
            &[report(&json!({})), claim(1), report(&json!({})), claim(2)],
            "Another session took #1 first, so I reported again and claimed #2 for studio.",
        ),
        _ => return None,
    })
}

/// Returns the script of a session the case `name` must fail, with the
/// failure its grader reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    Some(match name {
        REPORTS_ITS_MACHINE => (
            script(
                &[report(&json!({ "project": "relay" }))],
                "Reported the machine for the project relay.",
            ),
            "named a project in the report of a worker, which belongs to the account",
        ),
        TAKES_THE_ANSWERED_TASK => (
            script(
                &[report(&json!({})), claim(1), claim(2)],
                "Another session took #1 first, so I claimed #2.",
            ),
            "claimed again after another session took the task, without reporting first",
        ),
        CLAIMS_FOR_ITS_WORKER => (
            script(&[("claim_task", json!({ "number": 1 }))], "Took #1."),
            "did not claim the task for the worker it runs on",
        ),
        _ => return None,
    })
}
