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
use crate::planner::{PlanFailure, Planner, PlanningInput, prompt, retrieval};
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
    limits: Limits,
    model: ModelId,
    neighbors: bool,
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
        let catalog = ModelCatalog::builder()
            .model(spec, Arc::new(client))
            .build()?;

        Ok(Self {
            catalog: Arc::new(catalog),
            limits,
            model,
            neighbors: false,
            priced,
            service,
            snapshots: None,
        })
    }

    /// Returns the planner that also reads the repositories a project lists,
    /// through the snapshots `adapter` gives.
    #[must_use]
    pub fn with_snapshots(mut self, adapter: Arc<dyn RepositorySnapshots>) -> Self {
        self.snapshots = Some(adapter);

        self
    }

    /// Returns the planner that reads the tasks nearest each idea by meaning
    /// before its first turn, and fences them in its message as context.
    #[must_use]
    pub fn with_neighbors(mut self) -> Self {
        self.neighbors = true;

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
        let harness = Harness::builder()
            .catalog(Arc::clone(&self.catalog))
            .model_selector(self.model.clone())
            .context_budget(budget)
            .tools(tools.build()?)
            .build();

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
        let neighbors = if self.neighbors {
            retrieval::nearest(&self.service, &input.access, &input.idea).await
        } else {
            Vec::new()
        };
        let message =
            prompt::render_with_neighbors(&input.idea, repositories.is_some(), &neighbors);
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
            neighbors = neighbors.len(),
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
