//! Validated, provider-independent JSON Schemas for structured model output.

use std::fmt;
use std::io::{self, Write};
use std::sync::Arc;

use jsonschema::error::ValidationErrorKind;
use jsonschema::{Draft, PatternOptions, ReferencingError, Validator};
use serde_json::Value;
use thiserror::Error;

const DIAGNOSTIC_LIMIT_CHARS: usize = 512;
/// Characters [`response_tail`] keeps from the end of a response.
const RESPONSE_TAIL_LIMIT_CHARS: usize = 512;
const REGEX_DFA_LIMIT_BYTES: usize = 2 * 1024 * 1024;
const REGEX_SIZE_LIMIT_BYTES: usize = 256 * 1024;
const SCHEMA_LIMIT_BYTES: usize = 256 * 1024;
/// Maximum size of decoded model response content in bytes.
pub const RESPONSE_CONTENT_LIMIT_BYTES: usize = 2 * 1024 * 1024;
/// Lowercase opening and closing tags of the reasoning some models, such as
/// DeepSeek-R1 on a server that does not separate it, write into their
/// answer text.
const REASONING_TAGS: [(&str, &str); 2] = [("<think>", "</think>"), ("<thinking>", "</thinking>")];
/// The one property a schema must require for a plain-text reply to stand
/// as its value (see [`OutputSchema::parse_and_validate`]).
const TEXT_ANSWER_PROPERTY: &str = "answer";

/// A validated, provider-independent JSON Schema for model output.
#[derive(Clone)]
pub struct OutputSchema {
    schema: Value,
    /// Whether the schema requires exactly [`TEXT_ANSWER_PROPERTY`].
    text_answer: bool,
    validator: Arc<Validator>,
}

impl OutputSchema {
    /// Validates and compiles a JSON Schema for structured model output.
    ///
    /// # Errors
    ///
    /// Returns [`OutputSchemaError`] when the schema is oversized, references
    /// an external resource, or is outside the router's JSON Schema Draft
    /// 2020-12 safety profile.
    pub fn new(schema: Value) -> Result<Self, OutputSchemaError> {
        if schema.to_string().len() > SCHEMA_LIMIT_BYTES {
            return Err(OutputSchemaError::TooLarge);
        }

        let validator = jsonschema::options()
            .with_draft(Draft::Draft202012)
            .with_pattern_options(
                PatternOptions::regex()
                    .size_limit(REGEX_SIZE_LIMIT_BYTES)
                    .dfa_size_limit(REGEX_DFA_LIMIT_BYTES),
            )
            .build(&schema)
            .map_err(|error| {
                if matches!(
                    error.kind(),
                    ValidationErrorKind::Referencing(ReferencingError::Unretrievable { .. })
                ) {
                    return OutputSchemaError::ExternalReference;
                }

                OutputSchemaError::Invalid {
                    reason: bounded_diagnostic(error),
                }
            })?;
        let text_answer = schema
            .get("required")
            .and_then(Value::as_array)
            .is_some_and(|required| required.len() == 1 && required[0] == TEXT_ANSWER_PROPERTY);

        Ok(Self {
            schema,
            text_answer,
            validator: Arc::new(validator),
        })
    }

    /// Returns the underlying JSON Schema document.
    pub fn value(&self) -> &Value {
        &self.schema
    }

    /// Returns whether the schema explicitly allows an object at its root.
    pub fn has_object_root(&self) -> bool {
        let Some(schema_type) = self.schema.get("type") else {
            return false;
        };

        schema_type == "object"
            || schema_type
                .as_array()
                .is_some_and(|types| types.iter().any(|schema_type| schema_type == "object"))
    }

