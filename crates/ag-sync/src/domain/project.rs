//! Projects: a body of work, owned by one account, reached by its members
//! only, and named in URLs by a key that never changes and that no other
//! project has.

use ag_sync_types::limit::{
    AGENT_PROJECTS_OWNED_MAX, AGENT_PROJECTS_PER_DAY, PROJECT_KEY_MAX_CHARS, PROJECT_NAME_MAX_CHARS,
};
use ag_sync_types::model;

use crate::body::CreateProject;
use crate::clock::rfc3339;
use crate::domain::refusal::Refusal;
use crate::domain::{activity, repository, text};

/// A valid project key: 1 to 63 characters of `a-z`, `0-9`, `.`, `_`, and
/// `-`, starting with a letter or digit.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ProjectKey(String);

impl ProjectKey {
    /// Returns `value` as a key.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] naming `key` when `value` is not a valid
    /// key.
    pub fn parse(value: &str) -> Result<Self, Refusal> {
        let starts_well = value
            .bytes()
            .next()
            .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit());
        let only_allowed = value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
        });
        if !starts_well || !only_allowed || value.len() > PROJECT_KEY_MAX_CHARS {
            return Err(Refusal::invalid(format!(
                "key must be 1 to {PROJECT_KEY_MAX_CHARS} characters of a-z, 0-9, '.', '_', and \
                 '-', starting with a letter or digit"
            )));
        }

        Ok(Self(value.to_owned()))
    }

    /// Returns the key's text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What names a project in every read and write: its owning account and its
/// key, which no other project has.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ProjectId {
    /// The project's key.
    pub key: ProjectKey,
    /// The GitHub identifier of the account that owns the project.
    pub owner: u64,
}

/// A project as one account asks for it, which every read and write of a
/// project names. A store finds the project only when `member` is one of its
/// members, in the same step that reads or locks it, so to any other
/// account the project does not exist.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectAccess {
    /// The GitHub identifier of the account that asks.
    pub member: u64,
    /// The project the account asks for.
    pub project: ProjectId,
}

/// A project.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Project {
    /// Whether an agent may settle a question of its task that does not need
    /// a person. It is on until the owner turns it off.
    pub agents_decide: bool,
    /// The GitHub identifier of the account that created it. It never
    /// changes: handing the project to another owner leaves it, so it says
    /// who made the project and not who has it now.
    pub created_by: u64,
    /// When it was created, in Unix epoch milliseconds.
    pub created_at_ms: u64,
    /// Names the project.
    pub id: ProjectId,
    /// What it is called.
    pub name: String,
    /// The repositories its work is done in, in the order they were added,
    /// as [`crate::domain::repository`] keeps them.
    pub repositories: Vec<String>,
}

impl Project {
    /// Returns the project `request` describes for the account `owner`,
    /// created at `created_at_ms` by the account of `request.actor`.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] naming the first field outside its
    /// limits.
    pub fn new(owner: u64, request: &CreateProject, created_at_ms: u64) -> Result<Self, Refusal> {
        Ok(Self {
            agents_decide: model::agents_decide_by_default(),
            created_by: request.actor.github_id,
            created_at_ms,
            id: ProjectId {
                key: ProjectKey::parse(&request.key)?,
                owner,
            },
            name: text::line("name", &request.name, PROJECT_NAME_MAX_CHARS)?,
            repositories: repository::first(&request.repositories)?,
        })
    }

    /// Returns the project as the API answers it.
    pub fn to_api(&self) -> model::Project {
        model::Project {
            agents_decide: self.agents_decide,
            created_at_ms: self.created_at_ms,
            key: self.id.key.as_str().to_owned(),
            name: ag_sync_types::text::line(&self.name),
            repositories: self
                .repositories
                .iter()
                .map(|repository| ag_sync_types::text::line(repository))
                .collect(),
        }
    }
}

/// What an account has when an agent creates a project for it, which
/// [`check_quota`] decides on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Holdings {
    /// How many projects it created on the UTC day of the creation, in any
    /// way and whoever owns them now.
    pub created_that_day: usize,
    /// How many projects it owns, whoever created them.
    pub owned: usize,
}

/// Decides whether an agent may create a project at `at_ms` for an account
/// that has `holdings`.
///
/// # Errors
///
/// Refuses with `LimitReached` when the account owns
/// [`AGENT_PROJECTS_OWNED_MAX`] projects, and then when it created
/// [`AGENT_PROJECTS_PER_DAY`] that UTC day, which says when the day ends.
pub fn check_quota(holdings: Holdings, at_ms: u64) -> Result<(), Refusal> {
    let Holdings {
        created_that_day,
        owned,
    } = holdings;
    if owned >= AGENT_PROJECTS_OWNED_MAX {
        return Err(Refusal::LimitReached(format!(
            "This account owns {owned} projects, and an agent creates one only for an account \
             that owns fewer than {AGENT_PROJECTS_OWNED_MAX}"
        )));
    }
    if created_that_day >= AGENT_PROJECTS_PER_DAY {
        let (_, ends_at_ms) = activity::day_of(at_ms);

        return Err(Refusal::LimitReached(format!(
            "This account created {created_that_day} projects today, and an agent creates one \
             only for an account that created fewer than {AGENT_PROJECTS_PER_DAY} in the UTC day. \
             The next day starts at {}",
            rfc3339(ends_at_ms)
        )));
    }

    Ok(())
}

/// Returns the projects of `projects` whose repositories list `repository`,
/// equal without regard to ASCII case, in the order given: the candidates a
/// call that names the repository it works in may run on.
pub fn listing<'projects>(
    projects: &'projects [Project],
    repository: &str,
) -> Vec<&'projects Project> {
    projects
        .iter()
        .filter(|project| {
            ag_sync_types::repository::find(&project.repositories, repository).is_some()
        })
        .collect()
}

#[cfg(test)]
#[path = "project_test.rs"]
mod tests;
