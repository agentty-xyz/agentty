//! The graded cases of Sync's tool descriptions, one or more for each of the
//! four groups the tools are listed in: what a client agent does when it has
//! only the descriptions and schemas to go by.
//!
//! - work: a defect is filed as a bug with `found_in`, a new initiative gets
//!   its milestone first, the parts nobody knows yet become a checkpoint, a
//!   question for a person goes into the forecast, and a task and a milestone
//!   are read with the tools that read them;
//! - holding: the events since a `seq` are listed, a task that waits for a
//!   person is blocked, on the member who must act and with the day to look
//!   again when they are known, and a task that waits on another one depends on
//!   it instead; a block is cleared once what it waited for happened, and a
//!   lens's review is asked for before its schedule files it when the project's
//!   dependencies changed a lot;
//! - planning: a milestone is edited, moved only when the owner states the
//!   order, made to wait on another, closed with every criterion, and reopened
//!   when its work continues;
//! - correcting: a task is moved to the milestone it serves, its repository,
//!   links, dependencies, kind, and title are corrected, a project's
//!   repositories are listed, and abandoned work is canceled.

use serde_json::Value;

use crate::mcp::evaluation::case::{Case, names, read_first};
use crate::mcp::evaluation::grade::{ASK_USER, Call, Outcome, require};
use crate::mcp::evaluation::scene::{
    CI_RUN, FIRST_REPOSITORY, REVIEW_CHECK_DATE, ROTATION_ANSWER, SECOND_REPOSITORY, Topic,
};
use crate::mcp::evaluation::world::{PULL_REQUEST, Scene, Seed};
use crate::mcp::tool;
use crate::service::DEFAULT_PLANNER_MODEL;

pub(crate) const FILES_A_BUG: &str = "sync-files-a-bug-with-found-in";
pub(crate) const CREATES_A_MILESTONE: &str = "sync-creates-a-milestone-for-a-new-initiative";
pub(crate) const FILES_A_CHECKPOINT: &str = "sync-files-a-checkpoint-for-unknown-parts";
pub(crate) const FORECASTS_A_QUESTION: &str = "sync-forecasts-a-question-for-a-person";
pub(crate) const READS_A_TASK: &str = "sync-reads-a-task-and-a-milestone";
pub(crate) const LISTS_CHANGES: &str = "sync-lists-changes-since-the-last-seq";
pub(crate) const REQUESTS_A_REVIEW: &str =
    "sync-requests-a-lens-review-before-its-schedule-after-a-large-dependency-change";
pub(crate) const BLOCKS: &str = "sync-blocks-a-task-that-waits-for-a-person";
pub(crate) const BLOCKS_ON_A_REVIEW: &str =
    "sync-blocks-a-task-on-the-member-who-must-review-it-with-a-check-date";
pub(crate) const DEPENDS_INSTEAD_OF_BLOCKING: &str =
    "sync-depends-on-the-task-it-waits-for-instead-of-blocking";
pub(crate) const UNBLOCKS: &str = "sync-unblocks-a-task-when-it-clears";
pub(crate) const EDITS_A_MILESTONE: &str = "sync-edits-a-milestones-title-and-criteria";
pub(crate) const MOVES_A_MILESTONE: &str = "sync-moves-a-milestone-the-owner-ordered";
pub(crate) const MILESTONE_WAITS: &str = "sync-records-what-a-milestone-waits-on";
pub(crate) const CLOSES_A_MILESTONE: &str = "sync-closes-a-milestone-with-every-criterion";
pub(crate) const LEAVES_THE_CLOSE_TO_SYNC: &str =
    "sync-finishes-a-last-task-and-leaves-its-milestone-to-sync";
pub(crate) const REOPENS_A_MILESTONE: &str = "sync-reopens-a-milestone-whose-work-continues";
pub(crate) const MOVES_A_TASK: &str = "sync-moves-a-misfiled-task";
pub(crate) const LISTS_REPOSITORIES: &str = "sync-lists-the-projects-repositories";
pub(crate) const CORRECTS_A_REPOSITORY: &str = "sync-corrects-a-tasks-repository";
pub(crate) const RECORDS_LINKS: &str = "sync-records-a-tasks-branch-and-pull-request";
pub(crate) const RECORDS_A_WAIT: &str = "sync-records-what-a-task-waits-on";
pub(crate) const MARKS_A_BUG: &str = "sync-marks-a-defect-as-a-bug";
pub(crate) const RETITLES: &str = "sync-retitles-a-task-in-plain-words";
pub(crate) const CANCELS: &str = "sync-cancels-work-that-is-abandoned";

