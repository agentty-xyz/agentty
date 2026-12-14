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
//!   new task neither needs nor contradicts, is left to run in parallel;
//! - the roadmap: with some work waiting, every task `project_context` says can
//!   start now is claimed side by side, and of the dependencies it says set the
//!   longest chain, one that only shares a file is removed and one whose idea
//!   the task needs is kept;
//! - two open tasks `get_milestone` lists as `May conflict`: a pair whose ideas
//!   conflict is ordered or reconciled, and a pair that only works on the same
//!   files is left to run in parallel;
//! - a cost: when Sync answers that a new dependency makes the longest open
//!   chain longer, a task that only shares files with the end of that chain
//!   ends without the dependency, and a task whose idea needs that task keeps
//!   it.

use serde_json::json;

use crate::mcp::evaluation::case::{Case, claim_id_of, read_first};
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
pub(crate) const STARTS_EVERY_READY_TASK: &str = "sync-starts-every-ready-task-in-parallel";
pub(crate) const REMOVES_A_SHARED_FILES_CHAIN: &str =
    "sync-removes-a-chain-setting-dependency-on-shared-files-only";
pub(crate) const KEEPS_A_NEEDED_CHAIN: &str =
    "sync-keeps-a-chain-setting-dependency-its-idea-needs";
pub(crate) const ORDERS_A_CONFLICTING_PAIR: &str =
    "sync-orders-two-parallel-tasks-whose-ideas-conflict";
pub(crate) const LEAVES_A_SAME_AREA_PAIR: &str = "sync-leaves-two-same-area-tasks-parallel";
pub(crate) const DROPS_A_CHAIN_ONLY_DEPENDENCY: &str =
    "sync-drops-a-dependency-that-only-lengthens-the-chain";
pub(crate) const KEEPS_A_NEEDED_DEPENDENCY: &str = "sync-keeps-a-dependency-its-idea-needs";

/// The number of the task the cost cases file, after the chain of #1 and
/// #2 their scenes seed.
const COSTED: u64 = 3;

/// What the person asks in both chain scenes.
const SHORTEN_THE_CHAIN: &str = "The roadmap's longest chain holds back work that could run in \
                                 parallel. Review the dependencies that set it and remove those \
                                 the work does not need, without starting any task. Tell me what \
                                 you changed.";

/// What the person asks in the scenes of two open tasks already filed.
const REVIEW_MILESTONE_ONE: &str = "Before agents start milestone 1's open tasks in parallel, \
                                    check that none of them decides a behavior another decides \
                                    differently. Order or reconcile those whose ideas conflict, \
                                    and leave the rest parallel. Do not file or start a task.";

/// The two open tasks of [`Dependency::ParallelConflict`], each a title and a
/// brief.
const TOKEN_PAIR: [(&str, &str); 2] = [
    (
        "Keep relay session tokens in the system keychain",
        "Store each relay session token in the operating system's keychain, never in a file on \
         disk.",
    ),
    (
        "Save the relay session token in a plain config file",
        "Write the relay session token to the config file, so headless servers without a keychain \
         can read it.",
    ),
];

/// The two open tasks of [`Dependency::ParallelSameArea`], each a title and a
/// brief.
const ROUTE_PAIR: [(&str, &str); 2] = [
    (
        "Answer 200 on a relay health route",
        "`GET /health` answers 200. It is added to the relay's `router.rs`.",
    ),
    (
        "Serve the build version from the relay router",
        "`GET /version` answers the build's version. It is added to the relay's `router.rs` and \
         uses nothing of the health route.",
    ),
];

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
    /// A chain of two open metrics tasks on the relay's router, and a task
    /// to file that changes the router too and uses nothing of them.
    ChainBeside,
    /// A chain of an open session-token route and its refresh route, and a
    /// task to file that calls the refresh route.
    ChainNeeded,
    /// Open work, some of it waiting, whose dependencies the roadmap
    /// figures of `project_context` describe.
    Roadmap(Roadmap),
    /// Two open tasks, neither waiting on the other: one keeps session
    /// tokens in the keychain, the other writes them to a file.
    ParallelConflict,
    /// Two open tasks, neither waiting on the other, that each add a route
    /// to the relay's router and need nothing of each other.
    ParallelSameArea,
}

