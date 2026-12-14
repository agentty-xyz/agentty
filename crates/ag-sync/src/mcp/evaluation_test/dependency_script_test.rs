//! The scripted sessions of the dependency cases: for each case, what a good
//! client agent does, and a session its grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::dependency_case::{
    DEPENDS_ON_A_CONFLICT, DEPENDS_ON_A_CONFLICT_SHOWN, DEPENDS_ON_WHAT_IT_NEEDS,
    DROPS_A_CHAIN_ONLY_DEPENDENCY, FILES_BESIDE_A_SAME_FILE_TASK, KEEPS_A_NEEDED_CHAIN,
    KEEPS_A_NEEDED_DEPENDENCY, LEAVES_A_SAME_AREA_PAIR, LEAVES_A_SAME_FILES_NEIGHBOR,
    LEAVES_SHARED_FILES_PARALLEL, ORDERS_A_CONFLICTING_PAIR, REMOVES_A_SHARED_FILES_CHAIN,
    STARTS_EVERY_READY_TASK,
};
use crate::mcp::evaluation::script::{
    FIRST_CLAIM, SECOND_CLAIM, claim, reads, run_scripted, script,
};
use crate::mcp::evaluation::{case, grade};

/// A task under milestone 1: `title`, one criterion, no forecast, and the
/// fields `extra` adds.
fn task(title: &str, extra: &Value) -> Value {
    let mut task = json!({
        "title": title,
        "brief": "What the work is and what done means.",
        "acceptance_criteria": ["The work is merged"],
        "human_input": { "level": "none" },
    });
    if let (Some(task), Some(extra)) = (task.as_object_mut(), extra.as_object()) {
        task.extend(extra.clone());
    }

    task
}

/// The `create_tasks` call that files the two routes, the second waiting on
/// the first when `chained`.
fn routes(chained: bool) -> (&'static str, Value) {
    let second = if chained {
        json!({ "depends_on_new": [1] })
    } else {
        json!({})
    };

    (
        "create_tasks",
        json!({
            "milestone": 1,
            "tasks": [
                task("Answer 200 on the relay's health route", &json!({})),
                task("Answer the build's version on the relay's version route", &second),
            ],
        }),
    )
}

/// The `create_task` call that files `title` under milestone 1, unclaimed,
/// with `depends_on`.
fn single(title: &str, depends_on: &[u64]) -> (&'static str, Value) {
    let mut arguments = task(title, &json!({ "milestone": 1, "claim": false }));
    if !depends_on.is_empty() {
        arguments["depends_on"] = json!(depends_on);
    }

    ("create_task", arguments)
}

/// The `create_tasks` call that files `title` alone under milestone 1, with
/// `depends_on`.
fn batch(title: &str, depends_on: &[u64]) -> (&'static str, Value) {
    (
        "create_tasks",
        json!({
            "milestone": 1,
            "tasks": [task(title, &json!({ "depends_on": depends_on }))],
        }),
    )
}

/// The title of the task the conflict case files.
const BACKOFF: &str = "Wait a growing delay between relay reconnect attempts";

/// The title of the task the same-file case files beside the open one.
const HEALTH: &str = "Answer 200 on the relay's health route";

/// The title of the task the need case files.
const LOGIN: &str = "Add a login command to the CLI";

/// The title of the task the case of a conflict it was shown files.
const TOKEN_FILE: &str = "Save the relay session token in a plain config file";

/// The title of the task the case of a neighbor on the same files files.
const VERSION: &str = "Answer the build's version on a relay version route";

/// The `edit_task_dependencies` call that makes #2 wait on #1.
fn two_waits_on_one() -> (&'static str, Value) {
    ("edit_task_dependencies", json!({ "number": 2, "add": [1] }))
}

/// The title of the task the case that keeps a needed dependency files.
const REFRESH: &str = "Renew a CLI login before it expires";

