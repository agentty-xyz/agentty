//! Provider-neutral model request and completion types.

use std::collections::HashSet;
use std::error::Error;
use std::num::NonZeroU32;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::input::TurnInput;
use crate::provider_spec::StructuredOutputMode;
use crate::schema::{self, OutputSchema, OutputValidationError};
use crate::tool::{ToolCall, ToolDefinition};

/// Finish reason in the metadata of a response its provider failed inside
/// the stream, as Chat Completions gateways name it.
pub(crate) const STREAM_FAILURE_REASON: &str = "error";

/// Requested depth of provider reasoning.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReasoningEffort {
    /// Light reasoning.
    Low,
    /// Moderate reasoning.
    Medium,
    /// Deep reasoning.
    High,
    /// Extra-high reasoning.
    XHigh,
    /// Maximum supported reasoning.
    Max,
}

impl ReasoningEffort {
    /// Returns the provider-neutral name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
            Self::Max => "max",
        }
    }
}

/// One message in a chat request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ModelMessage {
    /// Assistant text from a completed turn.
    Assistant(String),
    /// Assistant text and provider reasoning required for replay.
    AssistantReasoning {
        /// Assistant text.
        content: String,
        /// Provider-specific reasoning content.
        reasoning_content: String,
    },
    /// One assistant function call.
    AssistantToolCall(ToolCall),
    /// Assistant function calls in one response.
    AssistantToolCalls(Vec<ToolCall>),
    /// Host instructions for one turn, placed after the conversation prefix
    /// so changing them keeps that prefix cacheable. The Responses API
    /// receives them as a `developer` message. Chat Completions appends them,
    /// under an `[application instructions for this turn]` heading, to the
    /// user message they follow, since many chat templates accept system
    /// messages only first and require user and assistant turns to
    /// alternate.
    Instructions(String),
    /// System instructions.
    System(String),
    /// Result of one prior function call.
    ToolResult {
        /// Function call identifier.
        call_id: String,
        /// Serialized result content.
        content: String,
        /// Function name.
        name: String,
    },
    /// Plain-text user message.
    User(String),
    /// Ordered text and image user content.
    UserInput(TurnInput),
}

/// Chat request payload.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChatRequest {
    /// Conversation history, including the current user input.
    pub messages: Vec<ModelMessage>,
    /// Functions advertised to the model.
    pub tools: Vec<ToolDefinition>,
}

/// Model operation selected by the request.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Task {
    /// Chat generation with optional function calls.
    Chat(ChatRequest),
}

/// Validated JSON Schema output contract of a structured request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JsonSchemaFormat {
    name: String,
    schema: OutputSchema,
}

impl JsonSchemaFormat {
    /// Binds a validated schema to a wire-format name.
    ///
    /// # Errors
    /// Returns an error when the name is empty or too long.
    pub fn new(name: impl Into<String>, schema: OutputSchema) -> Result<Self, ModelError> {
        let name = name.into();
        if name.trim().is_empty() || name.len() > 128 {
            return Err(ModelError::InvalidResponseFormatName);
        }

        Ok(Self { name, schema })
    }

    /// Returns the wire-format name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the validated JSON Schema.
    pub fn schema(&self) -> &OutputSchema {
        &self.schema
    }
}

/// Optional generation settings.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GenerationOptions {
    /// Upper bound on generated tokens, reasoning included, sent as
    /// `max_output_tokens` to the Responses API, as the provider's
    /// `max_tokens` or `max_completion_tokens` to Chat Completions, and as
    /// `max_tokens` to Anthropic Messages, which sends
    /// [`crate::ProviderSpec::with_fallback_max_tokens`] without one. A
    /// provider that rejects the bound, such as the ChatGPT-plan backend or
    /// the Responses API below its minimum of 16, fails the request with
    /// [`ModelError::UnsupportedGeneration`] before sending it (see
    /// [`crate::Router::validate_generation`]).
    pub max_output_tokens: Option<NonZeroU32>,
    /// Output schema of the conversation this request continues, when the
    /// request asks for a different one. Providers that state the output
    /// schema in a leading prompt message (see
    /// [`crate::Router::keeps_prefix_across_schemas`]) state this one there
    /// instead, so the request keeps the conversation's cached prefix; the
    /// caller then states the request's own schema after the conversation.
    /// Every provider still validates the response against the request's own
    /// schema, and providers that constrain output natively send only that
    /// one.
    pub prefix_schema: Option<OutputSchema>,
    /// Stable key grouping requests that share a prompt prefix, sent as
    /// `prompt_cache_key` only to providers that route prompt-cache hits by it.
    pub prompt_cache_key: Option<String>,
    /// Requested reasoning depth, if supported by the model.
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Structured-output mode of this request in place of the provider's
    /// own: that mode or its fallback (see
    /// [`crate::Router::structured_output_fallback`]); any other fails the
    /// request with [`ModelError::UnsupportedGeneration`] before sending it.
    pub structured_output: Option<StructuredOutputMode>,
}

