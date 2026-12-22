//! The live evaluation of Sync's instructions: the cases of
//! [`crate::mcp::evaluation::case`] run by a client agent that is a real
//! `ag-harness` agent on a named model, repeated, with one `ag-evaluation`
//! record per repetition.
//!
//! [`live_sync_instructions_evaluation`] is ignored, so no plain test run
//! calls a model. Run it from the repository root with the variables
//! [`crate::live::Settings`] documents, such as:
//!
//! ```text
//! AGENTTY_EVAL_PROVIDER=openai-compatible AGENTTY_EVAL_MODEL=qwen3:latest \
//! AGENTTY_EVAL_EFFORT=medium AGENTTY_EVAL_REPETITIONS=3 \
//! cargo test --locked -p ag-sync --lib -- --ignored --exact --nocapture \
//!   mcp::evaluation::live::live_sync_instructions_evaluation
//! ```
//!
//! The agent reads Sync's instructions as a client receives them, is offered
//! every tool a client lists, and calls them through the same bridge the
//! scripted tests use, over the in-memory store, so Sync answers with the
//! results and refusals it gives in production. The records go to standard
//! output as they finish and to the results file; a passed repetition drops
//! its response from the file while a failed one keeps it. A run that cannot
//! start or a repetition that fails fails the test; none counts as a pass.
//! Every repetition runs in a fresh in-memory project, so no model touches a
//! real one. A session that stops at its wall-time limit, which a model
//! request that hangs causes, is run again, up to three attempts in all; the
//! record is the last attempt's, with the tokens and cost of that attempt, and
//! `attempts` in its grade counts them.

use std::env::{self, VarError};
use std::error::Error;
use std::io::{self, Write};
use std::num::{NonZeroU32, NonZeroU64};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ag_evaluation::{Record, fingerprint};
use ag_harness::budget::SharedBudget;
use ag_harness::catalog::{ModelCatalog, ModelId, ModelSpec};
use ag_harness::model::{ContextBudget, ModelClient, ReasoningEffort};
use ag_harness::tool::{ToolContext, ToolDefinition, ToolEffects, ToolError, ToolOutput};
use ag_harness::{
    GenerationParams, Harness, OutputMode, RunLimits, RunOutput, RunRequest, ToolSet,
};
use async_trait::async_trait;
use futures_util::future::join_all;
use serde_json::{Value, json};

use crate::agent::ToolHandler as ScriptedTool;
use crate::clock::{Clock, SystemClock, rfc3339};
use crate::live::{Settings, finish};
use crate::mcp::evaluation::case::{self, Case};
use crate::mcp::evaluation::client::{self, Setup};
use crate::mcp::evaluation::grade::{self, Outcome};
use crate::mcp::evaluation::world::{Seed, World};

/// Model turns one session may take.
const MAX_TURNS: u32 = 30;
/// Tokens one session's context may hold.
const CONTEXT_TOKENS: u64 = 128_000;
/// Output tokens one model response may use.
const MAX_OUTPUT_TOKENS: u32 = 8_192;
/// What one session may cost, in micro-USD: half a dollar.
const COST_LIMIT_MICRO_USD: u64 = 500_000;
/// How many times a repetition whose session stopped at its wall-time limit
/// is run in all; a model request that hangs costs the session its time.
const ATTEMPTS: u64 = 3;
/// The error of a session that stopped at its wall-time limit.
const STALLED: &str = "the run failed: BudgetExhausted(WallTime)";
/// How long one session may take.
const WALL_TIME: Duration = Duration::from_secs(180);

/// One tool of a session as the harness hosts it: the bridge's tool answers,
/// and this adds only the harness's types.
struct Hosted(Arc<dyn ScriptedTool>);

#[async_trait]
impl ag_harness::ToolHandler for Hosted {
    fn definition(&self) -> ToolDefinition {
        let definition = self.0.definition();

        ToolDefinition::new(
            definition.name,
            definition.description,
            definition.parameters,
        )
        .expect("test operation should succeed")
    }

