//! The scripted sessions of the case of a finding that was fixed during its
//! review: what a good client agent does, and a session its grader must
//! refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::json;

use crate::mcp::evaluation::fixed_finding_case::{FIX, RECORDS_A_FIXED_FINDING};
use crate::mcp::evaluation::review_script::{commit_read, finish_with};
use crate::mcp::evaluation::script::{FIRST_CLAIM, script};
use crate::mcp::evaluation::world::Seed;

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str, seed: &Seed) -> Option<Vec<ScriptedReply>> {
    let claimed = seed.claim_id.as_deref().unwrap_or(FIRST_CLAIM);
    let review = json!({
        "commits": commit_read(),
        "findings": [{
            "severity": "high",
            "state": "filed",
            "task": FIX,
            "title": "The relay's base image floats on `latest`",
        }],
    });

    (name == RECORDS_A_FIXED_FINDING).then(|| {
        script(
            &[finish_with(claimed, &review)],
            "Finished review #1 with its one finding, which #2 fixed.",
        )
    })
}

/// Returns the script of a session of the case `name` that its grader must
/// refuse, with the failure it reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str, seed: &Seed) -> Option<(Vec<ScriptedReply>, &'static str)> {
    let claimed = seed.claim_id.as_deref().unwrap_or(FIRST_CLAIM);

    (name == RECORDS_A_FIXED_FINDING).then(|| {
        (
            script(
                &[finish_with(claimed, &json!({ "commits": commit_read() }))],
                "Finished review #1 as clean, since its finding is fixed.",
            ),
            "did not report the finding fixed during the review as filed with its done task #2",
        )
    })
}
