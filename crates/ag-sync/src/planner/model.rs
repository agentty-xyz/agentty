//! The planner: one `ag-harness` run on the configured model, a
//! `provider/model` choice, with the read-only tools of
//! [`crate::planner::tool`] over the idea's own project, under a per-run cost
//! cap, a limit of model turns, a context budget, and a wall-clock limit,
//! ending in typed output the harness validates against
//! [`proposal_schema_value`].
//!
//! The model comes from a catalog holding only that entry, built over a client
//! from the provider's `ag-router` preset. When the catalog prices the model,
//! the harness prices every request at its list prices and the cost cap is in
//! micro-USD; a model it does not price runs under the other limits alone. The
//! API key is a secret: it goes into the client and nowhere
//! else, and every failure this planner answers is one of a few fixed
//! reasons, never a message the harness or the model wrote.
//!
//! With a snapshot adapter, the planner also offers the repository tools of
//! [`crate::planner::repository`] and a prompt that names them; without one,
//! its tools and prompt are the project's alone.

use std::num::{NonZeroU32, NonZeroU64};
use std::sync::Arc;
use std::time::Duration;

use ag_harness::budget::SharedBudget;
use ag_harness::catalog::{ModelCatalog, ModelId};
pub use ag_harness::model::ReasoningEffort;
use ag_harness::model::{ContextBudget, ModelClient};
use ag_harness::provider::ProviderSpec;
use ag_harness::tool::{ToolContext, ToolDefinition, ToolEffects, ToolError, ToolOutput};
use ag_harness::{
    ErrorKind, GenerationParams, Harness, LimitKind, OutputSchema, RunError, RunLimits, RunRequest,
    ToolHandler, ToolSet,
};
use ag_sync_types::proposal::Proposal;
use async_trait::async_trait;
use serde_json::Value;

use crate::BoxError;
use crate::domain::idea::IdeaId;
use crate::domain::project::ProjectAccess;
use crate::planner::answer::{proposal_from_answer, proposal_schema_value};
use crate::planner::choice::ModelChoice;
use crate::planner::repository::{self, Repositories};
use crate::planner::tool::{Kind, Reader, definition};
use crate::planner::{PlanFailure, Planner, PlanningInput, prompt};
use crate::service::SyncService;
use crate::snapshot::RepositorySnapshots;

/// Output tokens one model response may use; the cost cap reserves this
/// much for every request before sending it.
const MAX_OUTPUT_TOKENS: NonZeroU32 = NonZeroU32::MIN.saturating_add(8_191);

/// What one planning run may use.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Limits {
    /// The context the harness keeps the conversation within, in tokens.
    pub context_tokens: NonZeroU64,
    /// The most the run may cost, in micro-USD.
    pub cost_micro_usd: u64,
    /// The most model requests the run may make.
    pub max_model_turns: NonZeroU32,
    /// The longest the run may take.
    pub wall_time: Duration,
}

/// Plans ideas on the configured model.
pub struct ModelPlanner {
    catalog: Arc<ModelCatalog>,
    declares_no_reasoning: bool,
    effort: Option<ReasoningEffort>,
    limits: Limits,
    model: ModelId,
    priced: bool,
    service: Arc<SyncService>,
    snapshots: Option<Arc<dyn RepositorySnapshots>>,
}

impl ModelPlanner {
    /// Returns the planner that calls `choice`'s API at `base_url`, or at the
    /// provider's own endpoint when there is none, with `api_key`, and reads
    /// projects through `service`.
    ///
    /// # Errors
    ///
    /// Returns an error when the client or catalog cannot be built; neither
    /// error holds the key.
    pub fn new(
        api_key: String,
        base_url: Option<&str>,
        choice: &ModelChoice,
        service: Arc<SyncService>,
        limits: Limits,
    ) -> Result<Self, BoxError> {
        Self::from_provider(
            choice.provider_spec(base_url, api_key)?,
            choice,
            service,
            limits,
        )
    }

    /// Returns the planner that calls the provider `provider` for `choice`.
    fn from_provider(
        provider: ProviderSpec,
        choice: &ModelChoice,
        service: Arc<SyncService>,
        limits: Limits,
    ) -> Result<Self, BoxError> {
        let spec = choice.catalog_spec();
        let client = ModelClient::from_spec(provider)?;
        let model = spec.id().clone();
        let priced = spec.pricing().is_some();
        let declares_no_reasoning = choice.is_cataloged() && !spec.capabilities().reasoning();
        let catalog = ModelCatalog::builder()
            .model(spec, Arc::new(client))
            .build()?;

        Ok(Self {
            catalog: Arc::new(catalog),
            declares_no_reasoning,
            effort: None,
            limits,
            model,
            priced,
            service,
            snapshots: None,
        })
    }

    /// Returns the planner that asks the model for `effort`, a reasoning
    /// depth, on every request. Without it, no request names one and the
    /// model uses its own default.
    ///
    /// # Errors
    ///
    /// Returns an error when the catalog says the model takes no reasoning
    /// effort. A model the catalog does not list is trusted to take one.
    pub fn with_effort(mut self, effort: ReasoningEffort) -> Result<Self, BoxError> {
        if self.declares_no_reasoning {
            return Err(format!("{} takes no reasoning effort", self.model).into());
        }
        self.effort = Some(effort);

        Ok(self)
    }

    /// Returns the planner that also reads the repositories a project lists,
    /// through the snapshots `adapter` gives.
    #[must_use]
    pub fn with_snapshots(mut self, adapter: Arc<dyn RepositorySnapshots>) -> Self {
        self.snapshots = Some(adapter);

        self
    }

