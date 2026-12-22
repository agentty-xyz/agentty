//! The rules of a project's repositories, which Sync's stores and its readers
//! both decide by: what names a repository, which repository of a project's
//! list a task names, and whether a change of the list is allowed and what it
//! changes.
//!
//! A repository is named `owner/name` as GitHub spells it, and two names are
//! the same repository when they are equal without regard to ASCII case. A
//! project lists each repository once, in the order they were added, spelled
//! as it was added; a task names one by the list's spelling.

use crate::limit::{
    PROJECT_REPOSITORIES_MAX, REPOSITORY_IN_USE_NAMED, REPOSITORY_NAME_MAX_CHARS,
    REPOSITORY_OWNER_MAX_CHARS,
};

/// The host whose remotes a start of work maps to a repository, and whose pull
/// requests [`crate::link::github_pull_request`] reads.
pub(crate) const GITHUB_HOST: &str = "github.com";

/// Returns `value`, trimmed, when it names a repository: an owner of 1 to
/// [`REPOSITORY_OWNER_MAX_CHARS`] ASCII letters, digits, and `-`, not
/// starting with `-`, a `/`, and a name of 1 to [`REPOSITORY_NAME_MAX_CHARS`]
/// ASCII letters, digits, `.`, `_`, and `-`, other than `.` and `..`.
///
/// # Errors
///
/// Returns a message naming `field` when `value` names no repository.
pub fn check(field: &str, value: &str) -> Result<String, String> {
    let value = value.trim();
    if is_name(value) {
        return Ok(value.to_owned());
    }

    Err(format!(
        "{field} must name a GitHub repository as owner/name: an owner of 1 to \
         {REPOSITORY_OWNER_MAX_CHARS} ASCII letters, digits, and '-', not starting with '-', and \
         a name of 1 to {REPOSITORY_NAME_MAX_CHARS} ASCII letters, digits, '.', '_', and '-'"
    ))
}

/// Returns whether `value` names a repository, as [`check`] describes.
pub(crate) fn is_name(value: &str) -> bool {
    let Some((owner, name)) = value.split_once('/') else {
        return false;
    };
    let owner_fits = (1..=REPOSITORY_OWNER_MAX_CHARS).contains(&owner.len())
        && !owner.starts_with('-')
        && owner
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
    let name_fits = (1..=REPOSITORY_NAME_MAX_CHARS).contains(&name.len())
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));

    owner_fits && name_fits
}

/// Returns whether `left` and `right` name the same repository: they are
/// equal without regard to ASCII case.
pub fn same(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
}

/// Returns the entry of `listed` that names the same repository as `name`,
/// spelled as the list spells it.
pub fn find<'list>(listed: &'list [String], name: &str) -> Option<&'list String> {
    listed.iter().find(|entry| same(entry, name))
}

/// Returns the repository of `listed` that a start of work's `remote`, a
/// host, a `/`, and a path, names: its host is `github.com` and its path a
/// repository the list holds, both without regard to ASCII case. Any other
/// remote names none.
pub fn of_remote<'list>(listed: &'list [String], remote: &str) -> Option<&'list String> {
    let (host, path) = remote.split_once('/')?;
    if !same(host, GITHUB_HOST) || !is_name(path) {
        return None;
    }

    find(listed, path)
}

/// Returns the repository a new task names, spelled as `listed`, the
/// project's list, spells it: `requested` when the list holds it, and none
/// when neither names one.
///
/// # Errors
///
/// Returns a message naming `repository` when `requested` names no
/// repository, when the list does not hold it, and when it names none while
/// the list holds any.
pub fn file(listed: &[String], requested: Option<&str>) -> Result<Option<String>, String> {
    let Some(requested) = requested else {
        if listed.is_empty() {
            return Ok(None);
        }

        return Err(format!(
            "repository is required: name the repository the work is done in, one of {}",
            listed.join(", ")
        ));
    };

    named(listed, requested).map(Some)
}

/// Returns the repository of `listed`, the project's list, that `requested`
/// names, spelled as the list spells it.
///
/// # Errors
///
/// Returns a message naming `repository` when `requested` names no
/// repository or one the list does not hold.
pub fn named(listed: &[String], requested: &str) -> Result<String, String> {
    let requested = check("repository", requested)?;
    if let Some(entry) = find(listed, &requested) {
        return Ok(entry.clone());
    }
    if listed.is_empty() {
        return Err(format!(
            "repository {requested} is not one of the project's repositories: it lists none, so \
             leave repository out"
        ));
    }

    Err(format!(
        "repository {requested} is not one of the project's repositories: name one of {}",
        listed.join(", ")
    ))
}

