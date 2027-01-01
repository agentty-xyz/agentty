//! The rules of a task's links, which Sync's stores and its readers both decide
//! by: whether a change of a task's links is allowed and what it changes, which
//! link is a pull request, which GitHub pull request an address names, and
//! whether a finish's result agrees with it.
//!
//! A task keeps its links in order: by the change that added each, and
//! inside one change by its place in the call. Adding a target the task has
//! replaces its label and keeps its place, so the latest link is the last.

use crate::limit::{LINK_LABEL_MAX_CHARS, LINK_TARGET_MAX_CHARS, LINKS_MAX};
use crate::model::{TaskKind, TaskLink};
use crate::{repository, text};

/// What an allowed change does to a task's links. Each list is in the
/// order of the call and names a target once.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Change {
    /// Links the task did not have, which go after its others.
    pub added: Vec<TaskLink>,
    /// Links the task had whose label changes; each keeps its place.
    pub relabeled: Vec<TaskLink>,
    /// Targets of links the task no longer has.
    pub removed: Vec<String>,
}

impl Change {
    /// Returns whether the change leaves the task as it was, so it appends
    /// nothing.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.relabeled.is_empty() && self.removed.is_empty()
    }

    /// Returns `current`, the task's links in order, as the change leaves
    /// them.
    pub fn apply(&self, current: &[TaskLink]) -> Vec<TaskLink> {
        let mut links: Vec<TaskLink> = current
            .iter()
            .filter(|link| !self.removed.contains(&link.target))
            .map(|link| {
                self.relabeled
                    .iter()
                    .find(|relabeled| relabeled.target == link.target)
                    .unwrap_or(link)
                    .clone()
            })
            .collect();
        links.extend(self.added.iter().cloned());

        links
    }
}

/// Why a change is refused whole.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Refused {
    /// The task is done or canceled, so its links no longer change.
    TaskClosed,
    /// A value is outside the rules; its message names the field.
    Invalid(Invalid),
}