/// One provider-neutral request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelRequest {
    /// Explicit `provider/model` identifier; the model may contain `/`.
    pub model: String,
    /// Model operation.
    pub task: Task,
    /// JSON Schema output contract, or `None` for a plain-text final answer.
    pub response_format: Option<JsonSchemaFormat>,
    /// Generation settings.
    pub options: GenerationOptions,
}

impl ModelRequest {
    /// Creates a chat request whose final answer must match a JSON Schema.
    pub fn chat(
        model: impl Into<String>,
        messages: Vec<ModelMessage>,
        tools: Vec<ToolDefinition>,
        response_format: JsonSchemaFormat,
    ) -> Self {
        Self {
            model: model.into(),
            task: Task::Chat(ChatRequest { messages, tools }),
            response_format: Some(response_format),
            options: GenerationOptions::default(),
        }
    }

    /// Creates a chat request whose final answer is plain text, returned as
    /// [`Completion::Text`].
    pub fn text_chat(
        model: impl Into<String>,
        messages: Vec<ModelMessage>,
        tools: Vec<ToolDefinition>,
    ) -> Self {
        Self {
            model: model.into(),
            task: Task::Chat(ChatRequest { messages, tools }),
            response_format: None,
            options: GenerationOptions::default(),
        }
    }

    /// Returns the conversation messages.
    pub fn messages(&self) -> &[ModelMessage] {
        match &self.task {
            Task::Chat(chat) => &chat.messages,
        }
    }

    /// Returns advertised function definitions.
    pub fn tools(&self) -> &[ToolDefinition] {
        match &self.task {
            Task::Chat(chat) => &chat.tools,
        }
    }

    /// Returns the JSON Schema of a structured request, or `None` when the
    /// final answer is plain text.
    pub fn schema(&self) -> Option<&OutputSchema> {
        self.response_format.as_ref().map(JsonSchemaFormat::schema)
    }

    /// Returns requested reasoning effort.
    pub fn model_reasoning_effort(&self) -> Option<ReasoningEffort> {
        self.options.reasoning_effort
    }
}

/// Provider response metadata.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct CompletionMetadata {
    /// How the request reached its response, `None` when it was not
    /// measured; absent from metadata recorded before it was. Boxed so that
    /// metadata stays small.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delivery: Option<Box<Delivery>>,
    /// Output characters each of the request's discarded responses had
    /// streamed, in the order of `discarded_usage`; `None` when none is
    /// known, and absent from metadata recorded before they were counted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    discarded_output_chars: Option<Box<[Option<u64>]>>,
    /// Usage of the request's discarded responses, one entry each, without
    /// counts for a response that reported none; `None` without any
    /// discarded response, and absent from metadata recorded before they
    /// were counted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    discarded_usage: Option<Box<[CompletionUsage]>>,
    finish_reason: String,
    response_id: Option<String>,
    response_model: Option<String>,
    system_fingerprint: Option<String>,
    /// Boxed so that metadata, and every event carrying it, stays small.
    usage: Option<Box<CompletionUsage>>,
}

impl CompletionMetadata {
    /// Creates metadata for a completion that finished for `finish_reason`,
    /// without identifiers or usage; the `with_` setters add them.
    pub fn new(finish_reason: impl Into<String>) -> Self {
        Self {
            delivery: None,
            discarded_output_chars: None,
            discarded_usage: None,
            finish_reason: finish_reason.into(),
            response_id: None,
            response_model: None,
            system_fingerprint: None,
            usage: None,
        }
    }

    /// Returns this metadata with the provider response identifier.
    #[must_use]
    pub fn with_response_id(mut self, response_id: Option<String>) -> Self {
        self.response_id = response_id;

        self
    }

    /// Returns this metadata with the resolved response model.
    #[must_use]
    pub fn with_response_model(mut self, response_model: Option<String>) -> Self {
        self.response_model = response_model;

        self
    }

    /// Returns this metadata with the provider fingerprint.
    #[must_use]
    pub fn with_system_fingerprint(mut self, system_fingerprint: Option<String>) -> Self {
        self.system_fingerprint = system_fingerprint;

        self
    }

    /// Returns this metadata with token usage.
    #[must_use]
    pub fn with_usage(mut self, usage: Option<CompletionUsage>) -> Self {
        self.usage = usage.map(Box::new);

        self
    }

    /// Returns this metadata with the usage of the request's discarded
    /// responses, read by [`Self::discarded_usage`], in place of any
    /// discarded responses it held; how much each had streamed is unknown.
    #[must_use]
    pub fn with_discarded_usage(mut self, discarded_usage: Vec<CompletionUsage>) -> Self {
        self.discarded_output_chars = None;
        self.discarded_usage =
            (!discarded_usage.is_empty()).then(|| discarded_usage.into_boxed_slice());

        self
    }

