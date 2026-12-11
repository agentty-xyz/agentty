//! A provider behind the router as the embedder port.

use std::num::NonZeroU32;
use std::sync::Arc;

use ag_router::{EmbeddingModel, FakeEmbeddingProvider};

use super::Routed;
use crate::embedding::{EmbedError, Embedder};

/// Result type of the suite.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Returns a model of four numbers.
fn model() -> Result<EmbeddingModel, ag_router::EmbeddingError> {
    EmbeddingModel::new(
        "fake/test",
        "1",
        NonZeroU32::MIN.saturating_add(3),
        NonZeroU32::MIN.saturating_add(511),
    )
}

#[tokio::test]
async fn a_text_is_embedded_under_the_stored_identifier_as_a_unit_vector() -> TestResult {
    // Arrange
    let provider =
        FakeEmbeddingProvider::new(model()?).with_vector("plan", vec![3.0, 4.0, 0.0, 0.0]);
    let embedder = Routed::new(Arc::new(provider), "stored@1".to_owned());

    // Act
    let name = embedder.model().to_owned();
    let vector = embedder.embed("plan").await?;

    // Assert
    assert_eq!(name, "stored@1");
    assert_eq!(vector, [0.6, 0.8, 0.0, 0.0]);

    Ok(())
}

#[tokio::test]
async fn a_provider_that_fails_fails_the_text() -> TestResult {
    // Arrange
    let provider = FakeEmbeddingProvider::new(model()?).with_failure(Some(500));
    let embedder = Routed::new(Arc::new(provider), "stored@1".to_owned());

    // Act
    let vector = embedder.embed("plan").await;

    // Assert
    assert_eq!(vector, Err(EmbedError));

    Ok(())
}

#[tokio::test]
async fn a_zero_vector_fails_the_text() -> TestResult {
    // Arrange
    let provider = FakeEmbeddingProvider::new(model()?).with_vector("zero", vec![0.0; 4]);
    let embedder = Routed::new(Arc::new(provider), "stored@1".to_owned());

    // Act
    let vector = embedder.embed("zero").await;

    // Assert
    assert_eq!(vector, Err(EmbedError));

    Ok(())
}
