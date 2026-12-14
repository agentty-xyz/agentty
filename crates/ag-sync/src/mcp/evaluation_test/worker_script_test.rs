//! The scripted sessions of the case of a worker: what a good client agent
//! does, and a session its grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::json;

use crate::mcp::evaluation::script::script;
use crate::mcp::evaluation::worker_case::{MACHINE, POOL, REPORTS_ITS_MACHINE, REPOSITORY};

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str) -> Option<Vec<ScriptedReply>> {
    Some(match name {
        REPORTS_ITS_MACHINE => script(
            &[(
                "report_worker",
                json!({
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
                }),
            )],
            "Reported the machine as studio in the pool home: 3 of 3 slots are free.",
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
                &[(
                    "report_worker",
                    json!({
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
                        "project": "relay",
                    }),
                )],
                "Reported the machine for the project relay.",
            ),
            "named a project in the report of a worker, which belongs to the account",
        ),
        _ => return None,
    })
}