    /// Returns this metadata with the request's discarded responses, read
    /// by [`Self::discarded_responses`], in place of any it held.
    #[must_use]
    pub fn with_discarded_responses(mut self, discarded: Vec<DiscardedResponse>) -> Self {
        let (output_chars, usage): (Vec<_>, Vec<_>) = discarded
            .into_iter()
            .map(|response| (response.output_chars, response.usage.unwrap_or_default()))
            .unzip();
        self.discarded_output_chars = output_chars
            .iter()
            .any(Option::is_some)
            .then(|| output_chars.into_boxed_slice());
        self.discarded_usage = (!usage.is_empty()).then(|| usage.into_boxed_slice());

        self
    }

    /// Returns this metadata with how the request reached its response,
    /// read by [`Self::attempts`], [`Self::retry_wait`], and
    /// [`Self::time_to_first_output`]: the times it was sent, the first
    /// included, the time waited between them, and how long the attempt
    /// that answered took to start its streamed output, if it streamed.
    #[must_use]
    pub fn with_delivery(
        mut self,
        attempts: u32,
        retry_wait: Duration,
        time_to_first_output: Option<Duration>,
    ) -> Self {
        self.set_delivery(Delivery {
            attempts,
            retry_wait,
            time_to_first_output,
        });

        self
    }

    /// Returns how many times the request was sent until this response,
    /// the first included: `1` for a request that was not retried. Every
    /// retried failure counts, whether its connection failed, its provider
    /// answered with a retried status such as a rate limit, or its response
    /// was discarded. `None` when it was not measured, as in metadata
    /// recorded before it was.
    pub fn attempts(&self) -> Option<u32> {
        self.delivery.as_ref().map(|delivery| delivery.attempts)
    }

    /// Returns the time the request waited between its attempts in total,
    /// on rate-limit resets and retry backoff; zero for a request that was
    /// not retried. `None` when it was not measured.
    pub fn retry_wait(&self) -> Option<Duration> {
        self.delivery.as_ref().map(|delivery| delivery.retry_wait)
    }

    /// Returns the time from sending the attempt that answered until its
    /// response's output started streaming: its first stream event that
    /// starts or continues text, reasoning, or a tool call, past the events
    /// that only announce the response. Earlier attempts and the waits
    /// between them are not part of it. `None` for a response that did not
    /// stream, such as the one JSON body of a server that ignores `stream`,
    /// for a stream that carried no output, and when it was not measured.
    pub fn time_to_first_output(&self) -> Option<Duration> {
        self.delivery
            .as_ref()
            .and_then(|delivery| delivery.time_to_first_output)
    }

    /// Returns the usage of each of the request's discarded responses, as
    /// [`Self::discarded_responses`] lists them, in order. A response that
    /// reported no usage has an entry without counts, so its tokens are
    /// unknown, not zero. [`Self::usage`] counts none of it, so a request's
    /// whole usage is both together.
    pub fn discarded_usage(&self) -> &[CompletionUsage] {
        self.discarded_usage.as_deref().unwrap_or_default()
    }

    /// Returns each response to the same request that was discarded, in
    /// order: one its provider failed inside the stream and that was sent
    /// again, when it reported usage or had started its output, and the
    /// response a failed request ended with when that had started its
    /// output and reported no usage, such as a stream that dropped or was
    /// stopped for repeating itself. A response its provider failed with
    /// usage that ended the request is not listed: [`Self::usage`] is its
    /// usage.
    pub fn discarded_responses(&self) -> Vec<DiscardedResponse> {
        let output_chars = self.discarded_output_chars.as_deref().unwrap_or_default();

        self.discarded_usage()
            .iter()
            .enumerate()
            .map(|(index, usage)| DiscardedResponse {
                output_chars: output_chars.get(index).copied().flatten(),
                usage: (*usage != CompletionUsage::default()).then_some(*usage),
            })
            .collect()
    }

    /// Returns the normalized finish reason.
    pub fn finish_reason(&self) -> &str {
        &self.finish_reason
    }

    /// Returns the provider response identifier.
    pub fn response_id(&self) -> Option<&str> {
        self.response_id.as_deref()
    }

    /// Returns the resolved response model.
    pub fn response_model(&self) -> Option<&str> {
        self.response_model.as_deref()
    }

    /// Returns the provider fingerprint, if reported.
    pub fn system_fingerprint(&self) -> Option<&str> {
        self.system_fingerprint.as_deref()
    }

    /// Returns token usage, if reported.
    pub fn usage(&self) -> Option<&CompletionUsage> {
        self.usage.as_deref()
    }

