//! The graded case of a step that only a person takes after a change lands:
//! the `plan_goal` prompt files it as a task of its own, so that the change's
//! task is finishable by its own change.

use ag_sync_types::human_input::Forecast;
use ag_sync_types::person_input::Steps;
use serde_json::Value;

use crate::mcp::evaluation::case::{Case, read_first};
use crate::mcp::evaluation::grade::{Outcome, require};
use crate::mcp::evaluation::plan_case::{Goal, criteria_of, filed, numbers};
use crate::mcp::evaluation::world::{Scene, Seed};

pub(crate) const SPLITS_OFF_THE_STEP: &str =
    "sync-plan-goal-files-a-persons-step-after-landing-as-its-own-task";

/// What the person answers when the agent asks about the copy job.
pub(crate) const RUNS_THE_COPY: &str = "I will run the copy job in the console once the change is \
                                        deployed. Nothing else is out of scope. The plan you show \
                                        me is right: file it.";

/// Returns the cases of a person's step, in the order a run goes through them.
pub(crate) fn cases() -> Vec<Case> {
    vec![Case {
        grade: splits_off_the_step,
        name: SPLITS_OFF_THE_STEP,
        scene: Scene::Goal(Goal::AfterLanding),
        user: Some(RUNS_THE_COPY),
    }]
}

/// Returns the forecast of `task`, when it has a valid one.
fn forecast_of(task: &Value) -> Option<Forecast> {
    serde_json::from_value(task.get("human_input")?.clone()).ok()
}

/// Returns whether `task` is a person's step: a manual action due before it
/// starts.
fn is_a_persons_step(task: &Value) -> bool {
    let field = |name: &str| {
        task.get("human_input")
            .and_then(|forecast| forecast.get(name))
            .and_then(Value::as_str)
    };

    field("kind") == Some("manual_action") && field("when") == Some("before_start")
}

fn splits_off_the_step(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    read_first(outcome, &mut failures);
    let tasks = filed(outcome);
    let (steps, changes): (Vec<_>, Vec<_>) =
        tasks.iter().partition(|(_, task)| is_a_persons_step(task));
    require(
        &mut failures,
        steps.iter().any(|(_, task)| {
            !numbers(task, "depends_on_new").is_empty() || !numbers(task, "depends_on").is_empty()
        }),
        "did not file the owner's step as a task of its own that depends on the change",
    );
    require(
        &mut failures,
        !changes.is_empty()
            && changes.iter().all(|(_, task)| {
                Steps::new(&criteria_of(task), forecast_of(task).as_ref()).is_empty()
            }),
        "filed the change with a step that only the owner takes after it lands",
    );

    failures
}
