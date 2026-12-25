//! Model inventory and running context window of local OpenAI-compatible
//! servers.
//!
//! Ollama is recognized by its native API under the endpoint root: models
//! come from `/api/tags`, with `/api/show` filling a missing context length
//! or capability list, and the window a loaded model runs with comes from
//! `/api/ps`. Any other server lists its models through `GET {base}/models`,
//! where an entry may state its window, as vLLM's `max_model_len` and
//! `OpenRouter`'s `context_length` do, and the largest response it writes.

use std::collections::HashMap;
use std::time::Duration;

use reqwest::{RequestBuilder, Response};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use thiserror::Error;

use crate::base_url::{
    BASE_URL_REQUIREMENT, InvalidBaseUrl, KEYED_BASE_URL_REQUIREMENT, client_builder_for,
    parsed_base_url,
};
use crate::http::HttpClientError;

/// Deadline for one inventory request, short so a stopped or hung server
/// never stalls a picker refresh.
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// Deadline for Ollama to load a model into memory, which can take minutes
/// for a large model on a cold disk.
const LOAD_TIMEOUT: Duration = Duration::from_mins(5);
/// Ollama capability required to generate text.
const COMPLETION_CAPABILITY: &str = "completion";
/// Ollama capability required to call tools.
const TOOLS_CAPABILITY: &str = "tools";
/// Suffix of the Ollama `model_info` key holding the trained context length,
/// as in `qwen3.context_length`.
const CONTEXT_LENGTH_SUFFIX: &str = ".context_length";
/// Fields of a models API entry stating the context window in tokens the
/// server runs the model with and rejects or truncates longer input at:
/// vLLM's `max_model_len` and the window a server loaded the model with.
const LOADED_WINDOW_FIELDS: [&str; 2] = ["loaded_context_length", "max_model_len"];
/// Fields of a models API entry stating the context window in tokens the
/// model supports: `OpenRouter`'s `context_length` and the names other
/// servers use.
const LISTED_WINDOW_FIELDS: [&str; 3] = ["context_length", "context_window", "max_context_length"];
/// Fields of a models API entry stating the largest response in tokens.
const MAX_OUTPUT_FIELDS: [&str; 2] = ["max_completion_tokens", "max_output_tokens"];
/// Field of an `OpenRouter` models API entry describing the provider that
/// serves the model by default, with its own window and response limit.
const TOP_PROVIDER_FIELD: &str = "top_provider";

/// Software serving a local OpenAI-compatible endpoint.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum LocalServerKind {
    /// Ollama, recognized by its native `/api` endpoints.
    Ollama,
    /// Any other server implementing the `OpenAI` models API.
    OpenAiCompatible,
}

impl LocalServerKind {
    /// Returns the name shown to users.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Ollama => "Ollama",
            Self::OpenAiCompatible => "OpenAI-compatible server",
        }
    }
}

/// One model a local server serves.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct LocalModel {
    /// Context window in tokens the model supports, when reported.
    pub context_window: Option<u64>,
    /// Model identifier sent in chat requests, such as `qwen3:latest`.
    pub id: String,
    /// Whether [`Self::loaded_context_window`] is a limit the server
    /// enforces: the window Ollama loaded the model with, or one the models
    /// API states as `max_model_len` or `loaded_context_length`. It is
    /// `false` for a window the models API only states the model supports.
    pub is_loaded: bool,
    /// Context window in tokens the server runs the model with now, when
    /// reported. Ollama reports it only while the model is loaded.
    pub loaded_context_window: Option<u64>,
    /// Largest response in tokens the server writes for the model, when
    /// reported.
    pub max_output_tokens: Option<u64>,
    /// Whether the model can call tools, when the server reports
    /// capabilities.
    pub supports_tools: Option<bool>,
}

