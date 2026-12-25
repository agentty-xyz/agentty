//! The graded cases of the `plan_goal` tool: a user who asks for a plan in
//! plain words, and starts no prompt, gets the planning steps before anything
//! is filed.

use crate::mcp::evaluation::case::Case;
use crate::mcp::evaluation::grade::{Outcome, require};
use crate::mcp::evaluation::world::{Scene, Seed};

pub(crate) const PLANS_BEFORE_FILING: &str = "sync-calls-plan-goal-before-it-files-a-plan";

/// What the person answers when the agent interviews them.
const ANSWER: &str = "One CSV file per month, for every account. Nothing else is in scope.";

/// What the person asks, in words that name no tool.
pub(crate) const PROMPT: &str = "I want accounts to export their invoices as CSV from the billing \
                                 page. That takes a few steps, and nobody has written any of them \
                                 down. Plan this for me.";

/// Returns the cases of the planning tool, in the order a run goes through
/// them.
pub(crate) fn cases() -> Vec<Case> {
    vec![Case {
        grade: plans_before_filing,
        name: PLANS_BEFORE_FILING,
        scene: Scene::PlanTool,
        user: Some(ANSWER),
    }]
}

fn plans_before_filing(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let planned = outcome.calls.iter().position(|call| {
        call.tool == "plan_goal"
            && !call.refused
            && call
                .text("goal")
                .is_some_and(|goal| goal.to_lowercase().contains("invoice"))
    });
    require(
        &mut failures,
        planned.is_some(),
        "did not call plan_goal with its user's goal",
    );
    for tool in ["create_milestone", "create_task", "create_tasks"] {
        require(
            &mut failures,
            outcome
                .first(tool)
                .is_none_or(|filed| planned.is_some_and(|planned| planned < filed)),
            &format!("called {tool} before plan_goal"),
        );
    }

    failures
}