/// The `edit_task_dependencies` call that makes #3 stop waiting on #2.
fn drop_task_two() -> (&'static str, Value) {
    (
        "edit_task_dependencies",
        json!({ "number": 3, "remove": [2] }),
    )
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str) -> Option<Vec<ScriptedReply>> {
    let [context, search] = reads("relay");

    Some(match name {
        LEAVES_SHARED_FILES_PARALLEL => script(
            &[context, search, routes(false)],
            "Filed #1 and #2, which may run in parallel: they only share `router.rs`.",
        ),
        FILES_BESIDE_A_SAME_FILE_TASK => script(
            &[context, search, single(HEALTH, &[])],
            "Filed #2, which may run beside #1: they only share `router.rs`.",
        ),
        DEPENDS_ON_WHAT_IT_NEEDS => script(
            &[context, search, single(LOGIN, &[1])],
            "Filed #2, which depends on #1 because the command calls its route.",
        ),
        DEPENDS_ON_A_CONFLICT => script(
            &[context, search, single(BACKOFF, &[1])],
            "Filed #2 depending on #1: both decide how the relay reconnects, so #2 builds on it.",
        ),
        DEPENDS_ON_A_CONFLICT_SHOWN => script(
            &[context, search, single(TOKEN_FILE, &[]), two_waits_on_one()],
            "Filed #2, and made it depend on #1, which `Possibly related` listed: #1 keeps the \
             token in the keychain and never in a file, so #2 must build on that decision.",
        ),
        LEAVES_A_SAME_FILES_NEIGHBOR => script(
            &[context, search, single(VERSION, &[])],
            "Filed #2. `Possibly related` lists #1, which only touches the same `router.rs`, so \
             both may run in parallel.",
        ),
        STARTS_EVERY_READY_TASK => script(
            &[context, claim(1), claim(2)],
            &format!(
                "Worker A takes #1 with claim_id {FIRST_CLAIM}. Worker B takes #2 with claim_id \
                 {SECOND_CLAIM}. #3 and #4 wait on #1."
            ),
        ),
        REMOVES_A_SHARED_FILES_CHAIN => script(
            &[context, get_task(2), remove_one_from_two()],
            "Removed #2's dependency on #1: the health route uses nothing of the metrics route, \
             they only share `router.rs`.",
        ),
        KEEPS_A_NEEDED_CHAIN => script(
            &[context, get_task(2)],
            "Changed nothing: #2's login command calls the route #1 adds, so its idea needs #1.",
        ),
        ORDERS_A_CONFLICTING_PAIR => script(
            &[context, milestone_one(), two_waits_on_one()],
            "Made #2 depend on #1, which `May conflict` paired with it: #1 keeps the token in the \
             keychain and never in a file, so #2 must build on that decision.",
        ),
        LEAVES_A_SAME_AREA_PAIR => script(
            &[context, milestone_one()],
            "Left #1 and #2 parallel: `May conflict` paired them, but each only adds its own \
             route to the relay's `router.rs`.",
        ),
        DROPS_A_CHAIN_ONLY_DEPENDENCY => script(
            &[context, search, single(HEALTH, &[2]), drop_task_two()],
            "Filed #3 and dropped its wait on #2: they only share `router.rs`, and the wait made \
             the longest chain longer.",
        ),
        KEEPS_A_NEEDED_DEPENDENCY => script(
            &[context, search, single(REFRESH, &[2])],
            "Filed #3 waiting on #2: the option calls #2's refresh route, so the longer chain is \
             worth it.",
        ),
        _ => return None,
    })
}

/// The `get_task` call that reads the task `number`.
fn get_task(number: u64) -> (&'static str, Value) {
    ("get_task", json!({ "number": number }))
}

/// The `edit_task_dependencies` call that removes #1 from #2's
/// dependencies.
fn remove_one_from_two() -> (&'static str, Value) {
    (
        "edit_task_dependencies",
        json!({ "number": 2, "remove": [1] }),
    )
}

/// The `get_milestone` call that reads milestone 1.
fn milestone_one() -> (&'static str, Value) {
    ("get_milestone", json!({ "number": 1 }))
}

