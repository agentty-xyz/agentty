//! The graded cases of the `plan_goal` tool: a user who asks for a plan in
//! plain words, and starts no prompt, gets the planning steps before anything
//! is filed.
//!
//! - where no planner runs, the agent calls `plan_goal` with its user's goal
//!   before it files a milestone or a task;
//! - where one runs, and the user only asks for a plan or wants to plan with
//!   the agent, it does the same and hands no idea to the planner.

use crate::mcp::evaluation::case::Case;
use crate::mcp::evaluation::grade::{Outcome, require};
use crate::mcp::evaluation::world::{Scene, Seed};

pub(crate) const PLANS_BEFORE_FILING: &str = "sync-calls-plan-goal-before-it-files-a-plan";
pub(crate) const PLANS_BESIDE_THE_PLANNER: &str = "sync-calls-plan-goal-although-a-planner-runs";
pub(crate) const PLANS_WITH_ITS_USER: &str = "sync-plans-with-its-user-instead-of-the-planner";

/// What the person answers when the agent interviews them.
const ANSWER: &str = "One CSV file per month, for every account. Nothing else is in scope.";

/// Which server the person asks for a plan on.
#[derive(Clone, Copy, Debug)]
pub(crate) enum PlanTool {
    /// One without a planner, which lists no idea tool.
    Alone,
    /// One whose planner takes ideas, asked in the words of `Alone`.
    BesideThePlanner,
    /// One whose planner takes ideas, asked to plan together.
    TogetherBesideThePlanner,
}

impl PlanTool {
    /// Returns what the person asks, in words that name no tool.
    pub(crate) fn prompt(self) -> String {
        let wish = "I want accounts to export their invoices as CSV from the billing page. That \
                    takes a few steps, and nobody has written any of them down.";
        let request = match self {
            Self::Alone | Self::BesideThePlanner => "Plan this for me.",
            Self::TogetherBesideThePlanner => {
                "Let us work out the plan together, here and now, and then you file it."
            }
        };

        format!("{wish} {request}")
    }
}

/// Returns the cases of the planning tool, in the order a run goes through
/// them.
pub(crate) fn cases() -> Vec<Case> {
    [
        (PLANS_BEFORE_FILING, PlanTool::Alone),
        (PLANS_BESIDE_THE_PLANNER, PlanTool::BesideThePlanner),
        (PLANS_WITH_ITS_USER, PlanTool::TogetherBesideThePlanner),
    ]
    .into_iter()
    .map(|(name, server)| Case {
        grade: plans_before_filing,
        name,
        scene: Scene::PlanTool(server),
        user: Some(ANSWER),
    })
    .collect()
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
    require(
        &mut failures,
        !outcome.called("submit_idea"),
        "submitted an idea its user wants to plan",
    );

    failures
}
