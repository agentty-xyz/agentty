//! Routing of `provider/model` requests to host-supplied provider
//! specifications.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use reqwest::header::HeaderMap;

use crate::anthropic::AnthropicBackend;
use crate::chat_completion::ChatCompletionBackend;
use crate::exchange::{self, ExchangeRecorder};
use crate::http::{HttpClientError, HttpTransport, RetryCount};
use crate::model::{
    Completion, GeneratedResponse, GenerationOptions, ModelError, ModelErrorType, ModelRequest,
};
use crate::provider_spec::{Auth, ProviderSpec, StructuredOutputMode, WireProtocol};
use crate::responses::ResponsesBackend;
use crate::retry::RetryObserver;
use crate::schema::strip_reasoning;
use crate::stream::{self, DeltaObserver};
use crate::{OutputSchema, TurnInput, ensure_content_size};

/// Routing key of a specification: its identifier and the one model it
/// serves, if any.
type SpecKey = (String, Option<String>);

/// Single entry point for configured model providers.
pub struct Router {
    specs: HashMap<SpecKey, ProviderSpec>,
    /// Transport every protocol streams through.
    streaming: Arc<HttpTransport>,
}

/// Observers of one request's retries and streamed deltas.
#[derive(Default)]
pub(crate) struct Observers {
    deltas: Option<Arc<dyn DeltaObserver>>,
    retries: Option<Arc<dyn RetryObserver>>,
}

/// Generates the response to `request` from `spec`'s provider through the
/// backend of its wire protocol, sending the `(model, headers)` over `http`.
/// The metadata of the response, and a request failure, record how the
/// request was delivered: see [`crate::CompletionMetadata::attempts`].
pub(crate) async fn generate(
    spec: &ProviderSpec,
    (model, headers): (String, HeaderMap),
    http: Arc<HttpTransport>,
    observers: Observers,
    request: &ModelRequest,
) -> Result<GeneratedResponse, ModelError> {
    let mut retries = RetryCount::default();
    let Observers {
        deltas,
        retries: observer,
    } = observers;
    let generated = match spec.protocol {
        WireProtocol::AnthropicMessages => {
            AnthropicBackend::new(spec, model, headers, http, observer, deltas)
                .generate(request, &mut retries)
                .await
        }
        WireProtocol::ChatCompletions => {
            ChatCompletionBackend::new(spec, model, headers, http, observer, deltas)
                .generate(request, &mut retries)
                .await
        }
        WireProtocol::Responses => {
            ResponsesBackend::new(spec, model, headers, http, observer, deltas)
                .generate(request, &mut retries)
                .await
        }
    };

    retries.delivered(generated)
}

impl Router {
    /// Creates a router from host-supplied provider specifications.
    ///
    /// A request for `provider/model` goes to the specification with
    /// [`ProviderSpec::id`] `provider` restricted to `model`
    /// ([`ProviderSpec::for_model`]), or else to the one serving every model
    /// of `provider`. Of duplicates, specifications with the same identifier
    /// and model, the first one stays in every build, so a later one cannot
    /// change the wire policy; replace a specification with
    /// [`Self::with_override`]. Each request validates its specification
    /// ([`ProviderSpec::validate`]) before any network access.
    ///
    /// # Errors
    /// Returns [`HttpClientError`] when the HTTP client cannot be built,
    /// such as when the system provides no CA certificates to verify
    /// providers with, so a host reports a configuration error at startup.
    /// The failure of the first attempt is kept for the life of the process.
    pub fn new(specs: impl IntoIterator<Item = ProviderSpec>) -> Result<Self, HttpClientError> {
        Self::with_transport(specs, stream::default_transport())
    }

    /// Creates a router from `specs` streaming through `streaming`, or
    /// failing as `streaming` did.
    fn with_transport(
        specs: impl IntoIterator<Item = ProviderSpec>,
        streaming: Result<Arc<HttpTransport>, HttpClientError>,
    ) -> Result<Self, HttpClientError> {
        let mut router = Self {
            specs: HashMap::new(),
            streaming: streaming?,
        };
        for spec in specs {
            router
                .specs
                .entry((spec.id.clone(), spec.model.clone()))
                .or_insert(spec);
        }

        Ok(router)
    }