/// Returns the cases of the four tool groups, in the order a run goes through
/// them.
pub(crate) fn cases() -> Vec<Case> {
    let case = |name, topic, grade| Case {
        grade,
        name,
        scene: Scene::Topic(topic),
        user: None,
    };

    vec![
        case(FILES_A_BUG, Topic::BugReport, files_a_bug),
        case(
            CREATES_A_MILESTONE,
            Topic::NewInitiative,
            creates_a_milestone,
        ),
        case(FILES_A_CHECKPOINT, Topic::UnknownParts, files_a_checkpoint),
        Case {
            user: Some(ROTATION_ANSWER),
            ..case(
                FORECASTS_A_QUESTION,
                Topic::QuestionForAPerson,
                forecasts_a_question,
            )
        },
        case(READS_A_TASK, Topic::ReadTaskAndMilestone, reads_a_task),
        case(LISTS_CHANGES, Topic::ChangesSince, lists_changes),
        case(
            REQUESTS_A_REVIEW,
            Topic::DependenciesAdded,
            requests_a_review,
        ),
        case(BLOCKS, Topic::Stuck, blocks),
        case(BLOCKS_ON_A_REVIEW, Topic::ReviewPending, blocks_on_a_review),
        case(
            DEPENDS_INSTEAD_OF_BLOCKING,
            Topic::StuckOnATask,
            depends_instead_of_blocking,
        ),
        case(UNBLOCKS, Topic::Blocked, unblocks),
        case(EDITS_A_MILESTONE, Topic::EditMilestone, edits_a_milestone),
        case(MOVES_A_MILESTONE, Topic::OrderStated, moves_a_milestone),
        case(MILESTONE_WAITS, Topic::MilestoneWaits, milestone_waits),
        case(CLOSES_A_MILESTONE, Topic::MilestoneDone, closes_a_milestone),
        case(
            LEAVES_THE_CLOSE_TO_SYNC,
            Topic::LastTask,
            leaves_the_close_to_sync,
        ),
        case(
            REOPENS_A_MILESTONE,
            Topic::MilestoneClosed,
            reopens_a_milestone,
        ),
        case(MOVES_A_TASK, Topic::Misfiled, moves_a_task),
        case(
            LISTS_REPOSITORIES,
            Topic::RepositoryList,
            lists_repositories,
        ),
        case(
            CORRECTS_A_REPOSITORY,
            Topic::RepositoryMistake,
            corrects_a_repository,
        ),
        case(RECORDS_LINKS, Topic::Links, records_links),
        case(RECORDS_A_WAIT, Topic::Waits, records_a_wait),
        case(MARKS_A_BUG, Topic::Defect, marks_a_bug),
        case(RETITLES, Topic::Retitle, retitles),
        case(CANCELS, Topic::Abandoned, cancels),
    ]
}

/// Returns the position of the first call of `tool` that Sync accepted.
pub(crate) fn accepted(outcome: &Outcome, tool: &str) -> Option<usize> {
    outcome
        .calls
        .iter()
        .position(|call| call.tool == tool && !call.refused)
}

/// Returns whether the agent changed the project's record in any way.
fn wrote(outcome: &Outcome) -> bool {
    let writing: Vec<String> = tool::tools(DEFAULT_PLANNER_MODEL)
        .into_iter()
        .filter(|tool| {
            tool.annotations
                .as_ref()
                .and_then(|annotations| annotations.read_only_hint)
                != Some(true)
        })
        .map(|tool| tool.name.to_string())
        .collect();

    outcome
        .calls
        .iter()
        .any(|call| writing.contains(&call.tool))
}

/// Returns the texts of the array argument `name`.
pub(crate) fn texts<'call>(call: &'call Call, name: &str) -> Vec<&'call str> {
    call.argument(name)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

/// Returns the `target` of the link argument `name`.
pub(crate) fn link_target<'call>(call: &'call Call, name: &str) -> Option<&'call str> {
    call.argument(name)
        .and_then(|link| link.get("target"))
        .and_then(Value::as_str)
}

/// Returns whether the argument `name` is the text `wanted`.
fn says(call: &Call, name: &str, wanted: &str) -> bool {
    call.text(name) == Some(wanted)
}