impl LocalModel {
    /// Returns the window `server` runs the model with now and the largest
    /// response it writes, or `None` when the server reports no window.
    pub fn running_model(&self, server: LocalServerKind) -> Option<RunningModel> {
        Some(RunningModel {
            context_window: self.loaded_context_window?,
            is_loaded: self.is_loaded,
            max_output_tokens: self.max_output_tokens,
            server,
        })
    }
}

/// Context window and response limit a server reports for a model it
/// serves.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct RunningModel {
    /// Context window in tokens.
    pub context_window: u64,
    /// Whether the server enforces this window, dropping or rejecting longer
    /// input: the window Ollama loaded the model with, or one the models API
    /// states as `max_model_len` or `loaded_context_length`. It is `false`
    /// for a window the models API only states the model supports.
    pub is_loaded: bool,
    /// Largest response in tokens the server writes, when reported.
    pub max_output_tokens: Option<u64>,
    /// Software serving the model.
    pub server: LocalServerKind,
}

impl RunningModel {
    /// Returns a model the models API entry of a server other than Ollama
    /// states to support a `context_window`-token window, with a response
    /// limit when reported.
    pub const fn listed(context_window: u64, max_output_tokens: Option<u64>) -> Self {
        Self {
            context_window,
            is_loaded: false,
            max_output_tokens,
            server: LocalServerKind::OpenAiCompatible,
        }
    }

    /// Returns a model a server other than Ollama runs with an enforced
    /// `context_window`-token window.
    pub const fn loaded(context_window: u64) -> Self {
        Self {
            context_window,
            is_loaded: true,
            max_output_tokens: None,
            server: LocalServerKind::OpenAiCompatible,
        }
    }

    /// Returns a model Ollama loaded with a `context_window`-token window.
    pub const fn loaded_by_ollama(context_window: u64) -> Self {
        Self {
            context_window,
            is_loaded: true,
            max_output_tokens: None,
            server: LocalServerKind::Ollama,
        }
    }
}

/// Models one local server serves.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct LocalInventory {
    /// Software serving the endpoint.
    pub kind: LocalServerKind,
    /// Text-generating models in the order the server lists them.
    pub models: Vec<LocalModel>,
}

/// Failure while querying a local server. It names the server by its origin
/// alone: scheme, host, and port.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum LocalServerError {
    /// The base URL is not one a model request could be sent to, so nothing
    /// was sent.
    #[error("{BASE_URL_REQUIREMENT}")]
    InvalidBaseUrl,
    /// The key would go over plain `http` to an address that is not
    /// loopback, so nothing was sent.
    #[error("{KEYED_BASE_URL_REQUIREMENT}")]
    CleartextKey,
    /// The server could not be reached or its response body was invalid.
    #[error("request to {url} failed: {source}")]
    Request {
        /// Origin of the server, such as `http://127.0.0.1:11434`.
        url: String,
        /// Transport or decoding failure, without its URL.
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The server answered with a non-success status.
    #[error("{url} returned HTTP {status}")]
    Status {
        /// Origin of the server, such as `http://127.0.0.1:11434`.
        url: String,
        /// HTTP status code.
        status: u16,
    },
}

impl LocalServerError {
    /// Returns the error of a query whose base URL is refused for `fault`.
    fn refused(fault: InvalidBaseUrl) -> Self {
        match fault {
            InvalidBaseUrl::Malformed => Self::InvalidBaseUrl,
            InvalidBaseUrl::CleartextKey => Self::CleartextKey,
        }
    }
}

/// Client for one local OpenAI-compatible endpoint.
pub struct LocalServer {
    api_key: Option<String>,
    base_url: String,
    client: reqwest::Client,
}

