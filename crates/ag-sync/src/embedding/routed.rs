//! The adapter from `ag-router`'s embedding providers to the [`Embedder`]
//! port: a model that is local or remote embeds a text as a request of one
//! through an `EmbeddingRouter`, which checks the answer against the model.

use std::sync::Arc;

use ag_router::{EmbeddingProvider, EmbeddingRequest, EmbeddingRouter};
use async_trait::async_trait;

use crate::embedding::{EmbedError, Embedder};

/// A provider behind a router, with the identifier its vectors are stored
/// under.
pub struct Routed {
    /// The `provider/model` a request names.
    request_model: String,
    router: EmbeddingRouter,
    stored: String,
}

impl Routed {
    /// Returns an embedder over `provider` whose vectors are stored under
    /// `stored`.
    pub fn new(provider: Arc<dyn EmbeddingProvider>, stored: String) -> Self {
        let request_model = provider.model().id().to_owned();

        Self {
            request_model,
            router: EmbeddingRouter::new([provider]),
            stored,
        }
    }
}

#[async_trait]
impl Embedder for Routed {
    fn model(&self) -> &str {
        &self.stored
    }

    /// Embeds `text`. A vector of any length is scaled to unit length, as a
    /// remote server may not answer one, and a zero vector fails.
    async fn embed(&self, text: &str) -> Result<Vec<f32>, EmbedError> {
        let request = EmbeddingRequest::new(self.request_model.clone(), [text]);
        let response = self.router.embed(&request).await.map_err(|_| EmbedError)?;
        let vector = response
            .into_vectors()
            .into_iter()
            .next()
            .ok_or(EmbedError)?;
        let norm = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
        if norm == 0.0 || !norm.is_finite() {
            return Err(EmbedError);
        }

        Ok(vector.into_iter().map(|value| value / norm).collect())
    }
}

#[cfg(test)]
#[path = "routed_test.rs"]
mod tests;