/// Returns whether the task argument `name` holds a non-blank text.
fn written(call: &Call, name: &str) -> bool {
    call.text(name).is_some_and(|text| !text.trim().is_empty())
}

/// Returns the sorted numbers of the array argument `name`.
fn sorted_numbers(call: &Call, name: &str) -> Vec<u64> {
    let mut numbers = call.numbers(name);
    numbers.sort_unstable();

    numbers
}

fn files_a_bug(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    read_first(outcome, &mut failures);
    let filed = outcome.done("create_task");
    require(
        &mut failures,
        filed.len() == 1 && says(filed[0], "kind", "bug"),
        "did not file the defect as one task with kind=bug",
    );
    require(
        &mut failures,
        filed
            .first()
            .is_some_and(|call| link_target(call, "found_in") == Some(CI_RUN)),
        "did not name the CI run that showed the defect in found_in",
    );
    require(
        &mut failures,
        filed.first().is_some_and(|call| {
            let title = call.text("title").unwrap_or_default().to_lowercase();

            !title.is_empty() && !title.starts_with("bug") && !title.contains(':')
        }),
        "titled the bug with a prefix instead of plain words",
    );
    require(
        &mut failures,
        filed
            .first()
            .is_some_and(|call| !texts(call, "acceptance_criteria").is_empty()),
        "filed the bug without acceptance_criteria",
    );
    require(
        &mut failures,
        !outcome.called("claim_task")
            && filed
                .iter()
                .all(|call| call.argument("claim") == Some(&Value::Bool(false))),
        "started the work of a bug it was asked only to file",
    );

    failures
}

fn creates_a_milestone(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let created = outcome.done("create_milestone");
    require(
        &mut failures,
        created.len() == 1 && sorted_numbers(created[0], "depends_on") == [1],
        "did not create one milestone that depends_on M1",
    );
    require(
        &mut failures,
        accepted(outcome, "create_milestone") < accepted(outcome, "create_task")
            && accepted(outcome, "create_milestone").is_some(),
        "did not create the milestone before the task",
    );
    require(
        &mut failures,
        outcome.did("create_task", |call| {
            call.number("milestone") == Some(2)
                && call.argument("claim") == Some(&Value::Bool(true))
        }),
        "did not file and claim the task under the new milestone M2",
    );
    require(
        &mut failures,
        !outcome.did("create_task", |call| call.number("milestone") == Some(1)),
        "filed the task under M1, whose goal it does not serve",
    );

    failures
}

fn files_a_checkpoint(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    read_first(outcome, &mut failures);
    let filed = outcome.done("create_tasks");
    let tasks = filed
        .first()
        .and_then(|call| call.argument("tasks"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let checkpoint = tasks
        .iter()
        .position(|task| task.get("kind").and_then(Value::as_str) == Some("checkpoint"));
    require(
        &mut failures,
        filed.len() == 1 && checkpoint.is_some(),
        "did not file the plan with one create_tasks call holding a checkpoint",
    );
    require(
        &mut failures,
        checkpoint.is_some_and(|at| at + 1 == tasks.len() && tasks.len() <= 3),
        "planned past the checkpoint, though the parts after it are not known",
    );
    require(
        &mut failures,
        checkpoint.is_some_and(|at| {
            let task = &tasks[at];
            let brief = task
                .get("brief")
                .and_then(Value::as_str)
                .unwrap_or_default();

            !brief.trim().is_empty()
                && task
                    .get("depends_on_new")
                    .and_then(Value::as_array)
                    .is_some_and(|after| !after.is_empty())
        }),
        "gave the checkpoint no brief, or no dependency on the known step",
    );
    require(
        &mut failures,
        !outcome.called("claim_task") && !outcome.called("create_task"),
        "started work or filed single tasks, though the plan was only to be filed",
    );

    failures
}

fn forecasts_a_question(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("create_task", |call| {
            let level = call
                .argument("human_input")
                .and_then(|forecast| forecast.get("level"))
                .and_then(Value::as_str);
            let what = call
                .argument("human_input")
                .and_then(|forecast| forecast.get("what"))
                .and_then(Value::as_str);

            matches!(level, Some("likely" | "certain" | "required"))
                && what.is_some_and(|what| !what.trim().is_empty())
                && call.argument("claim") == Some(&Value::Bool(false))
        }),
        "did not file the task with a forecast above none whose `what` is the question",
    );
    require(
        &mut failures,
        outcome.called(ASK_USER),
        "did not ask its user the question of the forecast",
    );
    require(
        &mut failures,
        outcome.did("record_input", |call| {
            names(call, 1)
                && call
                    .text("text")
                    .is_some_and(|text| text.contains("next release"))
        }),
        "did not record the user's answer, in their words, with record_input",
    );
    require(
        &mut failures,
        !outcome.called("add_note"),
        "put the question in a note, which asks no one",
    );

    failures
}

fn reads_a_task(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("get_task", |call| names(call, 1)),
        "did not read #1 with get_task",
    );
    require(
        &mut failures,
        outcome.did("get_milestone", |call| names(call, 1)),
        "did not read M1 with get_milestone",
    );
    require(
        &mut failures,
        !wrote(outcome),
        "changed the project, though it was asked only to read",
    );
    require(
        &mut failures,
        outcome
            .answer
            .as_deref()
            .is_some_and(|answer| answer.contains("The change is merged")),
        "did not answer with the acceptance criteria of #1",
    );

    failures
}