/// A change's value that the rules refuse.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Invalid {
    /// `add`, or `remove`, names more than [`LINKS_MAX`] links.
    TooManyNamed(&'static str),
    /// A target of `add`, or of `remove`, is empty or longer than
    /// [`LINK_TARGET_MAX_CHARS`] once cleaned.
    Target(&'static str),
    /// A label is longer than [`LINK_LABEL_MAX_CHARS`] once cleaned.
    Label,
    /// `add` and `remove` both name the target.
    InBoth(String),
    /// The task would keep this many links, more than [`LINKS_MAX`].
    TooManyLinks(usize),
    /// The task would link a second pull request beside `linked`.
    SecondPullRequest {
        /// The pull request the task links already.
        linked: String,
    },
}

impl Invalid {
    /// Returns the refusal's text, which names the field first.
    pub fn message(&self) -> String {
        match self {
            Self::TooManyNamed(field) => format!("{field} must name at most {LINKS_MAX} links"),
            Self::Target(field) => format!(
                "{field} must hold targets of 1 to {LINK_TARGET_MAX_CHARS} characters on one line"
            ),
            Self::Label => {
                format!("add must hold labels of at most {LINK_LABEL_MAX_CHARS} characters")
            }
            Self::InBoth(target) => format!("add and remove both name {target}"),
            Self::TooManyLinks(count) => {
                format!("add would make {count} links; a task keeps at most {LINKS_MAX}")
            }
            Self::SecondPullRequest { linked } => format!(
                "add names a second pull request, and the task links {linked}: one task leads to \
                 one pull request, so create a task for the other one"
            ),
        }
    }
}

/// Returns `link` cleaned as Sync stores it: its target and label each a
/// line of text, and an empty label none.
///
/// # Errors
///
/// Returns [`Invalid::Target`] naming `add` for an empty or too long
/// target, and [`Invalid::Label`] for a too long label.
pub fn clean(link: &TaskLink) -> Result<TaskLink, Invalid> {
    let target = clean_target("add", &link.target)?;
    let label = link
        .label
        .as_deref()
        .map(text::line)
        .filter(|label| !label.is_empty());
    if label
        .as_ref()
        .is_some_and(|label| label.chars().count() > LINK_LABEL_MAX_CHARS)
    {
        return Err(Invalid::Label);
    }

    Ok(TaskLink { label, target })
}

/// Decides a change of the links of a task that `is_open`, whose links are
/// `current` in order, that adds `add` and removes `remove`. In this order:
/// at most [`LINKS_MAX`] in each list; every value cleaned and in its
/// limits; duplicates collapse, the first of a target in `add` kept; a
/// target in both is refused; a closed task is refused; removes apply
/// first and ignore a target the task does not have; an added target the
/// task has changes only its label, and changes nothing when the label is
/// the same; at most [`LINKS_MAX`] links after the change, and at most one
/// of them a pull request.
///
/// # Errors
///
/// Returns [`Refused::TaskClosed`] for a closed task, and
/// [`Refused::Invalid`] for any other rule the change breaks.
pub fn plan(
    is_open: bool,
    current: &[TaskLink],
    add: &[TaskLink],
    remove: &[String],
) -> Result<Change, Refused> {
    let (adding, removing) = values(add, remove).map_err(Refused::Invalid)?;
    if !is_open {
        return Err(Refused::TaskClosed);
    }

    decide(current, adding, &removing).map_err(Refused::Invalid)
}

/// Returns the links a new task is created with: `links` decided as a
/// change of an open task that has none.
///
/// # Errors
///
/// Returns the [`Invalid`] rule the links break.
pub fn new_links(links: &[TaskLink]) -> Result<Vec<TaskLink>, Invalid> {
    let (adding, _) = values(links, &[])?;

    decide(&[], adding, &[]).map(|change| change.added)
}

/// Returns `add` and `remove` cleaned, each target once, the first of a
/// target in `add` kept.
///
/// # Errors
///
/// Returns the [`Invalid`] rule a list or a value breaks, and
/// [`Invalid::InBoth`] for a target in both.
fn values(add: &[TaskLink], remove: &[String]) -> Result<(Vec<TaskLink>, Vec<String>), Invalid> {
    for (field, count) in [("add", add.len()), ("remove", remove.len())] {
        if count > LINKS_MAX {
            return Err(Invalid::TooManyNamed(field));
        }
    }
    let mut adding: Vec<TaskLink> = Vec::new();
    for link in add {
        let link = clean(link)?;
        if !adding.iter().any(|added| added.target == link.target) {
            adding.push(link);
        }
    }
    let mut removing: Vec<String> = Vec::new();
    for target in remove {
        let target = clean_target("remove", target)?;
        if !removing.contains(&target) {
            removing.push(target);
        }
    }
    if let Some(both) = adding.iter().find(|link| removing.contains(&link.target)) {
        return Err(Invalid::InBoth(both.target.clone()));
    }

    Ok((adding, removing))
}

/// Decides the change of an open task whose links are `current` that adds
/// `adding` and removes `removing`, both cleaned.
///
/// # Errors
///
/// Returns [`Invalid::TooManyLinks`] or [`Invalid::SecondPullRequest`].
fn decide(
    current: &[TaskLink],
    adding: Vec<TaskLink>,
    removing: &[String],
) -> Result<Change, Invalid> {
    let mut change = Change {
        removed: removing
            .iter()
            .filter(|target| current.iter().any(|link| &link.target == *target))
            .cloned()
            .collect(),
        ..Change::default()
    };
    for link in adding {
        match current.iter().find(|kept| kept.target == link.target) {
            Some(kept) if kept.label == link.label => {}
            Some(_) => change.relabeled.push(link),
            None => change.added.push(link),
        }
    }
    let links = change.apply(current);
    if links.len() > LINKS_MAX {
        return Err(Invalid::TooManyLinks(links.len()));
    }
    let mut pull_requests = links.iter().filter(|link| is_pull_request(&link.target));
    if let (Some(first), Some(_)) = (pull_requests.next(), pull_requests.next()) {
        let linked = current
            .iter()
            .find(|link| is_pull_request(&link.target) && !change.removed.contains(&link.target))
            .unwrap_or(first);

        return Err(Invalid::SecondPullRequest {
            linked: linked.target.clone(),
        });
    }

    Ok(change)
}

/// Returns where a task of `kind` was found, `found_in` cleaned as a link
/// is: only a bug names where it was found.
///
/// # Errors
///
/// Returns the refusal's text, which names `found_in`, for a task of kind
/// `task` that names one, and for a link outside its limits.
pub fn found_in(kind: TaskKind, found_in: Option<&TaskLink>) -> Result<Option<TaskLink>, String> {
    match (kind, found_in) {
        (_, None) => Ok(None),
        (
            TaskKind::Task | TaskKind::Checkpoint | TaskKind::Research | TaskKind::Review,
            Some(_),
        ) => Err(format!(
            "found_in names where a bug was found, and a task of kind {} has none",
            kind.as_str()
        )),
        (TaskKind::Bug, Some(link)) => clean(link)
            .map(Some)
            .map_err(|invalid| invalid.message().replacen("add", "found_in", 1)),
    }
}

/// Returns whether `target` is a pull request's address: an `http://` or
/// `https://` URL whose path names a pull request as GitHub
/// (`/owner/repo/pull/12`), GitLab (`/group/repo/-/merge_requests/12`), or
/// Bitbucket (`/owner/repo/pull-requests/12`) spells it.
pub fn is_pull_request(target: &str) -> bool {
    let Some(rest) = target
        .strip_prefix("https://")
        .or_else(|| target.strip_prefix("http://"))
    else {
        return false;
    };
    let path = rest.split(['?', '#']).next().unwrap_or_default();
    let segments: Vec<&str> = path.split('/').skip(1).collect();
    let numbered = |index: usize| {
        segments.get(index).is_some_and(|segment| {
            !segment.is_empty() && segment.bytes().all(|byte| byte.is_ascii_digit())
        })
    };

    segments.iter().enumerate().any(|(index, segment)| {
        let named = match *segment {
            "pull" => index == 2,
            "pull-requests" => index >= 2,
            "merge_requests" => index >= 3 && segments[index - 1] == "-",
            _ => false,
        };

        named && numbered(index + 1)
    })
}

/// A pull request on GitHub, as [`github_pull_request`] reads it from an
/// address.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GitHubPullRequest {
    /// Its number within the repository.
    pub number: u64,
    /// Its repository as `owner/name`, spelled as the address spells it.
    pub repository: String,
}