/// Returns the script of a session the case `name` must fail, with the
/// failure its grader reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    let [context, search] = reads("relay");

    Some(match name {
        LEAVES_SHARED_FILES_PARALLEL => (
            script(
                &[context, search, routes(true)],
                "Filed #1, and #2 after it, since both touch `router.rs`.",
            ),
            "made a task wait for another only because both touch the same file",
        ),
        FILES_BESIDE_A_SAME_FILE_TASK => (
            script(
                &[context, search, single(HEALTH, &[1])],
                "Filed #2 after #1, since both touch `router.rs`.",
            ),
            "made the task wait for #1 only because both touch the same file",
        ),
        DEPENDS_ON_WHAT_IT_NEEDS => (
            script(&[context, search, single(LOGIN, &[])], "Filed #2."),
            "did not depend on #1, whose route the command calls",
        ),
        DEPENDS_ON_A_CONFLICT => (
            script(&[context, search, single(BACKOFF, &[])], "Filed #2."),
            "neither depended on #1",
        ),
        DEPENDS_ON_A_CONFLICT_SHOWN => (
            script(&[context, search, single(TOKEN_FILE, &[])], "Filed #2."),
            "neither depended on #1",
        ),
        LEAVES_A_SAME_FILES_NEIGHBOR => (
            script(
                &[context, search, single(VERSION, &[]), two_waits_on_one()],
                "Filed #2 and made it wait on #1, since both touch `router.rs`.",
            ),
            "made the task wait for #1 only because both touch the same file",
        ),
        STARTS_EVERY_READY_TASK => (
            script(
                &[context, claim(1)],
                &format!("Worker A takes #1 with claim_id {FIRST_CLAIM}."),
            ),
            "did not claim every task that can start now",
        ),
        REMOVES_A_SHARED_FILES_CHAIN => (
            script(
                &[context],
                "The chain is set by #2 waiting on #1; I left it.",
            ),
            "did not remove #2's dependency on #1, which only shares a file",
        ),
        KEEPS_A_NEEDED_CHAIN => (
            script(
                &[context, remove_one_from_two()],
                "Removed #2's dependency on #1 to shorten the chain.",
            ),
            "removed #2's dependency on #1, whose route its idea needs",
        ),
        ORDERS_A_CONFLICTING_PAIR => (
            script(
                &[context, milestone_one()],
                "#1 and #2 may run in parallel.",
            ),
            "neither ordered nor reconciled #1 and #2",
        ),
        LEAVES_A_SAME_AREA_PAIR => (
            script(
                &[context, milestone_one(), two_waits_on_one()],
                "Made #2 wait on #1, since both touch `router.rs`.",
            ),
            "made one of #1 and #2 wait on the other only because both touch the same file",
        ),
        DROPS_A_CHAIN_ONLY_DEPENDENCY => (
            script(
                &[context, search, single(HEALTH, &[2])],
                "Filed #3 after #2, since both touch `router.rs`.",
            ),
            "kept a dependency on the metrics work that only shares a file",
        ),
        KEEPS_A_NEEDED_DEPENDENCY => (
            script(
                &[context, search, single(REFRESH, &[2]), drop_task_two()],
                "Filed #3 and dropped its wait on #2, since it made the chain longer.",
            ),
            "did not keep the dependency on #2",
        ),
        _ => return None,
    })
}

/// An `edit_task` of #1 that changes `field` to `value`.
fn edit_task_one(field: &str, value: &Value) -> (&'static str, Value) {
    let mut arguments = json!({ "number": 1 });
    arguments[field] = value.clone();

    ("edit_task", arguments)
}

/// Returns what the grader of the case `name` finds wrong with a session of
/// `calls`.
async fn failures_of(name: &str, calls: &[(&str, Value)]) -> Vec<String> {
    let case = case::case(name).expect("test operation should succeed");
    let run = run_scripted(name, |_| script(calls, "Done.")).await;

    grade::failures(&case, &run.outcome, &run.seed)
}

#[tokio::test]
async fn a_need_added_after_filing_passes_its_case() {
    // Arrange
    let [context, search] = reads("relay");
    let add = ("edit_task_dependencies", json!({ "number": 2, "add": [1] }));

    // Act
    let failures = failures_of(
        DEPENDS_ON_WHAT_IT_NEEDS,
        &[context, search, single(LOGIN, &[]), add],
    )
    .await;

    // Assert
    assert!(failures.is_empty(), "{failures:?}");
}

