//! Deterministic fake embedding provider unit tests.

use std::num::NonZeroU32;

use crate::embedding::{EmbeddingError, EmbeddingModel, EmbeddingProvider};
use crate::fake_embedding::FakeEmbeddingProvider;

fn model(dimensions: u32) -> EmbeddingModel {
    EmbeddingModel::new(
        "fake/small",
        "1",
        NonZeroU32::new(dimensions).expect("fixture is not zero"),
        NonZeroU32::new(3).expect("fixture is not zero"),
    )
    .expect("valid model")
}

fn texts(texts: &[&str]) -> Vec<String> {
    texts.iter().map(ToString::to_string).collect()
}

#[tokio::test]
async fn derives_stable_unit_vectors_of_the_model_dimensions() {
    // Arrange
    let first = FakeEmbeddingProvider::new(model(40));
    let second = FakeEmbeddingProvider::new(model(40));
    let input = texts(&["alpha beta", "gamma", "alpha beta"]);

    // Act
    let from_first = first.embed(&input).await.expect("embeds");
    let from_second = second.embed(&input).await.expect("embeds");

    // Assert
    assert_eq!(from_first.vectors(), from_second.vectors());
    assert_eq!(from_first.vectors()[0], from_first.vectors()[2]);
    assert_ne!(from_first.vectors()[0], from_first.vectors()[1]);
    assert_eq!(from_first.input_tokens(), 5);
    for vector in from_first.vectors() {
        let norm: f32 = vector.iter().map(|value| value * value).sum();
        assert_eq!(vector.len(), 40);
        assert!((norm - 1.0).abs() < 1e-5);
    }
    assert!(first.model().stable_id().starts_with("fake/small@"));
    assert_eq!(
        format!("{from_first:?}"),
        "ProviderEmbeddings { input_tokens: 5, vectors: 3 }"
    );
}

#[tokio::test]
async fn script_overrides_a_vector_and_fails_calls_in_order() {
    // Arrange
    let provider = FakeEmbeddingProvider::new(model(2))
        .with_vector("pinned", vec![1.0, 0.0])
        .with_failure(None)
        .with_failure(Some(503));

    // Act
    let first = provider.embed(&texts(&["pinned"])).await;
    let second = provider.embed(&texts(&["pinned"])).await;
    let third = provider.embed(&texts(&["pinned", "free"])).await;

    // Assert
    assert!(matches!(
        first,
        Err(ref error) if error.http_status().is_none()
    ));
    assert!(matches!(
        second,
        Err(ref error) if error.http_status() == Some(503)
    ));
    assert_eq!(
        third.expect("scripted failures are used up").input_tokens(),
        2
    );
    assert_eq!(provider.calls(), 3);
    assert_eq!(provider.received()[2], texts(&["pinned", "free"]));
}

#[tokio::test]
async fn rejects_a_text_over_the_token_limit() {
    // Arrange
    let provider = FakeEmbeddingProvider::new(model(2));

    // Act
    let result = provider.embed(&texts(&["a b c", "a b c d"])).await;

    // Assert
    assert!(matches!(
        result,
        Err(EmbeddingError::InputTooLong {
            index: 1,
            max_input_tokens: 3
        })
    ));
}

#[test]
fn debug_hides_received_texts() {
    // Arrange
    let provider = FakeEmbeddingProvider::new(model(2));

    // Act
    let debug = format!("{provider:?}");

    // Assert
    assert_eq!(
        debug,
        r#"FakeEmbeddingProvider { model: "fake/small@1", calls: 0, .. }"#
    );
}
