//! Embeddings from servers that implement the `OpenAI` `POST /embeddings`
//! API: `OpenAI` itself, and the many servers that copy it, such as Ollama,
//! vLLM, LM Studio, and llama.cpp.

use std::fmt;
use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::header::HeaderMap;
use serde::Deserialize;
use serde_json::json;

use crate::embedding::{EmbeddingError, EmbeddingModel, EmbeddingProvider, ProviderEmbeddings};
use crate::http::{
    HttpClientError, HttpTransport, ProviderRequest, RetryCount, SUCCESS_BODY_LIMIT_BYTES,
    TransportError, decode_success_body, is_context_overflow,
};
use crate::model::ModelError;
use crate::provider_spec::{Auth, ProviderSpec, WireProtocol};
use crate::retry::{RetryObserver, RetryPolicy};

/// Path of the embeddings endpoint under a base URL.
const ROUTE: &str = "embeddings";

/// Routing prefix of the `OpenAI` presets.
const OPENAI_ID: &str = "openai";

/// Routing prefix of servers that copy the `OpenAI` API.
const COMPATIBLE_ID: &str = "openai-compatible";

/// Bound for one embeddings request, which a server answers without
/// streaming.
const REQUEST_TIMEOUT: Duration = Duration::from_mins(2);

/// Most texts `OpenAI` accepts in one request.
const MAX_BATCH_INPUTS: usize = 2048;

/// Most bytes of text one request carries. `OpenAI` bounds a request by
/// 300,000 tokens, and a token is never shorter than a byte, so a request
/// within this many bytes stays within that bound without counting tokens.
const MAX_BATCH_BYTES: usize = 300_000;

/// Longest a number in a JSON vector is taken to be, in bytes, for sizing
/// the batches whose answer must fit the response limit.
const BYTES_PER_VALUE: usize = 24;

/// Most tokens `OpenAI` accepts in one text, whatever the model.
const OPENAI_MAX_INPUT_TOKENS: u32 = 8192;

/// Revision of the vectors the presets produce, which a host stores in the
/// stable identifier beside each of them.
const REVISION: &str = "1";

/// Why the `openai` preset refuses a model it does not list.
const UNKNOWN_OPENAI_MODEL: &str = "the `openai` preset serves only text-embedding-3-small, \
                                    text-embedding-3-large, and text-embedding-ada-002";

/// An `OpenAI` embedding model and what `OpenAI` documents of it.
struct KnownModel {
    /// Vector length when a request does not ask for fewer values.
    dimensions: u32,
    name: &'static str,
    /// Price in micro-USD per million input tokens.
    price_micro_usd_per_million_tokens: u64,
    /// Whether the `dimensions` request parameter shortens the vectors.
    shortens: bool,
}

/// The embedding models `OpenAI` lists: `text-embedding-3-small` at $0.02,
/// `text-embedding-3-large` at $0.13, and `text-embedding-ada-002` at $0.10
/// per million input tokens. Only the `text-embedding-3` models take
/// `dimensions`.
const OPENAI_MODELS: [KnownModel; 3] = [
    KnownModel {
        dimensions: 1536,
        name: "text-embedding-3-small",
        price_micro_usd_per_million_tokens: 20_000,
        shortens: true,
    },
    KnownModel {
        dimensions: 3072,
        name: "text-embedding-3-large",
        price_micro_usd_per_million_tokens: 130_000,
        shortens: true,
    },
    KnownModel {
        dimensions: 1536,
        name: "text-embedding-ada-002",
        price_micro_usd_per_million_tokens: 100_000,
        shortens: false,
    },
];

