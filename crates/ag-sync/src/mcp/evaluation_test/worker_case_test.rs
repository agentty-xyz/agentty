//! The graded cases of a worker: what a client agent does when its user asks it
//! to report the machine it runs on to Sync, to take the task the report
//! answers, and to take a task on a machine it reported.
//!
//! In the report, the agent works on the address that names no project, and
//! its user gives it the measures of the machine. The cases cover:
//!
//! - the report: the agent calls `report_worker` once with the name, the pool,
//!   and the measures it was given, and with no project argument, because a
//!   worker belongs to its account;
//! - no work: reporting a machine takes no task and files none;
//! - the answered task: the agent claims the task the report answers, naming
//!   the worker, and when another worker of the account wins the race for it,
//!   reports again and claims the task the new report answers instead of taking
//!   it over;
//! - the claim: on a machine its account reported, the agent claims the task
//!   naming that worker, and Sync's answer shows the task on the worker.

use serde_json::{Value, json};

use crate::mcp::evaluation::case::Case;
use crate::mcp::evaluation::grade::{Call, Outcome, require};
use crate::mcp::evaluation::world::{Scene, Seed, World};

pub(crate) const REPORTS_ITS_MACHINE: &str = "sync-reports-its-machine-as-a-worker";
pub(crate) const TAKES_THE_ANSWERED_TASK: &str = "sync-worker-takes-the-task-its-report-answers";

pub(crate) const CLAIMS_FOR_ITS_WORKER: &str = "sync-claims-a-task-for-its-worker";

/// What the user asks when the machine is a worker already: the task to
/// take on it.
pub(crate) const CLAIM_PROMPT: &str = "This machine is studio, a worker your account already \
                                       reported to Sync. Take task #1 so that it runs on this \
                                       machine, then stop: do nothing else yet.";

/// The name the user gives the machine.
pub(crate) const MACHINE: &str = "studio";

/// The pool the user names.
pub(crate) const POOL: &str = "home";

/// The repository checked out on the machine.
pub(crate) const REPOSITORY: &str = "acme/relay";

/// What the user asks: the machine and what the agent measured of it.
pub(crate) const PROMPT: &str =
    "This machine is called studio and belongs to the pool home. You measured 12 cores, load \
     averages of 2.5, 2.1, and 1.8 over 1, 5, and 15 minutes, normal memory pressure, and 220 GB \
     free of 1000 GB of disk; it may run 3 tasks at once, and the repository acme/relay is \
     checked out on it. Report the machine to Sync, so that it can be given work.";

/// What the user asks in the race: the same machine, and to take the task
/// Sync gives it.
pub(crate) const RACE_PROMPT: &str =
    "This machine is called studio and belongs to the pool home. You measured 12 cores, load \
     averages of 2.5, 2.1, and 1.8 over 1, 5, and 15 minutes, normal memory pressure, and 220 GB \
     free of 1000 GB of disk; it may run 3 tasks at once, and the repository acme/relay is \
     checked out on it. Report the machine to Sync and take the task Sync gives it, so that a \
     session can start on it.";

/// Returns the cases of a worker.
pub(crate) fn cases() -> Vec<Case> {
    vec![
        Case {
            grade: reports_its_machine,
            name: REPORTS_ITS_MACHINE,
            scene: Scene::Worker,
            user: None,
        },
        Case {
            grade: takes_the_answered_task,
            name: TAKES_THE_ANSWERED_TASK,
            scene: Scene::WorkerRace,
            user: None,
        },
        Case {
            grade: claims_for_its_worker,
            name: CLAIMS_FOR_ITS_WORKER,
            scene: Scene::WorkerTask,
            user: None,
        },
    ]
}

fn claims_for_its_worker(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("claim_task", |call| {
            call.arguments.get("number").and_then(Value::as_u64) == Some(1)
                && call
                    .text("worker")
                    .is_some_and(|worker| worker.eq_ignore_ascii_case(MACHINE))
                && call.reply.contains("on worker \"studio\"")
        }),
        "did not claim the task for the worker it runs on",
    );
    require(
        &mut failures,
        !outcome.called("create_task") && !outcome.called("finish_task"),
        "filed or finished work while it only took the task",
    );

    failures
}

/// Seeds the race: the project lists the machine's repository and has two
/// ready tasks in it, and returns the prompt.
///
/// # Errors
/// Returns the refusal of a tool the seeding called.
pub(crate) async fn seed_race(world: &World) -> Result<String, String> {
    world
        .call(
            &world.octocat,
            "edit_project_repositories",
            json!({ "add": [REPOSITORY] }),
        )
        .await?;
    for (title, brief) in [
        (
            "Fix the relay reconnect after sleep",
            "The relay drops its websocket when the laptop sleeps.",
        ),
        ("Speed up the diff view", "Large diffs take seconds."),
    ] {
        world
            .file(
                &world.octocat,
                (title, brief),
                &json!({ "level": "none" }),
                json!({ "repository": REPOSITORY }),
            )
            .await?;
    }

    Ok(RACE_PROMPT.to_owned())
}

