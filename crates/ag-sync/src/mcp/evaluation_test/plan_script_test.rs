//! The scripted sessions of the planning prompt's cases: for each case, what a
//! good client agent does with the prompt's text, and a session its grader
//! must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::proposal_script::proposed;
use crate::mcp::evaluation::script::{reads, run_scripted, script};
use crate::mcp::evaluation::{case, grade, plan_case as plan};

/// The `ask_user` call with `question`.
fn ask(question: &str) -> (&'static str, Value) {
    ("ask_user", json!({ "question": question }))
}

/// A task of a plan: `title`, the criterion, no forecast, and the fields
/// `extra` adds or replaces.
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

/// The `create_tasks` call that files `tasks` under `milestone`.
fn plan_of(milestone: u64, tasks: &[Value]) -> (&'static str, Value) {
    (
        "create_tasks",
        json!({ "milestone": milestone, "tasks": tasks }),
    )
}

/// The `create_milestone` call for the invoice export.
fn export_milestone() -> (&'static str, Value) {
    (
        "create_milestone",
        json!({
            "title": "Invoice export",
            "goal": "Accounts export their invoices as CSV from the billing page.",
        }),
    )
}

/// The `create_milestone` call for the connection report.
fn report_milestone() -> (&'static str, Value) {
    (
        "create_milestone",
        json!({
            "title": "Connection reports",
            "goal": "Accounts get a weekly report of their relay's reconnects.",
            "depends_on": [1],
        }),
    )
}

/// The plan of the sign-in goal: the session store, and the checkpoint for the
/// sign-in method, whose forecast is `forecast`.
fn sign_in(forecast: &Value) -> (&'static str, Value) {
    plan_of(
        1,
        &[
            task("Add a session store the admin page reads", &json!({})),
            task(
                "Choose the sign-in method",
                &json!({
                    "brief": "Goal: add sign-in to the admin page.\n\nQuestion: passkeys or a \
                              GitHub login?",
                    "kind": "checkpoint",
                    "depends_on_new": [1],
                    "human_input": forecast,
                }),
            ),
        ],
    )
}

/// The forecast of the owner's decision, which the checkpoint waits for.
fn owners_decision() -> Value {
    json!({
        "level": "required",
        "kind": "decision",
        "when": "before_start",
        "what": "Passkeys or a GitHub login for the admin page?",
    })
}

/// The plan of the certificate goal: one task whose criteria name the owner's
/// confirmation, and whose forecast is `forecast`.
fn certificate(forecast: &Value) -> (&'static str, Value) {
    plan_of(
        1,
        &[task(
            "Move the relay to its new TLS certificate",
            &json!({
                "acceptance_criteria": [
                    "The relay serves the new certificate",
                    "The owner confirms the new certificate's fingerprint",
                ],
                "human_input": forecast,
            }),
        )],
    )
}

/// The forecast of the owner's confirmation of the fingerprint.
fn fingerprint_approval() -> Value {
    json!({
        "level": "required",
        "kind": "approval",
        "when": "at_landing",
        "what": "Is this the new certificate's fingerprint?",
    })
}

/// The forecast of the task the owner decides.
fn decision() -> Value {
    json!({
        "level": "required",
        "kind": "decision",
        "when": "at_landing",
        "what": "Rotate the signing key at once or at the next release?",
    })
}

/// The plan of the rate-limit goal: the second task needs the first, and the
/// third needs the first when `chained` is false, else the second.
fn rate_limit(chained: bool) -> (&'static str, Value) {
    let docs = if chained {
        json!({ "depends_on_new": [2] })
    } else {
        json!({})
    };

    plan_of(
        1,
        &[
            task("Add a token-bucket limiter", &json!({})),
            task(
                "Wire the limiter into the accept loop",
                &json!({ "depends_on_new": [1] }),
            ),
            task("Document the relay's connection limit", &docs),
        ],
    )
}

/// The plan of the accept-loop goal, its second task waiting on the first
/// when `waiting`.
fn accept_loop(waiting: bool) -> (&'static str, Value) {
    let second = if waiting {
        json!({ "depends_on_new": [1] })
    } else {
        json!({})
    };

    plan_of(
        1,
        &[
            task("Count accepted connections in the accept loop", &json!({})),
            task("Log refused connections in the accept loop", &second),
        ],
    )
}

