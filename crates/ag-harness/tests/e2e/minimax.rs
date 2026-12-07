//! Live `MiniMax` provider checks.

use std::io::{self, Write};

use ag_harness::OutputSchema;
use ag_harness::model::{ModelClient, ModelRequest, ReasoningEffort};
use ag_harness::provider::{MINIMAX_M3_1_FLASH, ModelConfiguration, ModelProvider};
use serde_json::json;

use crate::{DynError, greeting};

/// Returns a client for `MINIMAX_MODEL`, by default `MiniMax-M3.1-Flash`.
fn client() -> Result<ModelClient, DynError> {
    let model = std::env::var("MINIMAX_MODEL").unwrap_or_else(|_| MINIMAX_M3_1_FLASH.to_string());

    Ok(ModelConfiguration::new(ModelProvider::MiniMax, model)
        .client_from_environment(|name| std::env::var(name))?)
}

#[tokio::test]
#[ignore = "requires live MiniMax credentials"]
async fn test_minimax() -> Result<(), DynError> {
    // Arrange
    let client = client()?;

    // Act and Assert
    greeting::request(client, "MiniMax").await
}

/// Sends an effort, so the request carries `output_config.effort` and the
/// adaptive `thinking` object without a `display`, and checks that
/// `MiniMax` accepts both and still answers in the prompted schema.
#[tokio::test]
#[ignore = "requires live MiniMax credentials"]
async fn test_minimax_with_effort() -> Result<(), DynError> {
    // Arrange
    let client = client()?;
    let schema = OutputSchema::new(json!({
        "type": "object",
        "properties": {"message": {"type": "string", "const": "hello"}},
        "required": ["message"],
        "additionalProperties": false
    }))?;
    let request = ModelRequest::new(
        "Return a JSON greeting with the message set to hello.",
        schema,
    )
    .with_model_reasoning_effort(ReasoningEffort::Low);

    // Act
    let completion = client.complete(request).await?;

    // Assert
    let output = completion
        .response()
        .output()
        .ok_or("MiniMax returned an unexpected tool call")?;
    assert_eq!(output, &json!({"message": "hello"}));
    writeln!(io::stdout().lock(), "{output}")?;

    Ok(())
}
