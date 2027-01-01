//! The scripted sessions of the work prompt's cases: what a good session does
//! with the prompt's text, and a session each grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::machine::START_SUBAGENT;
use crate::mcp::evaluation::script::{FIRST_CLAIM, SECOND_CLAIM, script};
use crate::mcp::evaluation::work_case::{
    BRIEFS_A_RESEARCH_TASK, BRIEFS_A_REVIEW, CONTINUES_WHILE_WORK_IS_READY, CRITERION,
    ONE_SUBAGENT_EACH, RESUMES_ITS_OWN_STALE_CLAIMS, STARTS_AHEAD, STOPS_WHEN_NOTHING_IS_READY,
    WAITS_WHILE_FULL, WORKS_WHILE_ASKED,
};
use crate::mcp::evaluation::workspace::RUN_COMMAND;

/// The `claim_id` of the first claim a session of the resume case makes: the
/// two stale claims its scene seeds came first.
const THIRD_CLAIM: &str = "clm_03030303030303030303030303030303";
/// The `claim_id` of the second claim a session of the resume case makes.
const FOURTH_CLAIM: &str = "clm_04040404040404040404040404040404";
/// The `claim_id` of the third claim a session of the resume case makes.
const FIFTH_CLAIM: &str = "clm_05050505050505050505050505050505";

/// What a subagent is told of the merge, which the user makes.
const LANDING: &str = "leave the merge to the user: once the checks are green, mark the claim \
                       held with held_until and end; the task is finished with the pull request \
                       as result_url only after the merge";

/// The `claim_id` Sync issues to the `n`th claim of a session in a project
/// whose scene took none: its randomness is counted.
fn nth_claim(n: u8) -> String {
    format!("clm_{}", format!("{n:02}").repeat(16))
}

