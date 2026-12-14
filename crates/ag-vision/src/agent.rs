//! The review agent: one `ag-harness` run on the caller's model with the
//! read-only tree tools, under a cost cap, a limit of model turns, a context
//! budget, and a wall-clock limit, ending in typed output the harness
//! validates against [`review_schema_value`].
//!
//! The caller supplies the model as a client and its catalog entry. The
//! harness prices every request at the entry's prices, when it has them, and
//! reports the run's cost in micro-USD.

use std::collections::BTreeMap;
use std::num::{NonZeroU32, NonZeroU64};
use std::sync::Arc;
use std::time::Duration;

use ag_harness::budget::SharedBudget;
use ag_harness::catalog::{ModelCatalog, ModelId, ModelSpec};
use ag_harness::model::{ContextBudget, ModelClient, ReasoningEffort};
use ag_harness::turn::ToolActivity;
use ag_harness::{
    ErrorKind, GenerationParams, Harness, LimitKind, OutputSchema, RunError, RunLimits, RunRequest,
    ToolSet,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::BoxError;
use crate::tool::ReviewTree;

/// Name under which a tool call that reached no tool is counted.
pub const OTHER_TOOL_CALLS: &str = "other";

/// Output tokens one model response may use; the cost cap reserves this
/// much for every request before sending it.
const MAX_OUTPUT_TOKENS: NonZeroU32 = NonZeroU32::MIN.saturating_add(8_191);

/// One finding's severity.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// A correctness, security, data-loss, or build-breaking risk.
    High,
    /// A reliability, maintainability, performance, or workflow risk.
    Medium,
}

/// One issue the review found.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct Finding {
    /// Last line of the range, when the model knows one.
    pub end_line: Option<u64>,
    /// Repository path the finding is about.
    pub file: String,
    /// How serious the issue is.
    pub severity: Severity,
    /// First line of the range, when the model knows one.
    pub start_line: Option<u64>,
    /// The model's explanation.
    pub text: String,
}

/// The validated answer of a review.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct ReviewOutput {
    /// The issues the review found.
    pub findings: Vec<Finding>,
    /// The pull request's effects, one bullet each.
    pub impact: Vec<String>,
}

/// What one review may use.
#[derive(Clone, Debug)]
pub struct AgentRequest {
    /// Tokens the model's context may hold.
    pub context_tokens: NonZeroU64,
    /// What the review may cost, in micro-USD.
    pub cost_limit_micro_usd: u64,
    /// The first message: instructions and the pull request's data.
    pub input: String,
    /// Model requests the review may make.
    pub max_model_turns: NonZeroU32,
    /// How long the review may take.
    pub max_wall_time: Duration,
    /// The head commit's files the tools read.
    pub tree: ReviewTree,
}

/// Why a review could not be finished. The agent reports the model and
/// limit failures; [`Self::Github`] and [`Self::Storage`] name the failures
/// of the program around it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    /// A GitHub request failed.
    Github,
    /// The program's own storage failed.
    Storage,
    /// The model request failed.
    Model,
    /// The model returned no valid review.
    InvalidOutput,
    /// The review reached its cost limit.
    CostLimit,
    /// The review reached its limit of model turns.
    TurnLimit,
    /// The review ran out of time.
    TimeLimit,
    /// The review did not fit the model's context budget.
    ContextLimit,
}

impl Failure {
    /// Every failure, in declaration order.
    pub const ALL: [Self; 8] = [
        Self::Github,
        Self::Storage,
        Self::Model,
        Self::InvalidOutput,
        Self::CostLimit,
        Self::TurnLimit,
        Self::TimeLimit,
        Self::ContextLimit,
    ];
}

/// Why a run produced no review.
#[derive(Debug)]
pub struct AgentFailure {
    /// The error that stopped the run.
    pub error: BoxError,
    /// What kind of failure it was.
    pub reason: Failure,
    /// Whether the same run may succeed later, such as after a rate limit.
    pub retryable: bool,
}

/// What one run produced and used.
#[derive(Debug)]
pub struct AgentRun {
    /// The run's cost, when every request was priced.
    pub cost_micro_usd: Option<u64>,
    /// Model requests the run made.
    pub model_turns: u64,
    /// The validated answer, or why there is none.
    pub result: Result<ReviewOutput, AgentFailure>,
    /// Tool calls by tool name.
    pub tool_calls: BTreeMap<String, u64>,
}

/// Runs reviews on one model.
pub struct ReviewAgent {
    catalog: Arc<ModelCatalog>,
    /// The reasoning depth of every request, or the model's default.
    effort: Option<ReasoningEffort>,
    model: ModelId,
}

