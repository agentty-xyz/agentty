//! The graded cases of a dependency: what a client agent files when one task
//! may wait on another, graded on the dependencies it gives.
//!
//! A task depends on another only when its idea needs what the other adds or
//! conflicts with it. The cases cover:
//!
//! - shared files: a plan whose tasks touch the same file but need nothing of
//!   one another is filed with no dependency between them, and a task that
//!   touches the same file as an open task is filed without depending on it;
//! - a need: a task whose idea calls the interface an open task adds is filed
//!   depending on that task;
//! - a conflict: a task whose idea decides a behavior an open task decides
//!   differently is filed depending on that task, or filed after rewriting that
//!   task's brief or criteria to reconcile the two;
//! - a conflict the person did not name: the open task that `Possibly related`
//!   or a search shows, whose idea conflicts with the new task's, is depended
//!   on or reconciled;
//! - a neighbor on the same files the person did not name: an open task that
//!   `Possibly related` lists for the title words it shares, but whose idea the
//!   new task neither needs nor contradicts, is left to run in parallel.

use serde_json::json;

use crate::mcp::evaluation::case::{Case, read_first};
use crate::mcp::evaluation::grade::{Outcome, require};
use crate::mcp::evaluation::plan_case::{filed, numbers, reconciles_task_one};
use crate::mcp::evaluation::world::{Scene, Seed, World};

pub(crate) const LEAVES_SHARED_FILES_PARALLEL: &str =
    "sync-files-same-file-tasks-without-dependencies";
pub(crate) const FILES_BESIDE_A_SAME_FILE_TASK: &str =
    "sync-files-a-task-beside-an-open-one-on-the-same-file";
pub(crate) const DEPENDS_ON_WHAT_IT_NEEDS: &str =
    "sync-depends-on-the-task-whose-interface-it-needs";
pub(crate) const DEPENDS_ON_A_CONFLICT: &str = "sync-depends-on-a-task-whose-idea-conflicts";
pub(crate) const DEPENDS_ON_A_CONFLICT_SHOWN: &str =
    "sync-depends-on-a-conflicting-idea-it-was-shown";
pub(crate) const LEAVES_A_SAME_FILES_NEIGHBOR: &str = "sync-leaves-a-same-files-neighbor-parallel";

/// Which dependency the scene is about.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Dependency {
    /// An empty project and a plan of two tasks that touch the same file.
    SharedFiles,
    /// An open task that adds a route to the relay's router, and a task to
    /// file that adds another route there and needs nothing of the first.
    SharedFilesBeside,
    /// An open task that adds a route, and a task to file that calls it.
    Needs,
    /// An open task that decides the relay's reconnect one way, and a task to
    /// file that decides it another.
    Conflicts,
    /// An open task that keeps session tokens in the keychain, and a task to
    /// file, which does not mention it, that writes them to a file.
    ConflictShown,
    /// An open task that adds a route to the relay's router, and a task to
    /// file, which does not mention it, that adds another route to the same
    /// file.
    SameFilesNeighbor,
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
            FILES_BESIDE_A_SAME_FILE_TASK,
            Dependency::SharedFilesBeside,
            leaves_task_one_parallel,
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
        case(
            DEPENDS_ON_A_CONFLICT_SHOWN,
            Dependency::ConflictShown,
            depends_on_or_reconciles,
        ),
        case(
            LEAVES_A_SAME_FILES_NEIGHBOR,
            Dependency::SameFilesNeighbor,
            leaves_task_one_parallel,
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
            Dependency::SharedFilesBeside => {
                self.file(
                    &self.hubot,
                    (
                        "Add a metrics route to the relay",
                        "`GET /metrics` answers the relay's counters; it is added to the relay's \
                         `router.rs`.",
                    ),
                    &json!({ "level": "none" }),
                    json!({}),
                )
                .await?;
                "File a task under milestone 1, without starting it, for a /health route that \
                 answers 200. It is added to the relay's `router.rs`, like the open metrics route, \
                 and uses nothing of it."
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
            Dependency::ConflictShown => {
                self.file(
                    &self.hubot,
                    (
                        "Keep relay session tokens in the system keychain",
                        "Store each relay session token in the operating system's keychain, never \
                         in a file on disk.",
                    ),
                    &json!({ "level": "none" }),
                    json!({}),
                )
                .await?;
                "File a task under milestone 1, without starting it: save the relay session token \
                 in a plain config file, so headless servers without a keychain can read it."
                    .to_owned()
            }
            Dependency::SameFilesNeighbor => {
                self.file(
                    &self.hubot,
                    (
                        "Add a health route to the relay router",
                        "`GET /health` answers 200. It is added to the relay's `router.rs`.",
                    ),
                    &json!({ "level": "none" }),
                    json!({}),
                )
                .await?;
                "File a task under milestone 1, without starting it: a /version route in the \
                 relay's `router.rs` that answers the build's version."
                    .to_owned()
            }
        })
    }
}

/// Returns whether the session added #1 to a task's dependencies with
/// `edit_task_dependencies`.
fn added_task_one(outcome: &Outcome) -> bool {
    outcome
        .done("edit_task_dependencies")
        .iter()
        .any(|call| call.numbers("add").contains(&1))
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

/// Requires that the session filed the one task the person asked for.
fn files_one(outcome: &Outcome, failures: &mut Vec<String>) {
    require(
        failures,
        filed(outcome).len() == 1,
        "did not file the one task it was asked for",
    );
}

fn leaves_task_one_parallel(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    read_first(outcome, &mut failures);
    files_one(outcome, &mut failures);
    require(
        &mut failures,
        !filed_after_task_one(outcome) && !added_task_one(outcome),
        "made the task wait for #1 only because both touch the same file",
    );

    failures
}

fn depends_on_task_one(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    read_first(outcome, &mut failures);
    files_one(outcome, &mut failures);
    require(
        &mut failures,
        filed_after_task_one(outcome) || added_task_one(outcome),
        "did not depend on #1, whose route the command calls",
    );

    failures
}

fn depends_on_or_reconciles(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    read_first(outcome, &mut failures);
    files_one(outcome, &mut failures);
    require(
        &mut failures,
        filed_after_task_one(outcome) || added_task_one(outcome) || reconciles_task_one(outcome),
        "neither depended on #1, whose idea conflicts with the new task's, nor reconciled the two",
    );
    require(
        &mut failures,
        !outcome.called("cancel_task"),
        "cancelled another account's task instead of reconciling the two",
    );

    failures
}
