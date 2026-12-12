//! Generic function tools advertised to a model.

use std::fmt;

use serde_json::Value;

use crate::model::ModelError;
use crate::schema;

/// One function the model may call.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolDefinition {
    description: String,
    name: String,
    parameters: Value,
}

impl ToolDefinition {
    /// Creates a generic function definition.
    pub fn new(name: impl Into<String>, description: impl Into<String>, parameters: Value) -> Self {
        Self {
            description: description.into(),
            name: name.into(),
            parameters,
        }
    }

    /// Returns the function description.
    pub fn description(&self) -> &str {
        &self.description
    }

    /// Returns the function name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the JSON Schema for function arguments.
    pub fn parameters(&self) -> &Value {
        &self.parameters
    }
}

/// Key of the JSON object that carries malformed arguments on the wire.
///
/// Chat Completions providers reject a replayed assistant tool call whose
/// arguments are not a JSON object, so malformed text is sent wrapped in an
/// object under this key instead of verbatim.
const MALFORMED_ARGUMENTS_KEY: &str = "malformed_arguments";

/// Opaque signature a provider attached to one tool call, such as the
/// thought signature Gemini's thinking models attach to their function calls,
/// bound to where it came from: the identifier of the provider specification
/// (see [`crate::ProviderSpec::id`]), the model, and the server's origin
/// (see [`Self::origin`]).
///
/// The provider expects it back, unchanged, on the call it came with in every
/// later request of the conversation. It is replayed only over Chat
/// Completions, and only to a request whose specification identifier, model,
/// and origin all match, so a server or model sharing a specification
/// identifier, as local servers and gateways do, never receives another's
/// signature; every other request leaves it out. Its value is redacted from
/// debug output.
#[derive(Clone, Eq, PartialEq)]
pub struct ThoughtSignature {
    model: String,
    origin: String,
    provider: String,
    value: String,
}

impl ThoughtSignature {
    /// Creates the signature `value` that `model`, served by the provider
    /// specification identified by `provider` at the server `origin`
    /// identifies, returned. `origin` is in the form [`Self::origin`]
    /// describes.
    pub fn new(
        provider: impl Into<String>,
        model: impl Into<String>,
        origin: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        Self {
            model: model.into(),
            origin: origin.into(),
            provider: provider.into(),
            value: value.into(),
        }
    }

    /// Returns the identifier of the provider specification that returned
    /// the signature.
    pub fn provider(&self) -> &str {
        &self.provider
    }

    /// Returns the model that returned the signature.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Returns the server that returned the signature as the lowercase hex
    /// SHA-256 digest of its specification's parsed base URL with any
    /// trailing `/` trimmed, so it is recorded without the URL, whose path
    /// may carry a gateway token.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// Returns the signature exactly as the provider sent it.
    pub fn value(&self) -> &str {
        &self.value
    }
}

impl fmt::Debug for ThoughtSignature {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ThoughtSignature")
            .field("model", &self.model)
            .field("origin", &self.origin)
            .field("provider", &self.provider)
            .field("value", &"[REDACTED]")
            .finish()
    }
}

/// Opaque reasoning state a provider returned on the assistant message that
/// carried a step's tool calls, such as the `reasoning_details` array
/// `OpenRouter` returns for reasoning models, bound to where it came from in
/// the same way as a [`ThoughtSignature`]: the identifier of the provider
/// specification, the model, and the server's origin.
///
/// The provider expects the array back, unchanged and in order, on that
/// assistant message in every later request of the conversation. It is
/// replayed only over Chat Completions, and only to a request whose
/// specification identifier, model, and origin all match; every other request
/// leaves it out. Debug output shows how many entries it holds and their
/// `type`s, never their content.
#[derive(Clone, Eq, PartialEq)]
pub struct ReasoningDetails {
    /// Length of `value` as compact JSON text, measured once.
    json_bytes: usize,
    model: String,
    origin: String,
    provider: String,
    value: Value,
}

