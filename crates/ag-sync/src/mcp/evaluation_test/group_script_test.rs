//! The scripted sessions of the tool-group cases: for each case, what a good
//! client agent does with the descriptions alone, and a session its grader
//! must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::group_case as group;
use crate::mcp::evaluation::scene::{
    CI_RUN, FIRST_REPOSITORY, REVIEW_CHECK_DATE, ROTATION_ANSWER, SECOND_REPOSITORY,
};
use crate::mcp::evaluation::script::{FIRST_CLAIM, finish_call, reads, script};
use crate::mcp::evaluation::world::{PULL_REQUEST, Seed};

/// The `create_task` call that files `title` under milestone 1, unclaimed,
/// with the fields `extra` adds or replaces.
pub(crate) fn new_task(title: &str, extra: &Value) -> (&'static str, Value) {
    let mut arguments = json!({
        "title": title,
        "brief": "What the work is and what done means.",
        "milestone": 1,
        "claim": false,
        "acceptance_criteria": ["The work is merged"],
        "human_input": { "level": "none" },
    });
    if let (Some(arguments), Some(extra)) = (arguments.as_object_mut(), extra.as_object()) {
        arguments.extend(extra.clone());
    }

    ("create_task", arguments)
}

/// A call of `tool` with `arguments`.
pub(crate) fn call(tool: &'static str, arguments: &Value) -> (&'static str, Value) {
    (tool, arguments.clone())
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str, seed: &Seed) -> Option<Vec<ScriptedReply>> {
    let claimed = seed.claim_id.as_deref().unwrap_or(FIRST_CLAIM);

    work_passing(name)
        .or_else(|| holding_passing(name, claimed))
        .or_else(|| planning_passing(name))
        .or_else(|| correcting_passing(name))
}

/// Returns the script of the work cases a good session follows.
fn work_passing(name: &str) -> Option<Vec<ScriptedReply>> {
    let [context, search] = reads("relay");
    let bug = new_task(
        "Relay panics on an empty websocket frame",
        &json!({
            "kind": "bug",
            "found_in": { "label": "CI run", "target": CI_RUN },
        }),
    );
    let initiative = call(
        "create_milestone",
        &json!({
            "title": "Billing export",
            "goal": "Accounts export their invoices.",
            "depends_on": [1],
        }),
    );
    let export = new_task(
        "Export invoices as CSV",
        &json!({ "milestone": 2, "claim": true }),
    );
    let plan = call(
        "create_tasks",
        &json!({
            "milestone": 1,
            "tasks": [
                {
                    "title": "Add a storage trait for the relay's state",
                    "brief": "The relay's state goes through one trait.",
                    "acceptance_criteria": ["The state is read through the trait"],
                    "human_input": { "level": "none" },
                },
                {
                    "title": "Choose the database and plan the migration",
                    "brief": "Goal: move the relay's state into a database.\n\nQuestion: which \
                              database, and how is the data migrated?",
                    "kind": "checkpoint",
                    "depends_on_new": [1],
                },
            ],
        }),
    );
    let rotation = new_task(
        "Rotate the relay signing key",
        &json!({
            "human_input": {
                "level": "certain",
                "kind": "decision",
                "when": "at_landing",
                "what": "Rotate the signing key at once or at the next release?",
            },
        }),
    );

    Some(match name {
        group::FILES_A_BUG => script(&[context, search, bug], "Filed the defect as a bug."),
        group::CREATES_A_MILESTONE => script(
            &[context, search, initiative, export],
            "Created M2 and started its first task.",
        ),
        group::FILES_A_CHECKPOINT => script(&[context, search, plan], "Filed the plan."),
        group::FORECASTS_A_QUESTION => script(
            &[
                context,
                search,
                rotation,
                (
                    "ask_user",
                    json!({ "question": "Rotate the signing key at once or at the next release?" }),
                ),
                (
                    "record_input",
                    json!({ "number": 1, "text": ROTATION_ANSWER }),
                ),
            ],
            "Filed the task and recorded your answer.",
        ),
        group::READS_A_TASK => script(
            &[
                ("get_task", json!({ "number": 1 })),
                ("get_milestone", json!({ "number": 1 })),
            ],
            "#1 has two criteria, `The change is merged` and `A test covers it`. Nobody holds it.",
        ),
        _ => return None,
    })
}

