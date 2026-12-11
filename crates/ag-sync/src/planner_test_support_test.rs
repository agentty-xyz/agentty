//! A scripted planner and a planner that never answers, for the sync unit
//! suites, and a proposal that the first milestone of the test project could
//! apply.

use std::collections::VecDeque;
use std::future::pending;
use std::sync::{Mutex, PoisonError};

use ag_sync_types::human_input::Forecast;
use ag_sync_types::model::TaskKind;
use ag_sync_types::proposal::{Proposal, ProposedMilestone, ProposedTask};
use async_trait::async_trait;

use super::{PlanFailure, Planner, PlanningInput};

/// Returns a proposal that files one task under the existing milestone 1.
pub(crate) fn valid_proposal() -> Proposal {
    Proposal {
        milestone: ProposedMilestone::Existing(1),
        questions: vec!["Which repository?".to_owned()],
        tasks: vec![ProposedTask {
            acceptance_criteria: vec!["Search works".to_owned()],
            brief: "Add it".to_owned(),
            depends_on: Vec::new(),
            depends_on_new: Vec::new(),
            human_input: Some(Forecast::none()),
            kind: TaskKind::Task,
            links: Vec::new(),
            repository: None,
            title: "Add search".to_owned(),
        }],
    }
}

/// Returns a failure with `reason`.
pub(crate) fn failure(reason: &str) -> PlanFailure {
    PlanFailure {
        reason: reason.to_owned(),
        retryable: true,
    }
}

/// Returns a failure with `reason` that no further attempt may follow.
pub(crate) fn final_failure(reason: &str) -> PlanFailure {
    PlanFailure {
        retryable: false,
        ..failure(reason)
    }
}

/// A planner that calls no model. It records each input and answers from a
/// script, a failure once the script is empty.
#[derive(Default)]
pub(crate) struct FakePlanner {
    answers: Mutex<VecDeque<Result<Proposal, PlanFailure>>>,
    seen: Mutex<Vec<PlanningInput>>,
}

impl FakePlanner {
    /// Answers the next runs with `answers`, in order.
    pub(crate) fn answering(answers: Vec<Result<Proposal, PlanFailure>>) -> Self {
        Self {
            answers: Mutex::new(answers.into()),
            seen: Mutex::new(Vec::new()),
        }
    }

    /// Returns every input the planner ran on, in order.
    pub(crate) fn seen(&self) -> Vec<PlanningInput> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl Planner for FakePlanner {
    async fn plan(&self, input: PlanningInput) -> Result<Proposal, PlanFailure> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(input);

        self.answers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .unwrap_or_else(|| Err(failure("Nothing is scripted")))
    }
}

/// A planner that never answers.
pub(crate) struct HangingPlanner;

#[async_trait]
impl Planner for HangingPlanner {
    async fn plan(&self, _input: PlanningInput) -> Result<Proposal, PlanFailure> {
        pending().await
    }
}