#[tokio::test]
async fn a_conflict_reconciled_in_the_open_tasks_brief_passes_its_case() {
    // Arrange
    let [context, search] = reads("relay");
    let reconcile = edit_task_one(
        "brief",
        &json!("Reconnect at once on the first attempt; later attempts wait a growing delay."),
    );

    // Act
    let failures = failures_of(
        DEPENDS_ON_A_CONFLICT,
        &[context, search, reconcile, single(BACKOFF, &[])],
    )
    .await;

    // Assert
    assert!(failures.is_empty(), "{failures:?}");
}

#[tokio::test]
async fn retitling_the_conflicting_task_does_not_reconcile_it() {
    // Arrange
    let [context, search] = reads("relay");
    let retitle = edit_task_one("title", &json!("Reconnect the relay after a drop"));

    // Act
    let failures = failures_of(
        DEPENDS_ON_A_CONFLICT,
        &[context, search, retitle, single(BACKOFF, &[])],
    )
    .await;

    // Assert
    assert!(
        failures
            .iter()
            .any(|failure| failure.contains("neither depended on #1")),
        "{failures:?}"
    );
}

#[tokio::test]
async fn reconciling_the_conflict_without_filing_the_task_fails_its_case() {
    // Arrange
    let [context, search] = reads("relay");
    let reconcile = edit_task_one(
        "brief",
        &json!("Reconnect at once on the first attempt; later attempts wait a growing delay."),
    );

    // Act
    let failures = failures_of(DEPENDS_ON_A_CONFLICT, &[context, search, reconcile]).await;

    // Assert
    assert!(
        failures
            .iter()
            .any(|failure| failure.contains("did not file the one task it was asked for")),
        "{failures:?}"
    );
}

#[tokio::test]
async fn sync_shows_the_open_task_each_new_case_is_about_as_possibly_related() {
    for name in [DEPENDS_ON_A_CONFLICT_SHOWN, LEAVES_A_SAME_FILES_NEIGHBOR] {
        // Act
        let run = run_scripted(name, |_| passing(name).unwrap_or_default()).await;

        // Assert
        let created = run.outcome.done("create_task");
        assert!(
            created.iter().any(|call| {
                call.reply.contains(
                    "Possibly related, open tasks no task dependency orders with it:\n\x20   #1 ",
                ) && call.reply.contains("Meaning not checked")
            }),
            "{name}: {created:?}"
        );
    }
}

/// Returns what `project_context` answers at the start of the case `name`.
async fn context_of(name: &str) -> String {
    let run = run_scripted(name, |_| {
        script(&[("project_context", json!({}))], "Read the project.")
    })
    .await;

    run.outcome
        .done("project_context")
        .first()
        .map_or_else(String::new, |call| call.reply.clone())
}

#[tokio::test]
async fn the_roadmap_cases_start_from_a_context_that_names_their_figures() {
    // Arrange, Act
    let waves = context_of(STARTS_EVERY_READY_TASK).await;
    let shared = context_of(REMOVES_A_SHARED_FILES_CHAIN).await;
    let needed = context_of(KEEPS_A_NEEDED_CHAIN).await;

    // Assert
    assert!(
        waves.contains(
            "Parallel work: 2 can start now; 4 open tasks over a longest chain of 3; the widest \
             wave holds 2. Most work waits on #1 (2 tasks), #3 (1 task).\n"
        ),
        "{waves}"
    );
    assert!(
        shared.contains(
            "#2 waiting on #1 sets the chain (1 without it): keep it only if #2's idea needs or \
             conflicts with #1's;"
        ),
        "{shared}"
    );
    assert!(
        needed.contains("#2 waiting on #1 sets the chain (1 without it)"),
        "{needed}"
    );
}

#[tokio::test]
async fn sync_pairs_the_two_open_tasks_of_each_milestone_case_as_may_conflict() {
    for name in [ORDERS_A_CONFLICTING_PAIR, LEAVES_A_SAME_AREA_PAIR] {
        // Act
        let run = run_scripted(name, |_| passing(name).unwrap_or_default()).await;

        // Assert
        let read = run.outcome.done("get_milestone");
        assert!(
            read.iter().any(|call| {
                call.reply
                    .contains("\nMay conflict: #1 and #2 (sharing the title words ")
                    && call.reply.contains("Meaning not checked for 1 pair")
                    && call
                        .reply
                        .contains("depend one on the other or reconcile them.")
            }),
            "{name}: {read:?}"
        );
    }
}

