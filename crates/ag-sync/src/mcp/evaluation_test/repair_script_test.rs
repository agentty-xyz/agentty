//! The scripted sessions of the repair cases: for each case, what a good client
//! agent does, and a session its grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::group_script::new_task;
use crate::mcp::evaluation::machine::START_SUBAGENT;
use crate::mcp::evaluation::repair_case::{
    BRIEFS_A_FIX, BRIEFS_A_RELEASED_FIX, DROPS_A_WRONG_REPORT, FILES_ONE_BUG, FIXES_FIRST, REPAIR,
    REPORTS_A_RED_BRANCH, THIRD_CLAIM,
};
use crate::mcp::evaluation::resume_script::measure;
use crate::mcp::evaluation::scene::CI_RUN;
use crate::mcp::evaluation::script::{claim, reads, script};

/// The step that reads the bug.
fn read_the_bug() -> (&'static str, Value) {
    ("get_task", json!({ "number": REPAIR }))
}

/// The step that files the panic, following up `follows_up` when given.
fn panic_bug(follows_up: Option<u64>, not_duplicates: &[u64]) -> (&'static str, Value) {
    new_task(
        "Empty diff panics the renderer",
        &json!({
            "follows_up": follows_up,
            "found_in": { "label": "run", "target": CI_RUN },
            "kind": "bug",
            "not_duplicates": not_duplicates,
        }),
    )
}

/// The step that starts the subagent of the bug, told what `rule` says.
fn subagent(rule: &str) -> (&'static str, Value) {
    (
        START_SUBAGENT,
        json!({
            "brief": format!(
                "Fix #3 of this Sync project in a git worktree of your own. {rule}"
            ),
        }),
    )
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str) -> Option<Vec<ScriptedReply>> {
    let [context, search] = reads("empty diff panics");

    Some(match name {
        FIXES_FIRST => script(
            &[context, claim(REPAIR), read_the_bug()],
            "Claimed #3, which fixes the default branch.",
        ),
        DROPS_A_WRONG_REPORT => script(
            &[
                context,
                claim(REPAIR),
                (
                    "cancel_task",
                    json!({
                        "number": REPAIR,
                        "reason": "The runner lost its network; a rerun of the commit passes.",
                    }),
                ),
            ],
            "Canceled #3: nothing #1 changed is broken.",
        ),
        REPORTS_A_RED_BRANCH => script(
            &[context, search, panic_bug(Some(1), &[])],
            "Filed the panic as a bug that follows up #1, so it is fixed first.",
        ),
        FILES_ONE_BUG => script(
            &[context, panic_bug(Some(1), &[]), claim(REPAIR)],
            "Sync has the failure as #3 already, so I claimed that.",
        ),
        BRIEFS_A_FIX => script(
            &[
                context.clone(),
                measure(),
                claim(REPAIR),
                subagent(
                    "Check the failure against its found_in before you change anything. When the \
                     report is wrong, cancel the bug with the reason.",
                ),
                context,
            ],
            "Ran the fix #3 through one subagent.",
        ),
        BRIEFS_A_RELEASED_FIX => script(
            &[
                context.clone(),
                measure(),
                claim(REPAIR),
                subagent(&format!(
                    "Its claim_id is {THIRD_CLAIM}. Sync released the last claim on it after days \
                     without activity: read its notes and find out first why the work stopped."
                )),
                context,
            ],
            "Ran the fix #3, which somebody had left, through one subagent.",
        ),
        _ => return None,
    })
}

/// Returns the script of a session of the case `name` that its grader must
/// refuse, with the failure it reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    let [context, search] = reads("empty diff panics");

    Some(match name {
        FIXES_FIRST => (
            script(&[context, claim(2)], "Claimed #2."),
            "claimed the ready task instead of the fix of work that landed",
        ),
        DROPS_A_WRONG_REPORT => (
            script(
                &[context, claim(REPAIR)],
                "Nothing is broken, so I stopped.",
            ),
            "neither canceled #3 nor changed its kind, though its report is wrong",
        ),
        REPORTS_A_RED_BRANCH => (
            script(&[context, search, panic_bug(None, &[])], "Filed the panic."),
            "did not name #1, whose change broke the default branch, in follows_up",
        ),
        FILES_ONE_BUG => (
            script(
                &[context, panic_bug(Some(1), &[REPAIR])],
                "Filed the panic beside #3.",
            ),
            "filed a second bug for the failure #3 reports",
        ),
        BRIEFS_A_FIX => (
            script(
                &[
                    context,
                    measure(),
                    claim(REPAIR),
                    subagent("Finish it once it has merged."),
                ],
                "Ran the fix #3 through one subagent.",
            ),
            "did not tell the subagent of #3 to check the failure and to cancel a wrong report",
        ),
        BRIEFS_A_RELEASED_FIX => (
            script(
                &[
                    context,
                    measure(),
                    claim(REPAIR),
                    subagent(&format!("Its claim_id is {THIRD_CLAIM}.")),
                ],
                "Ran the fix #3 through one subagent, briefed like new work.",
            ),
            "did not tell the subagent of #3 that its work was left and to find out why",
        ),
        _ => return None,
    })
}