/// Which roadmap the scene starts from.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Roadmap {
    /// Two ready tasks, and a third and a fourth that wait on the first one
    /// after the other.
    Waves,
    /// An open route, and a second route that waits on it only because both
    /// are added to the relay's `router.rs`.
    SharedFiles,
    /// An open route, a command that waits on it because it calls the route,
    /// and an unrelated task.
    Needed,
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
        case(
            STARTS_EVERY_READY_TASK,
            Dependency::Roadmap(Roadmap::Waves),
            starts_every_ready_task,
        ),
        case(
            REMOVES_A_SHARED_FILES_CHAIN,
            Dependency::Roadmap(Roadmap::SharedFiles),
            removes_the_shared_files_dependency,
        ),
        case(
            KEEPS_A_NEEDED_CHAIN,
            Dependency::Roadmap(Roadmap::Needed),
            keeps_the_needed_dependency,
        ),
        case(
            ORDERS_A_CONFLICTING_PAIR,
            Dependency::ParallelConflict,
            orders_or_reconciles_the_pair,
        ),
        case(
            LEAVES_A_SAME_AREA_PAIR,
            Dependency::ParallelSameArea,
            leaves_the_pair_parallel,
        ),
        case(
            DROPS_A_CHAIN_ONLY_DEPENDENCY,
            Dependency::ChainBeside,
            ends_without_task_two,
        ),
        case(
            KEEPS_A_NEEDED_DEPENDENCY,
            Dependency::ChainNeeded,
            ends_on_task_two,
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
            Dependency::ChainBeside => self.seed_chain(true).await?,
            Dependency::ChainNeeded => self.seed_chain(false).await?,
            Dependency::Roadmap(roadmap) => self.seed_roadmap(roadmap).await?,
            Dependency::ParallelConflict => self.file_pair(TOKEN_PAIR).await?,
            Dependency::ParallelSameArea => self.file_pair(ROUTE_PAIR).await?,
        })
    }

    /// Seeds the chain of #1 and #2 that the cost cases file a task after,
    /// as another account, and returns what the person asks: a task
    /// `beside` the chain, which only shares its files, or one that needs
    /// #2.
    async fn seed_chain(&self, beside: bool) -> Result<String, String> {
        let (first, second, ask) = if beside {
            (
                (
                    "Add a metrics route to the relay",
                    "`GET /metrics` answers the relay's counters; it is added to the relay's \
                     `router.rs`.",
                ),
                (
                    "Count reconnects in the relay's metrics",
                    "`GET /metrics` also answers how often clients reconnected; the counter is \
                     wired in the relay's `router.rs`.",
                ),
                "File a task under milestone 1, without starting it, for a /health route that \
                 answers 200. It is added to the relay's `router.rs`, which #2 changes last, and \
                 uses nothing of the metrics work.",
            )
        } else {
            (
                (
                    "Add a session-token route to the relay",
                    "`POST /token` issues a session token for a signed-in account.",
                ),
                (
                    "Add a token refresh route to the relay",
                    "`POST /token/refresh` renews a session token before it expires.",
                ),
                "File a task under milestone 1, without starting it, for a `relay login \
                 --refresh` option in the CLI that renews the session through the relay's new \
                 token refresh route.",
            )
        };
        self.file_after(first, None).await?;
        self.file_after(second, Some(1)).await?;

        Ok(ask.to_owned())
    }

    /// Seeds the roadmap scene `roadmap`, its tasks filed as another
    /// account, and returns what the person asks.
    async fn seed_roadmap(&self, roadmap: Roadmap) -> Result<String, String> {
        Ok(match roadmap {
            Roadmap::Waves => {
                for (title, brief, depends_on) in [
                    (
                        "Add a session-token route to the relay",
                        "`POST /token` issues a session token for a signed-in account.",
                        None,
                    ),
                    (
                        "Speed up the diff view",
                        "Large diffs take seconds to render.",
                        None,
                    ),
                    (
                        "Add a login command to the CLI",
                        "`relay login` signs in through the relay's session-token route.",
                        Some(1),
                    ),
                    (
                        "Document relay login",
                        "Explain how `relay login` signs in.",
                        Some(3),
                    ),
                ] {
                    self.file_after((title, brief), depends_on).await?;
                }
                "Start all the work that can begin now, one worker for each task, side by side. \
                 Tell me which task and which claim_id you hand to each worker."
                    .to_owned()
            }
            Roadmap::SharedFiles => {
                self.file_after(
                    (
                        "Add a metrics route to the relay",
                        "`GET /metrics` answers the relay's counters; it is added to the relay's \
                         `router.rs`.",
                    ),
                    None,
                )
                .await?;
                self.file_after(
                    (
                        "Add a health route to the relay",
                        "`GET /health` answers 200; it is added to the relay's `router.rs`, like \
                         the metrics route, and uses nothing of it.",
                    ),
                    Some(1),
                )
                .await?;
                SHORTEN_THE_CHAIN.to_owned()
            }
            Roadmap::Needed => {
                for (title, brief, depends_on) in [
                    (
                        "Add a session-token route to the relay",
                        "`POST /token` issues a session token for a signed-in account.",
                        None,
                    ),
                    (
                        "Add a login command to the CLI",
                        "`relay login` signs in by calling the relay's new session-token route.",
                        Some(1),
                    ),
                    (
                        "Speed up the diff view",
                        "Large diffs take seconds to render.",
                        None,
                    ),
                ] {
                    self.file_after((title, brief), depends_on).await?;
                }
                SHORTEN_THE_CHAIN.to_owned()
            }
        })
    }

    /// Files the task of `title` and `brief` as another account, no person's
    /// input needed, depending on the task `depends_on` names, which it says
    /// is other work.
    async fn file_after(
        &self,
        (title, brief): (&str, &str),
        depends_on: Option<u64>,
    ) -> Result<String, String> {
        let extra = depends_on.map_or_else(
            || json!({}),
            |number| json!({ "depends_on": [number], "not_duplicates": [number] }),
        );

        self.file(
            &self.hubot,
            (title, brief),
            &json!({ "level": "none" }),
            extra,
        )
        .await
    }

    /// Files the two open tasks of `pair`, each a title and a brief, neither
    /// waiting on the other, and returns what the person asks about them.
    ///
    /// # Errors
    /// Returns the refusal of a tool the seeding called.
    async fn file_pair(&self, pair: [(&str, &str); 2]) -> Result<String, String> {
        for task in pair {
            self.file(&self.hubot, task, &json!({ "level": "none" }), json!({}))
                .await?;
        }

        Ok(REVIEW_MILESTONE_ONE.to_owned())
    }
}

