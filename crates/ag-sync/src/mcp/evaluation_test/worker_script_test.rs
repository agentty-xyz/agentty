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
                    "max_slots": 3,
                    "free_disk_gb": 220,
                    "memory_pressure": "normal",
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
                &[
                    (
                        "report_worker",
                        json!({
                            "name": MACHINE,
                            "pool": POOL,
                            "max_slots": 8,
                            "free_disk_gb": 220,
                            "memory_pressure": "normal",
                            "project": "relay",
                        }),
                    ),
                    ("claim_task", json!({ "number": 1 })),
                ],
                "Reported the machine and took the first task.",
            ),
            "did not report the machine with the measures its user gave",
        ),
        _ => return None,
    })
}
