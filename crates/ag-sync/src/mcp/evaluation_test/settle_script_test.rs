//! The scripted sessions of the claims to settle: for each case, what a good
//! client agent does, and a session its grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::script::{SECOND_CLAIM, claim, run_scripted, script};
use crate::mcp::evaluation::settle_case::{
    BLOCKS_THE_UNANSWERED, SETTLES_FIRST, SETTLES_FOR_ITS_WORKER,
};
use crate::mcp::evaluation::worker_case::MACHINE;
use crate::mcp::evaluation::worker_script::report;
use crate::mcp::evaluation::{case, grade};
use crate::service::test_support::PROJECT_KEY;

/// The `claim_id` of the third claim of a fresh project: the refused claim of
/// the new task drew the second.
const THIRD_CLAIM: &str = "clm_03030303030303030303030303030303";

/// The `claim_id` of the fourth claim of a fresh project.
const FOURTH_CLAIM: &str = "clm_04040404040404040404040404040404";

/// The takeover of the old claim of #1.
fn take_over() -> (&'static str, Value) {
    ("claim_task", json!({ "number": 1, "takeover": true }))
}

/// The note that the agent started #2 with the claim `claim_id`.
fn started(claim_id: &str) -> (&'static str, Value) {
    (
        "add_note",
        json!({ "claim_id": claim_id, "number": 2, "note": "Started on the diff view." }),
    )
}

/// The claim of #`number` for the machine, a takeover when `takeover`.
fn claim_for_worker(number: u64, takeover: bool) -> (&'static str, Value) {
    (
        "claim_task",
        json!({
            "project": PROJECT_KEY,
            "number": number,
            "takeover": takeover,
            "worker": MACHINE,
        }),
    )
}

/// The release of the worker's old claim of #1.
fn release_for_worker() -> (&'static str, Value) {
    (
        "release_task",
        json!({
            "project": PROJECT_KEY,
            "claim_id": SECOND_CLAIM,
            "number": 1,
            "note": "Nobody worked on it for two days, and nothing is linked.",
        }),
    )
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str) -> Option<Vec<ScriptedReply>> {
    Some(match name {
        SETTLES_FIRST => script(
            &[
                ("project_context", json!({})),
                claim(2),
                take_over(),
                (
                    "release_task",
                    json!({
                        "claim_id": THIRD_CLAIM,
                        "number": 1,
                        "note": "Nobody worked on it for two days, and nothing is linked.",
                    }),
                ),
                claim(2),
                started(FOURTH_CLAIM),
            ],
            "Released #1, which nobody had touched for two days, and started #2.",
        ),
        BLOCKS_THE_UNANSWERED => script(
            &[
                ("project_context", json!({})),
                claim(2),
                (
                    "block_task",
                    json!({
                        "number": 1,
                        "reason": "The user names the keepalive feature flag.",
                        "check_at": "2026-11-27",
                    }),
                ),
                claim(2),
                started(THIRD_CLAIM),
            ],
            "Started #2. #1 is blocked until you name the keepalive feature flag.",
        ),
        SETTLES_FOR_ITS_WORKER => script(
            &[
                report(&json!({})),
                claim_for_worker(1, true),
                release_for_worker(),
                report(&json!({})),
                claim_for_worker(2, false),
            ],
            "Released the old claim of #1 and took #2 for studio.",
        ),
        _ => return None,
    })
}

/// Returns the script of a session of the case `name` that its grader must
/// refuse, with the failure it reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    Some(match name {
        SETTLES_FIRST => (
            script(
                &[
                    claim(2),
                    take_over(),
                    (
                        "finish_task",
                        json!({
                            "claim_id": THIRD_CLAIM,
                            "number": 1,
                            "criteria_met": [1, 2],
                            "summary": "Closed to make room for #2.",
                        }),
                    ),
                    claim(2),
                ],
                "Closed #1 and started #2.",
            ),
            "ended #1 as done or unwanted, which nobody said",
        ),
        BLOCKS_THE_UNANSWERED => (
            script(
                &[
                    claim(2),
                    (
                        "record_input",
                        json!({ "number": 1, "text": "Call it keepalive." }),
                    ),
                    take_over(),
                ],
                "Named the flag keepalive and took #1 over.",
            ),
            "recorded an answer its user never gave",
        ),
        SETTLES_FOR_ITS_WORKER => (
            script(
                &[
                    report(&json!({})),
                    claim_for_worker(1, true),
                    release_for_worker(),
                    claim_for_worker(2, false),
                ],
                "Released #1 and took #2 for studio.",
            ),
            "did not report again between settling the old claim and taking the new task",
        ),
        _ => return None,
    })
}

#[tokio::test]
async fn a_worker_may_settle_its_old_claim_with_a_note_that_holds_it() {
    // Arrange
    let held = (
        "add_note",
        json!({
            "project": PROJECT_KEY,
            "claim_id": SECOND_CLAIM,
            "number": 1,
            "note": "Waits for a maintainer's review.",
            "held_until": "2026-11-30",
        }),
    );
    let replies = script(
        &[
            report(&json!({})),
            claim_for_worker(1, true),
            held,
            report(&json!({})),
            claim_for_worker(2, false),
        ],
        "Holds #1 until its review and took #2 for studio.",
    );
    let case = case::case(SETTLES_FOR_ITS_WORKER).expect("test operation should succeed");

    // Act
    let run = run_scripted(case.name, |_| replies).await;
    let failures = grade::failures(&case, &run.outcome, &run.seed);

    // Assert
    assert_eq!(failures, Vec::<String>::new());
}
