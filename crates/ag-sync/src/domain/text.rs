//! Untrusted text: every title, brief, goal, note, summary, name, and label
//! is cleaned by [`ag_sync_types::text`] and bounded here before it is
//! stored. Lengths count Unicode characters after cleaning.

use ag_sync_types::acceptance::Criteria;
use ag_sync_types::text as clean;

use crate::domain::refusal::Refusal;

/// Returns the one-line value of `field`, which must be 1 to `max` characters.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `field` when the cleaned value is
/// empty or longer than `max`.
pub fn line(field: &str, value: &str, max: usize) -> Result<String, Refusal> {
    bounded(field, clean::line(value), 1, max)
}

/// Returns the optional one-line value of `field`, at most `max` characters;
/// an empty value is none.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `field` when the cleaned value is
/// longer than `max`.
pub fn optional_line(
    field: &str,
    value: Option<&str>,
    max: usize,
) -> Result<Option<String>, Refusal> {
    let cleaned = bounded(field, clean::line(value.unwrap_or_default()), 0, max)?;

    Ok(Some(cleaned).filter(|cleaned| !cleaned.is_empty()))
}

/// Returns the multi-line value of `field`, `min` to `max` characters.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `field` when the cleaned value is
/// shorter than `min` or longer than `max`.
pub fn text(field: &str, value: &str, min: usize, max: usize) -> Result<String, Refusal> {
    bounded(field, clean::text(value), min, max)
}

/// Returns the acceptance criteria `values` cleaned, in order, by the rules
/// of [`ag_sync_types::acceptance::Criteria`].
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `acceptance_criteria`.
pub fn criteria(values: &[String]) -> Result<Vec<String>, Refusal> {
    Criteria::new(values)
        .map(Criteria::into_vec)
        .map_err(Refusal::invalid)
}

/// Returns the first line of `text`.
pub fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

/// Returns `value` when it holds `min` to `max` characters.
fn bounded(field: &str, value: String, min: usize, max: usize) -> Result<String, Refusal> {
    clean::bounded(field, value, min, max).map_err(Refusal::invalid)
}

#[cfg(test)]
#[path = "text_test.rs"]
mod tests;
