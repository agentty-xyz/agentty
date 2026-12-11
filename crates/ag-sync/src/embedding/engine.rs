//! The model and its one permit, shared by the background worker and the
//! searches that embed a query, so the model never runs two texts at once.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Semaphore;

use crate::embedding::{EmbedError, Embedder};

/// The most numbers a stored vector holds.
const MAX_DIMENSIONS: usize = 16_000;

/// Why a text got no vector.
#[derive(Debug, Eq, PartialEq)]
pub enum Missed {
    /// The model failed or made a vector a store refuses.
    Failed,
    /// The model did not answer within the time limit.
    TimedOut,
}

/// A loaded model with the permit that serializes its use.
pub struct Engine {
    embedder: Arc<dyn Embedder>,
    /// One embedding at a time, however many callers the model gets. An
    /// embedding past its time limit keeps it until the model returns. The
    /// semaphore grants it in the order it was asked for, and the worker asks
    /// again for each task, so a query that queues behind a running task gets
    /// the model before the worker's next one, and the worker, after queries
    /// already queued, before later ones.
    permit: Arc<Semaphore>,
}

impl Engine {
    /// Returns an engine over `embedder`.
    pub fn new(embedder: Arc<dyn Embedder>) -> Self {
        Self {
            embedder,
            permit: Arc::new(Semaphore::new(1)),
        }
    }

    /// Returns the model's stable identifier.
    pub fn model(&self) -> &str {
        self.embedder.model()
    }

    /// Embeds `text` in a task of its own that holds the permit, which is
    /// never closed, until the model returns. A model that panics, or makes a
    /// vector a store refuses (empty, longer than 16,000, or holding a value
    /// that is not finite), counts as one that failed, and one that does not
    /// answer within `time_limit`, waiting for the permit included, as one
    /// that timed out. The caller stops waiting for such a model but cannot
    /// stop it: it runs on, and the next text waits for it to finish. A text
    /// that times out while it waits for the permit is never embedded.
    ///
    /// # Errors
    ///
    /// Returns [`Missed`] when the model failed or made a vector that cannot be
    /// stored, or did not answer in time.
    pub async fn embed(&self, text: String, time_limit: Duration) -> Result<Vec<f32>, Missed> {
        let embedder = Arc::clone(&self.embedder);
        let permit = Arc::clone(&self.permit);
        let embedding = async move {
            let held = permit.acquire_owned().await.ok();
            tokio::spawn(async move {
                let vector = embedder.embed(&text).await;
                drop(held);
                vector
            })
            .await
            .unwrap_or(Err(EmbedError))
        };
        let vector = tokio::time::timeout(time_limit, embedding)
            .await
            .map_err(|_| Missed::TimedOut)?
            .map_err(|EmbedError| Missed::Failed)?;
        let storable = !vector.is_empty()
            && vector.len() <= MAX_DIMENSIONS
            && vector.iter().all(|value| value.is_finite());

        if storable {
            Ok(vector)
        } else {
            Err(Missed::Failed)
        }
    }
}

#[cfg(test)]
#[path = "engine_test.rs"]
mod tests;
