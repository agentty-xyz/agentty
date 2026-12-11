//! Provider-neutral text embeddings: models named `provider/model`, requests
//! answered with one vector per text, and the router that serves them.

use std::collections::HashMap;
use std::fmt;
use std::num::NonZeroU32;
use std::sync::Arc;

use async_trait::async_trait;

/// Failure to describe an embedding model or to embed texts.
///
/// No variant carries input text or credentials, so an error is safe to log.
/// Implementations of [`EmbeddingProvider`] keep that promise by reporting a
/// failure as [`Self::Provider`], never by echoing what the provider said.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum EmbeddingError {
    /// The model identifier is not `provider/model`.
    #[error("embedding model identifier must be provider/model")]
    InvalidModelId,
    /// The model revision is empty.
    #[error("embedding model revision must not be empty")]
    InvalidRevision,
    /// No provider serves the requested model.
    #[error("no embedding provider serves the requested model")]
    NoProvider,
    /// The request carries no texts.
    #[error("an embedding request needs at least one text")]
    EmptyBatch,
    /// A text is longer than the model accepts.
    #[error("text {index} exceeds the model's {max_input_tokens} input tokens")]
    #[non_exhaustive]
    InputTooLong {
        /// Position of the text in the request.
        index: usize,
        /// The model's input limit, in tokens.
        max_input_tokens: u32,
    },
    /// The provider returned vectors that do not match the request: a wrong
    /// count, a wrong dimension, or a value that is not finite.
    #[error("embedding provider returned vectors that do not match the request")]
    InvalidResponse,
    /// The provider failed to embed the texts.
    #[error("embedding provider request failed")]
    #[non_exhaustive]
    Provider {
        /// The provider's HTTP status, when the failure came with one.
        status: Option<u16>,
    },
}

impl EmbeddingError {
    /// Returns the error for the text at `index` holding more than
    /// `max_input_tokens` tokens.
    pub fn input_too_long(index: usize, max_input_tokens: u32) -> Self {
        Self::InputTooLong {
            index,
            max_input_tokens,
        }
    }

    /// Returns the error for a provider that failed with the HTTP `status`
    /// it answered with, if any.
    pub fn provider(status: Option<u16>) -> Self {
        Self::Provider { status }
    }

    /// Returns the provider's HTTP status when a provider answered the
    /// request with one.
    pub fn http_status(&self) -> Option<u16> {
        match self {
            Self::Provider { status } => *status,
            _ => None,
        }
    }
}

/// An embedding model: how a host names it, the shape of its vectors, its
/// input limit, and its price.
///
/// The [`Self::stable_id`] names the vector space. A host stores it beside
/// every vector and compares vectors only under the same value, so a model
/// whose output changes gets a new revision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EmbeddingModel {
    dimensions: NonZeroU32,
    id: String,
    max_input_tokens: NonZeroU32,
    /// Length of the provider part of `id`, up to its first `/`.
    provider_len: usize,
    price_micro_usd_per_million_tokens: Option<u64>,
    revision: String,
}

impl EmbeddingModel {
    /// Creates an unpriced model named `id`, a `provider/model` identifier
    /// without whitespace or `@` whose model part may contain `/`, at
    /// `revision`, producing vectors of `dimensions` values and accepting at
    /// most `max_input_tokens` tokens per text.
    ///
    /// # Errors
    /// Returns [`EmbeddingError::InvalidModelId`] when `id` is not
    /// `provider/model`, and [`EmbeddingError::InvalidRevision`] when
    /// `revision` is empty.
    pub fn new(
        id: impl Into<String>,
        revision: impl Into<String>,
        dimensions: NonZeroU32,
        max_input_tokens: NonZeroU32,
    ) -> Result<Self, EmbeddingError> {
        let id = id.into();
        let revision = revision.into();
        let provider_len = split_model_id(&id)
            .map(|(provider, _)| provider.len())
            .ok_or(EmbeddingError::InvalidModelId)?;
        if revision.trim().is_empty() {
            return Err(EmbeddingError::InvalidRevision);
        }

        Ok(Self {
            dimensions,
            id,
            max_input_tokens,
            price_micro_usd_per_million_tokens: None,
            provider_len,
            revision,
        })
    }

    /// Returns this model priced at `price` micro-USD per million input
    /// tokens, or unpriced for `None`.
    #[must_use]
    pub fn with_price_micro_usd_per_million_tokens(mut self, price: Option<u64>) -> Self {
        self.price_micro_usd_per_million_tokens = price;

        self
    }

    /// Returns the number of values in each vector the model produces.
    pub fn dimensions(&self) -> NonZeroU32 {
        self.dimensions
    }

    /// Returns the `provider/model` identifier requests name.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Returns the most tokens one text may hold.
    pub fn max_input_tokens(&self) -> NonZeroU32 {
        self.max_input_tokens
    }

