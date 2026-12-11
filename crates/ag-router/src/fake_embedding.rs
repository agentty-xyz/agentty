//! Deterministic embedding provider for host tests, behind the `test-utils`
//! feature.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::{Mutex, PoisonError};

use async_trait::async_trait;
use sha2::{Digest, Sha256};

use crate::embedding::{EmbeddingError, EmbeddingModel, EmbeddingProvider, ProviderEmbeddings};

/// An [`EmbeddingProvider`] that answers without network access, for a host's
/// tests.
///
/// The vector of a text is derived from the text alone: the same text gives
/// the same unit-length vector on every call, instance, and platform, and
/// different texts give different ones, unless the model has only a few
/// dimensions. A text holds as many tokens as it has
/// whitespace-separated words. Script the answers with
/// [`Self::with_vector`] and [`Self::with_failure`].
///
/// `Debug` shows the model and the number of calls, never the texts it
/// received.
///
/// Available with the `test-utils` feature, which a host enables in its
/// development dependencies.
pub struct FakeEmbeddingProvider {
    model: EmbeddingModel,
    state: Mutex<State>,
}

impl FakeEmbeddingProvider {
    /// Creates a fake serving `model`.
    pub fn new(model: EmbeddingModel) -> Self {
        Self {
            model,
            state: Mutex::new(State::default()),
        }
    }

    /// Returns this fake answering `text` with `vector` instead of the
    /// derived one. The router rejects the answer when `vector` does not fit
    /// the model, which tests a host against a misbehaving provider.
    #[must_use]
    pub fn with_vector(self, text: impl Into<String>, vector: Vec<f32>) -> Self {
        self.lock().overrides.insert(text.into(), vector);

        self
    }

    /// Returns this fake failing one more call with
    /// [`EmbeddingError::Provider`] carrying `status`. Failures are used up
    /// in the order scripted, one per call, before calls succeed again.
    #[must_use]
    pub fn with_failure(self, status: Option<u16>) -> Self {
        self.lock().failures.push_back(status);

        self
    }

    /// Returns how many times the fake was asked to embed texts, failed
    /// calls included.
    pub fn calls(&self) -> usize {
        self.lock().received.len()
    }

    /// Returns the texts of each call, in call order.
    pub fn received(&self) -> Vec<Vec<String>> {
        self.lock().received.clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Derives the unit-length vector of `text` from its SHA-256 digests, two
    /// bytes per value.
    fn derive(&self, text: &str) -> Vec<f32> {
        let dimensions = usize::try_from(self.model.dimensions().get()).unwrap_or(usize::MAX);
        let mut values = Vec::with_capacity(dimensions);
        let mut block = 0_u32;
        while values.len() < dimensions {
            let mut hasher = Sha256::new();
            hasher.update(block.to_le_bytes());
            hasher.update(text.as_bytes());
            let digest = hasher.finalize();
            for pair in digest.as_slice().as_chunks::<2>().0 {
                if values.len() == dimensions {
                    break;
                }
                let raw = f32::from(u16::from_le_bytes(*pair));
                values.push(raw / f32::from(u16::MAX) * 2.0 - 1.0);
            }
            block += 1;
        }
        let norm = values.iter().map(|value| value * value).sum::<f32>().sqrt();
        // No value is zero, because no 16-bit integer maps to the middle of
        // the range, so the norm is positive.
        for value in &mut values {
            *value /= norm;
        }

        values
    }
}

/// What the fake was scripted with and what it has received.
#[derive(Default)]
struct State {
    failures: VecDeque<Option<u16>>,
    overrides: HashMap<String, Vec<f32>>,
    received: Vec<Vec<String>>,
}

#[async_trait]
impl EmbeddingProvider for FakeEmbeddingProvider {
    fn model(&self) -> &EmbeddingModel {
        &self.model
    }

    async fn embed(&self, texts: &[String]) -> Result<ProviderEmbeddings, EmbeddingError> {
        let overrides = {
            let mut state = self.lock();
            state.received.push(texts.to_vec());
            if let Some(status) = state.failures.pop_front() {
                return Err(EmbeddingError::provider(status));
            }

            state.overrides.clone()
        };
        let limit = u64::from(self.model.max_input_tokens().get());
        let mut input_tokens = 0_u64;
        for (index, text) in texts.iter().enumerate() {
            let tokens = u64::try_from(text.split_whitespace().count()).unwrap_or(u64::MAX);
            if tokens > limit {
                return Err(EmbeddingError::input_too_long(
                    index,
                    self.model.max_input_tokens().get(),
                ));
            }
            input_tokens += tokens;
        }
        let vectors = texts
            .iter()
            .map(|text| {
                overrides
                    .get(text)
                    .cloned()
                    .unwrap_or_else(|| self.derive(text))
            })
            .collect();

        Ok(ProviderEmbeddings::new(vectors, input_tokens))
    }
}

impl fmt::Debug for FakeEmbeddingProvider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FakeEmbeddingProvider")
            .field("model", &self.model.stable_id())
            .field("calls", &self.calls())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
#[path = "fake_embedding_test.rs"]
mod tests;