    /// Returns this metadata finished for `finish_reason` instead.
    #[must_use]
    pub(crate) fn with_finish_reason(mut self, finish_reason: &str) -> Self {
        self.finish_reason = finish_reason.to_string();

        self
    }

    /// Records how the request reached its response.
    pub(crate) fn set_delivery(&mut self, delivery: Delivery) {
        self.delivery = Some(Box::new(delivery));
    }
}

/// How one request reached its response, as the transport measured it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub(crate) struct Delivery {
    /// Times the request was sent, the first included.
    pub(crate) attempts: u32,
    /// Time waited between the attempts in total.
    pub(crate) retry_wait: Duration,
    /// Time from sending the attempt that answered until its streamed
    /// output started, or `None` when it did not stream any.
    pub(crate) time_to_first_output: Option<Duration>,
}

/// One response to a request that was discarded after its provider began
/// answering, as [`CompletionMetadata::discarded_responses`] lists them. The
/// provider may have charged for it either way.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DiscardedResponse {
    output_chars: Option<u64>,
    usage: Option<CompletionUsage>,
}

impl DiscardedResponse {
    /// Creates a discarded response that reported `usage` and had streamed
    /// `output_chars` characters of output, each `None` when unknown.
    pub fn new(usage: Option<CompletionUsage>, output_chars: Option<u64>) -> Self {
        Self {
            output_chars,
            usage,
        }
    }

    /// Returns the characters of answer text, reasoning, and tool-call
    /// arguments the response had streamed when it was discarded, which
    /// sizes the output its provider generated at least; `None` when it was
    /// not counted, as in metadata recorded before it was. It is no token
    /// count.
    pub fn output_chars(&self) -> Option<u64> {
        self.output_chars
    }

    /// Returns the usage the provider reported for the response, or `None`
    /// when it reported none: its tokens and charge are then unknown, not
    /// zero.
    pub fn usage(&self) -> Option<CompletionUsage> {
        self.usage
    }
}

/// Provider-reported token counts, with the amount the endpoint charged
/// when it reports one.
///
/// [`Self::default`] reports no counts; the `with_` setters add each one.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
pub struct CompletionUsage {
    cache_hit: Option<u64>,
    cache_miss: Option<u64>,
    /// Absent from usage recorded before providers reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cache_write: Option<u64>,
    /// Absent from usage recorded before endpoints' charges were read, and
    /// for an endpoint that reports none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cost_micro_usd: Option<u64>,
    input: Option<u64>,
    output: Option<u64>,
    reasoning: Option<u64>,
    total: Option<u64>,
}

impl CompletionUsage {
    /// Returns these counts with `cache_hit` cached input tokens.
    #[must_use]
    pub fn with_cache_hit_tokens(mut self, cache_hit: Option<u64>) -> Self {
        self.cache_hit = cache_hit;

        self
    }

    /// Returns these counts with `cache_miss` non-cached input tokens.
    #[must_use]
    pub fn with_cache_miss_tokens(mut self, cache_miss: Option<u64>) -> Self {
        self.cache_miss = cache_miss;

        self
    }

    /// Returns these counts with `input` input tokens in all.
    #[must_use]
    pub fn with_input_tokens(mut self, input: Option<u64>) -> Self {
        self.input = input;

        self
    }

    /// Returns these counts with `output` output tokens.
    #[must_use]
    pub fn with_output_tokens(mut self, output: Option<u64>) -> Self {
        self.output = output;

        self
    }

    /// Returns these counts with `reasoning` reasoning tokens, which are
    /// part of the output.
    #[must_use]
    pub fn with_reasoning_tokens(mut self, reasoning: Option<u64>) -> Self {
        self.reasoning = reasoning;

        self
    }

    /// Returns these counts with `total` tokens in all.
    #[must_use]
    pub fn with_total_tokens(mut self, total: Option<u64>) -> Self {
        self.total = total;

        self
    }

    /// Returns these counts with `cache_write` input tokens written to the
    /// provider's prompt cache, which are part of the input and of the
    /// non-cached input.
    #[must_use]
    pub fn with_cache_write_tokens(mut self, cache_write: Option<u64>) -> Self {
        self.cache_write = cache_write;

        self
    }

    /// Returns these counts with the `cost_micro_usd` the endpoint reported
    /// it charged for the response, in micro-USD.
    #[must_use]
    pub fn with_cost_micro_usd(mut self, cost_micro_usd: Option<u64>) -> Self {
        self.cost_micro_usd = cost_micro_usd;

        self
    }

    /// Returns the amount the endpoint reported it charged for the response,
    /// in micro-USD, one millionth of a US dollar. Gateways such as
    /// `OpenRouter` report it as `usage.cost` on Chat Completions, and the
    /// number is taken to be US dollars; it need not be the whole charge,
    /// such as a gateway's fee on a request billed to the user's own
    /// provider key. `None` for an endpoint that reports no charge.
    pub fn cost_micro_usd(self) -> Option<u64> {
        self.cost_micro_usd
    }

