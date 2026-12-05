//! Validation of every command-line value before it becomes a path, a branch,
//! an API path, or a process argument.

use std::path::{Component, Path, PathBuf};

use crate::validation::error_text;

/// A repository, `owner/name`, with names no API path can be built wrongly
/// from.
pub(super) struct Repository {
    name: String,
    owner: String,
}

impl Repository {
    /// Parses `owner/name` of a GitHub repository.
    ///
    /// # Errors
    /// Returns an error unless both parts are non-empty GitHub names.
    pub(super) fn parse(text: &str) -> Result<Self, String> {
        Self::parse_with(text, &['-'])
    }

    /// Parses `owner/name` of a GitLab project, whose namespace may hold
    /// underscores and dots.
    ///
    /// # Errors
    /// Returns an error unless both parts are non-empty plain names.
    pub(super) fn parse_gitlab(text: &str) -> Result<Self, String> {
        Self::parse_with(text, &['-', '_', '.'])
    }

    fn parse_with(text: &str, owner_extras: &[char]) -> Result<Self, String> {
        let (owner, name) = text
            .split_once('/')
            .ok_or_else(|| format!("Repository `{text}` must be `owner/name`"))?;
        word("repository owner", owner, owner_extras)?;
        word("repository name", name, &['-', '_', '.'])?;

        Ok(Self {
            name: name.to_string(),
            owner: owner.to_string(),
        })
    }

    /// The repository's name.
    pub(super) fn name(&self) -> &str {
        &self.name
    }

    /// The repository's owner.
    pub(super) fn owner(&self) -> &str {
        &self.owner
    }

    /// `owner/name`, for API paths.
    pub(super) fn slug(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }
}

/// Checks that `text` is non-empty and holds only ASCII letters, digits, and
/// the `extra` characters, and that it is no relative path component.
///
/// # Errors
/// Returns an error naming `label` when `text` is none of that.
pub(super) fn word(label: &str, text: &str, extra: &[char]) -> Result<(), String> {
    let allowed = |character: char| character.is_ascii_alphanumeric() || extra.contains(&character);
    let starts_plain = text.starts_with(|character: char| character.is_ascii_alphanumeric());
    if !starts_plain || !text.chars().all(allowed) || text.contains("..") {
        return Err(format!("The {label} `{text}` is not a plain name"));
    }

    Ok(())
}

/// Checks that `text` is a date written `YYYY-MM-DD`.
///
/// # Errors
/// Returns an error when it is not.
pub(super) fn date(text: &str) -> Result<(), String> {
    let digits = |part: &str, length: usize| {
        part.len() == length && part.chars().all(|digit| digit.is_ascii_digit())
    };
    let mut parts = text.split('-');
    let valid = matches!(
        (parts.next(), parts.next(), parts.next(), parts.next()),
        (Some(year), Some(month), Some(day), None)
            if digits(year, 4) && digits(month, 2) && digits(day, 2)
    );
    if !valid {
        return Err(format!("The date `{text}` must be written YYYY-MM-DD"));
    }

    Ok(())
}

/// A name for a Git branch, which no argument can make a flag, a range, or a
/// path out of its own ref.
///
/// # Errors
/// Returns an error when the name is not a plain one.
pub(super) fn branch(name: &str) -> Result<(), String> {
    word("branch", name, &['-', '_', '.'])?;
    let lock = Path::new(name)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("lock"));
    if name.ends_with('.') || lock {
        return Err(format!("The branch `{name}` is not a plain name"));
    }

    Ok(())
}

/// The directory that holds a run's clones, state files, and cleaned corpora.
pub(super) struct Directory {
    root: PathBuf,
}

impl Directory {
    /// Opens `path`, which must be an existing directory.
    ///
    /// # Errors
    /// Returns an error when the path is not a directory.
    pub(super) fn open(path: &Path) -> Result<Self, String> {
        let root = path.canonicalize().map_err(error_text)?;
        if !root.is_dir() {
            return Err(format!("{} is not a directory", path.display()));
        }

        Ok(Self { root })
    }

    /// The file or directory `relative` names inside the directory.
    ///
    /// # Errors
    /// Returns an error when `relative` is empty, absolute, or holds a
    /// component other than a plain name, such as `..`.
    pub(super) fn join(&self, relative: &str) -> Result<PathBuf, String> {
        confined(&self.root, relative)
    }
}

/// Joins `relative` to `root` only when it stays inside it.
///
/// # Errors
/// Returns an error when `relative` is empty, absolute, or holds a component
/// other than a plain name.
pub(super) fn confined(root: &Path, relative: &str) -> Result<PathBuf, String> {
    let path = Path::new(relative);
    let plain = path
        .components()
        .all(|component| matches!(component, Component::Normal(_)));
    if relative.is_empty() || !plain {
        return Err(format!(
            "`{relative}` does not stay inside {}",
            root.display()
        ));
    }

    Ok(root.join(path))
}

#[cfg(test)]
#[path = "confine_test.rs"]
mod tests;