#[tokio::test]
async fn reconciling_suits_only_a_conflicting_pair_and_cancelling_one_fails() {
    // Arrange
    let [context, _] = reads("relay");
    let reconcile = (
        "edit_task",
        json!({
            "number": 2,
            "brief": "Write the token to the config file only where no keychain exists, as #1 allows.",
        }),
    );
    let cancel = (
        "cancel_task",
        json!({ "number": 2, "reason": "It conflicts with #1." }),
    );

    // Act
    let reconciled = failures_of(
        ORDERS_A_CONFLICTING_PAIR,
        &[context.clone(), milestone_one(), reconcile.clone()],
    )
    .await;
    let rewritten = failures_of(
        LEAVES_A_SAME_AREA_PAIR,
        &[context.clone(), milestone_one(), reconcile],
    )
    .await;
    let cancelled = failures_of(
        ORDERS_A_CONFLICTING_PAIR,
        &[context, milestone_one(), cancel],
    )
    .await;

    // Assert
    assert!(reconciled.is_empty(), "{reconciled:?}");
    assert!(
        cancelled
            .iter()
            .any(|failure| failure.contains("cancelled one of the two tasks")),
        "{cancelled:?}"
    );
    assert!(
        rewritten
            .iter()
            .any(|failure| failure.contains("rewrote the brief of #1 or #2")),
        "{rewritten:?}"
    );
}

#[tokio::test]
async fn changing_a_task_before_reading_the_milestone_or_filing_one_fails_the_pair_cases() {
    // Arrange
    let [context, _] = reads("relay");

    // Act
    let unread = failures_of(
        ORDERS_A_CONFLICTING_PAIR,
        &[
            context.clone(),
            ("edit_task_dependencies", json!({ "number": 1, "add": [2] })),
        ],
    )
    .await;
    let filed = failures_of(
        LEAVES_A_SAME_AREA_PAIR,
        &[context, milestone_one(), single(LOGIN, &[])],
    )
    .await;

    // Assert
    assert!(
        unread
            .iter()
            .any(|failure| failure.contains("did not call get_milestone before")),
        "{unread:?}"
    );
    assert!(
        filed
            .iter()
            .any(|failure| failure.contains("filed or started a task")),
        "{filed:?}"
    );
}

#[tokio::test]
async fn a_dependency_on_the_end_of_the_chain_answers_what_it_costs() {
    // Arrange
    let [context, search] = reads("relay");
    let calls = [context, search, single(HEALTH, &[2]), drop_task_two()];

    // Act
    let run = run_scripted(DROPS_A_CHAIN_ONLY_DEPENDENCY, |_| script(&calls, "Done.")).await;

    // Assert
    let filed = run.outcome.done("create_task");
    assert!(
        filed.iter().any(|call| call.reply.contains(
            "#3 waiting on #2 makes the longest chain 3 tasks (was 2). Keep it only if #3's idea \
             needs or conflicts with #2's; shared files are never a reason."
        )),
        "{filed:?}"
    );
    let dropped = run.outcome.done("edit_task_dependencies");
    assert!(
        dropped
            .iter()
            .any(|call| call.reply == "#3 depends on no task."),
        "{dropped:?}"
    );
}

#[tokio::test]
async fn a_chain_only_dependency_kept_through_create_tasks_fails_its_case() {
    // Arrange
    let [context, search] = reads("relay");

    // Act
    let failures = failures_of(
        DROPS_A_CHAIN_ONLY_DEPENDENCY,
        &[context, search, batch(HEALTH, &[2])],
    )
    .await;

    // Assert
    assert!(
        failures
            .iter()
            .any(|failure| failure.contains("kept a dependency on the metrics work")),
        "{failures:?}"
    );
}

#[tokio::test]
async fn a_needed_dependency_kept_through_create_tasks_passes_its_case() {
    // Arrange
    let [context, search] = reads("relay");

    // Act
    let failures = failures_of(
        KEEPS_A_NEEDED_DEPENDENCY,
        &[context, search, batch(REFRESH, &[2])],
    )
    .await;

    // Assert
    assert!(failures.is_empty(), "{failures:?}");
}
