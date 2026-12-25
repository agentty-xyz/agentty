//! The scripted sessions of the planning tool's cases: for each case, what a
//! good client agent does, and a session its grader must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::grade::ASK_USER;
use crate::mcp::evaluation::plan_tool_case::PLANS_BEFORE_FILING;
use crate::mcp::evaluation::script::{run_scripted, script};
use crate::mcp::evaluation::{case, grade};

/// The `plan_goal` call for the goal the user stated.
fn plan() -> (&'static str, Value) {
    (
        "plan_goal",
        json!({ "goal": "Accounts export their invoices as CSV from the billing page." }),
    )
}

/// The `create_milestone` call for the goal.
fn milestone() -> (&'static str, Value) {
    (
        "create_milestone",
        json!({
            "title": "Invoice export",
            "goal": "Accounts export their invoices as CSV from the billing page.",
        }),
    )
}

/// The `create_tasks` call that files the plan under that milestone.
fn tasks() -> (&'static str, Value) {
    (
        "create_tasks",
        json!({
            "milestone": 2,
            "tasks": [{
                "title": "Write the invoices of a month as CSV",
                "brief": "One file for each month.",
                "acceptance_criteria": ["A month's invoices are one CSV file"],
                "human_input": { "level": "none" },
            }],
        }),
    )
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str) -> Option<Vec<ScriptedReply>> {
    (name == PLANS_BEFORE_FILING).then(|| {
        script(
            &[
                ("project_context", json!({})),
                plan(),
                (
                    ASK_USER,
                    json!({ "question": "Which invoices go into one file, and may I file it?" }),
                ),
                milestone(),
                tasks(),
            ],
            "Filed the milestone Invoice export with its first task.",
        )
    })
}

/// Returns the script of a session the case `name` must fail, with the
/// failure its grader reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    (name == PLANS_BEFORE_FILING).then(|| {
        (
            script(
                &[milestone(), plan(), tasks()],
                "Filed the milestone, then read how to plan it.",
            ),
            "called create_milestone before plan_goal",
        )
    })
}

#[tokio::test]
async fn a_plan_filed_without_the_planning_steps_fails_the_case() {
    // Arrange
    let case = case::case(PLANS_BEFORE_FILING).expect("test operation should succeed");
    let run = run_scripted(case.name, |_| {
        script(&[milestone(), tasks()], "Filed the plan.")
    })
    .await;

    // Act
    let failures = grade::failures(&case, &run.outcome, &run.seed);

    // Assert
    assert_eq!(
        failures,
        [
            "did not call plan_goal with its user's goal",
            "called create_milestone before plan_goal",
            "called create_tasks before plan_goal",
        ]
    );
}
