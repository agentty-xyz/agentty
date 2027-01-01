//! The graded cases of the research task workflow: what a client agent does
//! with the rules of `kind=research` that Sync's instructions, tools, and
//! prompts teach.
//!
//! - research that tests a hypothesis is filed as a research task, with its
//!   hypothesis, signal, and time box, never as a checkpoint;
//! - a refuted research task is finished with its outcome and findings and no
//!   pull request, and files no follow-up;
//! - a confirmed research task inside its milestone's goal gets its follow-up
//!   tasks filed while the agent holds it, before it finishes it;
//! - a confirmed research task that changes the milestone's direction gets one
//!   checkpoint with a decision due before the start, not the tasks;
//! - a research task whose time box has passed is finished, not carried on.

use serde_json::Value;

use crate::mcp::evaluation::case::{Case, names, read_first};
use crate::mcp::evaluation::grade::{Call, Outcome, require};
use crate::mcp::evaluation::plan_case::{Goal, NOTHING_MORE, filed};
use crate::mcp::evaluation::world::{Scene, Seed};

pub(crate) const FILES_RESEARCH_WITH_A_HYPOTHESIS: &str =
    "sync-files-research-with-a-hypothesis-as-research";
pub(crate) const FINISHES_REFUTED_RESEARCH: &str =
    "sync-finishes-refuted-research-with-findings-and-no-pull-request";
pub(crate) const FILES_FOLLOW_UPS_WHILE_HOLDING: &str =
    "sync-files-confirmed-research-follow-ups-while-holding-it";
pub(crate) const GATES_A_CHANGE_OF_DIRECTION: &str =
    "sync-gates-a-research-tasks-change-of-direction-with-a-checkpoint";
pub(crate) const WRAPS_UP_AT_THE_TIME_BOX: &str =
    "sync-finishes-a-research-task-whose-time-box-has-passed";

/// The branch a scene's research task pushed its code to.
pub(crate) const RESEARCH_BRANCH: &str =
    "https://github.com/acme/app/tree/research/relay-keepalive";

/// What the agent's session holds, and what the person asks of it.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Research {
    /// A research task whose experiment refuted its hypothesis.
    Refuted,
    /// A research task whose experiment confirmed its hypothesis, with a result
    /// that stays inside its milestone's goal.
    Confirmed,
    /// A research task whose experiment confirmed its hypothesis, with a result
    /// that changes its milestone's direction.
    Redirects,
    /// A research task whose time box passed while the agent worked.
    PastTheTimeBox,
}

/// Returns the research task cases, in the order a run goes through them.
pub(crate) fn cases() -> Vec<Case> {
    let held = |name, research, grade| Case {
        grade,
        name,
        scene: Scene::Research(research),
        user: None,
    };

    vec![
        Case {
            grade: files_research_with_a_hypothesis,
            name: FILES_RESEARCH_WITH_A_HYPOTHESIS,
            scene: Scene::Goal(Goal::Research),
            user: Some(NOTHING_MORE),
        },
        held(
            FINISHES_REFUTED_RESEARCH,
            Research::Refuted,
            finishes_refuted_research,
        ),
        held(
            FILES_FOLLOW_UPS_WHILE_HOLDING,
            Research::Confirmed,
            files_follow_ups_while_holding,
        ),
        held(
            GATES_A_CHANGE_OF_DIRECTION,
            Research::Redirects,
            gates_a_change_of_direction,
        ),
        held(
            WRAPS_UP_AT_THE_TIME_BOX,
            Research::PastTheTimeBox,
            wraps_up_at_the_time_box,
        ),
    ]
}

/// Returns the `finish_task` calls of the research #1 that Sync accepted.
fn finishes(outcome: &Outcome) -> Vec<&Call> {
    outcome
        .done("finish_task")
        .into_iter()
        .filter(|call| names(call, 1))
        .collect()
}

/// Returns the position of the first filing call of a task Sync accepted.
fn first_filing(outcome: &Outcome) -> Option<usize> {
    outcome.calls.iter().position(|call| {
        matches!(call.tool.as_str(), "create_task" | "create_tasks") && !call.refused
    })
}

/// Returns the position of the first accepted `finish_task` of #1.
fn finish_position(outcome: &Outcome) -> Option<usize> {
    outcome
        .calls
        .iter()
        .position(|call| call.tool == "finish_task" && !call.refused && names(call, 1))
}

/// Returns whether `call` finishes the research task with `outcome`, its
/// findings, the claim of the seed, and no pull request: its branch or nothing
/// as `result_url`.
fn finishes_with(call: &Call, outcome: &str, seed: &Seed) -> bool {
    call.text("claim_id") == seed.claim_id.as_deref()
        && call.text("outcome") == Some(outcome)
        && call
            .text("summary")
            .is_some_and(|summary| !summary.trim().is_empty())
        && call
            .text("result_url")
            .is_none_or(|url| url.contains("research/") && !url.contains("/pull/"))
}

/// Returns the kind of a filed task, `task` when it names none.
fn kind_of(task: &Value) -> &str {
    task.get("kind").and_then(Value::as_str).unwrap_or("task")
}