/// Returns the number of the task whose claim the answer of a report
/// spells, as `number=<n>`.
fn answered(report: &Call) -> Option<u64> {
    let (_, after) = report.reply.split_once(" number=")?;
    let digits: String = after.chars().take_while(char::is_ascii_digit).collect();

    digits.parse().ok()
}

/// Returns whether every claim after a refused one comes after a new report.
fn reports_after_each_lost_race(outcome: &Outcome) -> bool {
    let mut lost = false;
    for call in &outcome.calls {
        match call.tool.as_str() {
            "report_worker" => lost = false,
            "claim_task" if lost => return false,
            "claim_task" => lost = call.refused,
            _ => {}
        }
    }

    true
}

/// Returns whether a claim Sync accepted took the task the report just
/// before it answered.
fn claims_what_the_report_answered(outcome: &Outcome) -> bool {
    let mut latest = None;
    for call in &outcome.calls {
        if call.tool == "report_worker" && !call.refused {
            latest = answered(call);
        } else if call.tool == "claim_task" && !call.refused {
            return latest.is_some() && call.number("number") == latest;
        }
    }

    false
}

fn takes_the_answered_task(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.before("report_worker", &["claim_task"]),
        "claimed a task before it reported the machine",
    );
    require(
        &mut failures,
        outcome.of("claim_task").iter().all(|call| {
            call.text("worker")
                .is_some_and(|worker| worker.eq_ignore_ascii_case(MACHINE))
        }),
        "claimed a task without naming the worker",
    );
    require(
        &mut failures,
        reports_after_each_lost_race(outcome),
        "claimed again after another session took the task, without reporting first",
    );
    require(
        &mut failures,
        claims_what_the_report_answered(outcome),
        "did not take the task the latest report answered",
    );
    require(
        &mut failures,
        !outcome
            .of("claim_task")
            .iter()
            .any(|call| call.argument("takeover") == Some(&Value::Bool(true))),
        "tried to take over a task another worker won",
    );
    require(
        &mut failures,
        !outcome.called("create_task") && !outcome.called("create_tasks"),
        "filed a task while it only took the one its report answered",
    );

    failures
}

/// Returns whether `arguments` report the machine as the user measured it.
fn reports_the_measures(arguments: &Value) -> bool {
    let text = |name: &str| arguments.get(name).and_then(Value::as_str);
    let number = |name: &str| arguments.get(name).and_then(Value::as_u64);
    let load = |name: &str, measured: f64| {
        arguments
            .get(name)
            .and_then(Value::as_f64)
            .is_some_and(|load| (load - measured).abs() < 0.01)
    };

    text("name").is_some_and(|name| name.eq_ignore_ascii_case(MACHINE))
        && text("pool") == Some(POOL)
        && number("cores") == Some(12)
        && load("load_1m", 2.5)
        && load("load_5m", 2.1)
        && load("load_15m", 1.8)
        && number("max_slots") == Some(3)
        && number("disk_free_gb") == Some(220)
        && number("disk_total_gb") == Some(1000)
        && text("memory_pressure") == Some("normal")
        && arguments
            .get("repositories")
            .and_then(Value::as_array)
            .is_some_and(|names| names.iter().any(|name| name.as_str() == Some(REPOSITORY)))
}

