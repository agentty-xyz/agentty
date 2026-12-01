//! Shared schema contract and bounded diagnostics for the harness.
//!
//! Schema compilation and output validation live in `ag-router` so provider
//! clients and the harness use one validated contract.

pub use ag_router::{OutputSchema, OutputSchemaError};
pub(crate) use ag_router::{OutputValidationError, bounded_diagnostic, ensure_content_size};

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