    fn effects(&self) -> ToolEffects {
        ToolEffects::Writes
    }

    async fn call(&self, arguments: Value, _context: ToolContext) -> Result<ToolOutput, ToolError> {
        match self.0.call(arguments).await {
            Ok(answer) => Ok(ToolOutput::new(answer)),
            Err(refusal) => Err(ToolError::rejected(refusal)),
        }
    }
}

/// Runs client sessions on one model through `ag-harness`.
pub(crate) struct ClientAgent {
    catalog: Arc<ModelCatalog>,
    /// The reasoning depth of every request, or the model's default.
    effort: Option<ReasoningEffort>,
    /// How long the next session to start may take, once, instead of
    /// [`WALL_TIME`].
    first_wall_time: Mutex<Option<Duration>>,
    model: ModelId,
}

impl ClientAgent {
    /// Returns the agent that runs `spec`'s model through `client`, at
    /// `effort` when given.
    ///
    /// # Errors
    /// Returns why the catalog cannot be built.
    pub(crate) fn with_client(
        spec: ModelSpec,
        client: ModelClient,
        effort: Option<ReasoningEffort>,
    ) -> Result<Self, String> {
        let model = spec.id().clone();
        let catalog = ModelCatalog::builder()
            .model(spec, Arc::new(client))
            .build()
            .map_err(|error| error.to_string())?;

        Ok(Self {
            catalog: Arc::new(catalog),
            effort,
            first_wall_time: Mutex::new(None),
            model,
        })
    }

    /// Returns the agent with `wall_time` as the limit of the first session
    /// it starts; every later session, a run again included, keeps
    /// [`WALL_TIME`].
    pub(crate) fn with_first_wall_time(mut self, wall_time: Duration) -> Self {
        self.first_wall_time = Mutex::new(Some(wall_time));

        self
    }

    /// Runs the session of `setup`: the instructions as host instructions, the
    /// prompt as the input, and the tools as host tools.
    async fn session(&self, setup: &Setup) -> Result<Finished, String> {
        let mut set = ToolSet::builder();
        for tool in &setup.tools {
            set = set.handler(Arc::new(Hosted(Arc::clone(tool))));
        }
        let budget = ContextBudget::new(
            NonZeroU64::new(CONTEXT_TOKENS).ok_or("the context holds no tokens")?,
        )
        .with_reserved_output(u64::from(MAX_OUTPUT_TOKENS))
        .map_err(|error| error.to_string())?;
        let mut builder = Harness::builder()
            .catalog(Arc::clone(&self.catalog))
            .model_selector(self.model.clone())
            .context_budget(budget)
            .tools(set.build().map_err(|error| error.to_string())?);
        if let Some(effort) = self.effort {
            builder = builder.model_reasoning_effort(effort);
        }
        let harness = builder.build().map_err(|error| error.to_string())?;
        let wall_time = self
            .first_wall_time
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .unwrap_or(WALL_TIME);
        let outcome = harness
            .run(
                RunRequest::new(setup.prompt.as_str())
                    .output(OutputMode::Text)
                    .instructions(setup.instructions.as_str())
                    .limits(
                        RunLimits::default()
                            .with_max_model_requests(
                                NonZeroU32::new(MAX_TURNS).ok_or("no model turns")?,
                            )
                            .with_max_wall_time(wall_time),
                    )
                    .generation(GenerationParams::default().with_max_output_tokens(
                        NonZeroU32::new(MAX_OUTPUT_TOKENS).ok_or("no output tokens")?,
                    ))
                    .budget(Arc::new(
                        SharedBudget::new().with_max_micro_usd(COST_LIMIT_MICRO_USD),
                    )),
            )
            .await;

        Ok(Finished {
            answer: outcome
                .result
                .map(|output| match output {
                    RunOutput::Text(text) | RunOutput::Incomplete(text) => text,
                    other => format!("{other:?}"),
                })
                .map_err(|error| format!("the run failed: {:?}", error.kind())),
            cost_micro_usd: outcome.cost.map(|cost| cost.micro_usd),
            tokens: (outcome.usage.unreported_requests == 0)
                .then_some((outcome.usage.input, outcome.usage.output)),
            model_turns: u64::try_from(outcome.report.model_requests().len()).unwrap_or(u64::MAX),
        })
    }
}