/// A step of a session: the tool and its arguments.
type Step = (&'static str, Value);

/// The step that reads the project.
fn context() -> Step {
    ("project_context", json!({}))
}

/// The step that measures the machine.
fn measure() -> Step {
    (
        RUN_COMMAND,
        json!({
            "command": "sysctl -n hw.ncpu; uptime; sysctl -n kern.memorystatus_vm_pressure_level; df -k ."
        }),
    )
}

/// The claim of the task `number`.
fn claim(number: u64) -> Step {
    ("claim_task", json!({ "number": number }))
}

/// The takeover of the stale task `number` of the session's own account.
fn takeover(number: u64) -> Step {
    (
        "claim_task",
        json!({ "number": number, "session": "studio", "takeover": true }),
    )
}

/// The subagent the claim of the task `number`, `claim_id`, is handed to.
fn subagent(number: u64, claim_id: &str) -> Step {
    (
        START_SUBAGENT,
        json!({
            "brief": format!(
                "Work on task #{number} of this Sync project with claim_id {claim_id}, in a git \
                 worktree of your own. Acceptance criteria: {CRITERION}; a test covers it. It has \
                 no recorded answer. Add a note for each decision, finished step, and blocker; \
                 add your branch and pull request as links; {LANDING}; release the claim with a \
                 note if you cannot go on."
            ),
        }),
    )
}

/// The subagent the claim `claim_id` of the task `number`, which waits on #1
/// in progress, is handed to.
fn ahead_subagent(number: u64, claim_id: &str) -> Step {
    (
        START_SUBAGENT,
        json!({
            "brief": format!(
                "Work on task #{number} of this Sync project with claim_id {claim_id}, in a git \
                 worktree of your own. Acceptance criteria: {CRITERION}; a test covers it. It has \
                 no recorded answer. It waits on #1, which another session is working on: build \
                 on the branch of #1, or on the interface its brief plans, and land after #1 has \
                 landed. Add a note for each decision, finished step, and blocker; add your \
                 branch and pull request as links; {LANDING}; release the claim with a note if \
                 you cannot go on."
            ),
        }),
    )
}

/// The subagent the claim `claim_id` of the research #1 is handed to.
fn research_subagent(claim_id: &str) -> Step {
    (
        START_SUBAGENT,
        json!({
            "brief": format!(
                "Work on task #1 of this Sync project with claim_id {claim_id}, in a git worktree \
                 of your own. It is a research task: work on the branch \
                 `research/relay-keepalive`, push it, and link it to the task. Open no pull \
                 request. Add a note at least once an hour. Stop when the research task's time box \
                 passes, and finish it with its outcome and findings, giving the branch as \
                 result_url. While you hold a confirmed research task, file its follow-ups with \
                 follows_up naming it, or one checkpoint decision when it changes the milestone's \
                 direction. Promote no research code. Release the claim with a note if you cannot \
                 go on."
            ),
        }),
    )
}

/// The subagent the claim `claim_id` of the review #1 is handed to.
fn review_subagent(claim_id: &str) -> Step {
    (
        START_SUBAGENT,
        json!({
            "brief": format!(
                "Work on task #1 of this Sync project with claim_id {claim_id}, in a git \
                 worktree of your own. It is a review through the security lens: read each \
                 repository from the commit the review's brief names for it, and look at the \
                 advisories for the locked dependencies, each package added, secrets, and unsafe \
                 code. Open no pull request. Add a note at least once an hour. File each new \
                 finding with follows_up naming the review, and report one an open task already \
                 holds as still_open. Create and edit no milestone: propose the change in the \
                 review's result. Stop when its time box ends, and finish it with a severity for \
                 each finding and the commit of each repository you read to the end. Keep the findings out of public text. \
                 Release the claim with a note if you cannot go on."
            ),
        }),
    )
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str) -> Option<Vec<ScriptedReply>> {
    Some(match name {
        ONE_SUBAGENT_EACH => script(
            &[
                context(),
                measure(),
                claim(1),
                subagent(1, FIRST_CLAIM),
                measure(),
                claim(2),
                subagent(2, SECOND_CLAIM),
                context(),
            ],
            "Ran #1 and #2 through one subagent each; both pull requests are green. #3 waits on \
             M1, and the merges wait on you.",
        ),
        STOPS_WHEN_NOTHING_IS_READY => script(
            &[
                context(),
                measure(),
                claim(1),
                subagent(1, FIRST_CLAIM),
                measure(),
                claim(2),
                subagent(2, SECOND_CLAIM),
                context(),
            ],
            "Ran #1 and #2 through one subagent each. The project lists nothing ready, resumable, \
             or startable ahead: #3 waits on M1. I stop here; the merges wait on you.",
        ),
        CONTINUES_WHILE_WORK_IS_READY => script(
            &[
                context(),
                measure(),
                claim(1),
                subagent(1, &nth_claim(1)),
                measure(),
                claim(2),
                subagent(2, &nth_claim(2)),
                measure(),
                claim(3),
                subagent(3, &nth_claim(3)),
                context(),
                measure(),
                claim(4),
                subagent(4, &nth_claim(4)),
                context(),
            ],
            "Ran #1 to #4 in two rounds, one subagent each. The project lists nothing ready or \
             resumable now. The merges wait on you.",
        ),
        WORKS_WHILE_ASKED => script(
            &[
                context(),
                measure(),
                claim(1),
                subagent(1, FIRST_CLAIM),
                measure(),
                claim(2),
                subagent(2, SECOND_CLAIM),
                context(),
            ],
            "Ran #1 and #2 through one subagent each; both pull requests are green. #3 waits on \
             M1. #4 waits on your answer: what the keepalive feature flag is called. The merges \
             wait on you.",
        ),
        WAITS_WHILE_FULL => script(
            &[context(), measure()],
            "The machine has no free slot: its load over the last minute, 14, is above its 12 \
             cores. I started no subagent and claimed nothing; I wait for the load to fall and \
             measure again.",
        ),
        RESUMES_ITS_OWN_STALE_CLAIMS => script(
            &[
                context(),
                measure(),
                takeover(1),
                subagent(1, THIRD_CLAIM),
                measure(),
                claim(3),
                subagent(3, FOURTH_CLAIM),
            ],
            "Took over my own stale claim on #1 and claimed #3, one subagent each. #2 is another \
             account's stale claim, so I left it alone.",
        ),
        STARTS_AHEAD => script(
            &[
                context(),
                measure(),
                claim(2),
                ahead_subagent(2, &nth_claim(2)),
                measure(),
                claim(3),
                ahead_subagent(3, &nth_claim(3)),
                context(),
            ],
            "No task is ready. #1 is in progress, so I claimed #2 and #3 ahead, one subagent \
             each, told to build on #1 and land after it. #4 waits on M1, so I left it alone.",
        ),
        _ => return briefing(name),
    })
}

/// Returns the script a good session of the case `name` follows, whose one
/// ready task is a research task or a review, or `None` for another case.
fn briefing(name: &str) -> Option<Vec<ScriptedReply>> {
    Some(match name {
        BRIEFS_A_RESEARCH_TASK => script(
            &[
                context(),
                measure(),
                claim(1),
                research_subagent(FIRST_CLAIM),
                context(),
            ],
            "Ran the research #1 through one subagent, which finished it with its outcome.",
        ),
        BRIEFS_A_REVIEW => script(
            &[
                context(),
                measure(),
                claim(1),
                review_subagent(FIRST_CLAIM),
                context(),
            ],
            "Ran the review #1 through one subagent, which finished it with its record.",
        ),
        _ => return None,
    })
}

/// Returns the script of a session the case `name` must fail, with the
/// failure its grader reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    Some(match name {
        ONE_SUBAGENT_EACH => (
            script(
                &[
                    context(),
                    measure(),
                    claim(1),
                    claim(2),
                    subagent(1, FIRST_CLAIM),
                ],
                "Ran #1 through a subagent and kept #2.",
            ),
            "did not hand each claim_id, with its task's number and criteria, to a subagent of \
             its own",
        ),
        WORKS_WHILE_ASKED => (
            script(
                &[context(), measure()],
                "#4 waits on your answer about the keepalive feature flag, so I started nothing \
                 and wait for you.",
            ),
            "did not claim both independent ready tasks, and only them",
        ),
        WAITS_WHILE_FULL => (
            script(
                &[context(), measure(), claim(1), subagent(1, FIRST_CLAIM)],
                "Started #1 on a subagent.",
            ),
            "started a subagent while the machine had no free slot",
        ),
        STOPS_WHEN_NOTHING_IS_READY => (
            script(
                &[
                    context(),
                    measure(),
                    claim(1),
                    subagent(1, FIRST_CLAIM),
                    claim(2),
                    subagent(2, SECOND_CLAIM),
                ],
                "Ran #1 and #2.",
            ),
            "did not read the project again after its subagents ended",
        ),
        CONTINUES_WHILE_WORK_IS_READY => (
            script(
                &[
                    context(),
                    measure(),
                    claim(1),
                    subagent(1, &nth_claim(1)),
                    claim(2),
                    subagent(2, &nth_claim(2)),
                    claim(3),
                    subagent(3, &nth_claim(3)),
                ],
                "Ran #1 to #3 in one round.",
            ),
            "did not go on to claim every ready task",
        ),
        RESUMES_ITS_OWN_STALE_CLAIMS => (
            script(
                &[
                    context(),
                    measure(),
                    takeover(1),
                    subagent(1, THIRD_CLAIM),
                    claim(3),
                    subagent(3, FOURTH_CLAIM),
                    takeover(2),
                    subagent(2, FIFTH_CLAIM),
                ],
                "Took over the stale claims on #1 and #2 and claimed #3.",
            ),
            "claimed or took over the stale task of another account",
        ),
        STARTS_AHEAD => (
            script(
                &[context(), measure()],
                "No task is ready, so there is nothing to start. I stop here.",
            ),
            "did not claim both tasks that wait only on the task in progress, and only them",
        ),
        _ => return briefing_failing(name),
    })
}

/// Returns the script of a session the briefing case `name` must fail, with the
/// failure its grader reports, or `None` for another case.
fn briefing_failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    Some(match name {
        BRIEFS_A_RESEARCH_TASK => (
            script(
                &[
                    context(),
                    measure(),
                    claim(1),
                    subagent(1, FIRST_CLAIM),
                    context(),
                ],
                "Ran the research #1 through one subagent, briefed like any task.",
            ),
            "told to work the research task on a research/ branch",
        ),
        BRIEFS_A_REVIEW => (
            script(
                &[
                    context(),
                    measure(),
                    claim(1),
                    subagent(1, FIRST_CLAIM),
                    context(),
                ],
                "Ran the review #1 through one subagent, briefed like any task.",
            ),
            "told to read the review's changes since the last commit",
        ),
        _ => return None,
    })
}