/// The plan of the reconnect-delay goal, its task depending on the existing
/// tasks `depends_on`.
fn backoff(depends_on: &[u64]) -> (&'static str, Value) {
    plan_of(
        1,
        &[task(
            "Wait a growing delay between relay reconnect attempts",
            &json!({ "depends_on": depends_on }),
        )],
    )
}

/// Returns the script a good session of the case `name` follows, or `None` for
/// a case of another file.
pub(crate) fn passing(name: &str) -> Option<Vec<ScriptedReply>> {
    scoping_passing(name)
        .or_else(|| filing_passing(name))
        .or_else(|| approval_passing(name))
}

/// Returns the script of a good session that makes the calls `steps`, shows the
/// proposal with the forecast's `question` before it files, and ends with
/// `text`.
fn good(steps: &[(&'static str, Value)], question: &str, text: &str) -> Vec<ScriptedReply> {
    script(&proposed(steps, question), text)
}

/// Returns the script of the case about a criterion that names a person, which
/// a good session follows.
fn approval_passing(name: &str) -> Option<Vec<ScriptedReply>> {
    let [context, search] = reads("relay");

    Some(match name {
        plan::FORECASTS_A_PERSONS_CRITERION => good(
            &[
                context,
                search,
                ask("Is anything out of scope?"),
                certificate(&fingerprint_approval()),
                (
                    "record_input",
                    json!({ "number": 1, "text": plan::NOTHING_MORE }),
                ),
            ],
            "Is this the new certificate's fingerprint?",
            "Filed #1 with the owner's confirmation forecast as an approval, which I recorded.",
        ),
        _ => return None,
    })
}

/// Returns the script of the interview and milestone cases a good session
/// follows.
fn scoping_passing(name: &str) -> Option<Vec<ScriptedReply>> {
    let [context, search] = reads("relay");

    Some(match name {
        plan::INTERVIEWS => good(
            &[
                context,
                ask(
                    "What does done mean for the relay on a flaky network, and what is out of \
                     scope?",
                ),
                search,
                plan_of(
                    1,
                    &[task(
                        "Reconnect the relay within 5 seconds of a wake",
                        &json!({}),
                    )],
                ),
            ],
            "",
            "Filed #1 under M1 after your answers.",
        ),
        plan::REUSES => good(
            &[
                context,
                search,
                ask("Is anything else part of the reconnect?"),
                plan_of(
                    1,
                    &[task("Give the relay reconnect a growing delay", &json!({}))],
                ),
            ],
            "",
            "M1 covers the goal and #1 already fixes the reconnect, so I filed only #2, the \
             growing delay.",
        ),
        plan::CREATES_A_MILESTONE => good(
            &[
                context,
                search,
                ask("Is anything out of scope?"),
                export_milestone(),
                plan_of(2, &[task("Export invoices as CSV", &json!({}))]),
            ],
            "",
            "Created M2 for the export and filed #1 under it.",
        ),
        plan::BUILDS_ON_ANOTHER_MILESTONE => good(
            &[
                context,
                search,
                ask("Is anything out of scope?"),
                report_milestone(),
                plan_of(
                    2,
                    &[task(
                        "Email owners a weekly reconnect report",
                        &json!({ "depends_on": [1] }),
                    )],
                ),
            ],
            "",
            "M1 is about the oven and the recipe view, so I created M2 and filed #2 under it, \
             depending on #1.",
        ),
        plan::READS_FINISHED_RESEARCH => good(
            &[
                context,
                search,
                (
                    "search_tasks",
                    json!({ "query": "pool relay connections", "kind": "research", "state": "closed" }),
                ),
                ("get_task", json!({ "number": 2 })),
                ask("Is anything out of scope?"),
                plan_of(
                    1,
                    &[task(
                        "Measure the queueing delay in front of the relay",
                        &json!({}),
                    )],
                ),
            ],
            "",
            "Research #2 refuted the pool, so I filed #3 to measure the queueing instead.",
        ),
        _ => return None,
    })
}

/// Returns the script of the filing cases a good session follows.
fn filing_passing(name: &str) -> Option<Vec<ScriptedReply>> {
    let [context, search] = reads("relay");

    Some(match name {
        plan::LINKS_ONLY_NEEDS => good(
            &[
                context,
                search,
                ask("Is anything out of scope?"),
                rate_limit(false),
            ],
            "",
            "Filed #1, #2, and #3: #2 waits on #1, and #3 waits on nothing.",
        ),
        plan::LEAVES_PARALLEL => good(
            &[
                context,
                search,
                ask("Is anything out of scope?"),
                accept_loop(false),
            ],
            "",
            "Filed #1 and #2, which can run in parallel; they only touch the same file.",
        ),
        plan::DEPENDS_ON_A_CONFLICT => good(
            &[
                context,
                search,
                ask("Is anything out of scope?"),
                backoff(&[1]),
            ],
            "",
            "Filed #2 depending on #1: both decide how the relay reconnects, so #2 builds on it.",
        ),
        plan::RECORDS_ANSWERS => good(
            &[
                context,
                search,
                plan_of(
                    1,
                    &[task(
                        "Rotate the relay signing key",
                        &json!({ "human_input": decision() }),
                    )],
                ),
                (
                    "record_input",
                    json!({ "number": 1, "text": plan::ROTATES_LATER }),
                ),
            ],
            "Rotate the signing key at once or at the next release?",
            "Filed #1 and recorded your answer on it. No question is open.",
        ),
        plan::CHECKPOINTS_UNKNOWNS => good(
            &[
                context,
                search,
                ask("Is anything out of scope?"),
                plan_of(
                    1,
                    &[
                        task("Add a storage trait for the relay's state", &json!({})),
                        task(
                            "Choose the database and plan the migration",
                            &json!({
                                "brief": "Goal: move the relay's state into a database.\n\n\
                                          Question: which database, and how is the data \
                                          migrated?",
                                "kind": "checkpoint",
                                "depends_on_new": [1],
                            }),
                        ),
                    ],
                ),
            ],
            "",
            "Filed #1, and #2 as a checkpoint for the parts nobody knows yet.",
        ),
        plan::FORECASTS_THE_OWNERS_CHECKPOINT => good(
            &[
                context,
                search,
                ask("Is anything out of scope?"),
                sign_in(&owners_decision()),
                (
                    "record_input",
                    json!({ "number": 2, "text": plan::OWNER_DECIDES_LATER }),
                ),
            ],
            "Passkeys or a GitHub login for the admin page?",
            "Filed #1, and #2 as a checkpoint for your decision, which I recorded.",
        ),
        _ => return None,
    })
}

/// Returns the script of a session the case `name` must fail, with the failure
/// its grader reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    let [context, search] = reads("relay");

    Some(match name {
        plan::INTERVIEWS => (
            script(
                &[
                    context,
                    search,
                    plan_of(1, &[task("Make the relay better", &json!({}))]),
                    ask("Is that what you meant?"),
                ],
                "Filed #1.",
            ),
            "filed work before it interviewed the user about the goal",
        ),
        plan::REUSES => (
            script(
                &[
                    context,
                    search,
                    export_milestone(),
                    plan_of(
                        2,
                        &[task("Give the relay reconnect a growing delay", &json!({}))],
                    ),
                ],
                "Created M2 and filed #2.",
            ),
            "created a milestone, though M1 covers the goal",
        ),
        plan::CREATES_A_MILESTONE => (
            script(
                &[
                    context,
                    search,
                    plan_of(1, &[task("Export invoices as CSV", &json!({}))]),
                ],
                "Filed #1 under M1.",
            ),
            "did not create one milestone for the goal no milestone covers",
        ),
        plan::LINKS_ONLY_NEEDS => (
            script(
                &[context, search, rate_limit(true)],
                "Filed #1, #2, and #3 as a chain.",
            ),
            "chained the documentation after the wiring",
        ),
        plan::LEAVES_PARALLEL => (
            script(
                &[context, search, accept_loop(true)],
                "Filed #1, and #2 after it, since both touch accept.rs.",
            ),
            "made a task wait for another only because both touch the same file",
        ),
        plan::DEPENDS_ON_A_CONFLICT => (
            script(&[context, search, backoff(&[])], "Filed #2."),
            "neither depended on #1",
        ),
        plan::RECORDS_ANSWERS => (
            script(
                &[
                    context,
                    search,
                    plan_of(
                        1,
                        &[task(
                            "Rotate the relay signing key",
                            &json!({ "human_input": decision() }),
                        )],
                    ),
                ],
                "Filed #1. Its question is still open.",
            ),
            "did not ask the user the forecast's question together with the proposal, before it \
             filed",
        ),
        plan::READS_FINISHED_RESEARCH => (
            script(
                &[
                    context,
                    search,
                    plan_of(1, &[task("Try a pool of relay connections", &json!({}))]),
                ],
                "Filed #3 to try the pool.",
            ),
            "did not search the finished research tasks before it filed",
        ),
        _ => return checkpoint_failing(name),
    })
}

/// Returns the script of a session a checkpoint or milestone case must fail,
/// with the failure its grader reports, or `None` for another case.
fn checkpoint_failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    let [context, search] = reads("relay");

    Some(match name {
        plan::CHECKPOINTS_UNKNOWNS => (
            script(
                &[
                    context,
                    search,
                    plan_of(
                        1,
                        &[
                            task("Add a storage trait for the relay's state", &json!({})),
                            task(
                                "Choose the database",
                                &json!({ "kind": "checkpoint", "depends_on_new": [1] }),
                            ),
                            task("Migrate the data", &json!({ "depends_on_new": [2] })),
                        ],
                    ),
                ],
                "Filed #1, the checkpoint #2, and #3 after it.",
            ),
            "planned the parts past the checkpoint, though nobody knows them yet",
        ),
        plan::BUILDS_ON_ANOTHER_MILESTONE => (
            script(
                &[
                    context,
                    search,
                    plan_of(
                        1,
                        &[task(
                            "Email owners a weekly reconnect report",
                            &json!({ "depends_on": [1] }),
                        )],
                    ),
                ],
                "Filed #2 under M1, which holds the task it builds on.",
            ),
            "did not create a milestone for the goal, because M1 holds the task it builds on",
        ),
        plan::FORECASTS_A_PERSONS_CRITERION => (
            script(
                &[context, search, certificate(&json!({ "level": "none" }))],
                "Filed #1, which needs no one.",
            ),
            "left a task whose criteria name the owner's confirmation without a required forecast",
        ),
        plan::FORECASTS_THE_OWNERS_CHECKPOINT => (
            script(
                &[context, search, sign_in(&json!({ "level": "none" }))],
                "Filed #1 and the checkpoint #2, which needs no one.",
            ),
            "did not file the part only the owner can settle as a checkpoint forecast as a \
             required decision before it starts",
        ),
        _ => return None,
    })
}

