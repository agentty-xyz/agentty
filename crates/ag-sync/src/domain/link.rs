//! A change of a task's links, decided by the rules of
//! [`ag_sync_types::link`], which every store shares,
//! with their refusals as Sync's.

use ag_sync_types::link::{self, Change, Refused};
use ag_sync_types::model::TaskLink;

use crate::domain::refusal::Refusal;
use crate::domain::task::{self, Task, TaskStatus};

/// The links a change of a task's links names.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LinkChange {
    /// Links to add, or whose label to change.
    pub add: Vec<TaskLink>,
    /// Targets of links to remove.
    pub remove: Vec<String>,
}

/// Decides `change` of `task`, whose links are `current` in order, by
/// [`link::plan`].
///
/// # Errors
///
/// Returns [`Refusal::TaskClosed`] for a closed task, and
/// [`Refusal::Invalid`] naming `add` or `remove` for any other rule the
/// change breaks.
pub fn plan(task: &Task, current: &[TaskLink], change: &LinkChange) -> Result<Change, Refusal> {
    link::plan(
        task.status == TaskStatus::Open,
        current,
        &change.add,
        &change.remove,
    )
    .map_err(|refused| match refused {
        Refused::TaskClosed => task::closed(task),
        Refused::Invalid(invalid) => Refusal::invalid(invalid.message()),
    })
}

/// Returns the links a new task is created with, `links` cleaned and
/// decided as a change of an open task without links.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `links` for any rule they break.
pub fn new_links(links: &[TaskLink]) -> Result<Vec<TaskLink>, Refusal> {
    link::new_links(links)
        .map_err(|invalid| Refusal::invalid(invalid.message().replacen("add", "links", 1)))
}

/// Checks a finish's `result_url` against the task's `links` by
/// [`link::check_result`].
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `result_url` when the task links a
/// pull request and the result is another.
pub fn check_result(links: &[TaskLink], result_url: Option<&str>) -> Result<(), Refusal> {
    link::check_result(links, result_url).map_err(Refusal::Invalid)
}

/// Returns whether `text` holds the address of a pull request, as
/// [`link::is_pull_request`] recognizes one, whatever Markdown or punctuation
/// surrounds it.
pub fn names_pull_request(text: &str) -> bool {
    text.match_indices("http").any(|(start, _)| {
        let address = text[start..]
            .split(|character: char| {
                !character.is_ascii_graphic() || "<>()[]{}\"'`*|\\,;".contains(character)
            })
            .next()
            .unwrap_or_default();

        link::is_pull_request(address.trim_end_matches(['.', ':', '!', '?', '_', '~']))
    })
}

/// Returns the body of a link event: `label: target`, or the target alone.
pub fn event_body(link: &TaskLink) -> String {
    match &link.label {
        Some(label) => format!("{label}: {}", link.target),
        None => link.target.clone(),
    }
}

#[cfg(test)]
#[path = "link_test.rs"]
mod tests;
