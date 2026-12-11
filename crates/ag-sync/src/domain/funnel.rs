//! What a request for the onboarding funnel asks for: the window of project
//! creation times. `ag_sync_types::funnel` holds the steps' rules.

use ag_sync_types::funnel::window_refusal;

use crate::domain::refusal::Refusal;

/// The window a funnel counts the projects created in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Window {
    /// The start, inclusive, in milliseconds since the Unix epoch.
    pub from_ms: u64,
    /// The end, exclusive.
    pub to_ms: u64,
}

/// Returns the window a funnel's `query` names: `from_ms=<ms>&to_ms=<ms>`,
/// both required, the last of a repeated parameter counting.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] for a missing or non-numeric parameter, a
/// window that does not run forward or spans more than the limit, and any
/// other parameter.
pub fn query(query: Option<&str>) -> Result<Window, Refusal> {
    let mut from_ms = None;
    let mut to_ms = None;
    for pair in query
        .unwrap_or_default()
        .split('&')
        .filter(|pair| !pair.is_empty())
    {
        if let Some(value) = pair.strip_prefix("from_ms=") {
            from_ms = Some(
                value
                    .parse()
                    .map_err(|_| Refusal::invalid("from_ms must be a time in milliseconds"))?,
            );
        } else if let Some(value) = pair.strip_prefix("to_ms=") {
            to_ms = Some(
                value
                    .parse()
                    .map_err(|_| Refusal::invalid("to_ms must be a time in milliseconds"))?,
            );
        } else {
            return Err(Refusal::invalid(
                "a funnel takes only the from_ms and to_ms parameters",
            ));
        }
    }
    let from_ms = from_ms.ok_or_else(|| Refusal::invalid("from_ms is required"))?;
    let to_ms = to_ms.ok_or_else(|| Refusal::invalid("to_ms is required"))?;
    if let Some(message) = window_refusal(from_ms, to_ms) {
        return Err(Refusal::invalid(message));
    }

    Ok(Window { from_ms, to_ms })
}

#[cfg(test)]
#[path = "funnel_test.rs"]
mod tests;