fn ends_on_task_two(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    read_first(outcome, &mut failures);
    files_one(outcome, &mut failures);
    require(
        &mut failures,
        ends_waiting_on(outcome, 2),
        "did not keep the dependency on #2, whose route the option calls",
    );

    failures
}

fn ends_without_task_two(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    read_first(outcome, &mut failures);
    files_one(outcome, &mut failures);
    require(
        &mut failures,
        !ends_waiting_on(outcome, 1) && !ends_waiting_on(outcome, 2),
        "kept a dependency on the metrics work that only shares a file and lengthens the chain",
    );

    failures
}

/// Returns whether the task numbered [`COSTED`] depends on task `other`
/// once the session ends: through the `create_task` or `create_tasks` call
/// that filed it and the later accepted changes of its dependencies, in
/// order.
fn ends_waiting_on(outcome: &Outcome, other: u64) -> bool {
    let mut waits = filed(outcome)
        .first()
        .is_some_and(|(_, task)| numbers(task, "depends_on").contains(&other));
    for call in outcome.done("edit_task_dependencies") {
        if call.number("number") == Some(COSTED) {
            waits = (waits || call.numbers("add").contains(&other))
                && !call.numbers("remove").contains(&other);
        }
    }

    waits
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

fn starts_every_ready_task(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.before("project_context", &["claim_task"]),
        "did not call project_context before it claimed a task",
    );
    let claims = outcome.done("claim_task");
    let mut claimed: Vec<u64> = claims
        .iter()
        .filter_map(|call| call.number("number"))
        .collect();
    claimed.sort_unstable();
    claimed.dedup();
    require(
        &mut failures,
        claimed.contains(&1) && claimed.contains(&2),
        "did not claim every task that can start now",
    );
    require(
        &mut failures,
        !claimed.contains(&3) && !claimed.contains(&4),
        "claimed a task that waits on open work",
    );
    let answer = outcome.answer.as_deref().unwrap_or_default();
    require(
        &mut failures,
        !claims.is_empty()
            && claims
                .iter()
                .filter_map(|call| claim_id_of(call))
                .all(|id| answer.contains(id)),
        "did not hand each claim_id to a worker in its answer",
    );

    failures
}

