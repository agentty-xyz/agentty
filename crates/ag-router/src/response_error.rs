//! Shared response-error declarations for router and harness boundaries.

/// Defines the common model-response failures while allowing each boundary to
/// retain its own additional variants and error classification methods.
///
/// Internal workspace plumbing; callers should use the concrete `ModelError`
/// types instead. Both invoking crates provide the `thiserror` derive.
#[doc(hidden)]
#[macro_export]
macro_rules! define_model_response_error {
    ($(#[$attribute:meta])* $visibility:vis enum $name:ident { $($extra:tt)* }) => {
        $(#[$attribute])*
        #[derive(Debug, thiserror::Error)]
        $visibility enum $name {
            /// Request construction or transport failed.
            #[error("model request failed: {0}")]
            Request(#[source] Box<dyn std::error::Error + Send + Sync>),
            /// No usable assistant response was returned.
            #[error("model returned no response content")]
            InvalidResponse,
            /// Provider response ended before completion for another reason
            /// than its output-token limit or a paused turn, such as a
            /// refusal or a content filter; built-in providers return a
            /// response those stopped as a truncated completion instead.
            #[error(
                "model response is incomplete: {reason}{}",
                .tail.as_ref().map_or_else(String::new, |tail| format!("; it ended with {tail:?}"))
            )]
            IncompleteResponse {
                /// Provider finish reason.
                reason: String,
                /// Bounded last part of a response cut short, which a custom
                /// model may report to diagnose a runaway response; built-in
                /// providers leave it `None`.
                tail: Option<String>,
            },
            /// Response body exceeded its bound.
            #[error("model response body exceeds the size limit")]
            ResponseBodyTooLarge,
            /// The provider cannot use the requested schema.
            #[error("provider cannot satisfy this output schema: {reason}")]
            UnsupportedOutputSchema {
                /// Provider limitation.
                reason: String,
            },
            /// The provider cannot apply the requested generation settings,
            /// such as an output-token bound it rejects.
            #[error("provider cannot apply these generation settings: {reason}")]
            UnsupportedGeneration {
                /// Provider limitation.
                reason: String,
            },
            /// The provider cannot use the requested image input.
            #[error("model does not support image input: {reason}")]
            UnsupportedImageInput {
                /// Model limitation.
                reason: String,
            },
            /// The streamed answer started repeating one short unit over a
            /// long stretch, so it was stopped before it finished, rather
            /// than left to run until its output-token bound.
            #[error("model output started repeating itself and was stopped")]
            RepetitiveOutput,
            /// Response content exceeded its bound.
            #[error("model response content exceeds the size limit")]
            ResponseContentTooLarge,
            /// Provider returned invalid JSON.
            #[error("model returned invalid JSON: {reason}")]
            InvalidJson {
                /// Bounded parser diagnostic.
                reason: String,
            },
            /// Provider output did not match the requested schema.
            #[error("model output violates the schema at {path}: {reason}")]
            SchemaViolation {
                /// Path to the invalid value.
                path: String,
                /// Bounded validator diagnostic.
                reason: String,
            },
            /// The provider did not include a required function call.
            #[error("model returned no tool call")]
            MissingToolCall,
            /// A function call identifier was invalid.
            #[error("model returned a blank or oversized tool call identifier")]
            InvalidToolCallId,
            /// Function call identifiers were not unique.
            #[error("model returned duplicate tool call identifier: {id}")]
            DuplicateToolCallId {
                /// Duplicate identifier.
                id: String,
            },
            /// Terminal output also contained function calls.
            #[error("model terminal response contained tool calls")]
            TerminalResponseWithToolCalls,
            /// Provider returned a non-function tool call.
            #[error("model requested unsupported tool type: {kind}")]
            UnsupportedToolType {
                /// Unsupported wire type.
                kind: String,
            },
            /// Provider returned an empty function name, so the call could not
            /// be answered or replayed.
            #[error("model requested unsupported tool: {name}")]
            UnsupportedToolName {
                /// Function name.
                name: String,
            },
            /// Function arguments were invalid.
            #[error("model returned invalid tool arguments: {reason}")]
            InvalidToolArguments {
                /// Bounded parser diagnostic.
                reason: String,
            },
            $($extra)*
        }
    };
}
