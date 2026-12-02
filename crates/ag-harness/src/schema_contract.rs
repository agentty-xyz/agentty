//! Shared schema contract and bounded diagnostics for the harness.
//!
//! Schema compilation and output validation live in `ag-router` so provider
//! clients and the harness use one validated contract.

use std::sync::LazyLock;

pub use ag_router::{OutputSchema, OutputSchemaError};
pub(crate) use ag_router::{OutputValidationError, bounded_diagnostic, ensure_content_size};
use serde_json::json;

/// Locations one answer of a delegated child may cite.
pub(crate) const DELEGATE_ANSWER_MAX_LOCATIONS: usize = 12;

/// Characters of the text one location of a delegated child's answer may
/// quote from its line.
pub(crate) const DELEGATE_ANSWER_MAX_QUOTE_CHARS: usize = 240;

/// Returns the schema of the answer a delegated child gives
/// ([`crate::Delegation`]): a bounded summary, whether anything was found,
/// and the bounded locations that support it. It is compiled once and
/// shared through its internal handle.
///
/// # Errors
/// Returns [`OutputSchemaError`] when the embedded schema fails to compile.
pub(crate) fn delegate_answer_schema() -> Result<OutputSchema, OutputSchemaError> {
    static DELEGATE_ANSWER_SCHEMA: LazyLock<Result<OutputSchema, OutputSchemaError>> =
        LazyLock::new(compile_delegate_answer_schema);

    DELEGATE_ANSWER_SCHEMA.clone()
}

fn compile_delegate_answer_schema() -> Result<OutputSchema, OutputSchemaError> {
    OutputSchema::new(json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["summary", "found", "locations"],
        "properties": {
            "summary": {
                "type": "string",
                "minLength": 1,
                "maxLength": 4000,
                "description": "The answer, conclusion first."
            },
            "found": {
                "type": "boolean",
                "description": "False when nothing in the repository answers the question."
            },
            "locations": {
                "type": "array",
                "maxItems": DELEGATE_ANSWER_MAX_LOCATIONS,
                "description": "Lines that support the summary; empty only when `found` is false.",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["path", "line", "quote"],
                    "properties": {
                        "path": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": 1024,
                            "description": "Repository-relative file path."
                        },
                        "line": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "One-based line number."
                        },
                        "quote": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": DELEGATE_ANSWER_MAX_QUOTE_CHARS,
                            "description": "Text copied from that line, one line only."
                        }
                    }
                }
            }
        }
    }))
}

/// Clips `answer`, a text answer joined from several responses, to the
/// response content bound at a character boundary. Returns whether it cut
/// any text.
pub(crate) fn clip_to_content_bound(answer: &mut String) -> bool {
    let oversized = answer.len() > ag_router::RESPONSE_CONTENT_LIMIT_BYTES;
    if oversized {
        answer.truncate(answer.floor_char_boundary(ag_router::RESPONSE_CONTENT_LIMIT_BYTES));
    }

    oversized
}
