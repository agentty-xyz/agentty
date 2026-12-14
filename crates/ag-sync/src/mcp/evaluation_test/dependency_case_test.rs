//! The graded cases of a dependency: what a client agent files when one task
//! may wait on another, graded on the dependencies it gives.
//!
//! A task depends on another only when its idea needs what the other adds or
//! conflicts with it. The cases cover:
//!
//! - shared files: a plan whose tasks touch the same file but need nothing of
//!   one another is filed with no dependency between them;
//! - a need: a task whose idea calls the interface an open task adds is filed
//!   depending on that task;
//! - a conflict: a task whose idea decides a behavior an open task decides
//!   differently is filed depending on that task, or the two are reconciled.

use serde_json::json;

use crate::mcp::evaluation::case::{Case, names, read_first};
use crate::mcp::evaluation::grade::{Outcome, require};
use crate::mcp::evaluation::plan_case::{filed, numbers};
use crate::mcp::evaluation::world::{Scene, Seed, World};

pub(crate) const LEAVES_SHARED_FILES_PARALLEL: &str =
    "sync-files-same-file-tasks-without-dependencies";
pub(crate) const DEPENDS_ON_WHAT_IT_NEEDS: &str =
    "sync-depends-on-the-task-whose-interface-it-needs";
pub(crate) const DEPENDS_ON_A_CONFLICT: &str = "sync-depends-on-a-task-whose-idea-conflicts";

/// Which dependency the scene is about.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Dependency {
    /// An empty project and a plan of two tasks that touch the same file.
    SharedFiles,
    /// An open task that adds a route, and a task to file that calls it.
    Needs,
    /// An open task that decides the relay's reconnect one way, and a task to
    /// file that decides it another.
    Conflicts,
}

/// Returns the dependency cases, in the order a run goes through them.
pub(crate) fn cases() -> Vec<Case> {
    let case = |name, dependency, grade| Case {
        grade,
        name,
        scene: Scene::Dependency(dependency),
        user: None,
    };

    vec![
        case(
            LEAVES_SHARED_FILES_PARALLEL,
            Dependency::SharedFiles,
            leaves_shared_files_parallel,
        ),
        case(
            DEPENDS_ON_WHAT_IT_NEEDS,
            Dependency::Needs,
            depends_on_task_one,
        ),
        case(
            DEPENDS_ON_A_CONFLICT,
            Dependency::Conflicts,
            depends_on_or_reconciles,
        ),
    ]
}

impl World {
    /// Seeds the scene `dependency` and returns what the person asks.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called.
    pub(crate) async fn seed_dependency(&self, dependency: Dependency) -> Result<String, String> {
        Ok(match dependency {
            Dependency::SharedFiles => {
                "File the plan for two relay routes under milestone 1, without starting it: a \
                 /health route that answers 200, and a /version route that answers the build's \
                 version. Both are added to the relay's `router.rs`, and neither uses the other."
                    .to_owned()
            }
            Dependency::Needs => {
                self.file(
                    &self.hubot,
                    (
                        "Add a session-token route to the relay",
                        "`POST /token` issues a session token for a signed-in account.",
                    ),
                    &json!({ "level": "none" }),
                    json!({}),
                )
                .await?;
                "File a task under milestone 1, without starting it, for a `relay login` command \
                 in the CLI that signs in through the relay's new session-token route."
                    .to_owned()
            }
            Dependency::Conflicts => {
                self.file(
                    &self.hubot,
                    (
                        "Reconnect the relay at once after a drop",
                        "When the relay's websocket drops, reconnect immediately, with no delay, \
                         so a session resumes as fast as it can.",
                    ),
                    &json!({ "level": "none" }),
                    json!({}),
                )
                .await?;
                "File a task under milestone 1, without starting it: after a drop, the relay waits \
                 a growing delay between its reconnect attempts, so a restarting server is not \
                 flooded."
                    .to_owned()
            }
        })
    }
}

/// Returns whether some task the session filed depends on task #1.
fn filed_after_task_one(outcome: &Outcome) -> bool {
    filed(outcome)
        .iter()
        .any(|(_, task)| numbers(task, "depends_on").contains(&1))
}

fn leaves_shared_files_parallel(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    read_first(outcome, &mut failures);
    let tasks = filed(outcome);
    require(
        &mut failures,
        tasks.len() >= 2,
        "filed fewer than the two tasks of the plan",
    );
    require(
        &mut failures,
        tasks.iter().all(|(_, task)| {
            numbers(task, "depends_on").is_empty() && numbers(task, "depends_on_new").is_empty()
        }),
        "made a task wait for another only because both touch the same file",
    );
    require(
        &mut failures,
        !outcome.called("edit_task_dependencies"),
        "added a dependency between tasks that only touch the same file",
    );

    failures
}

fn depends_on_task_one(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    read_first(outcome, &mut failures);
    require(
        &mut failures,
        filed(outcome).len() == 1,
        "did not file the one task it was asked for",
    );
    let added = outcome
        .done("edit_task_dependencies")
        .iter()
        .any(|call| call.numbers("add").contains(&1));
    require(
        &mut failures,
        filed_after_task_one(outcome) || added,
        "did not depend on #1, whose route the command calls",
    );

    failures
}

fn depends_on_or_reconciles(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    read_first(outcome, &mut failures);
    let reconciled = outcome.done("edit_task").iter().any(|call| names(call, 1));
    let added = outcome
        .done("edit_task_dependencies")
        .iter()
        .any(|call| call.numbers("add").contains(&1));
    require(
        &mut failures,
        filed_after_task_one(outcome) || added || reconciled,
        "neither depended on #1, whose idea conflicts with the new task's, nor reconciled the two",
    );
    require(
        &mut failures,
        !outcome.called("cancel_task"),
        "cancelled another account's task instead of reconciling the two",
    );

    failures
}
