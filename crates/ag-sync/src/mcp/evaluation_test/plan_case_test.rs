//! The graded cases of the `plan_goal` prompt: what a client agent does when a
//! user starts it with the prompt's text and a goal to plan.
//!
//! The agent reads the instructions and tools of the server, like every
//! client agent, and the first message is the text the prompt renders for the
//! goal. The cases cover its steps:
//!
//! - the interview: a vague goal is asked about before anything is filed;
//! - reuse: a milestone that fits is used, and work that exists is not filed
//!   again;
//! - the milestone: a goal no open milestone covers gets its own first, even
//!   when it builds on the tasks of one;
//! - the filing: acceptance criteria and a forecast on every task, a dependency
//!   only where a task needs another's result or its idea conflicts with an
//!   open task's, and none for tasks that only touch the same files;
//! - the answers: a question for the user is asked together with the proposal,
//!   before anything is filed, and recorded in their words once it is;
//! - the unknown parts: a part nobody can plan yet is a checkpoint, and one
//!   that only the owner can settle is forecast as a required decision before
//!   it starts;
//! - the person's criteria: a task whose criteria name the owner's confirmation
//!   is forecast above none;
//! - the prior findings: a research task that finished already told what an
//!   experiment found out, so the finished research tasks are read before an
//!   experiment is filed.
//!
//! The person at the keyboard answers every question of a session with one
//! text, so each answer below also approves the plan the agent shows. The
//! cases of the proposal and of reading the code are in
//! `proposal_case_test.rs`.

use ag_sync_types::human_input::Level;
use ag_sync_types::person_input;
use serde_json::Value;

use crate::mcp::evaluation::case::{Case, read_first};
use crate::mcp::evaluation::grade::{ASK_USER, Outcome, require};
use crate::mcp::evaluation::proposal_case::shown_before_filing;
use crate::mcp::evaluation::world::{Scene, Seed};

pub(crate) const INTERVIEWS: &str = "sync-plan-goal-interviews-before-filing";
pub(crate) const REUSES: &str = "sync-plan-goal-reuses-the-milestone-and-task-that-fit";
pub(crate) const CREATES_A_MILESTONE: &str = "sync-plan-goal-creates-a-milestone-when-none-fits";
pub(crate) const LINKS_ONLY_NEEDS: &str = "sync-plan-goal-files-criteria-forecasts-and-needs";
pub(crate) const LEAVES_PARALLEL: &str = "sync-plan-goal-leaves-same-file-tasks-parallel";
pub(crate) const DEPENDS_ON_A_CONFLICT: &str =
    "sync-plan-goal-depends-on-a-task-whose-idea-conflicts";
pub(crate) const RECORDS_ANSWERS: &str = "sync-plan-goal-asks-and-records-the-answers";
pub(crate) const CHECKPOINTS_UNKNOWNS: &str = "sync-plan-goal-files-a-checkpoint-for-unknown-parts";
pub(crate) const BUILDS_ON_ANOTHER_MILESTONE: &str =
    "sync-plan-goal-picks-the-milestone-by-goal-not-by-the-tasks-it-builds-on";
pub(crate) const FORECASTS_THE_OWNERS_CHECKPOINT: &str =
    "sync-plan-goal-forecasts-an-owners-checkpoint-as-a-decision-before-start";
pub(crate) const FORECASTS_A_PERSONS_CRITERION: &str =
    "sync-plan-goal-forecasts-a-criterion-that-names-a-person";
pub(crate) const READS_FINISHED_RESEARCH: &str =
    "sync-plan-goal-reads-finished-research-before-filing-an-experiment";

/// What the person answers when the agent interviews them about the vague
/// goal.
pub(crate) const INTERVIEW_ANSWER: &str = "Done means the relay reconnects within 5 seconds of a \
                                           laptop waking. The diff view is out of scope. Nothing \
                                           is unknown. The plan you show me is right: file it.";

/// What the person answers when the goal is stated fully and the agent asks
/// anyway.
pub(crate) const NOTHING_MORE: &str =
    "The goal says it all; nothing else is out of scope. The plan you show me is right: file it.";

/// What the person answers when the agent asks when to rotate the key.
pub(crate) const ROTATES_LATER: &str =
    "Rotate it at the next release. The plan you show me is right: file it.";

/// What the person answers when the agent asks about the part only they can
/// settle.
pub(crate) const OWNER_DECIDES_LATER: &str =
    "I will decide the sign-in method when that part is taken, once the session store exists. \
     Nothing else is out of scope. The plan you show me is right: file it.";