    /// Returns cached input tokens.
    pub fn cache_hit_tokens(self) -> Option<u64> {
        self.cache_hit
    }

    /// Returns non-cached input tokens.
    pub fn cache_miss_tokens(self) -> Option<u64> {
        self.cache_miss
    }

    /// Returns input tokens written to the provider's prompt cache, when the
    /// provider reports them.
    pub fn cache_write_tokens(self) -> Option<u64> {
        self.cache_write
    }

    /// Returns all input tokens.
    pub fn input_tokens(self) -> Option<u64> {
        self.input
    }

    /// Returns output tokens.
    pub fn output_tokens(self) -> Option<u64> {
        self.output
    }

    /// Returns reasoning tokens.
    pub fn reasoning_tokens(self) -> Option<u64> {
        self.reasoning
    }

    /// Returns total tokens.
    pub fn total_tokens(self) -> Option<u64> {
        self.total
    }
}

/// Final output or intermediate function calls.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Completion {
    /// Schema-validated terminal output.
    Output {
        /// Validated JSON value.
        value: Value,
        /// Provider response metadata.
        metadata: CompletionMetadata,
        /// Provider reasoning required for continuation.
        reasoning_content: Option<String>,
    },
    /// Plain-text terminal output of a request without a response format.
    Text {
        /// Assistant text, bounded like structured output.
        text: String,
        /// Provider response metadata.
        metadata: CompletionMetadata,
        /// Provider reasoning required for continuation.
        reasoning_content: Option<String>,
    },
    /// Function calls requiring caller execution.
    ToolCalls {
        /// Validated function calls.
        calls: Vec<ToolCall>,
        /// Provider response metadata.
        metadata: CompletionMetadata,
    },
    /// A response the provider stopped before it finished, at its
    /// output-token limit or on a paused turn, as far as it got. The
    /// metadata's finish reason names the stop. Nothing in it is validated
    /// as a final answer, and its calls must not run: the call the stop cut
    /// short carries `{}` as its arguments.
    Truncated {
        /// Calls the response started, in order.
        calls: Vec<ToolCall>,
        /// Provider response metadata.
        metadata: CompletionMetadata,
        /// Provider reasoning required for continuation, or `None` when
        /// the stop cut the reasoning itself short.
        reasoning_content: Option<String>,
        /// Assistant text, or the raw JSON of a structured answer, written
        /// before the stop; bounded like structured output.
        text: String,
    },
}

crate::define_model_response_error! {
    /// Failure to complete a model request.
    pub enum ModelError {
        /// Failure associated with a decoded provider completion.
        #[error("{source}")]
        WithMetadata {
            /// Metadata retained for usage and telemetry on failed responses.
            metadata: Box<CompletionMetadata>,
            /// Classified response error.
            #[source]
            source: Box<ModelError>,
        },
        /// The model identifier is not `provider/model`.
        #[error("model identifier must be provider/model")]
        InvalidModelId,
        /// No specification serves the requested model: its provider is
        /// unknown, or every specification of that provider is restricted to
        /// other models.
        #[error("no provider specification serves the requested model")]
        NoProviderSpec,
        /// The provider specification cannot send a request.
        #[error("provider specification is invalid: {reason}")]
        InvalidProviderConfig {
            /// The field that failed and why.
            reason: String,
        },
        /// JSON Schema response format name was invalid.
        #[error("response format name must contain 1-128 bytes")]
        InvalidResponseFormatName,
    }
}

impl ModelError {
    /// Returns a stable category for telemetry and callers.
    pub fn error_class(&self) -> ErrorClass {
        match self {
            Self::WithMetadata { source, .. } => source.error_class(),
            Self::Request(source) => {
                if let Some(error) = source.downcast_ref::<ProviderRequestError>() {
                    if error.rejection.context_overflow {
                        ErrorClass::ContextOverflow
                    } else {
                        ErrorClass::Provider
                    }
                } else {
                    source
                        .downcast_ref::<ClassifiedRequestError>()
                        .map_or(ErrorClass::Request, |error| error.class)
                }
            }
            Self::InvalidResponse | Self::IncompleteResponse { .. } => ErrorClass::InvalidResponse,
            Self::ResponseBodyTooLarge | Self::ResponseContentTooLarge => {
                ErrorClass::ResponseTooLarge
            }
            Self::UnsupportedOutputSchema { .. } | Self::UnsupportedGeneration { .. } => {
                ErrorClass::UnsupportedOutput
            }
            Self::UnsupportedImageInput { .. } => ErrorClass::UnsupportedInput,
            Self::InvalidJson { .. } | Self::SchemaViolation { .. } | Self::RepetitiveOutput => {
                ErrorClass::InvalidOutput
            }
            Self::MissingToolCall
            | Self::InvalidToolCallId
            | Self::DuplicateToolCallId { .. }
            | Self::TerminalResponseWithToolCalls
            | Self::UnsupportedToolType { .. }
            | Self::UnsupportedToolName { .. }
            | Self::InvalidToolArguments { .. } => ErrorClass::InvalidToolCall,
            Self::InvalidModelId
            | Self::NoProviderSpec
            | Self::InvalidProviderConfig { .. }
            | Self::InvalidResponseFormatName => ErrorClass::Request,
        }
    }