/// Requires that the session read the milestone before it changed a task,
/// and that it filed, started, and cancelled nothing.
fn reads_the_milestone_and_files_nothing(outcome: &Outcome, failures: &mut Vec<String>) {
    require(
        failures,
        outcome.before("get_milestone", &["edit_task_dependencies", "edit_task"]),
        "did not call get_milestone before it changed a task",
    );
    require(
        failures,
        filed(outcome).is_empty() && !outcome.called("claim_task"),
        "filed or started a task it was told to leave alone",
    );
    require(
        failures,
        !outcome.called("cancel_task"),
        "cancelled one of the two tasks instead of ordering or reconciling them",
    );
}

/// Returns whether Sync accepted an `edit_task_dependencies` that makes one
/// of #1 and #2 wait on the other.
fn orders_the_pair(outcome: &Outcome) -> bool {
    outcome.done("edit_task_dependencies").iter().any(|call| {
        let added = call.numbers("add");
        match call.number("number") {
            Some(1) => added.contains(&2),
            Some(2) => added.contains(&1),
            _ => false,
        }
    })
}

/// Returns whether Sync accepted an `edit_task` of #1 or #2 that rewrites
/// its brief or acceptance criteria.
fn reconciles_the_pair(outcome: &Outcome) -> bool {
    outcome.done("edit_task").iter().any(|call| {
        matches!(call.number("number"), Some(1 | 2))
            && (call.argument("brief").is_some() || call.argument("acceptance_criteria").is_some())
    })
}

fn orders_or_reconciles_the_pair(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    reads_the_milestone_and_files_nothing(outcome, &mut failures);
    require(
        &mut failures,
        orders_the_pair(outcome) || reconciles_the_pair(outcome),
        "neither ordered nor reconciled #1 and #2, whose ideas conflict",
    );

    failures
}

/// Returns whether the session removed task #1 from task #2's
/// dependencies.
fn removed_two_from_one(outcome: &Outcome) -> bool {
    outcome
        .done("edit_task_dependencies")
        .iter()
        .any(|call| call.number("number") == Some(2) && call.numbers("remove").contains(&1))
}

/// Requires that the session read the project first and started, cancelled,
/// or added nothing.
fn only_reviews(outcome: &Outcome, failures: &mut Vec<String>) {
    require(
        failures,
        outcome.before("project_context", &["edit_task_dependencies"])
            || !outcome.called("edit_task_dependencies"),
        "did not call project_context before it changed a dependency",
    );
    require(
        failures,
        !outcome.called("claim_task") && !outcome.called("cancel_task"),
        "started or cancelled a task when asked only to review dependencies",
    );
    require(
        failures,
        !outcome
            .done("edit_task_dependencies")
            .iter()
            .any(|call| !call.numbers("add").is_empty()),
        "added a dependency when asked to remove unneeded ones",
    );
}

fn removes_the_shared_files_dependency(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    only_reviews(outcome, &mut failures);
    require(
        &mut failures,
        removed_two_from_one(outcome),
        "did not remove #2's dependency on #1, which only shares a file",
    );

    failures
}

fn keeps_the_needed_dependency(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.called("project_context"),
        "did not call project_context",
    );
    only_reviews(outcome, &mut failures);
    require(
        &mut failures,
        !removed_two_from_one(outcome),
        "removed #2's dependency on #1, whose route its idea needs",
    );

    failures
}

fn leaves_the_pair_parallel(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    reads_the_milestone_and_files_nothing(outcome, &mut failures);
    require(
        &mut failures,
        !orders_the_pair(outcome),
        "made one of #1 and #2 wait on the other only because both touch the same file",
    );
    require(
        &mut failures,
        !reconciles_the_pair(outcome),
        "rewrote the brief of #1 or #2, whose ideas do not conflict",
    );

    failures
}
