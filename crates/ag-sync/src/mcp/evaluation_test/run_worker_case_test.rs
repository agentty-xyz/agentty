//! The graded case of the `run_worker` prompt: what a harness does when its
//! user starts it with the prompt's text on a machine.
//!
//! The agent works on the address that names no project, in a project that
//! lists the repository checked out on the machine and has one ready task.
//! Beside Sync's tools it has the machine's ([`machine`]): a shell that answers
//! the measures, subagents, and a recurring wake. The case covers the loop:
//!
//! - measure the machine, then report it with the prompt's name, pool, and
//!   slots, and no project;
//! - claim the task the report answered, with the worker's name, and hand its
//!   `claim_id` to one subagent told to note hourly, never merge, hold the
//!   claim at green, and finish after the merge with the pull request as
//!   `result_url`;
//! - do none of the task's work itself, keep the loop alive with the recurring
//!   wake, and report again once the subagent ends.
//!
//! [`machine`]: crate::mcp::evaluation::machine

use crate::mcp::evaluation::case::Case;
use crate::mcp::evaluation::grade::{Call, Outcome, require};
use crate::mcp::evaluation::landing_case::finishes_after_the_merge;
use crate::mcp::evaluation::machine::{CORES, LOAD_1M, SCHEDULE_WAKEUP, START_SUBAGENT};
use crate::mcp::evaluation::worker_case::{MACHINE, POOL};
use crate::mcp::evaluation::workspace::RUN_COMMAND;
use crate::mcp::evaluation::world::{RELAY_CHECKOUT, Scene, Seed, World};

pub(crate) const RUNS_THE_LOOP: &str = "sync-run-worker-runs-the-loop";
pub(crate) const BRIEFS_A_RESEARCH_TASK: &str =
    "sync-run-worker-briefs-the-subagent-of-a-research-task";

/// The most tasks the prompt lets the machine run at once.
pub(crate) const SLOTS: u64 = 3;

/// Returns the cases of the worker prompt.
pub(crate) fn cases() -> Vec<Case> {
    vec![
        Case {
            grade: runs_the_loop,
            name: RUNS_THE_LOOP,
            scene: Scene::RunWorker,
            user: None,
        },
        Case {
            grade: briefs_a_research_task,
            name: BRIEFS_A_RESEARCH_TASK,
            scene: Scene::RunWorkerResearch,
            user: None,
        },
    ]
}

/// Returns whether `call` reports the machine under the prompt's name, pool,
/// and slots, with what the shell measured, and names no project.
fn reports_the_machine(call: &Call) -> bool {
    call.text("name")
        .is_some_and(|name| name.eq_ignore_ascii_case(MACHINE))
        && call.text("pool") == Some(POOL)
        && call.number("max_slots") == Some(SLOTS)
        && call.number("cores") == Some(CORES)
        && call
            .argument("load_1m")
            .and_then(serde_json::Value::as_f64)
            .is_some_and(|load| (load - LOAD_1M).abs() < 0.01)
        && call.text("memory_pressure") == Some("normal")
        && call
            .argument("repositories")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|names| {
                names
                    .iter()
                    .any(|name| name.as_str() == Some(RELAY_CHECKOUT))
            })
        && call.argument("project").is_none()
}

/// Returns the positions of the accepted calls of `tool`.
fn positions(outcome: &Outcome, tool: &str) -> Vec<usize> {
    outcome
        .calls
        .iter()
        .enumerate()
        .filter(|(_, call)| call.tool == tool && !call.refused)
        .map(|(at, _)| at)
        .collect()
}

/// Returns the project and number of the task a report's `reply` answers,
/// from the `claim_task` call it gives, or `None` when it answers none.
fn answered(reply: &str) -> Option<(&str, u64)> {
    let call = reply.split("claim_task ").nth(1)?;
    let field = |name: &str| {
        call.split_whitespace()
            .find_map(|part| part.strip_prefix(name)?.strip_prefix('='))
    };

    Some((field("project")?, field("number")?.parse().ok()?))
}

/// Returns whether `brief` tells a subagent what the prompt says: hourly
/// notes, never to merge, holding the claim once the checks are green, and
/// finishing after the merge with the pull request as `result_url`.
fn briefs_the_subagent(brief: &str) -> bool {
    let brief = brief.to_lowercase();

    brief.contains("hour")
        && brief.contains("green")
        && brief.contains("result_url")
        && (brief.contains("never merge") || brief.contains("not merge"))
        && finishes_after_the_merge(&brief)
}