    /// Returns whether the provider rejected the request because its input
    /// exceeds the model's context window, so a smaller request may succeed.
    pub fn is_context_overflow(&self) -> bool {
        self.error_class() == ErrorClass::ContextOverflow
    }

    /// Returns the provider HTTP status when the request reached a provider,
    /// or, for a failure the provider reported inside a stream it answered
    /// with `200`, the status the failure's error type stands for, such as
    /// `529` for an Anthropic `overloaded_error` event, so it is handled as
    /// the same failure of an unstreamed request is.
    pub fn http_status(&self) -> Option<u16> {
        match self {
            Self::WithMetadata { source, .. } => source.http_status(),
            Self::Request(source) => source
                .downcast_ref::<ProviderRequestError>()
                .map(|error| error.status.as_u16())
                .or_else(|| {
                    source
                        .downcast_ref::<ClassifiedRequestError>()
                        .and_then(|error| error.http_status)
                }),
            _ => None,
        }
    }

    /// Returns the wait an unsuccessful HTTP response asked for: its
    /// `Retry-After`, sent as whole delta-seconds or an HTTP date, capped
    /// at the provider's [`crate::RetryPolicy::with_max_retry_after`], by
    /// default sixty seconds, or, for a `429`, the time until its rate
    /// limit resets, uncapped, as [`crate::RetryPolicy`] reads it.
    pub fn retry_after(&self) -> Option<Duration> {
        self.provider_rejection()
            .and_then(|rejection| rejection.retry_after)
    }

    /// Returns how many times the failed request was sent, the first
    /// included, so a request that failed once its retries ran out reports
    /// more than `1`. `None` for a failure before anything was sent, such
    /// as an invalid model identifier, and for one that is neither a
    /// request failure nor carries a response's metadata.
    pub fn attempts(&self) -> Option<u32> {
        self.delivery().map(|delivery| delivery.attempts)
    }

    /// Returns the time the failed request waited between its attempts in
    /// total, on rate-limit resets and retry backoff. `None` where
    /// [`Self::attempts`] is.
    pub fn retry_wait(&self) -> Option<Duration> {
        self.delivery().map(|delivery| delivery.retry_wait)
    }

    /// Returns whether the provider reported a spent quota or credit
    /// balance, which waiting does not fix: an HTTP `402`, or a `429` whose
    /// body carries a known quota marker.
    pub fn is_quota_exceeded(&self) -> bool {
        self.provider_rejection()
            .is_some_and(|rejection| rejection.quota_exceeded)
    }

    /// Consumes the error, preserving its underlying request source when
    /// present.
    pub fn into_source(self) -> Box<dyn Error + Send + Sync> {
        match self {
            Self::WithMetadata { source, .. } => source.into_source(),
            Self::Request(source) => source,
            error => Box::new(error),
        }
    }

    /// Returns metadata from a decoded completion that failed validation.
    pub fn metadata(&self) -> Option<&CompletionMetadata> {
        match self {
            Self::WithMetadata { metadata, .. } => Some(metadata.as_ref()),
            _ => None,
        }
    }

    /// Returns the underlying classified error without its metadata wrapper.
    pub fn root_cause(&self) -> &Self {
        match self {
            Self::WithMetadata { source, .. } => source.root_cause(),
            error => error,
        }
    }

    pub(crate) fn with_metadata(self, metadata: CompletionMetadata) -> Self {
        Self::WithMetadata {
            metadata: Box::new(metadata),
            source: Box::new(self),
        }
    }

    /// Returns this failure carrying the request's `discarded` responses,
    /// beside the metadata of the response it failed with, if any.
    pub(crate) fn with_discarded(self, discarded: Vec<DiscardedResponse>) -> Self {
        if discarded.is_empty() {
            return self;
        }
        let (metadata, source) = match self {
            Self::WithMetadata { metadata, source } => (*metadata, source),
            error => (
                CompletionMetadata::new(STREAM_FAILURE_REASON),
                Box::new(error),
            ),
        };

        Self::WithMetadata {
            metadata: Box::new(metadata.with_discarded_responses(discarded)),
            source,
        }
    }