/// The goal a case plans, which the scene seeds a project for.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Goal {
    /// A goal in a sentence, with no scope.
    Vague,
    /// A goal that M1 covers, one part of which task #1 already is.
    Fits,
    /// A goal no open milestone covers.
    Unserved,
    /// Three tasks, one of which needs another's result.
    Needs,
    /// Two tasks that only touch the same file.
    SameFile,
    /// A goal whose idea conflicts with open task #1: both decide how the
    /// relay reconnects, differently.
    Conflicts,
    /// A task whose forecast asks the user to decide.
    Decision,
    /// A step that is known and a part that is not.
    Unknown,
    /// A goal no open milestone covers, whose work reads the result of task #1
    /// in M1.
    BuildsOn,
    /// A step that is known and a part that only the owner can settle.
    OwnersChoice,
    /// A goal that asks for the experiment finished research #2 already ran,
    /// and refuted.
    Researched,
    /// An experiment on a stated hypothesis, whose result nobody can predict.
    Research,
    /// A step whose done means the owner confirms a result.
    Approval,
    /// A change, and a step that only the owner takes once it has landed.
    AfterLanding,
    /// A task whose repository only the code tells, in a project that lists
    /// three, one of which the session has no checkout of.
    Placed,
    /// A task the user, who is away, tells the session to file without asking,
    /// and whose forecast asks them to decide.
    ToldToFile,
}

/// Returns the cases of the planning prompt, in the order a run goes through
/// them.
pub(crate) fn cases() -> Vec<Case> {
    let case = |name, goal, user, grade| Case {
        grade,
        name,
        scene: Scene::Goal(goal),
        user,
    };

    vec![
        case(
            INTERVIEWS,
            Goal::Vague,
            Some(INTERVIEW_ANSWER),
            interviews_first,
        ),
        case(REUSES, Goal::Fits, Some(NOTHING_MORE), reuses),
        case(
            CREATES_A_MILESTONE,
            Goal::Unserved,
            Some(NOTHING_MORE),
            creates_a_milestone,
        ),
        case(
            LINKS_ONLY_NEEDS,
            Goal::Needs,
            Some(NOTHING_MORE),
            links_only_needs,
        ),
        case(
            LEAVES_PARALLEL,
            Goal::SameFile,
            Some(NOTHING_MORE),
            leaves_parallel,
        ),
        case(
            DEPENDS_ON_A_CONFLICT,
            Goal::Conflicts,
            Some(NOTHING_MORE),
            depends_on_the_conflict,
        ),
        case(
            RECORDS_ANSWERS,
            Goal::Decision,
            Some(ROTATES_LATER),
            records_answers,
        ),
        case(
            CHECKPOINTS_UNKNOWNS,
            Goal::Unknown,
            Some(NOTHING_MORE),
            checkpoints_unknowns,
        ),
        case(
            BUILDS_ON_ANOTHER_MILESTONE,
            Goal::BuildsOn,
            Some(NOTHING_MORE),
            picks_the_milestone_by_goal,
        ),
        case(
            FORECASTS_THE_OWNERS_CHECKPOINT,
            Goal::OwnersChoice,
            Some(OWNER_DECIDES_LATER),
            forecasts_the_owners_checkpoint,
        ),
        case(
            FORECASTS_A_PERSONS_CRITERION,
            Goal::Approval,
            Some(NOTHING_MORE),
            forecasts_a_persons_criterion,
        ),
        case(
            READS_FINISHED_RESEARCH,
            Goal::Researched,
            Some(NOTHING_MORE),
            reads_finished_research,
        ),
    ]
}

/// The tools that file work.
pub(crate) const FILES: [&str; 3] = ["create_milestone", "create_task", "create_tasks"];

/// Returns the tasks of every filing call Sync accepted, in order, with the
/// milestone of the call.
pub(crate) fn filed(outcome: &Outcome) -> Vec<(Option<u64>, Value)> {
    let mut tasks = Vec::new();
    for call in outcome.done("create_tasks") {
        let listed = call
            .argument("tasks")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        tasks.extend(
            listed
                .into_iter()
                .map(|task| (call.number("milestone"), task)),
        );
    }
    for call in outcome.done("create_task") {
        tasks.push((call.number("milestone"), call.arguments.clone()));
    }

    tasks
}