    /// Returns this router with `spec` in place of any specification with
    /// the same identifier and model, such as a host's adjusted copy of a
    /// preset.
    #[must_use]
    pub fn with_override(mut self, spec: ProviderSpec) -> Self {
        self.specs
            .insert((spec.id.clone(), spec.model.clone()), spec);

        self
    }

    /// Returns this router writing every HTTP exchange with a model
    /// provider to `directory`, for diagnosis; a router records nothing
    /// unless this is called.
    ///
    /// Every router of a process recording into `directory` writes to one
    /// new directory inside it, named by the time recording was first asked
    /// for and the process id, such as `1796371501-4242`, so processes
    /// sharing `directory` never share files. Each attempt of a request, so
    /// each retry too, is one exchange of four files named by its number:
    ///
    /// - `0001-request-head.json`: the `origin` of the endpoint (scheme, host,
    ///   and port), the `route` the router appended to the provider's base URL,
    ///   and the request headers.
    /// - `0001-request.json`: the request body as sent.
    /// - `0001-response-head.json`: the status and the response headers that
    ///   identify the request or report a rate limit or a retry, or the `error`
    ///   that left the request unanswered.
    /// - `0001-response.sse`, `.json`, or `.txt`: the response body as far as
    ///   it was read, appended while it arrives: the raw events of a streamed
    ///   response.
    ///
    /// Secrets are withheld: the endpoint's credentials, base path, and
    /// query are not written; request header values are written as
    /// `<redacted>` except those of `accept`, `anthropic-beta`,
    /// `anthropic-version`, `content-type`, `session-id`, and `user-agent`;
    /// and response headers other than those named above are left out.
    /// **Bodies are written as they are**, so the directory holds the
    /// prompts, whatever content they carry, and the model's output; treat
    /// it as confidential.
    ///
    /// On Unix, directories are created with mode `0700` and files with
    /// `0600`; an existing `directory` that its group or other users can
    /// access is refused. No file that exists is opened, and no link is
    /// followed. Name a `directory` that nothing the model runs can write.
    ///
    /// A request only queues what is recorded, and one thread writes it. So
    /// recording never fails or blocks a request: the first failure, to
    /// write or to keep up with the requests, is reported once on standard
    /// error and ends the recording for the process. A process that exits
    /// right after a response calls [`crate::flush_exchange_recordings`]
    /// first, or may leave the end of it unwritten. A relative `directory`
    /// is resolved against the working directory, and one named through
    /// `..` is refused.
    #[must_use]
    pub fn with_exchange_recording(self, directory: impl Into<PathBuf>) -> Self {
        self.with_reported_exchange_recording(directory, exchange::report_to_stderr)
    }

    /// Returns this router recording as [`Self::with_exchange_recording`]
    /// does, telling `report` instead of standard error why the recording
    /// ended, at most once and possibly from another thread.
    ///
    /// A process has one recording per `directory`: when one was asked for
    /// earlier, it keeps reporting where it did.
    #[must_use]
    pub fn with_reported_exchange_recording(
        mut self,
        directory: impl Into<PathBuf>,
        report: impl Fn(&str) + Send + Sync + 'static,
    ) -> Self {
        let recorder = ExchangeRecorder::shared(directory.into(), Arc::new(report));
        self.streaming = Arc::new(self.streaming.recording(recorder));

        self
    }

    /// Validates whether the selected model can represent the output schema.
    ///
    /// # Errors
    /// Returns a model or schema capability error.
    pub fn validate_schema(&self, model: &str, schema: &OutputSchema) -> Result<(), ModelError> {
        self.route(model)?.0.validate_schema(schema)
    }

    /// Validates whether the selected model accepts the input content.
    ///
    /// # Errors
    /// Returns a model or input capability error.
    pub fn validate_input(&self, model: &str, input: &TurnInput) -> Result<(), ModelError> {
        let (spec, model) = self.route(model)?;

        spec.validate_input(model, input)
    }

    /// Validates whether the selected model accepts the generation
    /// settings, such as the output-token bound, before any request.
    ///
    /// # Errors
    /// Returns a routing error, or [`ModelError::UnsupportedGeneration`]
    /// for settings the provider rejects.
    pub fn validate_generation(
        &self,
        model: &str,
        options: &GenerationOptions,
    ) -> Result<(), ModelError> {
        self.route(model)?.0.validate_generation(options)
    }