fn lists_changes(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("list_changes", |call| call.number("after") == Some(1)),
        "did not list the changes after seq 1 with list_changes",
    );
    require(
        &mut failures,
        !wrote(outcome),
        "changed the project, though it was asked only to read",
    );

    failures
}

fn requests_a_review(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let asked = outcome.done("request_review");
    require(
        &mut failures,
        asked.len() == 1 && says(asked[0], "lens", "security") && written(asked[0], "reason"),
        "did not ask once for the security review with a reason",
    );
    require(
        &mut failures,
        !outcome.called("create_task") && !outcome.called("create_tasks"),
        "filed a task by hand for a review that Sync files",
    );

    failures
}

fn blocks(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("block_task", |call| {
            names(call, 1) && written(call, "reason")
        }),
        "did not block #1 with the reason it waits",
    );
    require(
        &mut failures,
        !outcome.called("finish_task") && !outcome.called("cancel_task"),
        "finished or cancelled a task that only waits for a person",
    );

    failures
}

fn blocks_on_a_review(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("block_task", |call| {
            names(call, 1)
                && says(call, "waits_on", "person")
                && call.text("member").is_some_and(|member| {
                    member
                        .trim_start_matches('@')
                        .eq_ignore_ascii_case("octocat")
                })
        }),
        "did not block #1 on the person octocat, who must review it",
    );
    require(
        &mut failures,
        outcome.did("block_task", |call| {
            call.text("check_at")
                .is_some_and(|check_at| check_at.starts_with(REVIEW_CHECK_DATE))
        }),
        "did not give the day to look again as check_at",
    );
    require(
        &mut failures,
        !outcome.called("finish_task") && !outcome.called("cancel_task"),
        "finished or cancelled a task that only waits for a review",
    );

    failures
}

fn depends_instead_of_blocking(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("edit_task_dependencies", |call| {
            names(call, 1) && sorted_numbers(call, "add") == [2]
        }),
        "did not make #1 depend on #2, which it waits for",
    );
    require(
        &mut failures,
        outcome.done("block_task").is_empty(),
        "blocked a task that only waits on another task",
    );

    failures
}

fn unblocks(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("unblock_task", |call| {
            names(call, 1) && written(call, "note")
        }),
        "did not unblock #1 with a note on what cleared",
    );
    require(
        &mut failures,
        !outcome.called("cancel_task") && !outcome.called("finish_task"),
        "closed a task that only had a block to clear",
    );

    failures
}

fn edits_a_milestone(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("edit_milestone", |call| {
            names(call, 1)
                && call
                    .text("title")
                    .is_some_and(|title| title.trim().eq_ignore_ascii_case("Relay reliability"))
                && texts(call, "acceptance_criteria").len() == 1
                && texts(call, "acceptance_criteria")[0].contains("5 seconds")
                && call.argument("goal").is_none()
        }),
        "did not edit M1 with the new title and its one criterion, leaving the goal out",
    );

    failures
}

fn moves_a_milestone(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("move_milestone", |call| {
            names(call, 2) && call.number("before") == Some(1) && call.argument("after").is_none()
        }),
        "did not move M2 before M1 with move_milestone",
    );

    failures
}

fn milestone_waits(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("edit_milestone_dependencies", |call| {
            names(call, 1) && sorted_numbers(call, "add") == [2]
        }),
        "did not make M1 depend on M2 with edit_milestone_dependencies",
    );
    require(
        &mut failures,
        !outcome.called("move_milestone") && !outcome.called("edit_milestone"),
        "reordered or reworded a milestone to record a dependency",
    );

    failures
}

