//! Integration coverage for an `ag-harness` run over the scripted model
//! server of `ag-evaluation`.
#![cfg(test)]

use std::num::NonZeroU64;
use std::sync::Arc;

use ag_evaluation::scripted_model::{ScriptedModel, ScriptedReply};
use ag_harness::model::{ContextBudget, ModelClient};
use ag_harness::provider::{ProviderSpec, WireProtocol};
use ag_harness::tool::{ToolContext, ToolDefinition, ToolEffects, ToolError, ToolOutput};
use ag_harness::{Harness, OutputSchema, RunRequest, ToolHandler, ToolSet};
use serde_json::{Value, json};

/// A host tool that answers every lookup with a fixed note.
struct Lookup;

#[async_trait::async_trait]
impl ToolHandler for Lookup {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new(
            "lookup",
            "Look up a note by topic.",
            json!({
                "type": "object",
                "properties": {"topic": {"type": "string"}},
                "required": ["topic"],
            }),
        )
        .expect("the lookup definition is valid")
    }

    fn effects(&self) -> ToolEffects {
        ToolEffects::ReadOnly
    }

    async fn call(&self, arguments: Value, _context: ToolContext) -> Result<ToolOutput, ToolError> {
        let topic = arguments["topic"].as_str().unwrap_or_default();

        Ok(ToolOutput::new(format!("note about {topic}")))
    }
}

#[tokio::test]
async fn harness_run_follows_the_script_and_the_server_records_what_it_sent() {
    // Arrange
    let (model, base_url) = ScriptedModel::serve(vec![
        ScriptedReply::tool_call("lookup", &json!({"topic": "ports"}), 120, 0),
        ScriptedReply::answer(&json!({"summary": "ports are open"}), 180, 100),
    ])
    .await
    .expect("the loopback port should bind");
    let spec = ProviderSpec::new("scripted", WireProtocol::ChatCompletions, base_url)
        .for_model("scripted-model");
    let harness = Harness::builder()
        .model(Arc::new(
            ModelClient::from_spec(spec).expect("the specification is valid"),
        ))
        .context_budget(ContextBudget::new(
            NonZeroU64::new(32_000).expect("the budget is not zero"),
        ))
        .tools(
            ToolSet::builder()
                .handler(Arc::new(Lookup))
                .build()
                .expect("the tool set is valid"),
        )
        .build()
        .expect("the harness is valid");
    let request = RunRequest::new("Summarize what the notes say about ports.").output(
        OutputSchema::new(json!({
            "type": "object",
            "properties": {"summary": {"type": "string"}},
            "required": ["summary"],
        }))
        .expect("the schema is valid"),
    );

    // Act
    let outcome = harness.run(request).await;
    let requests = model.requests();

    // Assert
    let answer = outcome.result.expect("the run should end in the answer");
    assert_eq!(
        answer.parse::<Value>().expect("the answer is JSON"),
        json!({"summary": "ports are open"})
    );
    assert_eq!(requests.len(), 2, "one request per scripted turn");
    assert!(
        requests[0].to_string().contains("Summarize what the notes"),
        "the first request carries the prompt"
    );
    assert!(
        requests[1].to_string().contains("note about ports"),
        "the second request carries the tool result"
    );
}