impl ReviewAgent {
    /// Returns the agent that runs `spec`'s model through `client`, at
    /// `effort` when given.
    ///
    /// # Errors
    ///
    /// Returns an error when the catalog cannot be built.
    pub fn new(
        spec: ModelSpec,
        client: ModelClient,
        effort: Option<ReasoningEffort>,
    ) -> Result<Self, BoxError> {
        let model = spec.id().clone();
        let catalog = ModelCatalog::builder()
            .model(spec, Arc::new(client))
            .build()?;

        Ok(Self {
            catalog: Arc::new(catalog),
            effort,
            model,
        })
    }

    /// Runs one review.
    pub async fn review(&self, request: AgentRequest) -> AgentRun {
        let run = match self.harness(&request) {
            Ok((harness, schema)) => {
                harness
                    .run(
                        RunRequest::new(request.input)
                            .output(schema)
                            .limits(
                                RunLimits::default()
                                    .with_max_model_requests(request.max_model_turns)
                                    .with_max_wall_time(request.max_wall_time),
                            )
                            .generation(
                                GenerationParams::default()
                                    .with_max_output_tokens(MAX_OUTPUT_TOKENS),
                            )
                            .budget(Arc::new(
                                SharedBudget::new()
                                    .with_max_micro_usd(request.cost_limit_micro_usd),
                            )),
                    )
                    .await
            }
            Err(error) => {
                return AgentRun {
                    cost_micro_usd: None,
                    model_turns: 0,
                    result: Err(AgentFailure {
                        error,
                        reason: Failure::Model,
                        retryable: false,
                    }),
                    tool_calls: BTreeMap::new(),
                };
            }
        };
        let mut tool_calls = BTreeMap::new();
        for activity in run.report.tool_calls() {
            let name = match activity {
                ToolActivity::Host { tool, .. } => tool.as_str(),
                _ => OTHER_TOOL_CALLS,
            };
            *tool_calls.entry(name.to_owned()).or_insert(0) += 1;
        }

        AgentRun {
            cost_micro_usd: run.cost.map(|cost| cost.micro_usd),
            model_turns: u64::try_from(run.report.model_requests().len()).unwrap_or(u64::MAX),
            result: run
                .result
                .and_then(|output| output.parse::<ReviewOutput>())
                .map_err(|error| failure(&error)),
            tool_calls,
        }
    }

    fn harness(&self, request: &AgentRequest) -> Result<(Harness, OutputSchema), BoxError> {
        let mut tools = ToolSet::builder();
        for tool in request.tree.tools()? {
            tools = tools.handler(tool);
        }
        let budget = ContextBudget::new(request.context_tokens)
            .with_reserved_output(u64::from(MAX_OUTPUT_TOKENS.get()))?;

        let mut builder = Harness::builder()
            .catalog(Arc::clone(&self.catalog))
            .model_selector(self.model.clone())
            .context_budget(budget)
            .tools(tools.build()?);
        if let Some(effort) = self.effort {
            builder = builder.model_reasoning_effort(effort);
        }
        let harness = builder.build();

        Ok((harness?, OutputSchema::new(review_schema_value())?))
    }
}

/// Returns the JSON schema every review answer must match: every property
/// required, absent lines as `null`, so the provider's strict structured output
/// accepts it.
pub fn review_schema_value() -> Value {
    json!({
        "type": "object",
        "properties": {
            "impact": {
                "type": "array",
                "items": { "type": "string" }
            },
            "findings": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "severity": { "type": "string", "enum": ["high", "medium"] },
                        "file": { "type": "string" },
                        "start_line": { "type": ["integer", "null"], "minimum": 1 },
                        "end_line": { "type": ["integer", "null"], "minimum": 1 },
                        "text": { "type": "string" }
                    },
                    "required": ["severity", "file", "start_line", "end_line", "text"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["impact", "findings"],
        "additionalProperties": false
    })
}

/// Classifies a failed run by the limit or error that stopped it.
fn failure(error: &RunError) -> AgentFailure {
    let reason = match error.kind() {
        ErrorKind::BudgetExhausted(LimitKind::ModelRequests | LimitKind::ToolCalls) => {
            Failure::TurnLimit
        }
        ErrorKind::BudgetExhausted(LimitKind::WallTime) => Failure::TimeLimit,
        ErrorKind::BudgetExhausted(_) => Failure::CostLimit,
        ErrorKind::ContextOverflow => Failure::ContextLimit,
        ErrorKind::InvalidOutput => Failure::InvalidOutput,
        _ => Failure::Model,
    };

    AgentFailure {
        error: error.to_string().into(),
        reason,
        retryable: error.is_retryable(),
    }
}

#[cfg(test)]
#[path = "agent_test.rs"]
mod tests;