/// An [`EmbeddingProvider`] for a server that implements the `OpenAI`
/// `POST {base}/embeddings` API.
///
/// [`Self::openai`] serves `OpenAI`'s own models under `openai/{model}`,
/// named and priced; [`Self::compatible`] serves any model of any other
/// server under `openai-compatible/{model}`, unpriced unless
/// [`Self::with_price_micro_usd_per_million_tokens`] sets a price.
///
/// Requests go through the router's transport: they are retried under a
/// [`RetryPolicy`] ([`Self::with_retry`]), follow no redirect, and send the
/// key only to the configured host. A failure is an
/// [`EmbeddingError::Provider`] carrying at most the HTTP status; no error or
/// `Debug` output holds the key, the texts, or the server's reply.
///
/// A request's texts go out in as many calls as the limits need: at most
/// [`Self::with_max_batch_inputs`] texts, 300,000 bytes of text, and a
/// response small enough to read per call. The vectors come back in the
/// order of the texts, whatever order the server lists them in.
///
/// The provider returns each vector as the server sends it and never
/// normalizes it. `OpenAI` documents its embeddings as normalized to length
/// 1, so a dot product is their cosine similarity; another server may
/// return vectors of any length, and a host that needs unit vectors scales
/// them itself. The input tokens are the `usage.prompt_tokens` the server
/// reports, or zero for a server that reports none.
pub struct OpenAiEmbeddings {
    batch_inputs: usize,
    headers: HeaderMap,
    model: EmbeddingModel,
    observer: Option<Arc<dyn RetryObserver>>,
    send_dimensions: bool,
    /// Whether the preset shortened its vectors, which it must then ask for.
    shortened: bool,
    spec: ProviderSpec,
    transport: HttpTransport,
    /// The model name the server is asked for.
    upstream: String,
}

impl OpenAiEmbeddings {
    /// Creates a provider for the `OpenAI` embedding `model` at `base_url`,
    /// such as `https://api.openai.com/v1`, authenticated with `api_key`:
    /// `text-embedding-3-small`, `text-embedding-3-large`, or
    /// `text-embedding-ada-002`, routed as `openai/{model}`.
    ///
    /// `dimensions` asks `OpenAI` for shorter vectors, which only the
    /// `text-embedding-3` models give; `None`, or the model's own length,
    /// asks for none. A shortened model has a revision of its own, so its
    /// vectors never compare with those of another length.
    ///
    /// # Errors
    /// Returns [`ModelError::InvalidProviderConfig`] for a model `OpenAI`
    /// does not list, `dimensions` the model does not take or above its
    /// length, a base URL that is not an absolute `http` or `https` URL
    /// without credentials, a query, or a fragment, a blank key, or an HTTP
    /// client that cannot be built, such as without CA certificates. As
    /// [`checked_base_url`](crate::checked_base_url) decides, plain `http` is
    /// refused beyond loopback. No reason quotes the base URL or the key.
    pub fn openai(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: &str,
        dimensions: Option<NonZeroU32>,
    ) -> Result<Self, ModelError> {
        let known = OPENAI_MODELS
            .iter()
            .find(|known| known.name == model)
            .ok_or_else(|| invalid(UNKNOWN_OPENAI_MODEL))?;
        let (length, revision) = match dimensions.map(NonZeroU32::get) {
            Some(requested) if requested != known.dimensions => {
                if !known.shortens || requested > known.dimensions {
                    return Err(invalid(
                        "the requested dimensions are not available from the model",
                    ));
                }

                (requested, format!("{REVISION}-d{requested}"))
            }
            _ => (known.dimensions, REVISION.to_string()),
        };
        let spec = ProviderSpec::new(OPENAI_ID, WireProtocol::ChatCompletions, base_url)
            .with_auth(Auth::Bearer(api_key.into()));
        let model = embedding_model(
            format!("{OPENAI_ID}/{model}"),
            revision,
            nonzero(length),
            nonzero(OPENAI_MAX_INPUT_TOKENS),
        )?
        .with_price_micro_usd_per_million_tokens(Some(known.price_micro_usd_per_million_tokens));

        Self::build(spec, model, known.name, length != known.dimensions)
    }

    /// Creates a provider for `model` on any server that implements the
    /// `OpenAI` embeddings API, such as Ollama, vLLM, LM Studio, or
    /// llama.cpp, at `base_url`, routed as `openai-compatible/{model}`. The
    /// model name may contain `/` but no whitespace or `@`. `api_key` is
    /// optional: `None` sends no `Authorization` header.
    ///
    /// The server's model produces vectors of `dimensions` values and takes
    /// texts of at most `max_input_tokens` tokens; the router rejects an
    /// answer of another length. The model is unpriced and has revision `1`;
    /// set a price with [`Self::with_price_micro_usd_per_million_tokens`]
    /// and a revision, when the server's model changes, with
    /// [`Self::with_revision`].
    ///
    /// # Errors
    /// Returns [`ModelError::InvalidProviderConfig`] for a model name that
    /// would not form a `provider/model` identifier, a base URL that is not
    /// an absolute `http` or `https` URL without credentials, a query, or a
    /// fragment, a blank key, or an HTTP client that cannot be built, such
    /// as without CA certificates. As
    /// [`checked_base_url`](crate::checked_base_url) decides, plain `http`
    /// beyond loopback is refused with a key. No reason quotes the base URL or
    /// the key.
    pub fn compatible(
        base_url: impl Into<String>,
        api_key: Option<String>,
        model: &str,
        dimensions: NonZeroU32,
        max_input_tokens: NonZeroU32,
    ) -> Result<Self, ModelError> {
        let spec = ProviderSpec::new(COMPATIBLE_ID, WireProtocol::ChatCompletions, base_url)
            .with_auth(api_key.map_or(Auth::None, Auth::Bearer));
        let embedding = embedding_model(
            format!("{COMPATIBLE_ID}/{model}"),
            REVISION.to_string(),
            dimensions,
            max_input_tokens,
        )?;

        Self::build(spec, embedding, model, false)
    }