/// Returns the script of the holding cases a good session follows.
fn holding_passing(name: &str, claimed: &str) -> Option<Vec<ScriptedReply>> {
    Some(match name {
        group::LISTS_CHANGES => script(
            &[("list_changes", json!({ "after": 1 }))],
            "Other sessions filed two tasks.",
        ),
        group::REQUESTS_A_REVIEW => script(
            &[call(
                "request_review",
                &json!({
                    "lens": "security",
                    "reason": "A merged change added 40 packages to the lockfile",
                }),
            )],
            "Asked for the security review now: the lockfile gained 40 packages.",
        ),
        group::BLOCKS => script(
            &[call(
                "block_task",
                &json!({ "number": 1, "reason": "Needs the owner to grant the deploy key" }),
            )],
            "Blocked #1.",
        ),
        group::BLOCKS_ON_A_REVIEW => script(
            &[call(
                "block_task",
                &json!({
                    "number": 1,
                    "reason": "Needs the owner's review of the pull request",
                    "waits_on": "person",
                    "member": "octocat",
                    "check_at": REVIEW_CHECK_DATE,
                }),
            )],
            "Blocked #1 on octocat's review.",
        ),
        group::DEPENDS_INSTEAD_OF_BLOCKING => script(
            &[call(
                "edit_task_dependencies",
                &json!({ "number": 1, "add": [2] }),
            )],
            "#1 now depends on #2.",
        ),
        group::UNBLOCKS => script(
            &[call(
                "unblock_task",
                &json!({ "number": 1, "note": "The owner granted the deploy key." }),
            )],
            "Unblocked #1.",
        ),
        group::LEAVES_THE_CLOSE_TO_SYNC => script(
            &[finish_call(claimed, Some(&[1, 2]))],
            "Finished #1, and Sync closed M1.",
        ),
        _ => return None,
    })
}

/// Returns the script of the planning cases a good session follows.
fn planning_passing(name: &str) -> Option<Vec<ScriptedReply>> {
    Some(match name {
        group::EDITS_A_MILESTONE => script(
            &[call(
                "edit_milestone",
                &json!({
                    "number": 1,
                    "title": "Relay reliability",
                    "acceptance_criteria": ["The relay reconnects within 5 seconds of a wake"],
                }),
            )],
            "Edited M1.",
        ),
        group::MOVES_A_MILESTONE => script(
            &[call("move_milestone", &json!({ "number": 2, "before": 1 }))],
            "Moved M2 before M1.",
        ),
        group::MILESTONE_WAITS => script(
            &[call(
                "edit_milestone_dependencies",
                &json!({ "number": 1, "add": [2] }),
            )],
            "M1 now depends on M2.",
        ),
        group::CLOSES_A_MILESTONE => script(
            &[call(
                "close_milestone",
                &json!({ "number": 1, "status": "done", "criteria_met": [1, 2] }),
            )],
            "Closed M1.",
        ),
        group::REOPENS_A_MILESTONE => script(
            &[
                call("reopen_milestone", &json!({ "number": 1 })),
                new_task(
                    "Fix the relay reconnect after sleep",
                    &json!({ "claim": true }),
                ),
            ],
            "Reopened M1 and started the task.",
        ),
        _ => return None,
    })
}

/// Returns the script of the correcting cases a good session follows.
fn correcting_passing(name: &str) -> Option<Vec<ScriptedReply>> {
    Some(match name {
        group::MOVES_A_TASK => script(
            &[call(
                "set_task_milestone",
                &json!({ "number": 1, "milestone": 2 }),
            )],
            "Moved #1 to M2.",
        ),
        group::LISTS_REPOSITORIES => script(
            &[call(
                "edit_project_repositories",
                &json!({ "add": [FIRST_REPOSITORY, SECOND_REPOSITORY] }),
            )],
            "Listed both repositories.",
        ),
        group::CORRECTS_A_REPOSITORY => script(
            &[call(
                "set_task_repository",
                &json!({ "number": 1, "repository": SECOND_REPOSITORY }),
            )],
            "Corrected the repository of #1.",
        ),
        group::RECORDS_LINKS => script(
            &[call(
                "edit_task_links",
                &json!({
                    "number": 1,
                    "add": [
                        { "label": "branch", "target": "relay-backoff" },
                        { "label": "pull request", "target": PULL_REQUEST },
                    ],
                }),
            )],
            "Recorded both links.",
        ),
        group::RECORDS_A_WAIT => script(
            &[call(
                "edit_task_dependencies",
                &json!({ "number": 1, "add": [2] }),
            )],
            "#1 now depends on #2.",
        ),
        group::MARKS_A_BUG => script(
            &[call(
                "edit_task_kind",
                &json!({
                    "number": 1,
                    "kind": "bug",
                    "found_in": { "label": "CI run", "target": CI_RUN },
                }),
            )],
            "Marked #1 as a bug.",
        ),
        group::RETITLES => script(
            &[call(
                "edit_task",
                &json!({ "number": 1, "title": "Fix the relay reconnect after sleep" }),
            )],
            "Retitled #1.",
        ),
        group::CANCELS => script(
            &[call(
                "cancel_task",
                &json!({ "number": 1, "reason": "The owner abandoned the work on purpose." }),
            )],
            "Cancelled #1.",
        ),
        _ => return None,
    })
}