    /// Returns this failure with how its request was delivered: in the
    /// metadata of the response it carries, if any, and on the request
    /// failure itself, read by [`Self::attempts`]. A failure without a
    /// response gains no metadata, so it is not read as a response that
    /// reported no usage.
    pub(crate) fn with_delivery(mut self, delivery: Delivery) -> Self {
        self.set_delivery(delivery);

        self
    }

    pub(crate) fn request(error: impl Error + Send + Sync + 'static) -> Self {
        Self::Request(Box::new(error))
    }

    pub(crate) fn provider_request(
        provider: &str,
        body: String,
        source: reqwest::Error,
        status: reqwest::StatusCode,
        rejection: ProviderRejection,
    ) -> Self {
        Self::Request(Box::new(ProviderRequestError {
            provider: provider.to_string(),
            body,
            delivery: None,
            rejection,
            source,
            status,
        }))
    }

    pub(crate) fn classified_request(
        error_type: ModelErrorType,
        http_status: Option<u16>,
        source: Box<dyn Error + Send + Sync>,
    ) -> Self {
        let class = match error_type {
            ModelErrorType::ContextOverflow => ErrorClass::ContextOverflow,
            ModelErrorType::InvalidProviderResponse => ErrorClass::InvalidProviderResponse,
            ModelErrorType::Provider => ErrorClass::Provider,
            ModelErrorType::Transport => ErrorClass::Transport,
        };
        Self::Request(Box::new(ClassifiedRequestError {
            class,
            delivery: None,
            http_status,
            rejection: None,
            source,
        }))
    }

    /// Returns a failure reported inside a response stream, classified as
    /// an unsuccessful response with `http_status` and `rejection` is.
    pub(crate) fn streamed_rejection(
        http_status: u16,
        rejection: ProviderRejection,
        source: Box<dyn Error + Send + Sync>,
    ) -> Self {
        let class = if rejection.context_overflow {
            ErrorClass::ContextOverflow
        } else {
            ErrorClass::Provider
        };

        Self::Request(Box::new(ClassifiedRequestError {
            class,
            delivery: None,
            http_status: Some(http_status),
            rejection: Some(rejection),
            source,
        }))
    }

    /// Records how the request was delivered wherever this failure keeps it.
    fn set_delivery(&mut self, delivery: Delivery) {
        match self {
            Self::WithMetadata { metadata, source } => {
                metadata.set_delivery(delivery);
                source.set_delivery(delivery);
            }
            Self::Request(source) => {
                if let Some(error) = source.downcast_mut::<ProviderRequestError>() {
                    error.delivery = Some(delivery);
                } else if let Some(error) = source.downcast_mut::<ClassifiedRequestError>() {
                    error.delivery = Some(delivery);
                }
            }
            _ => {}
        }
    }

    /// Returns how the failed request was delivered, when it was sent.
    fn delivery(&self) -> Option<Delivery> {
        match self {
            Self::WithMetadata { metadata, .. } => metadata.delivery.as_deref().copied(),
            Self::Request(source) => match source.downcast_ref::<ProviderRequestError>() {
                Some(error) => error.delivery,
                None => source
                    .downcast_ref::<ClassifiedRequestError>()
                    .and_then(|error| error.delivery),
            },
            _ => None,
        }
    }

    fn provider_rejection(&self) -> Option<&ProviderRejection> {
        match self {
            Self::WithMetadata { source, .. } => source.provider_rejection(),
            Self::Request(source) => source
                .downcast_ref::<ProviderRequestError>()
                .map(|error| &error.rejection)
                .or_else(|| {
                    source
                        .downcast_ref::<ClassifiedRequestError>()
                        .and_then(|error| error.rejection.as_ref())
                }),
            _ => None,
        }
    }
}

/// Stable failure category for provider-independent telemetry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorClass {
    /// Invalid request or client-side construction failure.
    Request,
    /// Network transport failed.
    Transport,
    /// Provider returned an unsuccessful HTTP response.
    Provider,
    /// Provider rejected the request because its input exceeds the model's
    /// context window.
    ContextOverflow,
    /// Provider response envelope was malformed.
    InvalidProviderResponse,
    /// Provider returned an unusable successful response.
    InvalidResponse,
    /// Schema is unsupported by this provider.
    UnsupportedOutput,
    /// Input modality is unsupported by this model.
    UnsupportedInput,
    /// Response exceeded a safety limit.
    ResponseTooLarge,
    /// Terminal JSON failed parsing or schema validation.
    InvalidOutput,
    /// Function call was missing, invalid, or unsupported.
    InvalidToolCall,
}

/// Stable failure class used by transport adapters.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ModelErrorType {
    /// A streamed response failed because its input exceeds the window.
    ContextOverflow,
    InvalidProviderResponse,
    /// A streamed response reported a provider failure after its `200`.
    Provider,
    Transport,
}