    /// Returns the model part of [`Self::id`].
    pub fn name(&self) -> &str {
        &self.id[self.provider_len + 1..]
    }

    /// Returns the price in micro-USD per million input tokens, if the model
    /// is priced.
    pub fn price_micro_usd_per_million_tokens(&self) -> Option<u64> {
        self.price_micro_usd_per_million_tokens
    }

    /// Returns the provider part of [`Self::id`].
    pub fn provider(&self) -> &str {
        &self.id[..self.provider_len]
    }

    /// Returns the revision of the model's output.
    pub fn revision(&self) -> &str {
        &self.revision
    }

    /// Returns the identifier of the model's vector space, `id@revision`,
    /// which a host stores beside each vector.
    pub fn stable_id(&self) -> String {
        format!("{}@{}", self.id, self.revision)
    }

    /// Returns the cost of `input_tokens` in micro-USD, rounded up and
    /// saturating at `u64::MAX`, or `None` when the model is unpriced.
    pub fn cost_micro_usd(&self, input_tokens: u64) -> Option<u64> {
        let price = self.price_micro_usd_per_million_tokens?;
        let cost = (u128::from(input_tokens) * u128::from(price)).div_ceil(1_000_000);

        Some(u64::try_from(cost).unwrap_or(u64::MAX))
    }
}

/// Texts to embed with one model.
///
/// `Debug` shows the model and the number of texts, never the texts.
#[derive(Clone, Eq, PartialEq)]
pub struct EmbeddingRequest {
    model: String,
    texts: Vec<String>,
}

impl EmbeddingRequest {
    /// Creates a request to embed `texts` with the `provider/model` named
    /// `model`.
    pub fn new<Text: Into<String>>(
        model: impl Into<String>,
        texts: impl IntoIterator<Item = Text>,
    ) -> Self {
        Self {
            model: model.into(),
            texts: texts.into_iter().map(Into::into).collect(),
        }
    }

    /// Returns the `provider/model` identifier of the requested model.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Returns the texts to embed, in order.
    pub fn texts(&self) -> &[String] {
        &self.texts
    }
}

impl fmt::Debug for EmbeddingRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EmbeddingRequest")
            .field("model", &self.model)
            .field("texts", &self.texts.len())
            .finish()
    }
}

/// What an [`EmbeddingProvider`] returns for a batch of texts: one vector per
/// text, in order, and the input tokens the provider counted.
///
/// `Debug` shows counts, not values.
#[derive(Clone, PartialEq)]
pub struct ProviderEmbeddings {
    input_tokens: u64,
    vectors: Vec<Vec<f32>>,
}

impl ProviderEmbeddings {
    /// Creates the answer holding `vectors` for texts that used
    /// `input_tokens` input tokens.
    pub fn new(vectors: Vec<Vec<f32>>, input_tokens: u64) -> Self {
        Self {
            input_tokens,
            vectors,
        }
    }

    /// Returns the input tokens the provider counted.
    pub fn input_tokens(&self) -> u64 {
        self.input_tokens
    }

    /// Returns one vector per text, in order.
    pub fn vectors(&self) -> &[Vec<f32>] {
        &self.vectors
    }
}

impl fmt::Debug for ProviderEmbeddings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProviderEmbeddings")
            .field("input_tokens", &self.input_tokens)
            .field("vectors", &self.vectors.len())
            .finish()
    }
}

/// Input tokens an embedding request used and, for a priced model, what they
/// cost.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EmbeddingUsage {
    cost_micro_usd: Option<u64>,
    input_tokens: u64,
}

impl EmbeddingUsage {
    /// Returns the cost in micro-USD, rounded up, or `None` when the model
    /// is unpriced.
    pub fn cost_micro_usd(&self) -> Option<u64> {
        self.cost_micro_usd
    }

    /// Returns the input tokens the provider counted.
    pub fn input_tokens(&self) -> u64 {
        self.input_tokens
    }
}

/// The answer to an [`EmbeddingRequest`]: the model that produced it, one
/// vector per requested text in request order, and the usage.
///
/// Every vector has [`EmbeddingModel::dimensions`] finite values. `Debug`
/// shows counts, not values.
#[derive(Clone, PartialEq)]
pub struct EmbeddingResponse {
    model: EmbeddingModel,
    usage: EmbeddingUsage,
    vectors: Vec<Vec<f32>>,
}

impl EmbeddingResponse {
    /// Returns the model that produced the vectors, whose
    /// [`EmbeddingModel::stable_id`] a host stores beside each.
    pub fn model(&self) -> &EmbeddingModel {
        &self.model
    }

    /// Returns the answer's vectors, taking it apart.
    pub fn into_vectors(self) -> Vec<Vec<f32>> {
        self.vectors
    }

    /// Returns the input-token usage and its cost.
    pub fn usage(&self) -> EmbeddingUsage {
        self.usage
    }

