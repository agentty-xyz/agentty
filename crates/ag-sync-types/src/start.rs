//! Which tasks a start of work may give a session. A session's client
//! finishes the task when the session ends, knowing only its summary and
//! pull request, so it takes no task whose finish needs more.

use crate::model::TaskKind;

/// Returns whether a start of work may give a session a task of kind
/// `kind`: ordinary work or the fix of a defect. The other kinds finish only
/// with what the agent that did them records, so an agent claims and
/// finishes them through the MCP tools. A list of tasks to start work on
/// leaves them out.
#[must_use]
pub fn takes(kind: TaskKind) -> bool {
    why_not(kind).is_none()
}

/// Checks that a start of work may take task `number` of kind `kind`, which
/// its argument `field` names, by [`takes`].
///
/// # Errors
///
/// Returns the refusal's text, which names `field` first.
pub fn check(field: &str, number: u64, kind: TaskKind) -> Result<(), String> {
    match why_not(kind) {
        None => Ok(()),
        Some(why) => Err(format!(
            "{field} names #{number}, a {kind}, which {why} through the MCP tools: claim it with \
             claim_task from an agent",
            kind = kind.noun()
        )),
    }
}

/// Returns what only an agent does with a task of kind `kind`, or `None` for
/// a kind a start of work takes.
fn why_not(kind: TaskKind) -> Option<&'static str> {
    match kind {
        TaskKind::Task | TaskKind::Bug => None,
        TaskKind::Checkpoint => Some("is planned"),
        TaskKind::Research => Some("is finished with its outcome"),
        TaskKind::Review => Some("is finished with its report"),
    }
}

#[cfg(test)]
#[path = "start_test.rs"]
mod tests;