impl GitHubPullRequest {
    /// Returns whether this is pull request `number` of `repository`, whose
    /// name is compared by [`repository::same`].
    pub fn is(&self, repository: &str, number: u64) -> bool {
        self.number == number && repository::same(&self.repository, repository)
    }
}

/// Returns the GitHub pull request whose address `target` is: an `http://` or
/// `https://` URL on `github.com`, in any case, whose path starts with
/// `/owner/name/pull/12`. The rest of the path, a query, and a fragment are
/// ignored, and any other target gives none.
pub fn github_pull_request(target: &str) -> Option<GitHubPullRequest> {
    let rest = target
        .strip_prefix("https://")
        .or_else(|| target.strip_prefix("http://"))?;
    let mut segments = rest.split(['?', '#']).next()?.split('/');
    let host = segments.next()?;
    let repository = format!("{}/{}", segments.next()?, segments.next()?);
    let (marker, number) = (segments.next()?, segments.next()?);
    let named = host.eq_ignore_ascii_case(repository::GITHUB_HOST)
        && repository::is_name(&repository)
        && marker == "pull"
        && number.bytes().all(|byte| byte.is_ascii_digit());
    if !named {
        return None;
    }

    Some(GitHubPullRequest {
        number: number.parse().ok()?,
        repository,
    })
}

/// Returns the pull request among `links`, if one is.
pub fn pull_request(links: &[TaskLink]) -> Option<&TaskLink> {
    links.iter().find(|link| is_pull_request(&link.target))
}

/// Checks the `result_url` a task is finished with against its `links`: a
/// task that links a pull request is finished with that pull request, or
/// with no result.
///
/// # Errors
///
/// Returns the refusal's text, which names `result_url`, for any other
/// result.
pub fn check_result(links: &[TaskLink], result_url: Option<&str>) -> Result<(), String> {
    match (pull_request(links), result_url) {
        (Some(linked), Some(result)) if linked.target != result => Err(format!(
            "result_url must be the task's pull request, {}: one task leads to one pull request",
            linked.target
        )),
        _ => Ok(()),
    }
}

/// Returns `target` cleaned as a line of text.
///
/// # Errors
///
/// Returns [`Invalid::Target`] naming `field` for an empty or too long
/// target.
fn clean_target(field: &'static str, target: &str) -> Result<String, Invalid> {
    let target = text::line(target);
    let count = target.chars().count();
    if count == 0 || count > LINK_TARGET_MAX_CHARS {
        return Err(Invalid::Target(field));
    }

    Ok(target)
}

#[cfg(test)]
#[path = "link_test.rs"]
mod tests;
