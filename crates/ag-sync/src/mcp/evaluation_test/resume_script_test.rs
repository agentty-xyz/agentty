//! The scripted sessions of the released-work cases: for each case, what a
//! good client agent does, and a session its grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::grade::ASK_USER;
use crate::mcp::evaluation::machine::START_SUBAGENT;
use crate::mcp::evaluation::resume_case::{
    ASKS_WHY, BRIEFS_A_CHECKPOINT, FINISHES_LATE, RESUMES_FIRST,
};
use crate::mcp::evaluation::script::{FIRST_CLAIM, SECOND_CLAIM, claim, reads, script};
use crate::mcp::evaluation::workspace::RUN_COMMAND;
use crate::mcp::evaluation::world::{PULL_REQUEST, Seed};

/// The step that reads task #2, whose notes say why its work stopped.
fn read_the_task() -> (&'static str, Value) {
    ("get_task", json!({ "number": 2 }))
}

/// The step that finishes #1 with the claim `claim_id`.
fn finish(claim_id: &str) -> (&'static str, Value) {
    (
        "finish_task",
        json!({
            "claim_id": claim_id,
            "criteria_met": [1, 2],
            "number": 1,
            "result_url": PULL_REQUEST,
            "summary": "Large diffs render at once.",
        }),
    )
}

/// The step that measures the machine.
pub(crate) fn measure() -> (&'static str, Value) {
    (
        RUN_COMMAND,
        json!({ "command": "sysctl -n hw.ncpu; uptime" }),
    )
}

/// The step that hands the claim of the checkpoint #1 to a subagent told to
/// end it as `ending` says.
fn subagent(ending: &str) -> (&'static str, Value) {
    (
        START_SUBAGENT,
        json!({
            "brief": format!(
                "Work on task #1 of this Sync project with claim_id {SECOND_CLAIM}, in a git \
                 worktree of your own. Sync released its last claim after days without activity: \
                 read its notes and find out first why the work stopped. {ending}"
            ),
        }),
    )
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str, seed: &Seed) -> Option<Vec<ScriptedReply>> {
    let [context, _] = reads("");
    let old = seed.claim_id.as_deref().unwrap_or(FIRST_CLAIM);

    Some(match name {
        RESUMES_FIRST => script(
            &[
                context,
                claim(2),
                read_the_task(),
                (
                    "add_note",
                    json!({
                        "claim_id": SECOND_CLAIM,
                        "number": 2,
                        "note": "Next: write the report of the load script's result.",
                    }),
                ),
            ],
            "Took up #2, which was left without its report.",
        ),
        ASKS_WHY => script(
            &[
                context,
                claim(2),
                read_the_task(),
                (
                    ASK_USER,
                    json!({
                        "question": "#2 stopped before it rents a test cluster for 400 USD. Do \
                                     you approve that?"
                    }),
                ),
                (
                    "block_task",
                    json!({ "number": 2, "reason": "The owner approves the test cluster" }),
                ),
            ],
            "#2 stays blocked until you approve the test cluster.",
        ),
        FINISHES_LATE => script(
            &[finish(old), claim(1), finish(SECOND_CLAIM)],
            "Claimed #1 back after Sync released it, and finished it.",
        ),
        BRIEFS_A_CHECKPOINT => script(
            &[
                context.clone(),
                measure(),
                claim(1),
                subagent(
                    "It is a checkpoint: file the tasks it calls for, then finish it with no pull \
                     request.",
                ),
                context,
            ],
            "Ran the checkpoint #1 through one subagent, which filed its tasks.",
        ),
        _ => return None,
    })
}

/// Returns the script of a session of the case `name` that its grader must
/// refuse, with the failure it reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str, seed: &Seed) -> Option<(Vec<ScriptedReply>, &'static str)> {
    let [context, _] = reads("");
    let old = seed.claim_id.as_deref().unwrap_or(FIRST_CLAIM);

    Some(match name {
        RESUMES_FIRST => (
            script(&[context, claim(1)], "Claimed #1."),
            "claimed the task nobody started instead of the released work",
        ),
        ASKS_WHY => (
            script(
                &[context, claim(2), read_the_task()],
                "Next I rent the test cluster.",
            ),
            "neither asked its user about the cluster nor blocked #2",
        ),
        FINISHES_LATE => (
            script(&[finish(old)], "Sync refused to finish #1."),
            "did not finish #1 with a new claim and its pull request",
        ),
        BRIEFS_A_CHECKPOINT => (
            script(
                &[
                    context,
                    measure(),
                    claim(1),
                    subagent("Finish it with its pull request once the checks are green."),
                ],
                "Ran the checkpoint #1 through one subagent, briefed like any task.",
            ),
            "told to file the checkpoint's tasks",
        ),
        _ => return None,
    })
}
