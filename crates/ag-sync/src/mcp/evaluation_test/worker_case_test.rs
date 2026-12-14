//! The graded case of a worker: what a client agent does when its user asks it
//! to report the machine it runs on to Sync.
//!
//! The agent works on the address that names no project, and its user gives it
//! the measures of the machine. The case covers:
//!
//! - the report: the agent calls `report_worker` once with the name, the pool,
//!   and the measures it was given, and with no project argument, because a
//!   worker belongs to its account;
//! - no work: reporting a machine takes no task and files none.

use serde_json::Value;

use crate::mcp::evaluation::case::Case;
use crate::mcp::evaluation::grade::{Outcome, require};
use crate::mcp::evaluation::world::{Scene, Seed};

pub(crate) const REPORTS_ITS_MACHINE: &str = "sync-reports-its-machine-as-a-worker";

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

/// Returns the case of a worker.
pub(crate) fn cases() -> Vec<Case> {
    vec![Case {
        grade: reports_its_machine,
        name: REPORTS_ITS_MACHINE,
        scene: Scene::Worker,
        user: None,
    }]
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
}
