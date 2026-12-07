//! Live Tencent `TokenHub` provider checks.

use ag_harness::model::{ModelClient, ReasoningEffort};
use ag_harness::provider::{HY4_FLASH, ModelConfiguration, ModelProvider};

use crate::{DynError, greeting};

fn client() -> Result<ModelClient, DynError> {
    let model = std::env::var("TOKENHUB_MODEL").unwrap_or_else(|_| HY4_FLASH.to_string());

    Ok(ModelConfiguration::new(ModelProvider::Tencent, model)
        .client_from_environment(|name| std::env::var(name))?)
}

#[tokio::test]
#[ignore = "requires live Tencent TokenHub credentials"]
async fn test_tencent() -> Result<(), DynError> {
    // Arrange
    let client = client()?;

    // Act and Assert
    greeting::request(client, "Tencent TokenHub").await
}

#[tokio::test]
#[ignore = "requires live Tencent TokenHub credentials"]
async fn test_tencent_reasoning_effort() -> Result<(), DynError> {
    // Arrange
    let client = client()?;

    // Act and Assert
    greeting::request_with_effort(client, "Tencent TokenHub", ReasoningEffort::Low).await
}
