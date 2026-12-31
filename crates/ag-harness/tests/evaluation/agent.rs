//! The Harness session that runs a case.

use std::collections::BTreeMap;
use std::env::VarError;
use std::error::Error;
use std::path::Path;
use std::sync::Arc;

use ag_harness::budget::{BudgetLedger, Unlimited};
use ag_harness::catalog::{Capabilities, ModelCatalog, ModelId, ModelSpec};
use ag_harness::model::{
    ContextPolicy, ContextSummaryPolicy, ModelClient, ModelProfile, ModelRegistry, ReasoningEffort,
};
use ag_harness::provider::{ModelConfiguration, ModelProvider, StructuredOutputMode};
use ag_harness::store::MemoryStore;
use ag_harness::{
    Delegation, Harness, InstructionFiles, ModelSelector, OutputMode, OutputSchema, RunLimits,
    RunOutput, RunRequest, ToolSet, Usage,
};
use serde_json::json;

use crate::case::{Case, Tools};
use crate::repository_fixture::repository_with_host_git;

/// Profile of a model that neither the catalog nor the environment
/// describes.
const FALLBACK_PROFILE: ModelProfile = ModelProfile::new(32_768);

/// A provider and one of its models.
pub(crate) type Model<'a> = (ModelProvider, &'a str);

/// What a session runs with, beyond its case.
pub(crate) struct Setup {
    /// Ledger that admits the model requests of every turn.
    pub(crate) budget: Arc<dyn BudgetLedger>,
    /// Reasoning depth of every request.
    pub(crate) effort: ReasoningEffort,
    /// Variables the provider clients read.
    pub(crate) environment: BTreeMap<String, String>,
    /// Limits of every turn.
    pub(crate) limits: RunLimits,
    /// Structured-output mode that replaces the provider's own.
    pub(crate) output_mode: Option<StructuredOutputMode>,
    /// Context profile that replaces the one the catalog declares.
    pub(crate) profile: Option<ModelProfile>,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            budget: Arc::new(Unlimited),
            effort: ReasoningEffort::Low,
            environment: BTreeMap::new(),
            limits: RunLimits::default(),
            output_mode: None,
            profile: None,
        }
    }
}

impl Setup {
    /// Returns the client that calls `model` with these settings.
    fn client(&self, (provider, name): Model<'_>) -> Result<ModelClient, Box<dyn Error>> {
        let client = ModelConfiguration::new(provider, name)
            .client_from_environment(|variable| self.variable(variable))?;

        Ok(match self.output_mode {
            Some(mode) => client.with_structured_output(mode)?,
            None => client,
        })
    }

    /// Returns the variable `name` of these settings.
    fn variable(&self, name: &str) -> Result<String, VarError> {
        self.environment
            .get(name)
            .cloned()
            .ok_or(VarError::NotPresent)
    }

    /// Adds `model` to `registry`, with its catalog entry, or with only its
    /// capabilities when a local server serves it.
    fn register(
        &self,
        registry: &mut ModelRegistry,
        model: Model<'_>,
    ) -> Result<(), Box<dyn Error>> {
        let (provider, name) = model;
        let id = ModelId::cataloged(provider, name);
        let spec = provider.model_spec(name).unwrap_or_else(|| {
            ModelSpec::new(id.clone())
                .with_provider(provider)
                .with_capabilities(provider.capabilities(name).unwrap_or(Capabilities::NONE))
        });
        let declared = provider.declared_profile(name, |variable| self.variable(variable))?;
        let profile = self
            .profile
            .or(declared)
            .or(spec.profile())
            .unwrap_or(FALLBACK_PROFILE);
        let handle = ModelCatalog::builder()
            .model(spec.with_profile(profile), Arc::new(self.client(model)?))
            .build()?
            .resolve(&ModelSelector::Id(id))?;
        registry.register_catalog_entry(&handle, "1")?;

        Ok(())
    }
}

/// How the last turn of a session ended.
pub(crate) struct Finished {
    /// The turn's answer, or the error that ended it.
    pub(crate) answer: Result<String, String>,
    /// What the turns used together.
    pub(crate) usage: Usage,
}

/// Runs `turns`, each a model and a prompt, as the turns of one new session
/// of `case` in `folder`. The last is the case's own turn, so only it gets
/// the case's instructions. A turn that fails does not stop the ones after
/// it.
///
/// # Errors
/// Returns why the session could not be built or a model selected.
pub(crate) async fn run_turns(
    setup: &Setup,
    case: &Case,
    folder: &Path,
    turns: &[(Model<'_>, &str)],
) -> Result<Finished, Box<dyn Error>> {
    let mut registry = ModelRegistry::new();
    let mut keys = Vec::new();
    for (model, _) in turns {
        let key = ModelId::cataloged(model.0, model.1).as_str().to_string();
        if !keys.contains(&key) {
            setup.register(&mut registry, *model)?;
        }
        keys.push(key);
    }
    let first = keys.first().ok_or("a session needs at least one turn")?;
    let summaries = if case.summarizes {
        ContextSummaryPolicy::Enabled
    } else {
        ContextSummaryPolicy::Disabled
    };
    let harness = Harness::from_registry(&registry, first)?
        .context_policy(ContextPolicy::auto_compact())
        .context_summaries(summaries)
        .instruction_files(InstructionFiles::default())
        .model_reasoning_effort(setup.effort)
        .repository(repository_with_host_git(folder))
        .store(Arc::new(MemoryStore::new()));
    let mut session = harness
        .session("evaluation", output(case)?)
        .create()
        .await?;
    let mut finished = Finished {
        answer: Err("the session ran no turn".to_string()),
        usage: Usage::default(),
    };
    for (index, (key, (_, prompt))) in keys.iter().zip(turns).enumerate() {
        session.switch_model(&registry, key).await?;
        let own = index + 1 == turns.len();
        let outcome = session.run(request(setup, case, prompt, own)).await;
        finished.usage.input += outcome.usage.input;
        finished.usage.output += outcome.usage.output;
        finished.answer = outcome
            .result
            .map_err(|error| error.to_string())
            .and_then(answer_text);
    }

    Ok(finished)
}

/// Returns the request of one turn of `case` that sends `prompt`; `own` is
/// true for the case's own turn.
fn request(setup: &Setup, case: &Case, prompt: &str, own: bool) -> RunRequest {
    let tools = ToolSet::empty().with_read();
    let request = RunRequest::new(prompt)
        .budget(Arc::clone(&setup.budget))
        .limits(setup.limits)
        .tools(if case.tools == Tools::Write {
            tools.with_write()
        } else {
            tools
        });
    let request = if case.tools == Tools::Delegate {
        request.delegation(Delegation::new())
    } else {
        request
    };

    match case.instructions.filter(|_| own) {
        Some(instructions) => request.instructions(instructions),
        None => request,
    }
}

/// Returns what the answers of `case` look like: plain text, or an object
/// with the answer's text.
fn output(case: &Case) -> Result<OutputMode, Box<dyn Error>> {
    if case.text {
        return Ok(OutputMode::Text);
    }

    Ok(OutputSchema::new(json!({
        "type": "object",
        "properties": {"answer": {"type": "string"}},
        "required": ["answer"],
        "additionalProperties": false
    }))?
    .into())
}

/// Returns the text of a turn's `output`; an answer the provider cut short
/// is an error.
fn answer_text(output: RunOutput) -> Result<String, String> {
    match output {
        RunOutput::Text(text) => Ok(text),
        RunOutput::Json(answer) => answer["answer"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| format!("the answer holds no text: {answer}")),
        other => Err(format!("the turn left no whole answer: {other:?}")),
    }
}