    /// Parses model content as one JSON object and validates it; the schema
    /// always applies. Forgiving of weak models, it first drops the
    /// `<think>…</think>` or `<thinking>…</thinking>` reasoning a model
    /// wrote before its answer, including a block whose opening tag the
    /// chat template supplied, and accepts an object wrapped in Markdown fences
    /// or surrounding prose when the embedded object parses and validates.
    /// Under a schema that requires only `answer`, a reply that does not
    /// attempt a JSON object, by starting with one or by wrapping one in
    /// prose, stands as `{"answer": <the trimmed reply>}` when that
    /// validates.
    ///
    /// # Errors
    /// Returns an error for oversized content, invalid JSON, or schema
    /// violations.
    pub fn parse_and_validate(&self, output: &str) -> Result<Value, OutputValidationError> {
        ensure_content_size(output)?;
        let output = strip_reasoning(output);
        let error = match serde_json::from_str::<Value>(output) {
            Ok(value) if value.is_object() => return self.validate(&value).map(|()| value),
            // A reply such as `42` parses as JSON, yet answers in plain text.
            Ok(value) => {
                return self
                    .text_answer(output)
                    .map_or_else(|| self.validate(&value).map(|()| value), Ok);
            }
            Err(error) => error,
        };
        let span = embedded_object(output);
        let embedded = span
            .and_then(|embedded| serde_json::from_str::<Value>(embedded).ok())
            .map(|value| self.validate(&value).map(|()| value));
        if let Some(Ok(value)) = embedded {
            return Ok(value);
        }
        // Prose around an object, malformed or violating the schema,
        // attempted one, so it is corrected.
        let text_answer = if span.is_some_and(begins_json_object) {
            None
        } else {
            self.text_answer(output)
        };

        text_answer.map_or_else(
            || {
                embedded.unwrap_or_else(|| {
                    Err(OutputValidationError::InvalidJson(invalid_json_diagnostic(
                        output, &error,
                    )))
                })
            },
            Ok,
        )
    }

    /// Validates a decoded JSON value, including its serialized size.
    ///
    /// # Errors
    /// Returns a schema or size violation.
    pub fn validate_value(&self, output: &Value) -> Result<(), OutputValidationError> {
        let mut writer = ContentSizeWriter { bytes_written: 0 };
        serde_json::to_writer(&mut writer, output).map_err(|_| OutputValidationError::TooLarge)?;
        self.validate(output)
    }

    /// Returns the plain-text `reply` as the value of a schema requiring
    /// only `answer`, or `None` for another schema, a blank reply, one
    /// attempting a JSON object, or a value the schema rejects.
    fn text_answer(&self, reply: &str) -> Option<Value> {
        let reply = reply.trim();
        if !self.text_answer || reply.is_empty() || attempts_json_object(reply) {
            return None;
        }
        let value = Value::Object(serde_json::Map::from_iter([(
            TEXT_ANSWER_PROPERTY.to_string(),
            Value::String(reply.to_string()),
        )]));

        self.validate(&value).is_ok().then_some(value)
    }

    fn validate(&self, value: &Value) -> Result<(), OutputValidationError> {
        if let Err(error) = self.validator.validate(value) {
            let path = match error.instance_path().as_str() {
                "" => "$".to_string(),
                path => bounded_diagnostic(path),
            };

            return Err(OutputValidationError::SchemaViolation {
                path,
                reason: bounded_diagnostic(error),
            });
        }

        Ok(())
    }
}

struct ContentSizeWriter {
    bytes_written: usize,
}

impl Write for ContentSizeWriter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if buffer.len() > RESPONSE_CONTENT_LIMIT_BYTES.saturating_sub(self.bytes_written) {
            return Err(io::ErrorKind::WriteZero.into());
        }
        self.bytes_written += buffer.len();

        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl fmt::Debug for OutputSchema {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OutputSchema")
            .field("schema", &self.schema)
            .finish_non_exhaustive()
    }
}

impl PartialEq for OutputSchema {
    fn eq(&self, other: &Self) -> bool {
        self.schema == other.schema
    }
}

impl Eq for OutputSchema {}

/// Failure returned while constructing a structured-output schema.
#[derive(Clone, Debug, Error, Eq, PartialEq)]
#[non_exhaustive]
pub enum OutputSchemaError {
    /// The serialized schema exceeds the router safety limit.
    #[error("output schema exceeds the size limit")]
    TooLarge,
    /// The schema references a resource outside its own document.
    #[error("output schema contains an external reference")]
    ExternalReference,
    /// The document is invalid or outside the router safety profile.
    #[error("invalid output schema: {reason}")]
    Invalid {
        /// Validator-provided reason the schema is invalid or unsupported.
        reason: String,
    },
}

/// Failure to decode or validate a model response.
#[derive(Debug, Eq, PartialEq)]
pub enum OutputValidationError {
    /// Response content was not JSON.
    InvalidJson(String),
    /// Decoded JSON failed schema validation.
    SchemaViolation {
        /// Path to the invalid value.
        path: String,
        /// Bounded validator diagnostic.
        reason: String,
    },
    /// Response content exceeded the size limit.
    TooLarge,
}

