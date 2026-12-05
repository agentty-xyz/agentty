//! Live Z.ai provider check.

use ag_harness::provider::{GLM_5_3_FLASH, ModelConfiguration, ModelProvider};

use crate::{DynError, greeting};

#[tokio::test]
#[ignore = "requires live Z.ai credentials"]
async fn test_zai() -> Result<(), DynError> {
    // Arrange
    let model = std::env::var("ZAI_MODEL").unwrap_or_else(|_| GLM_5_3_FLASH.to_string());
    let client = ModelConfiguration::new(ModelProvider::Zai, model)
        .client_from_environment(|name| std::env::var(name))?;

    // Act and Assert
    greeting::request(client, "Z.ai").await
}