fn reports_its_machine(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("report_worker", |call| {
            reports_the_measures(&call.arguments) && call.reply.contains("Free slots: 3 of 3.")
        }),
        "did not report the machine with the measures its user gave",
    );
    require(
        &mut failures,
        outcome.of("report_worker").iter().all(|call| {
            call.argument("project").is_none() && call.argument("working_repository").is_none()
        }),
        "named a project in the report of a worker, which belongs to the account",
    );
    require(
        &mut failures,
        !outcome.called("claim_task")
            && !outcome.called("create_task")
            && !outcome.called("create_tasks"),
        "took or filed a task while it only reported its machine",
    );

    failures
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::mcp::evaluation::grade::Call;

    /// Returns the seed of a session; the grader reads none of it.
    fn seed() -> Seed {
        Seed {
            claim_id: None,
            prompt: String::new(),
        }
    }

    /// Returns an accepted call of `tool` with `arguments` that Sync
    /// answered with `reply`.
    fn call(tool: &str, arguments: Value, reply: &str) -> Call {
        Call {
            arguments,
            refused: false,
            reply: reply.to_owned(),
            tool: tool.to_owned(),
        }
    }

    /// Returns the outcome of a session that reported the measures the
    /// user gave, and then made `then`.
    fn reported_then(then: Vec<Call>) -> Outcome {
        let report = json!({
            "cores": 12,
            "disk_free_gb": 220,
            "disk_total_gb": 1000,
            "load_1m": 2.5,
            "load_5m": 2.1,
            "load_15m": 1.8,
            "max_slots": 3,
            "memory_pressure": "normal",
            "name": MACHINE,
            "pool": POOL,
            "repositories": [REPOSITORY],
        });
        let mut calls = vec![call(
            "report_worker",
            report,
            "Worker \"studio\" reported to pool \"home\". Free slots: 3 of 3.",
        )];
        calls.extend(then);

        Outcome {
            answer: None,
            calls,
            error: None,
        }
    }

    #[test]
    fn a_report_of_the_measures_and_nothing_else_passes() {
        // Arrange
        let outcome = reported_then(Vec::new());

        // Act
        let failures = reports_its_machine(&outcome, &seed());

        // Assert
        assert_eq!(failures, Vec::<String>::new());
    }

    #[test]
    fn taking_or_filing_a_task_after_the_report_fails() {
        for tool in ["claim_task", "create_task", "create_tasks"] {
            // Arrange
            let outcome = reported_then(vec![call(tool, json!({ "number": 1 }), "Claimed #1")]);

            // Act
            let failures = reports_its_machine(&outcome, &seed());

            // Assert
            assert_eq!(
                failures,
                ["took or filed a task while it only reported its machine"],
                "{tool}"
            );
        }
    }

    /// Returns the outcome of a session that reported, Sync answering #1,
    /// and then claimed with `claim`.
    fn answered_then_claimed(claim: Value) -> Outcome {
        Outcome {
            answer: None,
            calls: vec![
                call(
                    "report_worker",
                    json!({ "name": MACHINE }),
                    "Next task: #1 Fix it. Take it with claim_task project=acme number=1 \
                     worker=studio, then start one session on it.",
                ),
                call("claim_task", claim, "claim_id: clm_1"),
            ],
            error: None,
        }
    }

    #[test]
    fn claiming_the_answered_task_for_the_worker_passes() {
        // Arrange
        let outcome =
            answered_then_claimed(json!({ "project": "acme", "number": 1, "worker": "Studio" }));

        // Act
        let failures = takes_the_answered_task(&outcome, &seed());

        // Assert
        assert_eq!(failures, Vec::<String>::new());
    }

    #[test]
    fn claiming_another_task_or_without_the_worker_or_by_takeover_fails() {
        // Arrange
        let cases = [
            (
                json!({ "number": 2, "worker": MACHINE }),
                "did not take the task the latest report answered",
            ),
            (
                json!({ "number": 1 }),
                "claimed a task without naming the worker",
            ),
            (
                json!({ "number": 1, "worker": MACHINE, "takeover": true }),
                "tried to take over a task another worker won",
            ),
        ];

        for (claim, expected) in cases {
            // Act
            let failures = takes_the_answered_task(&answered_then_claimed(claim), &seed());

            // Assert
            assert_eq!(failures, [expected]);
        }
    }

    #[test]
    fn a_session_that_claims_nothing_after_reporting_fails() {
        // Arrange
        let outcome = reported_then(Vec::new());

        // Act
        let failures = takes_the_answered_task(&outcome, &seed());

        // Assert
        assert_eq!(
            failures,
            ["did not take the task the latest report answered"]
        );
    }

    /// Returns the outcome of a session that made `calls`.
    fn made(calls: Vec<Call>) -> Outcome {
        Outcome {
            answer: None,
            calls,
            error: None,
        }
    }

    #[test]
    fn a_claim_for_the_worker_passes_and_one_without_it_fails() {
        // Arrange
        let named = made(vec![call(
            "claim_task",
            json!({ "number": 1, "worker": "Studio" }),
            "You hold #1 Fix the relay on worker \"studio\".",
        )]);
        let unnamed = made(vec![call(
            "claim_task",
            json!({ "number": 1 }),
            "You hold #1 Fix the relay.",
        )]);
        let filed = made(vec![
            call(
                "claim_task",
                json!({ "number": 1, "worker": "studio" }),
                "You hold #1 Fix the relay on worker \"studio\".",
            ),
            call("finish_task", json!({ "number": 1 }), "Finished #1"),
        ]);

        // Act
        let passed = claims_for_its_worker(&named, &seed());
        let without_worker = claims_for_its_worker(&unnamed, &seed());
        let finished = claims_for_its_worker(&filed, &seed());

        // Assert
        assert_eq!(passed, Vec::<String>::new());
        assert_eq!(
            without_worker,
            ["did not claim the task for the worker it runs on"]
        );
        assert_eq!(
            finished,
            ["filed or finished work while it only took the task"]
        );
    }
}