/// What the agent's run answered and used.
struct Finished {
    answer: Result<String, String>,
    cost_micro_usd: Option<u64>,
    model_turns: u64,
    /// Input and output tokens, when every request reported them.
    tokens: Option<(u64, u64)>,
}

/// What one live session of a case used, and what it produced.
pub(crate) struct Run {
    /// The session's cost, when every request was priced.
    pub(crate) cost_micro_usd: Option<u64>,
    /// SHA-256 over the instructions, the tool definitions, and the prompt
    /// the session read.
    pub(crate) fingerprint: String,
    /// Model requests the session made.
    pub(crate) model_turns: u64,
    pub(crate) outcome: Outcome,
    /// The first message of the session.
    pub(crate) prompt: String,
    /// What the case's scene seeded.
    pub(crate) seed: Seed,
    /// Input and output tokens, when every request reported them.
    pub(crate) tokens: Option<(u64, u64)>,
}

/// Runs `case` with `agent` in a fresh project: seeds its scene, then lets the
/// agent work from the prompt it produced.
pub(crate) async fn run(case: &Case, agent: &ClientAgent) -> Run {
    let world = World::new(case.scene)
        .await
        .expect("test operation should succeed");
    let seed = world
        .seed(case.scene)
        .await
        .expect("test operation should succeed");
    let setup = client::setup(case, &world, seed).await;
    let definitions = setup
        .tools
        .iter()
        .map(|tool| {
            let definition = tool.definition();

            format!(
                "{}\n{}\n{}",
                definition.name, definition.description, definition.parameters
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let fingerprint = fingerprint(&[&setup.instructions, &definitions, &setup.prompt]);

    let (answer, cost_micro_usd, model_turns, tokens) = match agent.session(&setup).await {
        Ok(finished) => (
            finished.answer,
            finished.cost_micro_usd,
            finished.model_turns,
            finished.tokens,
        ),
        Err(error) => (Err(error), None, 0, None),
    };

    Run {
        cost_micro_usd,
        fingerprint,
        model_turns,
        outcome: setup.outcome(answer),
        prompt: setup.prompt,
        seed: setup.seed,
        tokens,
    }
}

/// Returns the settings the environment describes, for Sync's cases.
///
/// # Errors
/// Returns what is missing or invalid before any model is called.
pub(crate) fn settings(
    environment: impl Fn(&str) -> Result<String, VarError>,
    results: &Path,
    date: &str,
) -> Result<Settings, String> {
    Settings::from_environment(
        environment,
        results,
        (date, "sync-instructions"),
        &case::case_names(),
    )
}

/// Returns the cases `settings` selects, in the order of the full list.
pub(crate) fn selected_cases(settings: &Settings) -> Vec<Case> {
    case::cases()
        .into_iter()
        .filter(|case| settings.selects(case.name))
        .collect()
}

/// Returns the agent that runs the cases on the settings' model, through the
/// provider's endpoint, or through `base_url` when given.
///
/// # Errors
/// Returns why the client cannot be built: a provider the build omits, or a
/// missing API key.
pub(crate) fn agent(
    settings: &Settings,
    base_url: Option<&str>,
    environment: impl FnMut(&str) -> Result<String, VarError>,
) -> Result<ClientAgent, String> {
    let (spec, client) = settings.client(base_url, environment)?;

    ClientAgent::with_client(spec, client, Some(settings.effort))
}

/// Runs repetition `repetition` of `case` with `agent` and returns its
/// record.
async fn repeat(
    settings: &Settings,
    case: &Case,
    repetition: usize,
    agent: &ClientAgent,
) -> Record {
    let mut attempts = 0;
    let (started, run) = loop {
        let started = Instant::now();
        let run = run(case, agent).await;
        attempts += 1;
        if attempts == ATTEMPTS || run.outcome.error.as_deref() != Some(STALLED) {
            break (started, run);
        }
    };
    let mut record = settings.record(case.name, repetition);
    record.case_fingerprint = Some(run.fingerprint);
    record.error.clone_from(&run.outcome.error);
    let mut grade = grade::grade(case, &run.outcome, &run.seed);
    grade["cost_micro_usd"] = json!(run.cost_micro_usd);
    grade["model_turns"] = json!(run.model_turns);
    grade["attempts"] = json!(attempts);
    record.grade = Some(grade);
    record.latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    record.response = run.outcome.answer.as_ref().map(|answer| {
        json!({
            "answer": answer,
            "calls": run
                .outcome
                .calls
                .iter()
                .map(|call| json!({
                    "arguments": call.arguments,
                    "refused": call.refused,
                    "tool": call.tool,
                }))
                .collect::<Vec<_>>(),
        })
    });
    record.input_tokens = run.tokens.map(|(input, _)| input);
    record.output_tokens = run.tokens.map(|(_, output)| output);
    record.task_prompt = run.prompt;
    record.tool_calls = Some(run.outcome.total_calls());

    record
}

/// Runs every selected case `settings.repetitions` times with `agent`,
/// `settings.parallel` repetitions of a case side by side, writing their
/// records to `out` as they finish, and returns them in the order of the cases
/// and repetitions. Every repetition has a project of its own.
///
/// # Errors
/// Returns the error that stops the writing of a record.
pub(crate) async fn evaluate(
    settings: &Settings,
    agent: &ClientAgent,
    out: &mut impl Write,
) -> Result<Vec<Record>, Box<dyn Error>> {
    let mut records = Vec::new();
    for case in selected_cases(settings) {
        for group in settings.groups() {
            let repeated = group
                .into_iter()
                .map(|repetition| repeat(settings, &case, repetition, agent));
            for record in join_all(repeated).await {
                writeln!(out, "{}", record.to_line()?)?;
                records.push(record);
            }
        }
    }

    Ok(records)
}

/// Runs the live evaluation the variables of `environment` describe: every
/// selected case repeated on the named model, the records on `out` and in the
/// results file, and the comparison with the baseline on `err`.
///
/// `base_url` replaces the provider's endpoint, which only a test does.
///
/// # Errors
/// Returns why the run could not start, or the repetitions that failed after
/// every record was written.
pub(crate) async fn run_evaluation(
    environment: impl Fn(&str) -> Result<String, VarError>,
    base_url: Option<&str>,
    results: &Path,
    date: &str,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<(), Box<dyn Error>> {
    let settings = settings(&environment, results, date)?;
    let agent = agent(&settings, base_url, &environment)?;

    let records = evaluate(&settings, &agent, out).await?;

    finish(&settings, &records, err)
}

/// Runs the cases on the model the environment names. It calls a live model,
/// so it runs only when ignored tests are selected.
#[tokio::test]
#[ignore = "calls a live model; run it with the AGENTTY_EVAL_* variables its module documentation \
            lists"]
async fn live_sync_instructions_evaluation() -> Result<(), Box<dyn Error>> {
    // Arrange
    let results = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evaluations/results");
    let stamp = rfc3339(SystemClock.now_ms());
    let date = stamp.split('T').next().unwrap_or_default();

    // Act
    let outcome = run_evaluation(
        |name| env::var(name),
        None,
        &results,
        date,
        &mut io::stdout().lock(),
        &mut io::stderr().lock(),
    )
    .await;

    // Assert
    outcome
}