/// What an allowed change does to a project's repositories. Each list is
/// in the order of the call and names a repository once.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Change {
    /// Repositories the project did not list, which go after its others,
    /// spelled as the call spells them.
    pub added: Vec<String>,
    /// Repositories the project no longer lists, spelled as the list
    /// spelled them.
    pub removed: Vec<String>,
}

impl Change {
    /// Returns whether the change leaves the list as it was, so it appends
    /// nothing.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty()
    }

    /// Returns `current`, the project's list in order, as the change leaves
    /// it.
    pub fn apply(&self, current: &[String]) -> Vec<String> {
        let mut listed: Vec<String> = current
            .iter()
            .filter(|entry| !self.removed.contains(entry))
            .cloned()
            .collect();
        listed.extend(self.added.iter().cloned());

        listed
    }
}

/// Decides a change of a project's repositories: `current` is its list in
/// order, `add` and `remove` the names the change gives, and `open` the
/// open tasks that name a repository, each by number with the repository
/// it names, by number.
///
/// # Errors
///
/// Returns a message naming `add` or `remove` for a change the rules
/// refuse.
pub fn plan(
    current: &[String],
    add: &[String],
    remove: &[String],
    open: &[(u64, String)],
) -> Result<Change, String> {
    if add.is_empty() && remove.is_empty() {
        return Err("add or remove must name a repository".to_owned());
    }
    let add = collapsed("add", add)?;
    let remove = collapsed("remove", remove)?;
    if let Some(both) = add.iter().find(|name| find(&remove, name).is_some()) {
        return Err(format!("add and remove both name {both}"));
    }
    let removed: Vec<String> = remove
        .iter()
        .filter_map(|name| find(current, name).cloned())
        .collect();
    let added: Vec<String> = add
        .into_iter()
        .filter(|name| find(current, name).is_none())
        .collect();
    let after = current.len() - removed.len() + added.len();
    if after > PROJECT_REPOSITORIES_MAX {
        return Err(format!(
            "add would make the project list {after} repositories; it lists at most \
             {PROJECT_REPOSITORIES_MAX}"
        ));
    }
    for name in &removed {
        let naming: Vec<u64> = open
            .iter()
            .filter(|(_, repository)| same(repository, name))
            .map(|(number, _)| *number)
            .collect();
        if !naming.is_empty() {
            return Err(in_use(name, &naming));
        }
    }

    Ok(Change { added, removed })
}

/// Returns the names of `field`, each checked, without the later of two
/// that name the same repository: a new project's list, or one side of a
/// change.
///
/// # Errors
///
/// Returns a message naming `field` for a name that names no repository,
/// and for more than
/// [`PROJECT_REPOSITORIES_MAX`](crate::limit::PROJECT_REPOSITORIES_MAX)
/// names.
pub fn collapsed(field: &str, names: &[String]) -> Result<Vec<String>, String> {
    if names.len() > PROJECT_REPOSITORIES_MAX {
        return Err(format!(
            "{field} names {} repositories; it names at most {PROJECT_REPOSITORIES_MAX}",
            names.len()
        ));
    }
    let mut collapsed: Vec<String> = Vec::with_capacity(names.len());
    for name in names {
        let name = check(field, name)?;
        if find(&collapsed, &name).is_none() {
            collapsed.push(name);
        }
    }

    Ok(collapsed)
}

/// Returns the refusal to remove `name`, which the open tasks `naming`,
/// ascending, name.
fn in_use(name: &str, naming: &[u64]) -> String {
    let mut tasks: Vec<String> = naming
        .iter()
        .take(REPOSITORY_IN_USE_NAMED)
        .map(|number| format!("#{number}"))
        .collect();
    let more = naming.len().saturating_sub(REPOSITORY_IN_USE_NAMED);
    if more > 0 {
        tasks.push(format!("{more} more"));
    }

    format!(
        "remove names {name}, which open tasks name: {}; give them another repository first",
        tasks.join(", ")
    )
}

#[cfg(test)]
#[path = "repository_test.rs"]
mod tests;
