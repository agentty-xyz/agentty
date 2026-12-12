//! Live Gemini provider checks through the Gemini API's OpenAI-compatible
//! endpoint.

use ag_harness::model::{ModelClient, ReasoningEffort};
use ag_harness::provider::{GEMINI_4_NEON, ModelConfiguration, ModelProvider};

use crate::{DynError, greeting};

fn client() -> Result<ModelClient, DynError> {
    let model = std::env::var("GEMINI_MODEL").unwrap_or_else(|_| GEMINI_4_NEON.to_string());

    Ok(ModelConfiguration::new(ModelProvider::Gemini, model)
        .client_from_environment(|name| std::env::var(name))?)
}

#[tokio::test]
#[ignore = "requires live Google AI Studio credentials"]
async fn test_gemini() -> Result<(), DynError> {
    // Arrange
    let client = client()?;

    // Act and Assert
    greeting::request(client, "Google AI Studio").await
}

#[tokio::test]
#[ignore = "requires live Google AI Studio credentials"]
async fn test_gemini_reasoning_effort() -> Result<(), DynError> {
    // Arrange
    let client = client()?;

    // Act and Assert
    greeting::request_with_effort(client, "Google AI Studio", ReasoningEffort::Low).await
}
