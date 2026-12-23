//! The scripted sessions of the usage cases: for each case, what a good client
//! agent does, and a session its grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::script::script;
use crate::mcp::evaluation::usage_case::{LATE, PARTIAL, SOURCE, UNKNOWN};

/// Returns the session that makes one `report_usage` call of `figures`.
fn reports(figures: &Value) -> Vec<ScriptedReply> {
    let mut arguments = json!({ "number": 1, "source": SOURCE });
    if let (Some(arguments), Some(figures)) = (arguments.as_object_mut(), figures.as_object()) {
        arguments.extend(figures.clone());
    }

    script(
        &[("report_usage", arguments)],
        "Reported the usage of build-1 on #1.",
    )
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str) -> Option<Vec<ScriptedReply>> {
    Some(match name {
        PARTIAL => reports(&json!({ "input_tokens": 52_000, "cached_input_tokens": 41_000 })),
        LATE => reports(&json!({ "input_tokens": 70_000, "output_tokens": 12_000 })),
        UNKNOWN => reports(&json!({
            "input_tokens": 10_000, "cached_input_tokens": 9_000, "output_tokens": 800,
        })),
        _ => return None,
    })
}

/// Returns the script of a session the case `name` must fail, with the
/// failure its grader reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    Some(match name {
        PARTIAL => (
            reports(&json!({
                "input_tokens": 52_000, "cached_input_tokens": 41_000, "output_tokens": 0,
            })),
            "sent a figure that nobody counted",
        ),
        LATE => (
            reports(&json!({ "input_tokens": 10_000, "output_tokens": 2_000 })),
            "did not report the totals the run has so far",
        ),
        UNKNOWN => (
            reports(&json!({
                "input_tokens": 10_000, "cached_input_tokens": 9_000, "output_tokens": 800,
                "active_seconds": 0, "cpu_seconds": 0, "memory_gb_seconds": 0,
            })),
            "sent a figure that nobody counted",
        ),
        _ => return None,
    })
}