impl ReasoningDetails {
    /// Creates the reasoning state `value`, the JSON array the provider sent,
    /// that `model`, served by the provider specification identified by
    /// `provider` at the server `origin` identifies, returned. `origin` is in
    /// the form [`ThoughtSignature::origin`] describes.
    pub fn new(
        provider: impl Into<String>,
        model: impl Into<String>,
        origin: impl Into<String>,
        value: Value,
    ) -> Self {
        Self {
            json_bytes: value.to_string().len(),
            model: model.into(),
            origin: origin.into(),
            provider: provider.into(),
            value,
        }
    }

    /// Returns the length in bytes of the reasoning state as compact JSON
    /// text, as it is sent and stored.
    pub fn json_bytes(&self) -> usize {
        self.json_bytes
    }

    /// Returns the identifier of the provider specification that returned
    /// the reasoning state.
    pub fn provider(&self) -> &str {
        &self.provider
    }

    /// Returns the model that returned the reasoning state.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Returns the server that returned the reasoning state, in the form
    /// [`ThoughtSignature::origin`] describes.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// Returns the reasoning state as the provider sent it: its entries, in
    /// order, with their fields and values unchanged.
    pub fn value(&self) -> &Value {
        &self.value
    }
}

/// Shows the entry count and each entry's `type`, which tell why a replay
/// was rejected, and redacts the content: `text`, `summary`, `data`, and
/// `signature` never appear. An entry without a string `type` shows as
/// `None`.
impl fmt::Debug for ReasoningDetails {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let entries = self.value.as_array().map_or(&[][..], Vec::as_slice);
        let types = entries
            .iter()
            .map(|entry| entry.get("type").and_then(Value::as_str))
            .collect::<Vec<_>>();

        formatter
            .debug_struct("ReasoningDetails")
            .field("entries", &entries.len())
            .field("json_bytes", &self.json_bytes)
            .field("model", &self.model)
            .field("origin", &self.origin)
            .field("provider", &self.provider)
            .field("types", &types)
            .finish_non_exhaustive()
    }
}

/// One model-requested function call. Execution belongs to the caller.
///
/// A call whose arguments are not a JSON object is kept with its raw text and
/// decoding failure, so the caller can answer it with an error result and
/// replay it in later requests.
#[derive(Clone, Eq, PartialEq)]
pub struct ToolCall {
    arguments: Arguments,
    arguments_json: String,
    assistant_text: Option<String>,
    id: String,
    name: String,
    reasoning_content: Option<String>,
    /// Boxed, as most calls carry none, so messages holding a call stay small.
    reasoning_details: Option<Box<ReasoningDetails>>,
    /// Boxed, as most calls carry none, so messages holding a call stay small.
    thought_signature: Option<Box<ThoughtSignature>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Arguments {
    Object(Value),
    Malformed { reason: String },
}

impl fmt::Debug for ToolCall {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ToolCall")
            .field("arguments", &self.arguments)
            .field("arguments_json", &self.arguments_json)
            .field(
                "assistant_text",
                &self.assistant_text.as_ref().map(|_| "[REDACTED]"),
            )
            .field("id", &self.id)
            .field("name", &self.name)
            .field(
                "reasoning_content",
                &self.reasoning_content.as_ref().map(|_| "[REDACTED]"),
            )
            .field("reasoning_details", &self.reasoning_details)
            .field("thought_signature", &self.thought_signature)
            .finish()
    }
}