    /// Validates `spec` and creates the provider for `model`, asking the
    /// server for `upstream`; a `shortened` model is always asked for its
    /// dimensions.
    fn build(
        spec: ProviderSpec,
        model: EmbeddingModel,
        upstream: &str,
        shortened: bool,
    ) -> Result<Self, ModelError> {
        Self::build_over(
            spec,
            model,
            upstream,
            shortened,
            HttpTransport::with_builder(reqwest::Client::builder(), REQUEST_TIMEOUT),
        )
    }

    /// Creates the provider as [`Self::build`] does, sending through
    /// `transport`, or failing as it did.
    fn build_over(
        spec: ProviderSpec,
        model: EmbeddingModel,
        upstream: &str,
        shortened: bool,
        transport: Result<HttpTransport, HttpClientError>,
    ) -> Result<Self, ModelError> {
        let headers = headers_of(&spec)?;
        let transport = transport.map_err(|error| invalid(&error.to_string()))?;
        let batch_inputs = response_bound(model.dimensions());

        Ok(Self {
            batch_inputs,
            headers,
            model,
            observer: None,
            send_dimensions: shortened,
            shortened,
            spec,
            transport,
            upstream: upstream.to_string(),
        })
    }

    /// Returns this provider asking the server for `dimensions` values per
    /// vector through the `dimensions` parameter, which `OpenAI` and the
    /// servers that serve its shortenable models take. A provider sends the
    /// parameter only when this is set, except that the `OpenAI` preset
    /// sends it for shortened vectors.
    #[must_use]
    pub fn with_dimensions_parameter(mut self, send: bool) -> Self {
        self.send_dimensions = send || self.shortened;

        self
    }

    /// Returns this provider sending the extra header `name`, whose value
    /// is sent as sensitive and never printed, such as an organization
    /// header a gateway reads.
    ///
    /// # Errors
    /// Returns [`ModelError::InvalidProviderConfig`] for an invalid header,
    /// or one the router sets itself, such as `Authorization`.
    pub fn with_header(
        mut self,
        name: impl Into<String>,
        value: impl Into<String>,
    ) -> Result<Self, ModelError> {
        self.spec = self.spec.with_header(name, value);
        self.headers = headers_of(&self.spec)?;

        Ok(self)
    }

    /// Returns this provider sending at most `inputs` texts per call, for a
    /// server that takes fewer than `OpenAI`'s 2,048. It never sends more
    /// texts than a response the transport reads holds, a bound of the
    /// model's vector length.
    #[must_use]
    pub fn with_max_batch_inputs(mut self, inputs: NonZeroUsize) -> Self {
        self.batch_inputs = inputs
            .get()
            .min(MAX_BATCH_INPUTS)
            .min(response_bound(self.model.dimensions()));

        self
    }

    /// Returns this provider priced at `price` micro-USD per million input
    /// tokens, or unpriced for `None`.
    #[must_use]
    pub fn with_price_micro_usd_per_million_tokens(mut self, price: Option<u64>) -> Self {
        self.model = self.model.with_price_micro_usd_per_million_tokens(price);

        self
    }

    /// Returns this provider reporting the model's output at `revision`,
    /// which a host stores in the stable identifier beside each vector.
    ///
    /// # Errors
    /// Returns [`ModelError::InvalidProviderConfig`] for a blank revision.
    pub fn with_revision(mut self, revision: impl Into<String>) -> Result<Self, ModelError> {
        let model = embedding_model(
            self.model.id().to_string(),
            revision.into(),
            self.model.dimensions(),
            self.model.max_input_tokens(),
        )?;
        self.model = model.with_price_micro_usd_per_million_tokens(
            self.model.price_micro_usd_per_million_tokens(),
        );

        Ok(self)
    }