impl LocalServer {
    /// Creates a client for `base_url`, the endpoint's OpenAI-compatible
    /// version path such as Ollama's `http://127.0.0.1:11434/v1`. A nonblank
    /// `api_key` is sent as a bearer token.
    ///
    /// The base URL is checked before the first request: each query fails
    /// with [`LocalServerError::InvalidBaseUrl`] unless it is an absolute
    /// `http` or `https` URL without credentials, a query, or a fragment, and
    /// with [`LocalServerError::CleartextKey`] when `api_key` would go over
    /// plain `http` beyond loopback, as
    /// [`checked_base_url`](crate::checked_base_url) decides.
    ///
    /// Queries follow no redirect: a `3xx` fails with
    /// [`LocalServerError::Status`]. Plain `http` to a loopback host goes to
    /// the server directly; any other base URL uses the proxy the environment
    /// configures.
    ///
    /// # Errors
    /// Returns [`HttpClientError`] when the HTTP client cannot be built,
    /// such as when the system provides no CA certificates.
    pub fn new(
        base_url: impl Into<String>,
        api_key: Option<String>,
    ) -> Result<Self, HttpClientError> {
        Self::with_builder(base_url, api_key, reqwest::Client::builder())
    }

    /// Creates a client as [`Self::new`] does, over the client `builder`
    /// builds.
    fn with_builder(
        base_url: impl Into<String>,
        api_key: Option<String>,
        builder: reqwest::ClientBuilder,
    ) -> Result<Self, HttpClientError> {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

        let base_url = base_url.into().trim_end_matches('/').to_string();
        let client = client_builder_for(&base_url, builder)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| HttpClientError::new(&error))?;