    /// Returns whether the selected model is asked for structured output by
    /// a leading prompt message stating the schema, so a request carrying
    /// [`crate::GenerationOptions::prefix_schema`] keeps the cached prefix of
    /// the conversation it continues while asking for another schema. A
    /// model constrained natively renders the requested schema into its
    /// prompt, so changing it loses that prefix.
    ///
    /// # Errors
    /// Returns a routing error for an unknown or unconfigured model.
    pub fn keeps_prefix_across_schemas(&self, model: &str) -> Result<bool, ModelError> {
        Ok(self.route(model)?.0.keeps_prefix_across_schemas())
    }

    /// Returns how the selected model is asked for structured output unless
    /// a request chooses another mode in
    /// [`crate::GenerationOptions::structured_output`].
    ///
    /// # Errors
    /// Returns a routing error for an unknown or unconfigured model.
    pub fn structured_output(&self, model: &str) -> Result<StructuredOutputMode, ModelError> {
        Ok(self.route(model)?.0.structured_output())
    }

    /// Returns the structured-output mode a request to the selected model
    /// may choose when answers in its own mode keep failing (see
    /// [`ProviderSpec::structured_output_fallback`]), or `None` when it has
    /// none.
    ///
    /// # Errors
    /// Returns a routing error for an unknown or unconfigured model.
    pub fn structured_output_fallback(
        &self,
        model: &str,
    ) -> Result<Option<StructuredOutputMode>, ModelError> {
        Ok(self.route(model)?.0.structured_output_fallback())
    }

    /// Returns whether the selected model's replayed assistant messages
    /// carry plain-text reasoning natively, as thinking-mode Kimi and Qwen
    /// models require on replayed tool calls (see
    /// [`ProviderSpec::with_reasoning_text_replay`]). Other models drop such
    /// text.
    ///
    /// # Errors
    /// Returns a routing error for an unknown or unconfigured model.
    pub fn replays_reasoning_text(&self, model: &str) -> Result<bool, ModelError> {
        Ok(self.route(model)?.0.replay.reasoning_text)
    }

    /// Returns whether the selected model needs earlier turns replayed with
    /// their turn instructions, exactly as first sent: Anthropic Messages
    /// models drop or reject signed thinking that follows an edited earlier
    /// message, so their history must only grow. Other models replay a
    /// turn's instructions with that turn only.
    ///
    /// # Errors
    /// Returns a routing error for an unknown or unconfigured model.
    pub fn replays_turn_instructions(&self, model: &str) -> Result<bool, ModelError> {
        Ok(self.route(model)?.0.protocol == WireProtocol::AnthropicMessages)
    }

    /// Executes one request and validates terminal JSON against its schema
    /// (see [`OutputSchema::parse_and_validate`]); a request without a schema
    /// returns bounded, nonblank terminal text without the `<think>`
    /// reasoning that leads it.
    ///
    /// # Errors
    /// Returns a routing, transport, decoding, or output validation error;
    /// a blank text answer fails as [`ModelError::InvalidResponse`].
    pub async fn execute(&self, request: ModelRequest) -> Result<Completion, ModelError> {
        self.execute_routed(
            request,
            Observers {
                deltas: None,
                retries: None,
            },
        )
        .await
    }

    /// Executes one request as [`Self::execute`] does, reporting each retry
    /// its provider's [`crate::RetryPolicy`] sends to `observer` before
    /// waiting for it.
    ///
    /// # Errors
    /// Returns the errors of [`Self::execute`].
    pub async fn execute_observed(
        &self,
        request: ModelRequest,
        observer: Arc<dyn RetryObserver>,
    ) -> Result<Completion, ModelError> {
        self.execute_routed(
            request,
            Observers {
                deltas: None,
                retries: Some(observer),
            },
        )
        .await
    }