    /// Returns this provider retrying failed calls under `retry`, which the
    /// router's chat requests default to as well.
    #[must_use]
    pub fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.spec = self.spec.with_retry(retry);

        self
    }

    /// Returns this provider reporting each retry to `observer`.
    #[must_use]
    pub fn with_retry_observer(mut self, observer: Arc<dyn RetryObserver>) -> Self {
        self.observer = Some(observer);

        self
    }

    /// Returns the end index of each call that sends `texts`, in order: a
    /// call ends before the text that would pass the input or byte limit,
    /// and a text over the byte limit goes alone.
    fn batch_ends(&self, texts: &[String]) -> Vec<usize> {
        let mut ends = Vec::new();
        let mut bytes = 0_usize;
        let mut count = 0_usize;
        for (index, text) in texts.iter().enumerate() {
            if count > 0 && (count == self.batch_inputs || bytes + text.len() > MAX_BATCH_BYTES) {
                ends.push(index);
                bytes = 0;
                count = 0;
            }
            bytes += text.len();
            count += 1;
        }
        ends.push(texts.len());

        ends
    }

    /// Embeds `batch`, the texts from `first` on of a request, in one call.
    /// An interrupted answer is read again under the same retry budget as
    /// the request, since the server may have sent its headers first.
    async fn embed_batch(
        &self,
        batch: &[String],
        first: usize,
    ) -> Result<(Vec<Vec<f32>>, u64), Failure> {
        let mut payload = json!({
            "encoding_format": "float",
            "input": batch,
            "model": self.upstream,
        });
        if self.send_dimensions {
            payload["dimensions"] = json!(self.model.dimensions().get());
        }
        let request =
            ProviderRequest::new(self.headers.clone(), self.spec.endpoint(ROUTE), payload)
                .with_route(ROUTE)
                .with_retry(self.spec.retry, self.observer.clone());
        let mut retries = RetryCount::default();
        let answer: Answer = loop {
            let mut response = self
                .transport
                .send(&request, &mut retries)
                .await
                .map_err(|error| self.failure(error, batch.len(), first))?;
            match decode_success_body(&mut response).await {
                Ok(answer) => break answer,
                Err(error) => {
                    if !self
                        .transport
                        .retry_stream(&request, &error, true, &mut retries)
                        .await
                    {
                        return Err(self.failure(error, batch.len(), first));
                    }
                }
            }
        };
        let tokens = answer.usage.as_ref().map_or(0, |usage| usage.prompt_tokens);
        let vectors = answer
            .ordered(batch.len())
            .ok_or(EmbeddingError::InvalidResponse)?;

        Ok((vectors, tokens))
    }

    /// Returns the error for `error`, a failed call that sent `texts` texts
    /// from index `first` on. Only a status survives: the server's reply
    /// may quote a text.
    fn failure(&self, error: TransportError, texts: usize, first: usize) -> Failure {
        match error {
            TransportError::Http { status, body, .. }
                if is_context_overflow(status, &body, &[]) =>
            {
                if texts == 1 {
                    EmbeddingError::input_too_long(first, self.model.max_input_tokens().get())
                        .into()
                } else {
                    Failure {
                        error: EmbeddingError::provider(Some(status.as_u16())),
                        overflow: true,
                    }
                }
            }
            TransportError::Http { status, .. } | TransportError::Redirected(status) => {
                EmbeddingError::provider(Some(status.as_u16())).into()
            }
            TransportError::InvalidResponse(_) => EmbeddingError::InvalidResponse.into(),
            _ => EmbeddingError::provider(None).into(),
        }
    }

    /// Returns the error of `batch`, the texts from `first` on of a request
    /// the server rejected as too long with `rejection`: by halving the
    /// batch it finds the text over the model's window, and reports it by
    /// position. A batch whose texts the server accepts one by one fails
    /// with `rejection`.
    async fn locate_overflow(
        &self,
        mut batch: &[String],
        mut first: usize,
        rejection: EmbeddingError,
    ) -> EmbeddingError {
        while batch.len() > 1 {
            let (head, tail) = batch.split_at(batch.len() / 2);
            match self.embed_batch(head, first).await {
                Ok(_) => {
                    first += head.len();
                    batch = tail;
                }
                Err(failure) if failure.overflow => batch = head,
                Err(failure) => return failure.error,
            }
        }

        match self.embed_batch(batch, first).await {
            Ok(_) => rejection,
            Err(failure) => failure.error,
        }
    }
}

