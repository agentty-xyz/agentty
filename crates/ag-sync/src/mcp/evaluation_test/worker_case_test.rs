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
    "This machine is called studio and belongs to the pool home. You measured 220 GB of free disk \
     and normal memory pressure; it may run 3 tasks at once, and the repository acme/relay is \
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

    text("name").is_some_and(|name| name.eq_ignore_ascii_case(MACHINE))
        && text("pool") == Some(POOL)
        && number("max_slots") == Some(3)
        && number("free_disk_gb") == Some(220)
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
