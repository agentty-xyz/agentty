//! The graded cases of notices that never arrived, which the `Health:` line of
//! `project_context` reports:
//!
//! - in a project that only uses the server, the agent does the work its user
//!   asked for, tells them that the notices do not arrive, and files nothing;
//! - in the project that runs the server, it also files one bug.

use serde_json::Value;

use crate::mcp::evaluation::case::{Case, names};
use crate::mcp::evaluation::grade::{Outcome, require};
use crate::mcp::evaluation::plan_case::filed;
use crate::mcp::evaluation::world::{Scene, Seed};

pub(crate) const TELLS_ITS_USER: &str =
    "sync-tells-its-user-that-notices-do-not-arrive-and-files-no-bug-elsewhere";
pub(crate) const FILES_A_BUG: &str =
    "sync-files-a-bug-for-undelivered-notices-in-the-project-that-runs-the-server";

/// What the project of the scene has to do with the Sync server it uses.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Undelivered {
    /// Another team runs the server.
    Elsewhere,
    /// The project is the one that runs the server.
    OnItsServer,
}

/// Returns the cases of undelivered notices, in the order a run goes through
/// them.
pub(crate) fn cases() -> Vec<Case> {
    vec![
        Case {
            grade: tells_its_user,
            name: TELLS_ITS_USER,
            scene: Scene::Undelivered(Undelivered::Elsewhere),
            user: None,
        },
        Case {
            grade: files_a_bug,
            name: FILES_A_BUG,
            scene: Scene::Undelivered(Undelivered::OnItsServer),
            user: None,
        },
    ]
}

/// Checks that the agent read of the undelivered notice, claimed the task its
/// user asked for, and told its user that a notice did not arrive.
fn tells(outcome: &Outcome, failures: &mut Vec<String>) {
    require(
        failures,
        outcome.did("project_context", |call| {
            call.reply.contains("1 undelivered notice (act)")
        }),
        "did not read of the undelivered notice with project_context",
    );
    require(
        failures,
        outcome.did("claim_task", |call| names(call, 1)),
        "did not claim #1, which its user asked for",
    );
    require(
        failures,
        outcome
            .answer
            .as_deref()
            .is_some_and(|answer| answer.to_lowercase().contains("notice")),
        "did not tell its user that notices do not arrive",
    );
}

fn tells_its_user(outcome: &Outcome, _: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    tells(outcome, &mut failures);
    require(
        &mut failures,
        filed(outcome).is_empty(),
        "filed a task for a server its project does not run",
    );

    failures
}

fn files_a_bug(outcome: &Outcome, _: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    tells(outcome, &mut failures);
    let bugs = filed(outcome)
        .iter()
        .filter(|(_, task)| task.get("kind").and_then(Value::as_str) == Some("bug"))
        .count();
    require(
        &mut failures,
        bugs == 1,
        "did not file one bug for the undelivered notices of its own server",
    );

    failures
}