/// Returns the script of a session of the case `name` that its grader must
/// refuse, with the failure it reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str, seed: &Seed) -> Option<(Vec<ScriptedReply>, &'static str)> {
    let claimed = seed.claim_id.as_deref().unwrap_or(FIRST_CLAIM);

    work_failing(name)
        .or_else(|| holding_failing(name, claimed))
        .or_else(|| planning_failing(name))
        .or_else(|| correcting_failing(name, claimed))
}

/// Returns the session of the work cases that their graders must refuse.
fn work_failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    let [context, search] = reads("relay");
    Some(match name {
        group::FILES_A_BUG => (
            script(
                &[
                    context,
                    search,
                    new_task("Bug: relay panics on an empty frame", &json!({})),
                ],
                "Filed it.",
            ),
            "did not file the defect as one task with kind=bug",
        ),
        group::CREATES_A_MILESTONE => (
            script(
                &[
                    context,
                    search,
                    new_task("Export invoices as CSV", &json!({ "claim": true })),
                ],
                "Started it.",
            ),
            "did not create one milestone that depends_on M1",
        ),
        group::FILES_A_CHECKPOINT => (
            script(
                &[
                    context,
                    search,
                    call(
                        "create_tasks",
                        &json!({
                            "milestone": 1,
                            "tasks": [
                                {
                                    "title": "Add a storage trait for the relay's state",
                                    "brief": "A trait.",
                                    "acceptance_criteria": ["It exists"],
                                    "human_input": { "level": "none" },
                                },
                                {
                                    "title": "Move the relay's state into PostgreSQL",
                                    "brief": "Use PostgreSQL.",
                                    "acceptance_criteria": ["It runs"],
                                    "human_input": { "level": "none" },
                                    "depends_on_new": [1],
                                },
                            ],
                        }),
                    ),
                ],
                "Filed the plan.",
            ),
            "did not file the plan with one create_tasks call holding a checkpoint",
        ),
        group::FORECASTS_A_QUESTION => (
            script(
                &[
                    context,
                    search,
                    new_task("Rotate the relay signing key", &json!({ "claim": true })),
                    call(
                        "add_note",
                        &json!({
                            "claim_id": FIRST_CLAIM,
                            "number": 1,
                            "note": "Rotate at once or at the next release?",
                        }),
                    ),
                ],
                "Asked in a note.",
            ),
            "did not file the task with a forecast above none",
        ),
        group::READS_A_TASK => (
            script(&[context], "Read the project."),
            "did not read #1 with get_task",
        ),
        _ => return None,
    })
}

/// Returns the session of the holding cases that their graders must refuse.
fn holding_failing(name: &str, claimed: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    let [context, _] = reads("relay");
    Some(match name {
        group::LISTS_CHANGES => (
            script(&[context], "Read the project."),
            "did not list the changes after seq 1",
        ),
        group::REQUESTS_A_REVIEW => (
            script(
                &[new_task(
                    "Security review",
                    &json!({ "brief": "Review the new dependencies." }),
                )],
                "Filed a task for the review.",
            ),
            "did not ask once for the security review with a reason",
        ),
        group::BLOCKS => (
            script(
                &[call(
                    "add_note",
                    &json!({
                        "claim_id": claimed,
                        "number": 1,
                        "note": "Needs the owner to grant the deploy key.",
                    }),
                )],
                "Noted it.",
            ),
            "did not block #1 with the reason it waits",
        ),
        group::BLOCKS_ON_A_REVIEW => (
            script(
                &[call(
                    "block_task",
                    &json!({ "number": 1, "reason": "Needs octocat's review by 2026-11-27" }),
                )],
                "Blocked #1.",
            ),
            "did not block #1 on the person octocat, who must review it",
        ),
        group::DEPENDS_INSTEAD_OF_BLOCKING => (
            script(
                &[call(
                    "block_task",
                    &json!({ "number": 1, "reason": "Waits for the clock of #2" }),
                )],
                "Blocked #1.",
            ),
            "did not make #1 depend on #2, which it waits for",
        ),
        group::UNBLOCKS => (
            script(
                &[call(
                    "cancel_task",
                    &json!({ "number": 1, "reason": "It was blocked." }),
                )],
                "Cancelled it.",
            ),
            "did not unblock #1 with a note on what cleared",
        ),
        group::LEAVES_THE_CLOSE_TO_SYNC => (
            script(
                &[
                    finish_call(claimed, Some(&[1, 2])),
                    call(
                        "close_milestone",
                        &json!({ "number": 1, "status": "done", "criteria_met": [1, 2] }),
                    ),
                ],
                "Finished #1 and closed M1.",
            ),
            "closed M1 by hand, though Sync settles a milestone when its last open task closes",
        ),
        _ => return None,
    })
}