/// Returns `content` without the reasoning a model wrote into it before its
/// answer, in `<think>…</think>` or `<thinking>…</thinking>` tags of any
/// case: everything through a first closing tag that no opening tag
/// precedes, as a chat template that opens the block itself leaves it (see
/// [`closes_template_reasoning`]), then each block that leads the rest. A
/// leading block that never closes is all reasoning, so nothing remains.
/// Tags after the answer begins are its text, so content without leading
/// reasoning returns unchanged.
pub(crate) fn strip_reasoning(content: &str) -> &str {
    // ASCII lowercasing keeps every byte offset.
    let lowercase = content.to_ascii_lowercase();
    let mut start = 0;
    for (open, close) in REASONING_TAGS {
        if let Some(end) = lowercase.find(close)
            && !lowercase[..end].contains(open)
            && closes_template_reasoning(&content[..end])
        {
            start = start.max(end + close.len());
        }
    }
    loop {
        let rest = lowercase[start..].trim_start();
        let Some((open, close)) = REASONING_TAGS
            .into_iter()
            .find(|(open, _)| rest.starts_with(open))
        else {
            break;
        };
        let body = lowercase.len() - rest.len() + open.len();
        start = lowercase[body..]
            .find(close)
            .map_or(content.len(), |end| body + end + close.len());
    }

    if start == 0 {
        content
    } else {
        content[start..].trim_start()
    }
}

/// Returns whether `prefix`, the content before a closing reasoning tag
/// that no opening tag precedes, is reasoning a chat template opened: the
/// tag starts its own line, as reasoning models end such a block, and the
/// prefix does not begin an answer with a JSON object or a Markdown fence.
/// A tag inside a sentence or an answer is the answer's text.
fn closes_template_reasoning(prefix: &str) -> bool {
    let before_tag = prefix.trim_end_matches([' ', '\t']);
    let reasoning = prefix.trim_start();

    (before_tag.is_empty() || before_tag.ends_with('\n'))
        && !reasoning.starts_with('{')
        && !reasoning.starts_with("```")
}

/// Returns whether `reply` attempts a JSON object, bare or in a Markdown
/// fence, so that a malformed one is corrected rather than read as text.
fn attempts_json_object(reply: &str) -> bool {
    let unfenced = reply.strip_prefix("```").map_or(reply, |fenced| {
        fenced.strip_prefix("json").unwrap_or(fenced).trim_start()
    });

    unfenced.starts_with('{')
}

/// Locates the outermost `{...}` span so fenced or prose-wrapped objects can
/// still be parsed; the caller decides whether that span is valid JSON.
fn embedded_object(output: &str) -> Option<&str> {
    let start = output.find('{')?;
    let end = output.rfind('}')?;

    (end > start).then(|| &output[start..=end])
}

/// Returns whether the `{...}` span opens like a JSON object, with a quoted
/// key, rather than a code block or a placeholder.
fn begins_json_object(span: &str) -> bool {
    span[1..].trim_start().starts_with('"')
}

/// Describes malformed content without reproducing it: the parser
/// diagnostic, the leading character class, and the content length.
fn invalid_json_diagnostic(output: &str, error: &serde_json::Error) -> String {
    let leading = output.trim_start().chars().next().map_or_else(
        || "content is empty".to_string(),
        |first| format!("content starts with {first:?}"),
    );

    bounded_diagnostic(format!("{error}; {leading}; {} bytes", output.len()))
}

/// Rejects response content exceeding the shared safety limit.
///
/// # Errors
/// Returns [`OutputValidationError::TooLarge`] for oversized content.
pub fn ensure_content_size(output: &str) -> Result<(), OutputValidationError> {
    if output.len() > RESPONSE_CONTENT_LIMIT_BYTES {
        return Err(OutputValidationError::TooLarge);
    }

    Ok(())
}

/// Truncates an error diagnostic to the shared character limit.
pub fn bounded_diagnostic(reason: impl fmt::Display) -> String {
    let reason = reason.to_string();
    let mut characters = reason.chars();
    let mut summary: String = characters.by_ref().take(DIAGNOSTIC_LIMIT_CHARS).collect();
    if characters.next().is_some() {
        summary.push_str(" ...");
    }

    summary
}

/// Returns the last [`RESPONSE_TAIL_LIMIT_CHARS`] characters of the content
/// a response generated, led by `...` when longer, or `None` when it is
/// blank.
pub(crate) fn response_tail(content: &str) -> Option<String> {
    if content.trim().is_empty() {
        return None;
    }
    let start = content
        .char_indices()
        .rev()
        .nth(RESPONSE_TAIL_LIMIT_CHARS - 1)
        .map_or(0, |(index, _)| index);

    Some(if start == 0 {
        content.to_string()
    } else {
        format!("...{}", &content[start..])
    })
}

#[cfg(test)]
#[path = "schema_test.rs"]
mod tests;
