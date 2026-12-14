//! Where a search gets the vector of its query.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;

use super::{Queries, Unavailable};
use crate::embedding::engine::Engine;
use crate::embedding::{EmbedError, Embedder, FakeEmbedder};

/// A model that fails on every text.
struct FailingModel;

#[async_trait]
impl Embedder for FailingModel {
    fn model(&self) -> &'static str {
        "failing@1"
    }

    async fn embed(&self, _text: &str) -> Result<Vec<f32>, EmbedError> {
        Err(EmbedError)
    }
}

/// A model that waits, once released, to answer a text.
struct SlowModel {
    release: Arc<AtomicBool>,
}

#[async_trait]
impl Embedder for SlowModel {
    fn model(&self) -> &'static str {
        "slow@1"
    }

    async fn embed(&self, _text: &str) -> Result<Vec<f32>, EmbedError> {
        while !self.release.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        Ok(vec![1.0])
    }
}

const LIMIT: Duration = Duration::from_millis(100);

/// A model that takes 600 ms for each text.
struct PacedModel;

#[async_trait]
impl Embedder for PacedModel {
    fn model(&self) -> &'static str {
        "paced@1"
    }

    async fn embed(&self, _text: &str) -> Result<Vec<f32>, EmbedError> {
        tokio::time::sleep(Duration::from_millis(600)).await;

        Ok(vec![1.0])
    }
}

#[tokio::test]
async fn a_source_that_waits_for_a_model_says_it_is_loading_then_embeds() {
    // Arrange
    let queries = Queries::loading(Duration::from_secs(10));

    // Act
    let before = queries.embed("rate limit").await;
    queries.ready(Arc::new(Engine::new(Arc::new(FakeEmbedder))));
    let after = queries.embed("rate limit").await;

    // Assert
    assert_eq!(before.err(), Some(Unavailable::Loading));
    let semantic = after.ok();
    assert_eq!(
        semantic.as_ref().map(|semantic| semantic.model.as_str()),
        Some(FakeEmbedder::MODEL)
    );
    assert_eq!(
        semantic.map(|semantic| semantic.vector),
        FakeEmbedder.embed("rate limit").await.ok()
    );
}

#[tokio::test]
async fn a_source_without_a_model_is_off_and_stays_off_when_one_arrives_late() {
    // Arrange
    let off = Queries::off(LIMIT);
    let gave_up = Queries::loading(LIMIT);
    gave_up.give_up();

    // Act
    off.ready(Arc::new(Engine::new(Arc::new(FakeEmbedder))));
    let refused = off.embed("rate limit").await;
    let given_up = gave_up.embed("rate limit").await;

    // Assert
    assert_eq!(refused.err(), Some(Unavailable::Off));
    assert_eq!(given_up.err(), Some(Unavailable::Off));
}

#[test]
fn a_source_names_its_model_once_loaded_without_embedding() {
    // Arrange
    let off = Queries::off(LIMIT);
    let queries = Queries::loading(LIMIT);

    // Act
    let loading = queries.model();
    queries.ready(Arc::new(Engine::new(Arc::new(FailingModel))));
    let loaded = queries.model();

    // Assert
    assert_eq!(off.model(), Err(Unavailable::Off));
    assert_eq!(loading, Err(Unavailable::Loading));
    assert_eq!(loaded.as_deref(), Ok("failing@1"));
}

#[tokio::test]
async fn a_model_that_fails_or_is_busy_is_no_reason_to_refuse_a_search() {
    // Arrange
    let failing = Queries::loading(Duration::from_secs(10));
    failing.ready(Arc::new(Engine::new(Arc::new(FailingModel))));
    let release = Arc::new(AtomicBool::new(false));
    let slow = Arc::new(Engine::new(Arc::new(SlowModel {
        release: Arc::clone(&release),
    })));
    let slowed = Queries::loading(LIMIT);
    slowed.ready(Arc::clone(&slow));
    let patient = Queries::loading(Duration::from_secs(10));
    patient.ready(slow);

    // Act
    let failed = failing.embed("rate limit").await;
    let timed_out = slowed.embed("rate limit").await;
    let still_busy = slowed.embed("rate limit").await;
    release.store(true, Ordering::SeqCst);
    let answered = patient.embed("rate limit").await;

    // Assert
    assert_eq!(failed.err(), Some(Unavailable::Failed));
    assert_eq!(timed_out.err(), Some(Unavailable::TimedOut));
    assert_eq!(still_busy.err(), Some(Unavailable::TimedOut));
    assert_eq!(
        answered.ok().map(|semantic| semantic.vector),
        Some(vec![1.0])
    );
}

#[tokio::test]
async fn several_texts_share_one_time_limit_and_each_answers_or_says_why_not() {
    // Arrange
    let texts: Vec<String> = ["one", "two"].map(str::to_owned).to_vec();
    let patient = Queries::loading(Duration::from_secs(10));
    patient.ready(Arc::new(Engine::new(Arc::new(FakeEmbedder))));
    let failing = Queries::loading(Duration::from_secs(10));
    failing.ready(Arc::new(Engine::new(Arc::new(FailingModel))));
    let off = Queries::off(LIMIT);
    let release = Arc::new(AtomicBool::new(false));
    let slowed = Queries::loading(LIMIT);
    slowed.ready(Arc::new(Engine::new(Arc::new(SlowModel { release }))));

    // Act
    let answered = patient.embed_all(&texts).await;
    let failed = failing.embed_all(&texts).await;
    let switched_off = off.embed_all(&texts).await;
    let timed_out = slowed.embed_all(&texts).await;
    let paced = Queries::loading(Duration::from_millis(1_000));
    paced.ready(Arc::new(Engine::new(Arc::new(PacedModel))));
    let shared = paced.embed_all(&texts).await;
    let none = patient.embed_all(&[]).await;

    // Assert
    let vectors: Vec<Option<Vec<f32>>> = answered
        .into_iter()
        .map(|answer| answer.ok().map(|semantic| semantic.vector))
        .collect();
    assert_eq!(
        vectors,
        [
            FakeEmbedder.embed("one").await.ok(),
            FakeEmbedder.embed("two").await.ok()
        ]
    );
    assert_eq!(
        failed.into_iter().map(Result::err).collect::<Vec<_>>(),
        [Some(Unavailable::Failed), Some(Unavailable::Failed)]
    );
    assert_eq!(
        switched_off
            .into_iter()
            .map(Result::err)
            .collect::<Vec<_>>(),
        [Some(Unavailable::Off), Some(Unavailable::Off)]
    );
    assert_eq!(
        timed_out.into_iter().map(Result::err).collect::<Vec<_>>(),
        [Some(Unavailable::TimedOut), Some(Unavailable::TimedOut)]
    );
    assert_eq!(
        shared.into_iter().map(Result::err).collect::<Vec<_>>(),
        [None, Some(Unavailable::TimedOut)],
        "the second text had its own limit"
    );
    assert_eq!(none.len(), 0);
}

#[test]
fn each_reason_completes_the_sentence_about_the_embedding_model() {
    // Arrange
    let reasons = [
        Unavailable::Off,
        Unavailable::Loading,
        Unavailable::TimedOut,
        Unavailable::Failed,
    ];

    // Act
    let sentences = reasons.map(|reason| format!("the embedding model {}", reason.reason()));

    // Assert
    assert_eq!(
        sentences,
        [
            "the embedding model is off",
            "the embedding model is still loading",
            "the embedding model did not answer in time",
            "the embedding model failed on the query",
        ]
    );
}
