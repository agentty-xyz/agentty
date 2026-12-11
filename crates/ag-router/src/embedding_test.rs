//! Embedding model, request, error, and router unit tests.

use std::num::NonZeroU32;
use std::sync::Arc;

use async_trait::async_trait;

use crate::embedding::{
    EmbeddingError, EmbeddingModel, EmbeddingProvider, EmbeddingRequest, EmbeddingRouter,
    ProviderEmbeddings,
};
use crate::fake_embedding::FakeEmbeddingProvider;

const SECRET_TEXT: &str = "quarterly numbers stay private";

/// Provider answering with the vectors it was built with, whatever the texts.
struct Canned {
    model: EmbeddingModel,
    vectors: Vec<Vec<f32>>,
}

#[async_trait]
impl EmbeddingProvider for Canned {
    fn model(&self) -> &EmbeddingModel {
        &self.model
    }

    async fn embed(&self, _texts: &[String]) -> Result<ProviderEmbeddings, EmbeddingError> {
        Ok(ProviderEmbeddings::new(self.vectors.clone(), 7))
    }
}

fn nonzero(value: u32) -> NonZeroU32 {
    NonZeroU32::new(value).expect("fixture is not zero")
}

fn model(id: &str) -> EmbeddingModel {
    EmbeddingModel::new(id, "2", nonzero(4), nonzero(8)).expect("valid model")
}

fn router(providers: Vec<Arc<dyn EmbeddingProvider>>) -> EmbeddingRouter {
    EmbeddingRouter::new(providers)
}

fn fake(id: &str) -> Arc<FakeEmbeddingProvider> {
    Arc::new(FakeEmbeddingProvider::new(model(id)))
}

#[test]
fn model_reports_its_metadata_and_stable_identifier() {
    // Arrange / Act
    let model = model("local/bge/small").with_price_micro_usd_per_million_tokens(Some(20_000));

    // Assert
    assert_eq!(model.id(), "local/bge/small");
    assert_eq!(model.provider(), "local");
    assert_eq!(model.name(), "bge/small");
    assert_eq!(model.revision(), "2");
    assert_eq!(model.stable_id(), "local/bge/small@2");
    assert_eq!(model.dimensions().get(), 4);
    assert_eq!(model.max_input_tokens().get(), 8);
    assert_eq!(model.price_micro_usd_per_million_tokens(), Some(20_000));
}

#[test]
fn model_rejects_identifiers_and_revisions_it_cannot_name() {
    // Arrange / Act / Assert
    for id in [
        "small",
        "/small",
        "local/",
        " /small",
        "local/ ",
        "local/a b",
    ] {
        assert!(matches!(
            EmbeddingModel::new(id, "1", nonzero(4), nonzero(8)),
            Err(EmbeddingError::InvalidModelId)
        ));
    }
    assert!(matches!(
        EmbeddingModel::new("local/small", "  ", nonzero(4), nonzero(8)),
        Err(EmbeddingError::InvalidRevision)
    ));
}

#[test]
fn stable_identifiers_of_different_models_differ() {
    // Arrange
    let revision = |id: &str, revision: &str| {
        EmbeddingModel::new(id, revision, nonzero(4), nonzero(8)).map(|model| model.stable_id())
    };

    // Act / Assert
    assert!(revision("local/model@v1", "v2").is_err());
    assert_eq!(
        revision("local/model", "v1@v2").expect("valid model"),
        "local/model@v1@v2"
    );
}

#[test]
fn cost_rounds_up_and_needs_a_price() {
    // Arrange
    let priced = model("local/small").with_price_micro_usd_per_million_tokens(Some(20_000));

    // Act / Assert
    assert_eq!(model("local/small").cost_micro_usd(1_000), None);
    assert_eq!(priced.cost_micro_usd(0), Some(0));
    assert_eq!(priced.cost_micro_usd(1), Some(1));
    assert_eq!(priced.cost_micro_usd(1_000_000), Some(20_000));
    assert_eq!(
        priced
            .with_price_micro_usd_per_million_tokens(Some(u64::MAX))
            .cost_micro_usd(u64::MAX),
        Some(u64::MAX)
    );
}

#[test]
fn request_debug_hides_its_texts() {
    // Arrange
    let request = EmbeddingRequest::new("local/small", [SECRET_TEXT, "second"]);

    // Act
    let debug = format!("{request:?}");

    // Assert
    assert_eq!(request.model(), "local/small");
    assert_eq!(request.texts(), [SECRET_TEXT, "second"]);
    assert!(debug.contains("local/small"));
    assert!(debug.contains("texts: 2"));
    assert!(!debug.contains("private"));
}