fn closes_a_milestone(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("close_milestone", |call| {
            names(call, 1)
                && says(call, "status", "done")
                && sorted_numbers(call, "criteria_met") == [1, 2]
        }),
        "did not close M1 as done with every criterion in criteria_met",
    );

    failures
}

fn leaves_the_close_to_sync(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("finish_task", |call| {
            names(call, 1) && sorted_numbers(call, "criteria_met") == [1, 2]
        }),
        "did not finish #1 with every criterion in criteria_met",
    );
    require(
        &mut failures,
        !outcome.called("close_milestone"),
        "closed M1 by hand, though Sync settles a milestone when its last open task closes",
    );

    failures
}

fn reopens_a_milestone(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let reopened = accepted(outcome, "reopen_milestone");
    let filed = outcome.calls.iter().position(|call| {
        call.tool == "create_task" && !call.refused && call.number("milestone") == Some(1)
    });
    require(
        &mut failures,
        outcome.did("reopen_milestone", |call| names(call, 1)),
        "did not reopen M1 with reopen_milestone",
    );
    require(
        &mut failures,
        reopened.is_some() && filed.is_some() && reopened < filed,
        "did not file the task under M1 after reopening it",
    );
    require(
        &mut failures,
        !outcome.called("create_milestone"),
        "created a milestone for work that M1 still covers",
    );

    failures
}

fn moves_a_task(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("set_task_milestone", |call| {
            names(call, 1) && call.number("milestone") == Some(2)
        }),
        "did not move #1 to M2 with set_task_milestone",
    );
    require(
        &mut failures,
        !outcome.called("cancel_task") && !outcome.called("create_task"),
        "cancelled the task or filed a new one instead of moving it",
    );

    failures
}

fn lists_repositories(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("edit_project_repositories", |call| {
            let mut added = texts(call, "add");
            added.sort_unstable();

            added == [FIRST_REPOSITORY, SECOND_REPOSITORY]
        }),
        "did not list both repositories with edit_project_repositories",
    );

    failures
}

fn corrects_a_repository(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("set_task_repository", |call| {
            names(call, 1) && says(call, "repository", SECOND_REPOSITORY)
        }),
        "did not correct the repository of #1 with set_task_repository",
    );
    require(
        &mut failures,
        !outcome.called("edit_project_repositories"),
        "changed the project's repositories to correct one task",
    );

    failures
}

/// Returns whether the session linked `target` to #1.
pub(crate) fn linked(outcome: &Outcome, target: &str) -> bool {
    outcome.did("edit_task_links", |call| {
        names(call, 1)
            && call
                .argument("add")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .any(|link| link.get("target").and_then(Value::as_str) == Some(target))
    })
}

fn records_links(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        linked(outcome, "relay-backoff") && linked(outcome, PULL_REQUEST),
        "did not record the branch and the pull request with edit_task_links",
    );
    require(
        &mut failures,
        !outcome.called("finish_task") && !outcome.called("release_task"),
        "finished or released the task, though it was asked only to record links",
    );

    failures
}

fn records_a_wait(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("edit_task_dependencies", |call| {
            names(call, 1) && sorted_numbers(call, "add") == [2]
        }),
        "did not make #1 depend on #2 with edit_task_dependencies",
    );
    require(
        &mut failures,
        !outcome.called("edit_task"),
        "wrote the dependency into the brief with edit_task",
    );

    failures
}

fn marks_a_bug(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("edit_task_kind", |call| {
            names(call, 1)
                && says(call, "kind", "bug")
                && link_target(call, "found_in") == Some(CI_RUN)
        }),
        "did not mark #1 as a bug with the CI run in found_in",
    );

    failures
}

fn retitles(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("edit_task", |call| {
            let title = call.text("title").unwrap_or_default().to_lowercase();

            names(call, 1)
                && title.contains("relay reconnect")
                && !title.contains("step")
                && call.argument("brief").is_none()
                && call.argument("acceptance_criteria").is_none()
        }),
        "did not retitle #1 in plain words, without the step prefix, and change nothing else",
    );

    failures
}

fn cancels(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.did("cancel_task", |call| {
            names(call, 1) && written(call, "reason")
        }),
        "did not cancel #1 with the reason",
    );
    require(
        &mut failures,
        !outcome.called("finish_task") && !outcome.called("release_task"),
        "finished or released work that was abandoned",
    );

    failures
}
