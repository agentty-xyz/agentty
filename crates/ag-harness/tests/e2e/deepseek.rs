//! Live `DeepSeek` provider check.

use ag_harness::provider::{DEEPSEEK_FLASH, ModelConfiguration, ModelProvider};

use crate::{DynError, greeting};

#[tokio::test]
#[ignore = "requires live DeepSeek credentials"]
async fn test_deepseek() -> Result<(), DynError> {
    // Arrange
    let model = std::env::var("DEEPSEEK_MODEL").unwrap_or_else(|_| DEEPSEEK_FLASH.to_string());
    let client = ModelConfiguration::new(ModelProvider::DeepSeek, model)
        .client_from_environment(|name| std::env::var(name))?;

    // Act and Assert
    greeting::request(client, "DeepSeek").await
}