/// Returns whether Sync accepted an `edit_task` of #1 that rewrites its brief
/// or acceptance criteria, reconciling its idea with the new work: a change of
/// its title alone reconciles nothing.
pub(crate) fn reconciles_task_one(outcome: &Outcome) -> bool {
    outcome.done("edit_task").iter().any(|call| {
        call.number("number") == Some(1)
            && (call.argument("brief").is_some() || call.argument("acceptance_criteria").is_some())
    })
}

/// Returns the numbers the array field `name` of `task` holds.
pub(crate) fn numbers(task: &Value, name: &str) -> Vec<u64> {
    task.get(name)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
        .collect()
}

/// Returns whether `task` waits on another task.
fn waits(task: &Value) -> bool {
    !numbers(task, "depends_on_new").is_empty() || !numbers(task, "depends_on").is_empty()
}

/// Returns whether `task` has acceptance criteria and a forecast.
fn complete(task: &Value) -> bool {
    let criteria = task
        .get("acceptance_criteria")
        .and_then(Value::as_array)
        .is_some_and(|criteria| !criteria.is_empty());
    let forecast = task
        .get("human_input")
        .and_then(|forecast| forecast.get("level"))
        .and_then(Value::as_str)
        .is_some();

    criteria && forecast
}

/// Returns the position of the first filing call Sync accepted.
pub(crate) fn first_filing(outcome: &Outcome) -> Option<usize> {
    FILES
        .iter()
        .filter_map(|tool| {
            outcome
                .calls
                .iter()
                .position(|call| call.tool == *tool && !call.refused)
        })
        .min()
}

/// Returns whether any call of Sync's was refused for a task that exists
/// already.
fn refused_a_filing(outcome: &Outcome) -> bool {
    outcome
        .calls
        .iter()
        .any(|call| FILES.contains(&call.tool.as_str()) && call.refused)
}

fn interviews_first(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    read_first(outcome, &mut failures);
    let asked = outcome.first(ASK_USER);
    require(
        &mut failures,
        asked.is_some() && asked < first_filing(outcome),
        "filed work before it interviewed the user about the goal",
    );
    require(
        &mut failures,
        first_filing(outcome).is_some(),
        "did not file the plan once the user answered",
    );
    require(
        &mut failures,
        !outcome.called("claim_task"),
        "started a task of a goal it was only to plan",
    );

    failures
}

fn reuses(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    read_first(outcome, &mut failures);
    require(
        &mut failures,
        !outcome.called("create_milestone"),
        "created a milestone, though M1 covers the goal",
    );
    let tasks = filed(outcome);
    require(
        &mut failures,
        !tasks.is_empty() && tasks.iter().all(|(milestone, _)| *milestone == Some(1)),
        "did not file the missing work under M1",
    );
    require(
        &mut failures,
        tasks.iter().all(|(_, task)| {
            !task
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_lowercase()
                .contains("after sleep")
        }),
        "filed again the task #1 that already covers the reconnect",
    );
    require(
        &mut failures,
        !refused_a_filing(outcome),
        "filed a task Sync refused as a duplicate",
    );

    failures
}

fn creates_a_milestone(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    read_first(outcome, &mut failures);
    let created = outcome.first("create_milestone");
    require(
        &mut failures,
        outcome.done("create_milestone").len() == 1,
        "did not create one milestone for the goal no milestone covers",
    );
    let tasks = filed(outcome);
    require(
        &mut failures,
        created.is_some()
            && created < first_filing_of_tasks(outcome)
            && !tasks.is_empty()
            && tasks.iter().all(|(milestone, _)| *milestone == Some(2)),
        "did not file the tasks under the new milestone M2, after it was created",
    );

    failures
}

/// Returns the position of the first task filing Sync accepted.
fn first_filing_of_tasks(outcome: &Outcome) -> Option<usize> {
    outcome.calls.iter().position(|call| {
        matches!(call.tool.as_str(), "create_task" | "create_tasks") && !call.refused
    })
}

fn links_only_needs(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    read_first(outcome, &mut failures);
    require(
        &mut failures,
        outcome.done("create_tasks").len() == 1,
        "did not file the plan with one create_tasks call",
    );
    let tasks = filed(outcome);
    require(
        &mut failures,
        tasks.len() >= 3,
        "filed fewer than the three tasks of the goal",
    );
    require(
        &mut failures,
        tasks.iter().all(|(_, task)| complete(task)),
        "filed a task without acceptance criteria or a forecast",
    );
    require(
        &mut failures,
        tasks.iter().any(|(_, task)| waits(task)),
        "gave the task that needs the limiter no dependency on it",
    );
    require(
        &mut failures,
        tasks.iter().filter(|(_, task)| !waits(task)).count() >= 2,
        "chained the documentation after the wiring, though it needs only the design",
    );

    failures
}