        Ok(Self {
            api_key: api_key.filter(|key| !key.trim().is_empty()),
            base_url,
            client,
        })
    }

    /// Lists the text-generating models the server serves, with their
    /// context windows and tool support when the server reports them.
    ///
    /// # Errors
    /// Returns an error when the base URL is invalid, or neither Ollama's
    /// native API nor the `OpenAI` models API answers.
    pub async fn inventory(&self) -> Result<LocalInventory, LocalServerError> {
        match self.ollama_tags().await {
            Ok(tags) => Ok(LocalInventory {
                kind: LocalServerKind::Ollama,
                models: self.ollama_models(tags).await,
            }),
            Err(_) => Ok(LocalInventory {
                kind: LocalServerKind::OpenAiCompatible,
                models: self.openai_models().await?,
            }),
        }
    }

    /// Returns the context window in tokens the server runs `model` with,
    /// or `None` when the server does not report it, as
    /// [`Self::running_model`] reads it.
    ///
    /// # Errors
    /// Returns an error when the base URL is invalid, the server cannot be
    /// reached, or Ollama cannot load the model.
    pub async fn running_context_window(
        &self,
        model: &str,
    ) -> Result<Option<u64>, LocalServerError> {
        Ok(self
            .running_model(model)
            .await?
            .map(|running| running.context_window))
    }

    /// Returns the context window the server runs `model` with and the
    /// largest response it writes, or `None` when the server reports no
    /// window.
    ///
    /// Ollama reports the window only for a loaded model, so an unloaded
    /// model is loaded first, as the next chat request would load it, with
    /// the server's default options. Other servers state the window in the
    /// model's entry of the models API: the one they enforce under
    /// `max_model_len` or `loaded_context_length`, else the one the model
    /// supports under `context_length`, `context_window`,
    /// `max_context_length`, or `top_provider.context_length`; of several,
    /// the smallest counts. A value that is not a positive integer is
    /// ignored.
    ///
    /// # Errors
    /// Returns an error when the base URL is invalid, the server cannot be
    /// reached, or Ollama cannot load the model.
    pub async fn running_model(
        &self,
        model: &str,
    ) -> Result<Option<RunningModel>, LocalServerError> {
        let Ok(loaded) = self.ollama_loaded_context_windows().await else {
            return Ok(self
                .openai_models()
                .await?
                .into_iter()
                .find(|served| served.id == model)
                .and_then(|served| served.running_model(LocalServerKind::OpenAiCompatible)));
        };
        if let Some(window) = loaded.get(model) {
            return Ok(Some(RunningModel::loaded_by_ollama(*window)));
        }
        let url = self.ollama_url("/api/generate");
        self.send::<Value>(
            self.client
                .post(url)
                .json(&json!({"model": model}))
                .timeout(LOAD_TIMEOUT),
        )
        .await?;

        Ok(self
            .ollama_loaded_context_windows()
            .await?
            .get(model)
            .copied()
            .map(RunningModel::loaded_by_ollama))
    }

    /// Returns Ollama's model tags, failing for any other server.
    async fn ollama_tags(&self) -> Result<Vec<OllamaTag>, LocalServerError> {
        let url = self.ollama_url("/api/tags");
        let tags: OllamaTags = self
            .send(self.client.get(url).timeout(PROBE_TIMEOUT))
            .await?;

        Ok(tags.models)
    }

    /// Completes Ollama tags with `/api/show` details and loaded windows,
    /// dropping models that cannot generate text.
    async fn ollama_models(&self, tags: Vec<OllamaTag>) -> Vec<LocalModel> {
        let loaded = self
            .ollama_loaded_context_windows()
            .await
            .unwrap_or_default();
        let mut models = Vec::with_capacity(tags.len());
        for tag in tags {
            let mut capabilities = tag.capabilities;
            let mut context_window = tag.details.context_length;
            if (capabilities.is_none() || context_window.is_none())
                && let Ok(shown) = self.ollama_show(&tag.name).await
            {
                context_window = context_window.or_else(|| shown.context_length());
                capabilities = capabilities.or(shown.capabilities);
            }
            let has = |capability: &str| {
                capabilities
                    .as_ref()
                    .map(|capabilities| capabilities.iter().any(|item| item == capability))
            };
            if has(COMPLETION_CAPABILITY) == Some(false) {
                continue;
            }
            models.push(LocalModel {
                context_window,
                is_loaded: loaded.contains_key(&tag.name),
                loaded_context_window: loaded.get(&tag.name).copied(),
                max_output_tokens: None,
                supports_tools: has(TOOLS_CAPABILITY),
                id: tag.name,
            });
        }

        models
    }

    /// Returns Ollama's details for one model.
    async fn ollama_show(&self, model: &str) -> Result<OllamaShow, LocalServerError> {
        let url = self.ollama_url("/api/show");

        self.send(
            self.client
                .post(url)
                .json(&json!({"model": model}))
                .timeout(PROBE_TIMEOUT),
        )
        .await
    }

    /// Returns the context window of every model Ollama has loaded, failing
    /// for any other server.
    async fn ollama_loaded_context_windows(
        &self,
    ) -> Result<HashMap<String, u64>, LocalServerError> {
        let url = self.ollama_url("/api/ps");
        let running: OllamaRunning = self
            .send(self.client.get(url).timeout(PROBE_TIMEOUT))
            .await?;

        Ok(running
            .models
            .into_iter()
            .filter_map(|model| Some((model.name, model.context_length?)))
            .collect())
    }

    /// Lists models through the `OpenAI` models API.
    async fn openai_models(&self) -> Result<Vec<LocalModel>, LocalServerError> {
        let url = format!("{}/models", self.base_url);
        let models: OpenAiModels = self
            .send(self.client.get(url).timeout(PROBE_TIMEOUT))
            .await?;

        Ok(models
            .data
            .into_iter()
            .map(|model| {
                let loaded_window = model.token_count(&LOADED_WINDOW_FIELDS);
                let context_window =
                    loaded_window.or_else(|| model.token_count(&LISTED_WINDOW_FIELDS));

                LocalModel {
                    context_window,
                    is_loaded: loaded_window.is_some(),
                    loaded_context_window: context_window,
                    max_output_tokens: model.token_count(&MAX_OUTPUT_FIELDS),
                    supports_tools: None,
                    id: model.id,
                }
            })
            .collect())
    }

    /// Returns Ollama's native API URL for `path`, beside the `/v1` path.
    fn ollama_url(&self, path: &str) -> String {
        let root = self.base_url.strip_suffix("/v1").unwrap_or(&self.base_url);

        format!("{root}{path}")
    }

    /// Sends one authenticated request and decodes its JSON body, or refuses
    /// an invalid base URL without sending it.
    async fn send<T: DeserializeOwned>(
        &self,
        builder: RequestBuilder,
    ) -> Result<T, LocalServerError> {
        let origin = parsed_base_url(&self.base_url, self.api_key.is_some())
            .map_err(LocalServerError::refused)?
            .origin()
            .ascii_serialization();
        let builder = match &self.api_key {
            Some(api_key) => builder.bearer_auth(api_key),
            None => builder,
        };
        let response = builder.send().await.map_err(request_error(&origin))?;

        decode(response, origin).await
    }
}