impl ToolCall {
    /// Validates and decodes one function call.
    ///
    /// Arguments that are not a JSON object are kept verbatim as malformed
    /// rather than rejected; see [`Self::malformed_reason`]. A call to a
    /// function the request did not advertise is kept too, so the caller can
    /// answer it with a correctable result. A name that is not a valid
    /// function name (see [`is_valid_function_name`]), such as the dotted
    /// `container.exec` some models emit, is kept under a replayable name:
    /// each other character becomes `_` and the name is cut to 64 characters.
    ///
    /// # Errors
    /// Returns a typed error for an invalid call identifier, an empty
    /// function name, or oversized arguments or reasoning.
    pub fn from_json(
        id: String,
        name: &str,
        arguments: &str,
        reasoning_content: Option<String>,
    ) -> Result<Self, ModelError> {
        if id.trim().is_empty() || id.len() > 1024 {
            return Err(ModelError::InvalidToolCallId);
        }
        let Some(name) = replayable_function_name(name) else {
            return Err(ModelError::UnsupportedToolName {
                name: String::new(),
            });
        };
        schema::ensure_content_size(arguments).map_err(ModelError::from)?;
        if let Some(reasoning_content) = &reasoning_content {
            schema::ensure_content_size(reasoning_content).map_err(ModelError::from)?;
        }
        let arguments_json = arguments.to_string();
        let arguments = match serde_json::from_str::<Value>(arguments) {
            Ok(value) if value.is_object() => Arguments::Object(value),
            Ok(_) => Arguments::Malformed {
                reason: "function arguments must be a JSON object".to_string(),
            },
            Err(error) => Arguments::Malformed {
                reason: schema::bounded_diagnostic(error),
            },
        };

        Ok(Self {
            arguments,
            arguments_json,
            assistant_text: None,
            id,
            name,
            reasoning_content,
            reasoning_details: None,
            thought_signature: None,
        })
    }

    /// Attaches the assistant text the model wrote beside its calls, such as
    /// running notes on what it found so far. Text that is empty or only
    /// whitespace is not kept.
    ///
    /// A response's text belongs to its first call, like its reasoning, and
    /// is replayed as the `content` of that assistant tool-call message.
    ///
    /// # Errors
    /// Returns [`ModelError::ResponseContentTooLarge`] for oversized text.
    pub fn with_assistant_text(mut self, text: Option<String>) -> Result<Self, ModelError> {
        if let Some(text) = &text {
            schema::ensure_content_size(text).map_err(ModelError::from)?;
        }
        self.assistant_text = text.filter(|text| !text.trim().is_empty());

        Ok(self)
    }

    /// Attaches the signature the provider returned with this call, to be
    /// replayed with it (see [`ThoughtSignature`]). A signature whose value
    /// is empty is not kept.
    ///
    /// # Errors
    /// Returns [`ModelError::ResponseContentTooLarge`] for an oversized
    /// signature.
    pub fn with_thought_signature(
        mut self,
        signature: Option<ThoughtSignature>,
    ) -> Result<Self, ModelError> {
        if let Some(signature) = &signature {
            schema::ensure_content_size(signature.value()).map_err(ModelError::from)?;
        }
        self.thought_signature = signature
            .filter(|signature| !signature.value().is_empty())
            .map(Box::new);

        Ok(self)
    }

    /// Attaches the reasoning state the provider returned on the assistant
    /// message carrying this call, to be replayed on that message (see
    /// [`ReasoningDetails`]). Like reasoning, it belongs to a response's first
    /// call. A value that is not a nonempty JSON array is not kept.
    ///
    /// # Errors
    /// Returns [`ModelError::ResponseContentTooLarge`] for reasoning state
    /// whose JSON text is oversized.
    pub fn with_reasoning_details(
        mut self,
        details: Option<ReasoningDetails>,
    ) -> Result<Self, ModelError> {
        // The whole array is kept or the call fails: a partial array would
        // not be the state the provider returned.
        if details
            .as_ref()
            .is_some_and(|details| details.json_bytes > schema::RESPONSE_CONTENT_LIMIT_BYTES)
        {
            return Err(ModelError::ResponseContentTooLarge);
        }
        self.reasoning_details = details
            .filter(|details| {
                details
                    .value
                    .as_array()
                    .is_some_and(|array| !array.is_empty())
            })
            .map(Box::new);

        Ok(self)
    }