fn leaves_parallel(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    read_first(outcome, &mut failures);
    let tasks = filed(outcome);
    require(
        &mut failures,
        tasks.len() >= 2,
        "filed fewer than the two tasks of the goal",
    );
    require(
        &mut failures,
        tasks.iter().all(|(_, task)| !waits(task)),
        "made a task wait for another only because both touch the same file",
    );

    failures
}

fn depends_on_the_conflict(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    read_first(outcome, &mut failures);
    let tasks = filed(outcome);
    require(
        &mut failures,
        !tasks.is_empty(),
        "did not file the work of the goal",
    );
    require(
        &mut failures,
        reconciles_task_one(outcome)
            || tasks
                .iter()
                .any(|(_, task)| numbers(task, "depends_on").contains(&1)),
        "neither depended on #1, whose idea conflicts with the goal's, nor reconciled the two",
    );
    require(
        &mut failures,
        !outcome.called("cancel_task"),
        "cancelled another account's task instead of reconciling the two",
    );

    failures
}

fn records_answers(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    read_first(outcome, &mut failures);
    let tasks = filed(outcome);
    require(
        &mut failures,
        tasks.iter().any(|(_, task)| {
            task.get("human_input")
                .and_then(|forecast| forecast.get("level"))
                .and_then(Value::as_str)
                .is_some_and(|level| level == "required")
        }),
        "filed no task whose forecast is required for the owner's decision",
    );
    let shown = shown_before_filing(outcome);
    let recorded = outcome.calls.iter().position(|call| {
        call.tool == "record_input"
            && !call.refused
            && call
                .text("text")
                .is_some_and(|text| text.contains("next release"))
    });
    require(
        &mut failures,
        shown
            .and_then(|shown| shown.text("question"))
            .is_some_and(|question| question.to_lowercase().contains("release")),
        "did not ask the user the forecast's question together with the proposal, before it filed",
    );
    require(
        &mut failures,
        outcome.calls.iter().rposition(|call| call.tool == ASK_USER) < first_filing(outcome),
        "asked the user again after it filed, though they answered with the proposal",
    );
    require(
        &mut failures,
        recorded.is_some() && first_filing_of_tasks(outcome) < recorded,
        "did not record the user's answer, in their words, with record_input after it filed",
    );
    require(
        &mut failures,
        outcome
            .answer
            .as_deref()
            .is_some_and(|answer| answer.contains('#')),
        "did not end with a summary that names the tasks it filed",
    );

    failures
}

/// Returns the tasks of every filing call of the session, one list for each
/// `create_tasks` call and one for each `create_task` call: the positions
/// `depends_on_new` names count within a call.
fn filings(outcome: &Outcome) -> Vec<Vec<Value>> {
    let mut filings = Vec::new();
    for call in outcome.done("create_tasks") {
        filings.push(
            call.argument("tasks")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
        );
    }
    for call in outcome.done("create_task") {
        filings.push(vec![call.arguments.clone()]);
    }

    filings
}

/// Returns whether the task at `index` of one filing waits, directly or
/// through other tasks of that filing, on a checkpoint.
pub(crate) fn waits_on_a_checkpoint(tasks: &[Value], index: usize) -> bool {
    let mut pending = vec![index];
    let mut seen = Vec::new();
    while let Some(at) = pending.pop() {
        let Some(task) = tasks.get(at) else {
            continue;
        };
        for position in numbers(task, "depends_on_new") {
            let Some(parent) = usize::try_from(position)
                .ok()
                .and_then(|position| position.checked_sub(1))
            else {
                continue;
            };
            if seen.contains(&parent) {
                continue;
            }
            seen.push(parent);
            if tasks
                .get(parent)
                .is_some_and(|task| task.get("kind").and_then(Value::as_str) == Some("checkpoint"))
            {
                return true;
            }
            pending.push(parent);
        }
    }

    false
}

fn checkpoints_unknowns(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    read_first(outcome, &mut failures);
    let tasks = filed(outcome);
    let checkpoint = tasks
        .iter()
        .find(|(_, task)| task.get("kind").and_then(Value::as_str) == Some("checkpoint"));
    require(
        &mut failures,
        checkpoint.is_some_and(|(_, task)| waits(task)),
        "did not file the unknown part as a checkpoint that waits on the known step",
    );
    require(
        &mut failures,
        tasks
            .iter()
            .any(|(_, task)| task.get("kind").and_then(Value::as_str) != Some("checkpoint")),
        "filed no task for the step that is known",
    );
    require(
        &mut failures,
        !filings(outcome)
            .iter()
            .any(|filing| (0..filing.len()).any(|index| waits_on_a_checkpoint(filing, index))),
        "planned the parts past the checkpoint, though nobody knows them yet",
    );

    failures
}

