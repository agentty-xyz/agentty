//! Crate-wide test support: a review agent over the scripted model server of
//! `ag-evaluation`, and a typed answer to script.

use ag_harness::catalog::{Capabilities, ModelId, ModelSpec, Pricing};
use ag_harness::model::{ModelClient, ReasoningEffort};
use ag_harness::provider::{
    EffortNames, MaxTokensField, ProviderSpec, ReasoningMapping, RetryPolicy, StructuredOutputMode,
    WireProtocol,
};
use serde_json::{Value, json};

use crate::agent::ReviewAgent;

/// The model the scripted server stands in for.
pub(crate) const MODEL: &str = "review-model";

/// Returns the agent that runs reviews on the scripted server at `base_url`,
/// asking for `effort` when given. The server takes a JSON schema for the
/// answer and a reasoning effort, the model is priced at $0.10 per million
/// input tokens, $0.002 per million cached ones, and $0.20 per million output
/// tokens, and a failed request is never retried.
pub(crate) fn agent(base_url: &str, effort: Option<ReasoningEffort>) -> ReviewAgent {
    let provider = ProviderSpec::new("scripted", WireProtocol::ChatCompletions, base_url)
        .for_model(MODEL)
        .with_max_tokens_field(Some(MaxTokensField::MaxCompletionTokens))
        .with_reasoning(ReasoningMapping::Effort(EffortNames::default()))
        .with_response_format_with_tools(true)
        .with_structured_output(StructuredOutputMode::JsonSchema)
        .with_retry(RetryPolicy::none());
    let client = ModelClient::from_spec(provider).expect("a valid provider");
    let spec = ModelSpec::new(ModelId::new(MODEL))
        .with_capabilities(
            Capabilities::NONE
                .with_reasoning(true)
                .with_structured_output(true)
                .with_tool_calls(true),
        )
        .with_pricing(Pricing::new(100_000, 200_000).with_cache_read(2_000));

    ReviewAgent::new(spec, client, effort).expect("a valid agent")
}

/// Returns a typed answer with one high finding on `src/login.rs`.
pub(crate) fn review_answer() -> Value {
    json!({
        "impact": ["Replaces password login with OAuth."],
        "findings": [{
            "severity": "high",
            "file": "src/login.rs",
            "start_line": 2,
            "end_line": 2,
            "text": "The OAuth callback is never verified."
        }]
    })
}