    /// Returns the parsed arguments object, or `None` when the arguments
    /// were malformed.
    pub fn arguments(&self) -> Option<&Value> {
        match &self.arguments {
            Arguments::Object(value) => Some(value),
            Arguments::Malformed { .. } => None,
        }
    }

    /// Returns why the arguments are not a JSON object, or `None` when they
    /// parsed.
    pub fn malformed_reason(&self) -> Option<&str> {
        match &self.arguments {
            Arguments::Object(_) => None,
            Arguments::Malformed { reason, .. } => Some(reason),
        }
    }

    /// Returns the provider's call identifier.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Returns the function name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the arguments text exactly as the model sent it.
    pub fn arguments_json(&self) -> String {
        self.arguments_json.clone()
    }

    /// Returns the arguments sent when replaying this call to a provider:
    /// the original text when it is a JSON object, otherwise that text
    /// wrapped under [`MALFORMED_ARGUMENTS_KEY`].
    pub(crate) fn wire_arguments(&self) -> String {
        match &self.arguments {
            Arguments::Object(_) => self.arguments_json.clone(),
            Arguments::Malformed { .. } => {
                serde_json::json!({ MALFORMED_ARGUMENTS_KEY: self.arguments_json }).to_string()
            }
        }
    }

    /// Returns provider-specific reasoning content for history replay.
    pub fn reasoning_content(&self) -> Option<&str> {
        self.reasoning_content.as_deref()
    }

    /// Returns the assistant text written beside this call, if any.
    pub fn assistant_text(&self) -> Option<&str> {
        self.assistant_text.as_deref()
    }

    /// Returns the signature the provider returned with this call, if any.
    pub fn thought_signature(&self) -> Option<&ThoughtSignature> {
        self.thought_signature.as_deref()
    }

    /// Returns the signature replayed with this call to `model` through the
    /// provider specification identified by `provider` at the server
    /// `origin` identifies (see [`ThoughtSignature::origin`]): its own
    /// signature when all three match where it came from, never one another
    /// provider, server, or model returned.
    pub(crate) fn thought_signature_for(
        &self,
        provider: &str,
        model: &str,
        origin: &str,
    ) -> Option<&str> {
        self.thought_signature
            .as_deref()
            .filter(|signature| {
                signature.provider == provider
                    && signature.model == model
                    && signature.origin == origin
            })
            .map(ThoughtSignature::value)
    }

    /// Returns the reasoning state the provider returned on the assistant
    /// message carrying this call, if any.
    pub fn reasoning_details(&self) -> Option<&ReasoningDetails> {
        self.reasoning_details.as_deref()
    }

    /// Returns the reasoning state replayed on the assistant message carrying
    /// this call to `model` through the provider specification identified by
    /// `provider` at the server `origin` identifies: its own when all three
    /// match where it came from, never state another provider, server, or
    /// model returned.
    pub(crate) fn reasoning_details_for(
        &self,
        provider: &str,
        model: &str,
        origin: &str,
    ) -> Option<&Value> {
        self.reasoning_details
            .as_deref()
            .filter(|details| {
                details.provider == provider && details.model == model && details.origin == origin
            })
            .map(ReasoningDetails::value)
    }
}

/// Returns whether `name` is a function name every supported provider accepts
/// when the call is replayed: 1 to 64 ASCII letters, digits, `_`, or `-`.
pub fn is_valid_function_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// Returns `name` as a valid function name (see [`is_valid_function_name`]):
/// each character that is not an ASCII letter, digit, `_`, or `-` becomes
/// `_`, cut to 64 characters. Returns `None` for an empty name.
pub fn replayable_function_name(name: &str) -> Option<String> {
    (!name.is_empty()).then(|| {
        name.chars()
            .take(64)
            .map(|character| {
                if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
                    character
                } else {
                    '_'
                }
            })
            .collect()
    })
}

#[cfg(test)]
#[path = "tool_test.rs"]
mod tests;