    /// Returns one vector per requested text, in request order.
    pub fn vectors(&self) -> &[Vec<f32>] {
        &self.vectors
    }
}

impl fmt::Debug for EmbeddingResponse {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EmbeddingResponse")
            .field("model", &self.model.stable_id())
            .field("usage", &self.usage)
            .field("vectors", &self.vectors.len())
            .finish()
    }
}

/// A source of embeddings for one model, such as a remote endpoint or a model
/// running in process.
///
/// An implementation never puts input text or credentials in an error or in
/// its `Debug` output; a failure is [`EmbeddingError::Provider`].
#[async_trait]
pub trait EmbeddingProvider: Send + Sync {
    /// Returns the model this provider serves.
    fn model(&self) -> &EmbeddingModel;

    /// Embeds `texts`, returning one vector per text in order and the input
    /// tokens used. The router checks the vectors against the model.
    ///
    /// The router passes a request's whole batch through, so a provider
    /// whose endpoint caps a call splits the batch itself, and one that
    /// computes on the CPU does so off the async runtime, such as with
    /// `tokio::task::spawn_blocking`.
    ///
    /// # Errors
    /// Returns [`EmbeddingError::InputTooLong`] for a text over the model's
    /// limit, and [`EmbeddingError::Provider`] when the provider fails.
    async fn embed(&self, texts: &[String]) -> Result<ProviderEmbeddings, EmbeddingError>;
}

/// Routes [`EmbeddingRequest`]s to host-supplied [`EmbeddingProvider`]s by
/// their `provider/model` identifier.
///
/// Like the chat [`Router`](crate::Router), it never retries a request on
/// another provider.
pub struct EmbeddingRouter {
    providers: HashMap<String, Arc<dyn EmbeddingProvider>>,
}

impl EmbeddingRouter {
    /// Creates a router serving each provider's model. Of providers serving
    /// the same [`EmbeddingModel::id`], the first one stays.
    pub fn new(providers: impl IntoIterator<Item = Arc<dyn EmbeddingProvider>>) -> Self {
        let mut routed = HashMap::new();
        for provider in providers {
            routed
                .entry(provider.model().id().to_string())
                .or_insert(provider);
        }

        Self { providers: routed }
    }

    /// Returns the model served as `id`, to read its dimensions, limit, and
    /// price before embedding anything.
    pub fn model(&self, id: &str) -> Option<&EmbeddingModel> {
        self.providers.get(id).map(|provider| provider.model())
    }

    /// Embeds the request's texts with the provider serving its model.
    ///
    /// # Errors
    /// Returns [`EmbeddingError::InvalidModelId`] for a model that is not
    /// `provider/model`, [`EmbeddingError::NoProvider`] when no provider
    /// serves it, [`EmbeddingError::EmptyBatch`] for a request without texts,
    /// the provider's own failure, and [`EmbeddingError::InvalidResponse`]
    /// when its vectors do not match the request and the model.
    pub async fn embed(
        &self,
        request: &EmbeddingRequest,
    ) -> Result<EmbeddingResponse, EmbeddingError> {
        let provider = self.providers.get(request.model()).ok_or_else(|| {
            match split_model_id(request.model()) {
                Some(_) => EmbeddingError::NoProvider,
                None => EmbeddingError::InvalidModelId,
            }
        })?;
        if request.texts().is_empty() {
            return Err(EmbeddingError::EmptyBatch);
        }
        let model = provider.model();
        let answer = provider.embed(request.texts()).await?;
        let dimensions = usize::try_from(model.dimensions().get()).unwrap_or(usize::MAX);
        let matches = answer.vectors.len() == request.texts().len()
            && answer.vectors.iter().all(|vector| {
                vector.len() == dimensions && vector.iter().all(|value| value.is_finite())
            });
        if !matches {
            return Err(EmbeddingError::InvalidResponse);
        }

        Ok(EmbeddingResponse {
            model: model.clone(),
            usage: EmbeddingUsage {
                cost_micro_usd: model.cost_micro_usd(answer.input_tokens),
                input_tokens: answer.input_tokens,
            },
            vectors: answer.vectors,
        })
    }
}

impl fmt::Debug for EmbeddingRouter {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut models: Vec<&str> = self.providers.keys().map(String::as_str).collect();
        models.sort_unstable();

        formatter
            .debug_struct("EmbeddingRouter")
            .field("models", &models)
            .finish()
    }
}

/// Splits `provider/model` at its first `/`, requiring both parts, no
/// whitespace, so identifiers match exactly, and no `@`, so that the first `@`
/// of a stable identifier ends the model identifier.
fn split_model_id(id: &str) -> Option<(&str, &str)> {
    id.split_once('/').filter(|(provider, name)| {
        !provider.is_empty()
            && !name.is_empty()
            && !id.contains(|character: char| character.is_whitespace() || character == '@')
    })
}

#[cfg(test)]
#[path = "embedding_test.rs"]
mod tests;
