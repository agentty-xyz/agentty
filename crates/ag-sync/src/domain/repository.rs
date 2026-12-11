//! A project's repositories and the repository each task names. The rules
//! live in [`ag_sync_types::repository`], which every store
//! shares; these functions call them, map their refusals, and add
//! what only Sync decides: who changes the list and what the events of a
//! change say.

use ag_sync_types::model::MemberRole;
use ag_sync_types::repository::{self, Change};

use crate::domain::refusal::Refusal;

/// Returns `value`, trimmed, when it names a repository as `owner/name`.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `repository` when it names none.
pub fn check(value: &str) -> Result<String, Refusal> {
    repository::check("repository", value).map_err(Refusal::Invalid)
}

/// Returns the repository a new task names: `requested` as the project's
/// list `listed` spells it, or none when neither names one.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `repository` when `requested` names
/// no repository, one the list does not hold, or none while the list holds
/// any.
pub fn file(listed: &[String], requested: Option<&str>) -> Result<Option<String>, Refusal> {
    repository::file(listed, requested).map_err(Refusal::Invalid)
}

/// Returns the repository of `listed` that a task comes to name when a
/// caller names `requested` for it.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `repository` when `requested` names
/// no repository or one the list does not hold.
pub fn named(listed: &[String], requested: &str) -> Result<String, Refusal> {
    repository::named(listed, requested).map_err(Refusal::Invalid)
}

/// Returns the repository of `listed` that a start of work from the
/// session's `remote` records, if the project lists it.
pub fn of_session(listed: &[String], remote: &str) -> Option<String> {
    repository::of_remote(listed, remote).cloned()
}

/// Decides a change of the repositories `listed`, as `role` asks it, by
/// [`ag_sync_types::repository::plan`]: `open` holds the open tasks that
/// name a repository, each by number with the repository it names.
///
/// # Errors
///
/// Refuses with [`Refusal::NotOwner`] for any role but the owner's, and with
/// [`Refusal::Invalid`] naming `add` or `remove` for a change the rules
/// refuse.
pub fn plan(
    role: MemberRole,
    listed: &[String],
    (add, remove): (&[String], &[String]),
    open: &[(u64, String)],
) -> Result<Change, Refusal> {
    if role != MemberRole::Owner {
        return Err(Refusal::NotOwner);
    }

    repository::plan(listed, add, remove, open).map_err(Refusal::Invalid)
}

/// Returns the repositories a new project lists, from `names`: each valid,
/// once, at most
/// [`PROJECT_REPOSITORIES_MAX`](ag_sync_types::limit::PROJECT_REPOSITORIES_MAX).
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `repositories` for a list the rules
/// refuse.
pub fn first(names: &[String]) -> Result<Vec<String>, Refusal> {
    repository::collapsed("repositories", names).map_err(Refusal::Invalid)
}

/// Returns the body of the `task_repository_set` that makes a task name
/// `repository` instead of `was`.
pub fn set_body(repository: &str, was: Option<&str>) -> String {
    match was {
        Some(was) => format!("{repository}, was {was}"),
        None => repository.to_owned(),
    }
}

#[cfg(test)]
#[path = "repository_test.rs"]
mod tests;