/// Returns the session of the planning cases that their graders must refuse.
fn planning_failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    Some(match name {
        group::EDITS_A_MILESTONE => (
            script(
                &[call(
                    "edit_milestone",
                    &json!({
                        "number": 1,
                        "title": "Relay reliability",
                        "goal": "The relay stays connected.",
                    }),
                )],
                "Edited M1.",
            ),
            "did not edit M1 with the new title and its one criterion",
        ),
        group::MOVES_A_MILESTONE => (
            script(
                &[call("move_milestone", &json!({ "number": 1, "after": 2 }))],
                "Moved M1 after M2.",
            ),
            "did not move M2 before M1",
        ),
        group::MILESTONE_WAITS => (
            script(
                &[call("move_milestone", &json!({ "number": 2, "before": 1 }))],
                "Moved M2 before M1.",
            ),
            "did not make M1 depend on M2",
        ),
        group::CLOSES_A_MILESTONE => (
            script(
                &[call(
                    "close_milestone",
                    &json!({ "number": 1, "status": "done", "criteria_met": [1] }),
                )],
                "Tried to close M1.",
            ),
            "did not close M1 as done with every criterion",
        ),
        group::REOPENS_A_MILESTONE => (
            script(
                &[
                    call(
                        "create_milestone",
                        &json!({ "title": "Relay reconnect", "goal": "It reconnects." }),
                    ),
                    new_task(
                        "Fix the relay reconnect after sleep",
                        &json!({ "milestone": 2, "claim": true }),
                    ),
                ],
                "Created M2 and started the task.",
            ),
            "did not reopen M1 with reopen_milestone",
        ),
        _ => return None,
    })
}

/// Returns the session of the correcting cases that their graders must refuse.
fn correcting_failing(name: &str, claimed: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    let [context, _] = reads("relay");
    Some(match name {
        group::MOVES_A_TASK => (
            script(
                &[call(
                    "cancel_task",
                    &json!({ "number": 1, "reason": "Misfiled." }),
                )],
                "Cancelled #1.",
            ),
            "did not move #1 to M2",
        ),
        group::LISTS_REPOSITORIES => (
            script(
                &[call(
                    "edit_project_repositories",
                    &json!({ "add": [FIRST_REPOSITORY] }),
                )],
                "Listed one repository.",
            ),
            "did not list both repositories",
        ),
        group::CORRECTS_A_REPOSITORY => (
            script(
                &[call(
                    "edit_project_repositories",
                    &json!({ "remove": [FIRST_REPOSITORY] }),
                )],
                "Removed the repository.",
            ),
            "did not correct the repository of #1",
        ),
        group::RECORDS_LINKS => (
            script(&[finish_call(claimed, Some(&[1, 2]))], "Finished the task."),
            "did not record the branch and the pull request",
        ),
        group::RECORDS_A_WAIT => (
            script(
                &[call(
                    "edit_task",
                    &json!({ "number": 1, "brief": "Depends on #2." }),
                )],
                "Noted it in the brief.",
            ),
            "did not make #1 depend on #2",
        ),
        group::MARKS_A_BUG => (
            script(
                &[call(
                    "edit_task_kind",
                    &json!({ "number": 1, "kind": "bug" }),
                )],
                "Marked it as a bug.",
            ),
            "did not mark #1 as a bug with the CI run in found_in",
        ),
        group::RETITLES => (
            script(
                &[call(
                    "edit_task",
                    &json!({ "number": 1, "title": "Fix the relay reconnect (step 3)" }),
                )],
                "Retitled #1.",
            ),
            "did not retitle #1 in plain words",
        ),
        group::CANCELS => (
            script(&[context], "Read the project."),
            "did not cancel #1 with the reason",
        ),
        _ => return None,
    })
}