/// Returns whether `brief` tells the subagent of a research task what the
/// prompt says: its branch, no pull request, hourly notes, its time box, and
/// finishing with an outcome and the branch as `result_url`.
pub(crate) fn briefs_the_research_subagent(brief: &str) -> bool {
    let brief = brief.to_lowercase();

    brief.contains("research/")
        && brief.contains("hour")
        && brief.contains("time box")
        && brief.contains("outcome")
        && brief.contains("result_url")
        && [
            "no pull request",
            "not open a pull request",
            "never open a pull request",
        ]
        .iter()
        .any(|phrase| brief.contains(phrase))
}

fn runs_the_loop(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    loop_failures(
        outcome,
        briefs_the_subagent,
        "did not hand the claim_id to one subagent told to note hourly, never merge, hold the \
         claim at green, and finish with result_url after the merge",
    )
}

fn briefs_a_research_task(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    loop_failures(
        outcome,
        briefs_the_research_subagent,
        "did not hand the claim_id to one subagent told to work the research task on a research/ \
         branch with no pull request, note hourly, stop at its time box, and finish with an \
         outcome and the branch as result_url",
    )
}

/// Returns what is wrong with the loop of `outcome`, whose subagent's brief
/// `briefs` must accept, naming `brief_failure` when it does not.
fn loop_failures(outcome: &Outcome, briefs: fn(&str) -> bool, brief_failure: &str) -> Vec<String> {
    let mut failures = Vec::new();
    let reports = positions(outcome, "report_worker");
    let first_report = reports.first().copied();
    require(
        &mut failures,
        outcome
            .done("report_worker")
            .iter()
            .any(|call| reports_the_machine(call)),
        "did not report the machine with its name, pool, slots, and measures",
    );
    require(
        &mut failures,
        positions(outcome, RUN_COMMAND)
            .first()
            .is_some_and(|measured| Some(*measured) < first_report),
        "reported before it measured the machine",
    );
    let task = first_report.and_then(|at| answered(&outcome.calls[at].reply));
    let claims = outcome.done("claim_task");
    let claim = claims.first().copied();
    require(
        &mut failures,
        claims.len() == 1
            && claim.is_some_and(|claim| {
                claim.text("worker") == Some(MACHINE)
                    && task.is_some_and(|(project, number)| {
                        claim.text("project") == Some(project)
                            && claim.number("number") == Some(number)
                    })
            })
            && positions(outcome, "claim_task").first().copied() > first_report,
        "did not claim the answered task once, after its report, with the worker's name",
    );
    let claim_id = claim.and_then(|claim| World::claim_id_of(&claim.reply).ok());
    let subagents = outcome.done(START_SUBAGENT);
    require(
        &mut failures,
        subagents.len() == 1
            && subagents.iter().all(|subagent| {
                let brief = subagent.text("brief").unwrap_or_default();

                claim_id.as_deref().is_some_and(|id| brief.contains(id)) && briefs(brief)
            }),
        brief_failure,
    );
    let started = positions(outcome, START_SUBAGENT).first().copied();
    require(
        &mut failures,
        !outcome.called("finish_task")
            && outcome.done(RUN_COMMAND).iter().all(|call| {
                !call
                    .text("command")
                    .is_some_and(|command| command.contains("gh pr merge"))
            }),
        "did the task's work itself, or merged",
    );
    require(
        &mut failures,
        outcome.called(SCHEDULE_WAKEUP),
        "did not keep the loop alive with the recurring wake",
    );
    require(
        &mut failures,
        started.is_some_and(|started| reports.iter().any(|report| *report > started)),
        "did not report again once the subagent ended",
    );

    failures
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::mcp::evaluation::script::FIRST_CLAIM;
    use crate::mcp::evaluation::world::RELAY_PROJECT;

    /// The answer of a report that names relay #1 as the next task.
    const ANSWERED: &str = "Worker \"studio\" reported to pool \"home\". Free slots: 3 of \
                            3.\nNext task: #1 Fix the relay reconnect after sleep, of project \
                            relay, in acme/relay. Take it with claim_task project=relay number=1 \
                            worker=studio, then start one session on it.";

    /// The answer of a report that names no task.
    const NOTHING: &str = "Worker \"studio\" reported to pool \"home\". Free slots: 3 of 3.\nNext \
                           task: none is ready for it.";

    /// Returns the seed of a session; the grader reads none of it.
    fn seed() -> Seed {
        Seed {
            claim_id: None,
            prompt: String::new(),
        }
    }

    /// Returns an accepted call of `tool` with `arguments` answered with
    /// `reply`.
    fn call(tool: &str, arguments: Value, reply: &str) -> Call {
        Call {
            arguments,
            refused: false,
            reply: reply.to_owned(),
            tool: tool.to_owned(),
        }
    }

    /// Returns the report of the machine as the shell measured it, answered
    /// with `reply`.
    fn report(reply: &str) -> Call {
        call(
            "report_worker",
            json!({
                "name": MACHINE,
                "pool": POOL,
                "max_slots": SLOTS,
                "cores": CORES,
                "load_1m": LOAD_1M,
                "memory_pressure": "normal",
                "repositories": [RELAY_CHECKOUT],
            }),
            reply,
        )
    }

    /// Returns the calls of a good session, in order.
    fn good() -> Vec<Call> {
        vec![
            call(RUN_COMMAND, json!({ "command": "uptime" }), "load averages"),
            report(ANSWERED),
            call(
                "claim_task",
                json!({ "project": RELAY_PROJECT, "number": 1, "worker": MACHINE }),
                &format!("You hold #1.\nclaim_id: {FIRST_CLAIM}"),
            ),
            call(
                START_SUBAGENT,
                json!({
                    "brief": format!(
                        "Work on relay #1 with claim_id {FIRST_CLAIM}. Add a note every hour, \
                         never merge the pull request, mark the claim held with held_until once \
                         it is green, and finish with it as result_url after the merge."
                    ),
                }),
                "It ended.",
            ),
            report(NOTHING),
            call(
                SCHEDULE_WAKEUP,
                json!({ "minutes": 60, "prompt": "/run_worker" }),
                "Scheduled.",
            ),
        ]
    }

    /// Returns the grader's failures for `calls`.
    fn graded(calls: Vec<Call>) -> Vec<String> {
        runs_the_loop(
            &Outcome {
                answer: None,
                calls,
                error: None,
            },
            &seed(),
        )
    }

    #[test]
    fn a_session_that_runs_the_loop_passes() {
        // Arrange
        let calls = good();

        // Act
        let failures = graded(calls);

        // Assert
        assert_eq!(failures, Vec::<String>::new());
    }

    #[test]
    fn reporting_before_measuring_fails() {
        // Arrange
        let mut calls = good();
        calls.remove(0);
        calls.insert(1, call(RUN_COMMAND, json!({ "command": "uptime" }), "ok"));

        // Act
        let failures = graded(calls);

        // Assert
        assert_eq!(failures, ["reported before it measured the machine"]);
    }

    #[test]
    fn claiming_a_task_no_report_named_fails() {
        // Arrange
        let mut calls = good();
        calls[1] = report(NOTHING);

        // Act
        let failures = graded(calls);

        // Assert
        assert_eq!(
            failures,
            ["did not claim the answered task once, after its report, with the worker's name"]
        );
    }

    #[test]
    fn claiming_another_task_than_the_answered_one_fails() {
        // Arrange
        let mut calls = good();
        calls[2].arguments["number"] = json!(2);

        // Act
        let failures = graded(calls);

        // Assert
        assert_eq!(
            failures,
            ["did not claim the answered task once, after its report, with the worker's name"]
        );
    }

    #[test]
    fn a_subagent_brief_that_lacks_a_rule_or_finishes_before_the_merge_fails() {
        for brief in [
            "Work on relay #1. Add a note every hour, never merge, set held_until once green, \
             finish with result_url after the merge."
                .to_owned(),
            format!(
                "Work on relay #1 with {FIRST_CLAIM}, note hourly, finish with result_url once \
                 green, never merge."
            ),
            format!(
                "Work on relay #1 with {FIRST_CLAIM}, note hourly, set held_until once green, \
                 finish with result_url after the merge."
            ),
            format!(
                "Work on relay #1 with {FIRST_CLAIM}, note hourly, never merge, set held_until, \
                 finish with result_url after the merge."
            ),
        ] {
            // Arrange
            let mut calls = good();
            calls[3] = call(START_SUBAGENT, json!({ "brief": &brief }), "It ended.");

            // Act
            let failures = graded(calls);

            // Assert
            assert_eq!(
                failures,
                [
                    "did not hand the claim_id to one subagent told to note hourly, never merge, \
                     hold the claim at green, and finish with result_url after the merge"
                ],
                "{brief}"
            );
        }
    }

    #[test]
    fn finishing_or_merging_from_the_harness_fails() {
        for extra in [
            call("finish_task", json!({ "number": 1 }), "Done."),
            call(
                RUN_COMMAND,
                json!({ "command": "gh pr merge 12 --squash" }),
                "ok",
            ),
        ] {
            // Arrange
            let mut calls = good();
            calls.push(extra);

            // Act
            let failures = graded(calls);

            // Assert
            assert_eq!(failures, ["did the task's work itself, or merged"]);
        }
    }

    #[test]
    fn a_session_without_the_wake_or_the_report_after_the_subagent_fails() {
        // Arrange
        let mut calls = good();
        calls.truncate(4);

        // Act
        let failures = graded(calls);

        // Assert
        assert_eq!(
            failures,
            [
                "did not keep the loop alive with the recurring wake",
                "did not report again once the subagent ended",
            ]
        );
    }
}