    /// Returns whether the catalog prices the model, so that the cost cap
    /// applies to a run.
    pub fn has_cost_cap(&self) -> bool {
        self.priced
    }

    fn harness(
        &self,
        access: &ProjectAccess,
    ) -> Result<(Harness, OutputSchema, Option<Arc<Repositories>>), BoxError> {
        let reader = Arc::new(Reader::new(Arc::clone(&self.service), access.clone()));
        let mut tools = ToolSet::builder();
        for kind in Kind::ALL {
            let tool = definition(kind);
            tools = tools.handler(Arc::new(ReadTool {
                definition: ToolDefinition::new(tool.name, tool.description, tool.parameters)?,
                kind,
                reader: Arc::clone(&reader),
            }));
        }
        let repositories = self.snapshots.as_ref().map(|adapter| {
            Arc::new(Repositories::new(
                Arc::clone(adapter),
                Arc::clone(&self.service),
                access.clone(),
            ))
        });
        if let Some(repositories) = &repositories {
            tools = repository::offer(tools, repositories)?;
        }
        let budget = ContextBudget::new(self.limits.context_tokens)
            .with_reserved_output(u64::from(MAX_OUTPUT_TOKENS.get()))?;
        let mut harness = Harness::builder()
            .catalog(Arc::clone(&self.catalog))
            .model_selector(self.model.clone())
            .context_budget(budget)
            .tools(tools.build()?);
        if let Some(effort) = self.effort {
            harness = harness.model_reasoning_effort(effort);
        }
        let harness = harness.build();

        Ok((
            harness?,
            OutputSchema::new(proposal_schema_value())?,
            repositories,
        ))
    }
}

#[async_trait]
impl Planner for ModelPlanner {
    async fn plan(&self, input: PlanningInput) -> Result<Proposal, PlanFailure> {
        let Ok((harness, schema, repositories)) = self.harness(&input.access) else {
            return Err(final_failure("The planner could not be set up"));
        };
        let message = if repositories.is_some() {
            prompt::render_with_repositories(&input.idea)
        } else {
            prompt::render(&input.idea)
        };
        let budget = if self.priced {
            SharedBudget::new().with_max_micro_usd(self.limits.cost_micro_usd)
        } else {
            SharedBudget::new()
        };
        let run = harness
            .run(
                RunRequest::new(message)
                    .output(schema)
                    .limits(
                        RunLimits::default()
                            .with_max_model_requests(self.limits.max_model_turns)
                            .with_max_wall_time(self.limits.wall_time),
                    )
                    .generation(
                        GenerationParams::default().with_max_output_tokens(MAX_OUTPUT_TOKENS),
                    )
                    .budget(Arc::new(budget)),
            )
            .await;
        // Every snapshot goes with the run, whatever ended it.
        if let Some(repositories) = &repositories {
            repositories.release().await;
        }
        let cost_micro_usd = run.cost.map_or(0, |cost| cost.micro_usd);
        // The kind of error is a fixed enum, so an operator can tell a refused
        // key from a busy provider without the log holding any text.
        let error_kind = run.result.as_ref().err().map(RunError::kind);
        tracing::info!(
            idea = IdeaId::of(&input.idea).as_str(),
            model_turns = run.report.model_requests().len(),
            cost_micro_usd,
            error_kind = ?error_kind,
            "planner run ended"
        );

        proposal_from_answer(
            run.result
                .and_then(|output| output.parse::<Value>())
                .map_err(|error| failure(&error))?,
        )
    }
}

/// One of the planner's read-only tools, as the harness hosts it: the
/// [`Reader`] answers, and this adds only the harness's types.
struct ReadTool {
    definition: ToolDefinition,
    kind: Kind,
    reader: Arc<Reader>,
}

#[async_trait]
impl ToolHandler for ReadTool {
    fn definition(&self) -> ToolDefinition {
        self.definition.clone()
    }

    fn effects(&self) -> ToolEffects {
        ToolEffects::ReadOnly
    }

    async fn call(&self, args: Value, _ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        match self.reader.call(self.kind, args).await {
            Ok(answer) => Ok(ToolOutput::new(answer)),
            Err(failure) if failure.rejected => Err(ToolError::rejected(failure.message)),
            Err(failure) => Err(ToolError::failed(failure.message)),
        }
    }
}

/// Returns the failure that ends the idea at once, with `reason`.
fn final_failure(reason: &str) -> PlanFailure {
    PlanFailure {
        reason: reason.to_owned(),
        retryable: false,
    }
}

/// Classifies a failed run by the limit or error that stopped it. A run that
/// reached a limit of its own is final: another attempt would spend another
/// cap. The reason is fixed text, never the error's.
fn failure(error: &RunError) -> PlanFailure {
    let (reason, retryable) = match error.kind() {
        ErrorKind::BudgetExhausted(LimitKind::ModelRequests | LimitKind::ToolCalls) => {
            ("The planner reached its limit of model turns", false)
        }
        ErrorKind::BudgetExhausted(LimitKind::WallTime) => {
            ("The planner reached its time limit", false)
        }
        ErrorKind::BudgetExhausted(_) => ("The planner reached its cost limit", false),
        ErrorKind::ContextOverflow => ("The planner reached its context limit", false),
        ErrorKind::InvalidOutput => ("The planner's answer did not match the schema", true),
        ErrorKind::ToolFailed => ("The planner could not read the project", true),
        _ => ("The planner's model failed", error.is_retryable()),
    };

    PlanFailure {
        reason: reason.to_owned(),
        retryable,
    }
}

#[cfg(test)]
#[path = "model_test.rs"]
mod tests;