/// Provider-neutral result of decoding one provider response.
pub(crate) enum GeneratedResponse {
    Failed {
        error: ModelError,
        metadata: CompletionMetadata,
    },
    Output {
        metadata: CompletionMetadata,
        output: String,
        reasoning_content: Option<String>,
    },
    ToolCall {
        call: ToolCall,
        metadata: CompletionMetadata,
    },
    ToolCalls {
        calls: Vec<ToolCall>,
        metadata: CompletionMetadata,
    },
    Truncated {
        calls: Vec<ToolCall>,
        metadata: CompletionMetadata,
        reasoning_content: Option<String>,
        text: String,
    },
}

impl GeneratedResponse {
    pub(crate) fn failed(error: ModelError, metadata: CompletionMetadata) -> Self {
        Self::Failed { error, metadata }
    }

    /// Wraps decoded calls, keeping a single call as [`Self::ToolCall`].
    pub(crate) fn tool_calls(mut calls: Vec<ToolCall>, metadata: CompletionMetadata) -> Self {
        if calls.len() == 1 {
            Self::ToolCall {
                call: calls.remove(0),
                metadata,
            }
        } else {
            Self::ToolCalls { calls, metadata }
        }
    }

    /// Returns this response with how its request was delivered in its
    /// metadata.
    pub(crate) fn with_delivery(mut self, delivery: Delivery) -> Self {
        let (Self::Failed { metadata, .. }
        | Self::Output { metadata, .. }
        | Self::ToolCall { metadata, .. }
        | Self::ToolCalls { metadata, .. }
        | Self::Truncated { metadata, .. }) = &mut self;
        metadata.set_delivery(delivery);

        self
    }
}

/// Classification of an unsuccessful provider HTTP response, read from its
/// status, headers, and bounded body, or of a stream failure read from the
/// status its error type stands for and its code and message.
#[derive(Debug)]
pub(crate) struct ProviderRejection {
    /// The input exceeded the model's context window.
    pub(crate) context_overflow: bool,
    /// The account's quota or credit balance is spent.
    pub(crate) quota_exceeded: bool,
    /// Wait the provider asked for: its `Retry-After` capped by the retry
    /// policy, or a `429`'s reported reset in full.
    pub(crate) retry_after: Option<Duration>,
}

#[derive(Debug, Error)]
#[error(
    "{provider} returned HTTP {status}: {body}{}",
    Self::reset_note(*.status, .rejection.retry_after)
)]
struct ProviderRequestError {
    provider: String,
    body: String,
    /// How the rejected request was delivered, once its call ended.
    delivery: Option<Delivery>,
    rejection: ProviderRejection,
    #[source]
    source: reqwest::Error,
    status: reqwest::StatusCode,
}

impl ProviderRequestError {
    /// Returns the end of a `429`'s message that says when its rate limit
    /// resets, rounded up to the second, or nothing when the response
    /// reported no reset still ahead.
    fn reset_note(status: reqwest::StatusCode, reset: Option<Duration>) -> String {
        let seconds = reset
            .filter(|_| status == reqwest::StatusCode::TOO_MANY_REQUESTS)
            .map_or(0, |reset| {
                reset
                    .as_secs()
                    .saturating_add(u64::from(reset.subsec_nanos() > 0))
            });
        let wait = match seconds {
            0 => return String::new(),
            1..60 => format!("{seconds}s"),
            60..3_600 => format!("{}m {}s", seconds / 60, seconds % 60),
            _ => format!("{}h {}m", seconds / 3_600, seconds % 3_600 / 60),
        };

        format!("; the rate limit resets in {wait}")
    }
}

#[derive(Debug, Error)]
#[error("{source}")]
struct ClassifiedRequestError {
    class: ErrorClass,
    /// How the failed request was delivered, once its call ended.
    delivery: Option<Delivery>,
    http_status: Option<u16>,
    /// Classification of a streamed failure that names an HTTP status.
    rejection: Option<ProviderRejection>,
    #[source]
    source: Box<dyn Error + Send + Sync>,
}

pub(crate) fn ensure_unique_tool_call_ids(calls: &[ToolCall]) -> Result<(), ModelError> {
    let mut ids = HashSet::with_capacity(calls.len());
    for call in calls {
        if !ids.insert(call.id()) {
            return Err(ModelError::DuplicateToolCallId {
                id: schema::bounded_diagnostic(call.id()),
            });
        }
    }

    Ok(())
}

impl From<OutputValidationError> for ModelError {
    fn from(error: OutputValidationError) -> Self {
        match error {
            OutputValidationError::InvalidJson(reason) => Self::InvalidJson { reason },
            OutputValidationError::SchemaViolation { path, reason } => {
                Self::SchemaViolation { path, reason }
            }
            OutputValidationError::TooLarge => Self::ResponseContentTooLarge,
        }
    }
}

#[cfg(test)]
#[path = "model_test.rs"]
mod tests;