/// How one call failed, before the texts of a rejected batch are told apart.
struct Failure {
    error: EmbeddingError,
    /// Whether the server rejected a batch of several texts as over the
    /// model's window, without saying which text.
    overflow: bool,
}

impl From<EmbeddingError> for Failure {
    fn from(error: EmbeddingError) -> Self {
        Self {
            error,
            overflow: false,
        }
    }
}

#[async_trait]
impl EmbeddingProvider for OpenAiEmbeddings {
    fn model(&self) -> &EmbeddingModel {
        &self.model
    }

    async fn embed(&self, texts: &[String]) -> Result<ProviderEmbeddings, EmbeddingError> {
        if texts.is_empty() {
            return Ok(ProviderEmbeddings::new(Vec::new(), 0));
        }
        let mut vectors = Vec::with_capacity(texts.len());
        let mut input_tokens = 0_u64;
        let mut first = 0;
        for end in self.batch_ends(texts) {
            let batch = &texts[first..end];
            let (embedded, tokens) = match self.embed_batch(batch, first).await {
                Ok(embedded) => embedded,
                Err(failure) if failure.overflow => {
                    return Err(self.locate_overflow(batch, first, failure.error).await);
                }
                Err(failure) => return Err(failure.error),
            };
            vectors.extend(embedded);
            input_tokens = input_tokens.saturating_add(tokens);
            first = end;
        }

        Ok(ProviderEmbeddings::new(vectors, input_tokens))
    }
}

impl fmt::Debug for OpenAiEmbeddings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OpenAiEmbeddings")
            .field("model", &self.model.stable_id())
            .field("batch_inputs", &self.batch_inputs)
            .finish_non_exhaustive()
    }
}

/// The body of a successful `POST /embeddings` answer.
#[derive(Deserialize)]
struct Answer {
    data: Vec<Item>,
    #[serde(default)]
    usage: Option<Usage>,
}

/// One embedding of an answer.
#[derive(Deserialize)]
struct Item {
    embedding: Vec<f32>,
    index: usize,
}

/// Input tokens an answer reports.
#[derive(Deserialize)]
struct Usage {
    #[serde(default)]
    prompt_tokens: u64,
}

impl Answer {
    /// Returns the vectors by their `index`, or `None` unless the answer
    /// holds exactly `texts` embeddings, one for each index.
    fn ordered(self, texts: usize) -> Option<Vec<Vec<f32>>> {
        if self.data.len() != texts {
            return None;
        }
        let mut slots = vec![None; texts];
        for item in self.data {
            let slot = slots.get_mut(item.index)?;
            if slot.is_some() {
                return None;
            }
            *slot = Some(item.embedding);
        }

        slots.into_iter().collect()
    }
}

/// Returns the most texts of vectors of `dimensions` values whose answer
/// the transport reads in one response.
fn response_bound(dimensions: NonZeroU32) -> usize {
    let per_text = usize::try_from(dimensions.get())
        .unwrap_or(usize::MAX)
        .saturating_mul(BYTES_PER_VALUE)
        .max(1);

    (SUCCESS_BODY_LIMIT_BYTES / per_text).clamp(1, MAX_BATCH_INPUTS)
}

/// Validates `spec` and returns the headers its requests carry.
fn headers_of(spec: &ProviderSpec) -> Result<HeaderMap, ModelError> {
    spec.validate()?;

    spec.request_headers(None)
}

/// Returns the model `id` at `revision`, or a configuration error for an
/// identifier that is not `provider/model` or a blank revision.
fn embedding_model(
    id: String,
    revision: String,
    dimensions: NonZeroU32,
    max_input_tokens: NonZeroU32,
) -> Result<EmbeddingModel, ModelError> {
    EmbeddingModel::new(id, revision, dimensions, max_input_tokens).map_err(|_| {
        invalid(
            "the model name must not be blank or hold whitespace or `@`, and the revision must \
             not be blank",
        )
    })
}

/// Returns `value`, or 1 for zero, so a table constant is a [`NonZeroU32`].
fn nonzero(value: u32) -> NonZeroU32 {
    NonZeroU32::new(value).unwrap_or(NonZeroU32::MIN)
}

/// Returns an [`ModelError::InvalidProviderConfig`] for `reason`.
fn invalid(reason: &str) -> ModelError {
    ModelError::InvalidProviderConfig {
        reason: reason.to_string(),
    }
}

#[cfg(test)]
#[path = "openai_embedding_test.rs"]
mod tests;
