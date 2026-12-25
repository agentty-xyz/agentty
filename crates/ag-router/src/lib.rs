//! Provider-neutral routing for structured LLM chat requests over the Chat
//! Completions, `OpenAI` Responses, and Anthropic Messages wire APIs.
//!
//! A request names a `provider/model`, supplies a JSON Schema response format,
//! and receives either locally validated JSON or function calls for the caller
//! to execute. Each provider is a host-supplied [`ProviderSpec`]: a wire
//! protocol, endpoint, credentials, and request policy, with the built-in
//! providers available as [`preset`]s.
//!
//! Embeddings follow the same naming: an [`EmbeddingRequest`] names a
//! `provider/model` and carries texts, and an [`EmbeddingRouter`] answers with
//! one vector per text, the input-token usage, and the cost of a priced
//! [`EmbeddingModel`]. [`OpenAiEmbeddings`] serves `OpenAI`'s embedding
//! models and any server that implements its `POST /embeddings` API,
//! `LocalOnnxProvider`, behind the `local-onnx` feature, embeds in process
//! with an ONNX model, and `FakeEmbeddingProvider`, behind the `test-utils`
//! feature, serves host tests without network access.

mod anthropic;
mod anthropic_schema;
mod base_url;
mod call_id;
mod chat_completion;
pub mod chatgpt;
mod credential;
mod embedding;
mod exchange;
#[cfg(any(test, feature = "test-utils"))]
mod fake_embedding;
mod http;
mod input;
#[cfg(feature = "local-onnx")]
mod local_onnx;
mod local_server;
mod model;
mod openai_embedding;
pub mod preset;
mod provider;
mod provider_spec;
mod rate_limit;
mod reasoning;
mod repetition;
mod response_error;
mod responses;
mod retry;
mod schema;
mod stream;
mod template_text;
mod tool;
#[cfg(feature = "local-onnx")]
mod wordpiece;

pub use base_url::{InvalidBaseUrl, checked_base_url, is_direct_url, is_loopback_host};
pub use credential::CredentialSource;
pub use embedding::{
    EmbeddingError, EmbeddingModel, EmbeddingProvider, EmbeddingRequest, EmbeddingResponse,
    EmbeddingRouter, EmbeddingUsage, ProviderEmbeddings,
};
pub use exchange::flush_exchange_recordings;
#[cfg(any(test, feature = "test-utils"))]
pub use fake_embedding::FakeEmbeddingProvider;
pub use http::HttpClientError;
pub use input::{ImageContent, ImageMediaType, InputBlock, InputError, TurnInput};
#[cfg(feature = "local-onnx")]
pub use local_onnx::{LocalOnnxError, LocalOnnxFiles, LocalOnnxProvider};
pub use local_server::{
    LocalInventory, LocalModel, LocalServer, LocalServerError, LocalServerKind, RunningModel,
};
pub use model::{
    ChatRequest, Completion, CompletionMetadata, CompletionUsage, DiscardedResponse, ErrorClass,
    GenerationOptions, JsonSchemaFormat, ModelError, ModelMessage, ModelRequest, ReasoningEffort,
    Task,
};
pub use openai_embedding::OpenAiEmbeddings;
pub use provider::Router;
pub use provider_spec::{
    Auth, EffortNames, InstructionPlacement, MaxTokensField, ProviderSpec, ReasoningMapping,
    StructuredOutputMode, ThinkingOptions, WireProtocol,
};
pub use reasoning::{ReasoningView, reasoning_view};
pub use retry::{Jitter, RetryKind, RetryNotice, RetryObserver, RetryPolicy};
pub use schema::{
    OutputSchema, OutputSchemaError, OutputValidationError, RESPONSE_CONTENT_LIMIT_BYTES,
    bounded_diagnostic, ensure_content_size,
};
pub use stream::{DeltaObserver, ResponseDelta};
pub use tool::{
    ReasoningDetails, ThoughtSignature, ToolCall, ToolDefinition, is_valid_function_name,
    replayable_function_name,
};

/// Compiles the README's Rust examples as doctests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;