#[tokio::test]
async fn router_returns_one_vector_per_text_in_order_with_usage_and_cost() {
    // Arrange
    let provider = Arc::new(FakeEmbeddingProvider::new(
        model("local/small").with_price_micro_usd_per_million_tokens(Some(500_000)),
    ));
    let router = router(vec![provider.clone()]);
    let request = EmbeddingRequest::new("local/small", ["one two", "three", "one two"]);

    // Act
    let response = router.embed(&request).await.expect("embeds");

    // Assert
    assert_eq!(response.vectors().len(), 3);
    assert_eq!(response.vectors()[0], response.vectors()[2]);
    assert_ne!(response.vectors()[0], response.vectors()[1]);
    assert_eq!(response.model().stable_id(), "local/small@2");
    assert_eq!(
        format!("{response:?}"),
        r#"EmbeddingResponse { model: "local/small@2", usage: EmbeddingUsage { cost_micro_usd: Some(3), input_tokens: 5 }, vectors: 3 }"#
    );
    assert_eq!(response.usage().input_tokens(), 5);
    assert_eq!(response.usage().cost_micro_usd(), Some(3));
    assert_eq!(provider.calls(), 1);
    assert_eq!(response.into_vectors().len(), 3);
}

#[tokio::test]
async fn router_reports_no_cost_for_an_unpriced_model() {
    // Arrange
    let router = router(vec![fake("local/small")]);

    // Act
    let response = router
        .embed(&EmbeddingRequest::new("local/small", ["one"]))
        .await
        .expect("embeds");

    // Assert
    assert_eq!(response.usage().input_tokens(), 1);
    assert_eq!(response.usage().cost_micro_usd(), None);
}

#[tokio::test]
async fn router_rejects_requests_it_cannot_route() {
    // Arrange
    let router = router(vec![fake("local/small")]);

    // Act / Assert
    assert!(matches!(
        router.embed(&EmbeddingRequest::new("small", ["one"])).await,
        Err(EmbeddingError::InvalidModelId)
    ));
    assert!(matches!(
        router
            .embed(&EmbeddingRequest::new("other/small", ["one"]))
            .await,
        Err(EmbeddingError::NoProvider)
    ));
    assert!(matches!(
        router
            .embed(&EmbeddingRequest::new("local/small", Vec::<String>::new()))
            .await,
        Err(EmbeddingError::EmptyBatch)
    ));
}

#[tokio::test]
async fn router_serves_each_model_and_keeps_the_first_of_duplicates() {
    // Arrange
    let first = fake("local/small");
    let duplicate = fake("local/small");
    let router = router(vec![first.clone(), fake("local/large"), duplicate.clone()]);

    // Act
    router
        .embed(&EmbeddingRequest::new("local/small", ["one"]))
        .await
        .expect("embeds");

    // Assert
    assert_eq!(first.calls(), 1);
    assert_eq!(duplicate.calls(), 0);
    assert_eq!(
        router.model("local/large").map(EmbeddingModel::name),
        Some("large")
    );
    assert!(router.model("local/other").is_none());
    assert_eq!(
        format!("{router:?}"),
        r#"EmbeddingRouter { models: ["local/large", "local/small"] }"#
    );
}

#[tokio::test]
async fn router_rejects_vectors_that_do_not_match_the_request_or_model() {
    // Arrange
    let good = vec![0.5_f32; 4];
    let cases = [
        vec![good.clone()],
        vec![good.clone(), vec![0.5; 3]],
        vec![good.clone(), vec![f32::NAN, 0.0, 0.0, 0.0]],
        vec![good.clone(), vec![f32::INFINITY, 0.0, 0.0, 0.0]],
    ];

    for vectors in cases {
        let router = router(vec![Arc::new(Canned {
            model: model("local/small"),
            vectors,
        })]);

        // Act
        let result = router
            .embed(&EmbeddingRequest::new("local/small", ["one", "two"]))
            .await;

        // Assert
        assert!(matches!(result, Err(EmbeddingError::InvalidResponse)));
    }
}

#[tokio::test]
async fn provider_failures_and_limits_pass_through_without_text() {
    // Arrange
    let provider =
        Arc::new(FakeEmbeddingProvider::new(model("local/small")).with_failure(Some(429)));
    let router = router(vec![provider]);
    let request = EmbeddingRequest::new("local/small", [SECRET_TEXT]);
    let long = EmbeddingRequest::new("local/small", ["short", "a b c d e f g h i"]);

    // Act
    let failed = router.embed(&request).await.expect_err("scripted failure");
    let too_long = router.embed(&long).await.expect_err("over the limit");

    // Assert
    assert_eq!(failed.http_status(), Some(429));
    assert!(matches!(
        too_long,
        EmbeddingError::InputTooLong {
            index: 1,
            max_input_tokens: 8
        }
    ));
    assert_eq!(too_long.http_status(), None);
    for error in [failed, too_long] {
        let shown = format!("{error} {error:?}");
        assert!(!shown.contains("private"));
        assert!(!shown.contains("short"));
    }
}