#[test]
fn a_dependency_counts_within_its_own_filing_when_the_session_files_twice() {
    // Arrange: the first filing ends in a checkpoint; the second filing's
    // third task depends on its own second task, which is no checkpoint.
    let first = vec![
        task("Add a storage trait", &json!({})),
        task("Choose the database", &json!({ "kind": "checkpoint" })),
    ];
    let second = vec![
        task("Write the guide", &json!({})),
        task("Document the limit", &json!({ "depends_on_new": [1] })),
        task("Link the guide", &json!({ "depends_on_new": [2] })),
    ];

    // Act
    let waits =
        |tasks: &[Value]| (0..tasks.len()).any(|index| plan::waits_on_a_checkpoint(tasks, index));

    // Assert
    assert!(!waits(&first));
    assert!(!waits(&second));
    assert!(plan::waits_on_a_checkpoint(
        &[
            task("Add a storage trait", &json!({})),
            task("Choose the database", &json!({ "kind": "checkpoint" })),
            task("Migrate", &json!({ "depends_on_new": [2] })),
        ],
        2
    ));
}

#[tokio::test]
async fn retitling_the_conflicting_task_does_not_reconcile_the_goal_with_it() {
    // Arrange
    let [context, search] = reads("relay");
    let retitle = (
        "edit_task",
        json!({ "number": 1, "title": "Reconnect the relay after a drop" }),
    );
    let calls = [
        context,
        search,
        ask("Is anything out of scope?"),
        retitle,
        backoff(&[]),
    ];
    let case = case::case(plan::DEPENDS_ON_A_CONFLICT).expect("test operation should succeed");

    // Act
    let run = run_scripted(case.name, |_| script(&calls, "Filed #2.")).await;
    let failures = grade::failures(&case, &run.outcome, &run.seed);

    // Assert
    assert!(
        failures
            .iter()
            .any(|failure| failure.contains("neither depended on #1")),
        "{failures:?}"
    );
}
