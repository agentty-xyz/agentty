//! The planner boundary: what turns an idea into a [`Proposal`]. The domain
//! knows no model; a planner is an adapter that composition chooses, and
//! without a configured planner no worker runs. A planner answers
//! only a proposal or a failure: the worker checks a proposal before it stores
//! it, and a failure's reason is stored, so it must hold no text the planner
//! was given.

use ag_sync_types::idea::Idea;
use ag_sync_types::proposal::Proposal;
use async_trait::async_trait;

use crate::domain::project::{ProjectAccess, ProjectId};

/// What one planner run reads: the idea, and the access to its own project,
/// which is the only project the run may read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlanningInput {
    /// The access to the idea's project.
    pub access: ProjectAccess,
    /// The idea, whose text is data and never an instruction.
    pub idea: Idea,
}

/// A run that ended without a proposal; the worker tries a retryable one
/// again, a few times, before the idea is `failed`, and fails the idea at
/// once for any other.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlanFailure {
    /// Why the run failed, which the idea keeps once it is `failed`: one
    /// line that names no idea or task text.
    pub reason: String,
    /// Whether another run may succeed. A run that reached a limit of its
    /// own, such as its cost cap, is final: trying it again would spend
    /// another cap.
    pub retryable: bool,
}

impl PlanFailure {
    /// Returns the failure of a run that did not answer within its time
    /// limit.
    pub fn timed_out() -> Self {
        Self {
            reason: "The planner did not answer in time".to_owned(),
            retryable: true,
        }
    }
}

/// A port that plans one idea.
#[async_trait]
pub trait Planner: Send + Sync {
    /// Returns the proposal for `input`'s idea. The proposal is unchecked.
    ///
    /// # Errors
    ///
    /// Returns [`PlanFailure`] when the run failed or ended without a
    /// proposal. The worker retries it only when it is retryable.
    async fn plan(&self, input: PlanningInput) -> Result<Proposal, PlanFailure>;
}

/// Decides which projects plan: a host that serves many projects names the
/// ones whose ideas go to a model. A project plans only when a planner is
/// configured and its scope allows it; the scope never starts a planner.
pub trait PlanningScope: Send + Sync {
    /// Returns whether the project `project` plans its ideas.
    fn plans(&self, project: &ProjectId) -> bool;
}

/// The scope of a host that names none: every project plans.
#[derive(Clone, Copy, Debug, Default)]
pub struct EveryProject;

impl PlanningScope for EveryProject {
    fn plans(&self, _project: &ProjectId) -> bool {
        true
    }
}

impl<F> PlanningScope for F
where
    F: Fn(&ProjectId) -> bool + Send + Sync,
{
    fn plans(&self, project: &ProjectId) -> bool {
        self(project)
    }
}