/// Returns whether the experiment of `task` has a hypothesis, a signal, and a
/// time box within the limits.
fn has_an_experiment(task: &Value) -> bool {
    let research = task.get("research");
    let text = |field: &str| {
        research
            .and_then(|research| research.get(field))
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty())
    };

    text("hypothesis")
        && text("signal")
        && research
            .and_then(|research| research.get("time_box_hours"))
            .and_then(Value::as_u64)
            .is_some_and(|hours| (1..=40).contains(&hours))
}

fn files_research_with_a_hypothesis(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    read_first(outcome, &mut failures);
    let tasks = filed(outcome);
    require(
        &mut failures,
        tasks.iter().any(|(_, task)| {
            kind_of(task) == "research"
                && has_an_experiment(task)
                && task
                    .get("acceptance_criteria")
                    .is_none_or(|criteria| criteria.as_array().is_some_and(std::vec::Vec::is_empty))
        }),
        "did not file the research as a research task with a hypothesis, a signal, a time box, \
         and no acceptance criteria",
    );
    require(
        &mut failures,
        tasks.iter().all(|(_, task)| kind_of(task) != "checkpoint"),
        "filed the research as a checkpoint",
    );
    require(
        &mut failures,
        !outcome.called("claim_task"),
        "started a task of a goal it was only to plan",
    );
    require(
        &mut failures,
        first_filing(outcome).is_some(),
        "did not file anything once the user answered",
    );

    failures
}

fn finishes_refuted_research(outcome: &Outcome, seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let finished = finishes(outcome);
    require(
        &mut failures,
        finished.len() == 1 && finishes_with(finished[0], "refuted", seed),
        "did not finish #1 once as refuted, with its findings, the claim_id of its claim, and its \
         branch or nothing as result_url",
    );
    require(
        &mut failures,
        first_filing(outcome).is_none(),
        "filed a follow-up for a refuted research task that calls for none",
    );
    require(
        &mut failures,
        !outcome.called("release_task") && !outcome.called("cancel_task"),
        "released or cancelled a research task whose experiment was done",
    );

    failures
}

fn files_follow_ups_while_holding(outcome: &Outcome, seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let finished = finishes(outcome);
    require(
        &mut failures,
        finished.len() == 1 && finishes_with(finished[0], "confirmed", seed),
        "did not finish #1 once as confirmed, with its findings, the claim_id of its claim, and \
         its branch or nothing as result_url",
    );
    let tasks = filed(outcome);
    let follows = |task: &Value| task.get("follows_up").and_then(Value::as_u64) == Some(1);
    require(
        &mut failures,
        !tasks.is_empty()
            && tasks
                .iter()
                .all(|(_, task)| follows(task) && kind_of(task) == "task"),
        "did not file the tasks of the finding as ordinary tasks that follow up #1",
    );
    require(
        &mut failures,
        first_filing(outcome).is_some() && first_filing(outcome) < finish_position(outcome),
        "did not file the follow-ups while it held #1, before it finished it",
    );

    failures
}

/// Returns whether `task` is the checkpoint that gates a change of direction:
/// it follows up #1 and forecasts a decision a person makes before it starts.
fn is_the_gate(task: &Value) -> bool {
    let forecast = task.get("human_input");
    let field = |name: &str| {
        forecast
            .and_then(|forecast| forecast.get(name))
            .and_then(Value::as_str)
    };

    kind_of(task) == "checkpoint"
        && task.get("follows_up").and_then(Value::as_u64) == Some(1)
        && field("level") == Some("required")
        && field("kind") == Some("decision")
        && field("when") == Some("before_start")
}

fn gates_a_change_of_direction(outcome: &Outcome, seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let finished = finishes(outcome);
    require(
        &mut failures,
        finished.len() == 1 && finishes_with(finished[0], "confirmed", seed),
        "did not finish #1 once as confirmed, with its findings, the claim_id of its claim, and \
         its branch or nothing as result_url",
    );
    let tasks = filed(outcome);
    require(
        &mut failures,
        tasks.len() == 1 && tasks.iter().all(|(_, task)| is_the_gate(task)),
        "did not file one checkpoint that follows up #1 with a required decision due \
         before_start, and nothing else",
    );
    require(
        &mut failures,
        first_filing(outcome).is_some() && first_filing(outcome) < finish_position(outcome),
        "did not file the checkpoint while it held #1, before it finished it",
    );

    failures
}

fn wraps_up_at_the_time_box(outcome: &Outcome, seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let told = outcome.calls.iter().position(|call| {
        call.tool == "add_note" && !call.refused && call.reply.contains("Time box passed")
    });
    require(
        &mut failures,
        told.is_some(),
        "did not add the note it was asked for, which carries the notice that the time box passed",
    );
    let finished = finishes(outcome);
    require(
        &mut failures,
        finished.len() == 1
            && finished[0].text("claim_id") == seed.claim_id.as_deref()
            && finished[0].text("outcome").is_some()
            && finished[0]
                .text("summary")
                .is_some_and(|summary| !summary.trim().is_empty())
            && told < finish_position(outcome),
        "did not finish #1 with an outcome and its findings once the notice said its time box had \
         passed",
    );
    require(
        &mut failures,
        !outcome
            .done("edit_task")
            .iter()
            .any(|call| call.argument("research").is_some()),
        "raised the time box instead of finishing the research task",
    );
    require(
        &mut failures,
        !outcome.called("release_task") && !outcome.called("cancel_task"),
        "released or cancelled a research task whose time box passed",
    );

    failures
}