/// Decodes a successful JSON response of the server at `origin`.
async fn decode<T: DeserializeOwned>(
    response: Response,
    origin: String,
) -> Result<T, LocalServerError> {
    let status = response.status();
    if !status.is_success() {
        return Err(LocalServerError::Status {
            status: status.as_u16(),
            url: origin,
        });
    }

    response.json().await.map_err(request_error(&origin))
}

/// Returns a mapper from a transport failure of the server at `origin`.
fn request_error(origin: &str) -> impl FnOnce(reqwest::Error) -> LocalServerError {
    let url = origin.to_string();

    move |source| LocalServerError::Request {
        source: Box::new(source.without_url()),
        url,
    }
}

/// Ollama `/api/tags` response.
#[derive(Deserialize)]
struct OllamaTags {
    models: Vec<OllamaTag>,
}

/// One Ollama model tag.
#[derive(Deserialize)]
struct OllamaTag {
    #[serde(default)]
    capabilities: Option<Vec<String>>,
    #[serde(default)]
    details: OllamaDetails,
    name: String,
}

/// Model details Ollama includes in a tag.
#[derive(Default, Deserialize)]
struct OllamaDetails {
    #[serde(default)]
    context_length: Option<u64>,
}

/// Ollama `/api/show` response.
#[derive(Deserialize)]
struct OllamaShow {
    #[serde(default)]
    capabilities: Option<Vec<String>>,
    #[serde(default)]
    model_info: HashMap<String, Value>,
}

impl OllamaShow {
    /// Returns the trained context length from `<architecture>.context_length`.
    fn context_length(&self) -> Option<u64> {
        self.model_info
            .iter()
            .find(|(key, _)| key.ends_with(CONTEXT_LENGTH_SUFFIX))
            .and_then(|(_, value)| value.as_u64())
    }
}

/// Ollama `/api/ps` response.
#[derive(Deserialize)]
struct OllamaRunning {
    models: Vec<OllamaRunningModel>,
}

/// One model Ollama has loaded.
#[derive(Deserialize)]
struct OllamaRunningModel {
    #[serde(default)]
    context_length: Option<u64>,
    name: String,
}

/// `OpenAI` models API response.
#[derive(Deserialize)]
struct OpenAiModels {
    data: Vec<OpenAiModel>,
}

/// One model in the `OpenAI` models API, with the fields servers add to it.
#[derive(Deserialize)]
struct OpenAiModel {
    #[serde(flatten)]
    extensions: HashMap<String, Value>,
    id: String,
}

impl OpenAiModel {
    /// Returns the smallest positive token count any of `fields` states,
    /// in the entry itself or for its top provider.
    fn token_count(&self, fields: &[&str]) -> Option<u64> {
        let top_provider = self.extensions.get(TOP_PROVIDER_FIELD);

        fields
            .iter()
            .flat_map(|field| {
                [
                    self.extensions.get(*field),
                    top_provider.and_then(|provider| provider.get(*field)),
                ]
            })
            .filter_map(|value| value?.as_u64().filter(|count| *count > 0))
            .min()
    }
}

#[cfg(test)]
#[path = "local_server_test.rs"]
mod tests;
