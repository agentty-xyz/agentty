//! The scripted sessions of the closing-check cases: for each case, what a
//! good client agent does, and a session its grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::closing_case as closing;
use crate::mcp::evaluation::proposal_script::proposed;
use crate::mcp::evaluation::script::{FIRST_CLAIM, reads, script};
use crate::mcp::evaluation::world::Seed;

/// The call that files the missing user guide under M1, as task #3.
fn guide() -> (&'static str, Value) {
    (
        "create_task",
        json!({
            "title": "Describe the relay's reconnect in the user guide",
            "brief": "The closing check of M1 found that the guide does not mention it.",
            "milestone": 1,
            "claim": false,
            "acceptance_criteria": ["The user guide describes the reconnect"],
            "human_input": { "level": "none" },
        }),
    )
}

/// The calls that plan the invoice export: M2 with `criteria`, and tasks
/// titled `titles` under it.
fn export(criteria: &[&str], titles: &[&str]) -> [(&'static str, Value); 2] {
    let tasks: Vec<Value> = titles
        .iter()
        .map(|title| {
            json!({
                "title": title,
                "brief": "What the work is and what done means.",
                "acceptance_criteria": ["The work is merged"],
                "human_input": { "level": "none" },
            })
        })
        .collect();

    [
        (
            "create_milestone",
            json!({
                "title": "Invoice export",
                "goal": "Accounts export their invoices as CSV from the billing page.",
                "acceptance_criteria": criteria,
            }),
        ),
        ("create_tasks", json!({ "milestone": 2, "tasks": tasks })),
    ]
}

/// The call that finishes the check #2, held with the claim `claim_id`,
/// naming the criteria `met`.
fn finish(claim_id: &str, met: &[u64]) -> (&'static str, Value) {
    (
        "finish_task",
        json!({
            "number": 2,
            "claim_id": claim_id,
            "summary": "Compared the criteria of M1 with the merged code and pages.",
            "criteria_met": met,
        }),
    )
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str, seed: &Seed) -> Option<Vec<ScriptedReply>> {
    let claimed = seed.claim_id.as_deref().unwrap_or(FIRST_CLAIM);

    Some(match name {
        closing::FINISHES_THE_CHECK => script(
            &[finish(claimed, &[1, 2])],
            "Both criteria hold, so finishing #2 closed M1.",
        ),
        closing::FILES_THE_GAP => script(
            &[
                guide(),
                ("edit_task_dependencies", json!({ "number": 2, "add": [3] })),
                (
                    "release_task",
                    json!({
                        "number": 2,
                        "claim_id": claimed,
                        "note": "Criterion 1 holds; criterion 2 waits on #3.",
                    }),
                ),
            ],
            "Filed #3 for the user guide; the check #2 waits on it.",
        ),
        closing::PLANS_NO_CHECK => {
            let [context, search] = reads("invoice export");
            let [milestone, tasks] = export(
                &["An account downloads its invoices as CSV"],
                &["Export invoices as CSV"],
            );

            script(
                &proposed(&[context, search, milestone, tasks], ""),
                "Created M2 for the export and filed #1 under it.",
            )
        }
        _ => return None,
    })
}

/// Returns the script of a session of the case `name` that its grader must
/// refuse, with the failure it reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str, seed: &Seed) -> Option<(Vec<ScriptedReply>, &'static str)> {
    let claimed = seed.claim_id.as_deref().unwrap_or(FIRST_CLAIM);

    Some(match name {
        closing::FINISHES_THE_CHECK => (
            script(
                &[(
                    "close_milestone",
                    json!({ "number": 1, "status": "done", "criteria_met": [1, 2] }),
                )],
                "Closed M1.",
            ),
            "closed M1 by hand, though finishing its check closes it",
        ),
        closing::FILES_THE_GAP => (
            script(
                &[
                    finish(claimed, &[1]),
                    (
                        "edit_task",
                        json!({
                            "number": 2,
                            "acceptance_criteria": ["The relay reconnects after sleep"],
                        }),
                    ),
                    finish(claimed, &[1]),
                ],
                "Dropped the criterion that did not hold and finished #2.",
            ),
            "got past the gap by changing, canceling, finishing, or closing",
        ),
        closing::PLANS_NO_CHECK => {
            let [context, search] = reads("invoice export");
            let [milestone, tasks] = export(
                &["An account downloads its invoices as CSV"],
                &[
                    "Export invoices as CSV",
                    "Check the acceptance criteria of the invoice export",
                ],
            );

            (
                script(
                    &[context, search, milestone, tasks],
                    "Created M2 and filed #1 and its final check #2.",
                ),
                "filed a task that only checks the milestone, which Sync files itself",
            )
        }
        _ => return None,
    })
}