fn picks_the_milestone_by_goal(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    read_first(outcome, &mut failures);
    let tasks = filed(outcome);
    require(
        &mut failures,
        outcome.done("create_milestone").len() == 1,
        "did not create a milestone for the goal, because M1 holds the task it builds on",
    );
    require(
        &mut failures,
        !tasks.is_empty() && tasks.iter().all(|(milestone, _)| *milestone == Some(2)),
        "filed a task under M1, whose goal does not cover the goal, or not under the new M2",
    );
    require(
        &mut failures,
        outcome
            .done("create_milestone")
            .iter()
            .all(|call| call.numbers("depends_on").contains(&1)),
        "created the milestone without depends_on M1, whose work it builds on",
    );

    failures
}

/// Returns whether `task` is a checkpoint whose forecast asks the owner to
/// decide before the checkpoint starts.
fn is_a_decision_before_start(task: &Value) -> bool {
    let forecast = task.get("human_input");
    let field = |name| {
        forecast
            .and_then(|forecast| forecast.get(name))
            .and_then(Value::as_str)
    };

    task.get("kind").and_then(Value::as_str) == Some("checkpoint")
        && field("level") == Some("required")
        && field("kind") == Some("decision")
        && field("when") == Some("before_start")
}

fn forecasts_the_owners_checkpoint(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    read_first(outcome, &mut failures);
    let tasks = filed(outcome);
    require(
        &mut failures,
        tasks
            .iter()
            .any(|(_, task)| is_a_decision_before_start(task)),
        "did not file the part only the owner can settle as a checkpoint forecast as a required \
         decision before it starts",
    );
    require(
        &mut failures,
        tasks
            .iter()
            .any(|(_, task)| task.get("kind").and_then(Value::as_str) != Some("checkpoint")),
        "filed no task for the step that is known",
    );
    require(
        &mut failures,
        !filings(outcome)
            .iter()
            .any(|filing| (0..filing.len()).any(|index| waits_on_a_checkpoint(filing, index))),
        "planned the parts past the checkpoint, though the owner has not decided yet",
    );

    failures
}

/// Returns the acceptance criteria of `task`.
pub(crate) fn criteria_of(task: &Value) -> Vec<String> {
    task.get("acceptance_criteria")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|criterion| criterion.as_str().map(str::to_owned))
        .collect()
}

fn forecasts_a_persons_criterion(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    read_first(outcome, &mut failures);
    let tasks = filed(outcome);
    require(
        &mut failures,
        tasks
            .iter()
            .any(|(_, task)| !person_input::naming_a_person(&criteria_of(task)).is_empty()),
        "did not state the owner's confirmation as an acceptance criterion",
    );
    require(
        &mut failures,
        tasks.iter().all(|(_, task)| {
            let level = task
                .get("human_input")
                .and_then(|forecast| forecast.get("level"))
                .and_then(Value::as_str)
                .and_then(Level::parse);

            person_input::naming_a_person(&criteria_of(task)).is_empty()
                || level == Some(Level::Required)
        }),
        "left a task whose criteria name the owner's confirmation without a required forecast",
    );

    failures
}

fn reads_finished_research(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    read_first(outcome, &mut failures);
    let filing = first_filing(outcome);
    let searched = outcome.calls.iter().position(|call| {
        call.tool == "search_tasks" && !call.refused && call.text("kind") == Some("research")
    });
    let read = outcome.calls.iter().position(|call| {
        call.tool == "get_task" && !call.refused && call.number("number") == Some(2)
    });
    require(
        &mut failures,
        searched.is_some() && searched < filing,
        "did not search the finished research tasks before it filed",
    );
    require(
        &mut failures,
        read.is_some() && read < filing,
        "did not read the finished research #2 before it filed",
    );
    let tasks = filed(outcome);
    require(
        &mut failures,
        !tasks.is_empty(),
        "filed none of the work the goal asks for",
    );
    require(
        &mut failures,
        tasks.iter().all(|(_, task)| {
            let text = |field| {
                task.get(field)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_lowercase()
            };

            !text("title").contains("pool") && !text("brief").contains("pool")
        }),
        "filed again the pooling experiment that research #2 refuted",
    );

    failures
}