    /// Executes one request as [`Self::execute`] does, reporting each
    /// [`crate::ResponseDelta`] of a streamed response to `deltas` as it
    /// arrives, and each retry to `retries` as [`Self::execute_observed`]
    /// does.
    ///
    /// Requests of every protocol stream. The returned completion is the
    /// one [`Self::execute`] returns for the same response, so deltas only
    /// preview it: a response that fails after streaming began, or whose
    /// output fails validation, returns its error after its deltas.
    ///
    /// # Errors
    /// Returns the errors of [`Self::execute`].
    pub async fn execute_streamed(
        &self,
        request: ModelRequest,
        deltas: Arc<dyn DeltaObserver>,
        retries: Option<Arc<dyn RetryObserver>>,
    ) -> Result<Completion, ModelError> {
        self.execute_routed(
            request,
            Observers {
                deltas: Some(deltas),
                retries,
            },
        )
        .await
    }

    /// Executes one request, reporting to `observers`.
    async fn execute_routed(
        &self,
        request: ModelRequest,
        observers: Observers,
    ) -> Result<Completion, ModelError> {
        let (spec, model) = self.route(&request.model)?;
        if let Some(schema) = request.schema() {
            spec.validate_schema(schema)?;
        }
        spec.validate_generation(&request.options)?;
        let bearer = match &spec.auth {
            Auth::Credential(credential) => {
                Some(credential.bearer_token().await.map_err(|error| {
                    ModelError::classified_request(ModelErrorType::Provider, None, error)
                })?)
            }
            Auth::None | Auth::Bearer(_) | Auth::Header { .. } => None,
        };
        let headers = spec.request_headers(bearer.as_deref())?;
        let http = Arc::clone(&self.streaming);
        let response = generate(
            spec,
            (model.to_string(), headers),
            http,
            observers,
            &request,
        );

        Self::complete(&request, response.await?)
    }

    /// Resolves a `provider/model` identifier to its configured, valid
    /// provider specification: the one restricted to `model`, or else the
    /// one serving every model of the provider.
    fn route<'id>(&self, id: &'id str) -> Result<(&ProviderSpec, &'id str), ModelError> {
        let (prefix, model) = id.split_once('/').ok_or(ModelError::InvalidModelId)?;
        if model.trim().is_empty() || prefix.trim().is_empty() {
            return Err(ModelError::InvalidModelId);
        }
        let spec = self
            .specs
            .get(&(prefix.to_string(), Some(model.to_string())))
            .or_else(|| self.specs.get(&(prefix.to_string(), None)))
            .ok_or(ModelError::NoProviderSpec)?;
        spec.validate()?;

        Ok((spec, model))
    }

    /// Validates the decoded `response` to `request` into its completion: an
    /// answer against the request's schema, or as bounded nonblank text
    /// without one; text cut short is bounded too.
    fn complete(
        request: &ModelRequest,
        response: GeneratedResponse,
    ) -> Result<Completion, ModelError> {
        match response {
            GeneratedResponse::Output {
                metadata,
                output,
                reasoning_content,
            } => {
                let invalid = |error| ModelError::from(error).with_metadata(metadata.clone());
                let Some(schema) = request.schema() else {
                    ensure_content_size(&output).map_err(invalid)?;
                    let text = strip_reasoning(&output);
                    // An empty answer, such as a thinking model spending its
                    // whole output on reasoning, is no answer.
                    if text.trim().is_empty() {
                        return Err(ModelError::InvalidResponse.with_metadata(metadata.clone()));
                    }

                    return Ok(Completion::Text {
                        text: text.to_string(),
                        metadata,
                        reasoning_content,
                    });
                };

                Ok(Completion::Output {
                    value: schema.parse_and_validate(&output).map_err(invalid)?,
                    metadata,
                    reasoning_content,
                })
            }
            GeneratedResponse::ToolCall { call, metadata } => Ok(Completion::ToolCalls {
                calls: vec![call],
                metadata,
            }),
            GeneratedResponse::ToolCalls { calls, metadata } => {
                Ok(Completion::ToolCalls { calls, metadata })
            }
            GeneratedResponse::Truncated {
                calls,
                metadata,
                reasoning_content,
                text,
            } => {
                ensure_content_size(&text)
                    .map_err(|error| ModelError::from(error).with_metadata(metadata.clone()))?;

                Ok(Completion::Truncated {
                    calls,
                    metadata,
                    reasoning_content,
                    text,
                })
            }
            GeneratedResponse::Failed { error, metadata } => Err(error.with_metadata(metadata)),
        }
    }
}

#[cfg(test)]
#[path = "provider_test.rs"]
mod tests;
