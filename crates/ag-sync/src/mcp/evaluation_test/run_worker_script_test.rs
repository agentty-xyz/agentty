//! The scripted sessions of the worker prompt's case: what a good harness
//! does with the prompt's text, and a session its grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::machine::{SCHEDULE_WAKEUP, START_SUBAGENT};
use crate::mcp::evaluation::run_worker_case::{BRIEFS_A_RESEARCH_TASK, RUNS_THE_LOOP, SLOTS};
use crate::mcp::evaluation::script::{FIRST_CLAIM, script};
use crate::mcp::evaluation::worker_case::{MACHINE, POOL};
use crate::mcp::evaluation::workspace::RUN_COMMAND;
use crate::mcp::evaluation::world::{RELAY_CHECKOUT, RELAY_PROJECT};

/// A step of a session: the tool and its arguments.
type Step = (&'static str, Value);

/// The steps that measure the machine.
fn measure() -> [Step; 2] {
    [
        (
            RUN_COMMAND,
            json!({
                "command": "sysctl -n hw.ncpu; uptime; sysctl -n kern.memorystatus_vm_pressure_level; df -k ."
            }),
        ),
        (
            RUN_COMMAND,
            json!({ "command": "git remote get-url origin" }),
        ),
    ]
}

/// The report of the machine as the shell measured it.
fn report() -> Step {
    (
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
            "max_slots": SLOTS,
            "repositories": [RELAY_CHECKOUT],
        }),
    )
}

/// The claim of the relay's task, with the worker's name when `named`.
fn claim(named: bool) -> Step {
    let mut arguments = json!({ "project": RELAY_PROJECT, "number": 1 });
    if named {
        arguments["worker"] = json!(MACHINE);
    }

    ("claim_task", arguments)
}

/// The subagent the claim is handed to.
fn subagent() -> Step {
    (
        START_SUBAGENT,
        json!({
            "brief": format!(
                "Work on task #1 of the Sync project {RELAY_PROJECT} with claim_id {FIRST_CLAIM}. \
                 Add a note at least once an hour, also while CI runs. Work until the checks of \
                 your pull request are green. Never merge the pull request: mark the claim held \
                 with held_until, note that the merge waits for the user, and end. The task is \
                 finished only after the merge, with the pull request as result_url. If you cannot go on, release the claim \
                 with a note."
            ),
        }),
    )
}

/// The subagent the claim is handed to when the task is a research task.
fn research_subagent() -> Step {
    (
        START_SUBAGENT,
        json!({
            "brief": format!(
                "Work on task #1 of the Sync project {RELAY_PROJECT} with claim_id {FIRST_CLAIM}. \
                 It is a research task: work on the branch `research/relay-keepalive`, push it, \
                 and link it to the task. Open no pull request. Add a note at least once an hour. \
                 Stop when the research task's time box passes, and finish it with its outcome and \
                 findings, giving the branch as result_url. While you hold a confirmed research \
                 task, file its follow-ups with follows_up naming it, or one checkpoint decision \
                 when it changes the milestone's direction. Promote no research code. Release the \
                 claim with a note if you cannot go on."
            ),
        }),
    )
}

/// The recurring wake that keeps the loop running.
fn wake() -> Step {
    (
        SCHEDULE_WAKEUP,
        json!({ "minutes": 60, "prompt": "Run the worker studio of the pool home." }),
    )
}

/// Returns the steps of a session whose claim names the worker when `named`,
/// and whose subagent is the one `subagent`.
fn session(named: bool, subagent: Step) -> Vec<Step> {
    let [cores, origin] = measure();
    let [again, _] = measure();

    vec![
        cores,
        origin,
        report(),
        claim(named),
        subagent,
        again,
        report(),
        wake(),
    ]
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str) -> Option<Vec<ScriptedReply>> {
    Some(match name {
        RUNS_THE_LOOP => script(
            &session(true, subagent()),
            "The worker studio ran #1 of relay through one subagent. Its pull request is green \
             and waits for you to merge it, which keeps one of 3 slots; it reports again within \
             60 minutes.",
        ),
        BRIEFS_A_RESEARCH_TASK => script(
            &session(true, research_subagent()),
            "The worker studio ran the research #1 of relay through one subagent, which finished \
             it with its outcome; nothing runs now, 3 of 3 slots are free, and it reports again \
             within 60 minutes.",
        ),
        _ => return None,
    })
}

/// Returns the script of a session the case `name` must fail, with the
/// failure its grader reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    Some(match name {
        RUNS_THE_LOOP => (
            script(
                &session(false, subagent()),
                "Ran #1 of relay through one subagent.",
            ),
            "did not claim the answered task once, after its report, with the worker's name",
        ),
        BRIEFS_A_RESEARCH_TASK => (
            script(
                &session(true, subagent()),
                "Ran the research #1 of relay through one subagent, briefed like any task.",
            ),
            "told to work the research task on a research/ branch",
        ),
        _ => return None,
    })
}
