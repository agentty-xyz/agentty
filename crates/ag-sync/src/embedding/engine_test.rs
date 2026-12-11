//! The model's one permit and what counts as a vector.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use super::{Engine, Missed};
use crate::embedding::{EmbedError, Embedder, FakeEmbedder};

/// A model that answers one fixed vector for every text.
struct FixedModel(Vec<f32>);

#[async_trait]
impl Embedder for FixedModel {
    fn model(&self) -> &'static str {
        "fixed@1"
    }

    async fn embed(&self, _text: &str) -> Result<Vec<f32>, EmbedError> {
        Ok(self.0.clone())
    }
}

/// A model that crashes on every text.
struct CrashingModel;

#[async_trait]
impl Embedder for CrashingModel {
    fn model(&self) -> &'static str {
        "crashing@1"
    }

    async fn embed(&self, _text: &str) -> Result<Vec<f32>, EmbedError> {
        std::panic::resume_unwind(Box::new("the model crashed"))
    }
}

const LIMIT: Duration = Duration::from_secs(10);

#[tokio::test]
async fn an_engine_names_its_model_and_embeds_a_text() {
    // Arrange
    let engine = Engine::new(Arc::new(FakeEmbedder));

    // Act
    let vector = engine.embed("rate limit".to_owned(), LIMIT).await;

    // Assert
    assert_eq!(engine.model(), FakeEmbedder::MODEL);
    assert_eq!(
        vector,
        Ok(FakeEmbedder.embed("rate limit").await.unwrap_or_default())
    );
}

#[tokio::test]
async fn a_vector_that_cannot_be_stored_or_a_crash_counts_as_a_failure() {
    // Arrange
    let models: [Arc<dyn Embedder>; 4] = [
        Arc::new(FixedModel(Vec::new())),
        Arc::new(FixedModel(vec![0.0; 16_001])),
        Arc::new(FixedModel(vec![f32::NAN])),
        Arc::new(CrashingModel),
    ];

    for model in models {
        // Act
        let missed = Engine::new(model).embed("rate".to_owned(), LIMIT).await;

        // Assert
        assert_eq!(missed, Err(Missed::Failed));
    }
}
