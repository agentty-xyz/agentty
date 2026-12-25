//! Which rows an operation reads: the projects, tokens, roster, and workers it
//! concerns.

use std::collections::{BTreeSet, HashMap};

use sqlx::{Sqlite, Transaction};

use super::row::Cell;
use super::{SqliteError, ledger};
use crate::domain::activity;
use crate::domain::project::{Project, ProjectAccess};
use crate::domain::secret::SecretHash;
use crate::store::memory::State;

/// Which rows an operation reads and may change.
pub(super) struct Scope {
    /// The projects, whole.
    projects: Projects,
    /// Whether the roster is read.
    roster: bool,
    /// The tokens.
    tokens: Tokens,
    /// The account whose workers are read, if any.
    workers: Option<u64>,
}

/// Which projects an operation reads.
enum Projects {
    /// Every project.
    All,
    /// The projects the account owns or created on the UTC day of the time,
    /// and the one with the key.
    Creation(u64, u64, String),
    /// The projects with an invitation of the account, and one more.
    Invited(u64, Option<String>),
    /// The project with the key.
    Key(String),
    /// The projects the account is a member of.
    Member(u64),
    /// None.
    None,
}

/// Which tokens an operation reads.
enum Tokens {
    /// The tokens of the account.
    Account(u64),
    /// The token with the hash of its secret.
    Hash(SecretHash),
    /// The tokens of the members of the projects the operation reads.
    Members,
    /// None.
    None,
}

impl Scope {
    /// Returns the scope of every project.
    pub(super) fn all() -> Self {
        Self::of(Projects::All)
    }

    /// Returns the scope of creating `project` within the quota of its
    /// creator: the projects that account owns or created on the same UTC
    /// day, and the project with the same key.
    pub(super) fn creation(project: &Project) -> Self {
        Self::of(Projects::Creation(
            project.created_by,
            project.created_at_ms,
            project.id.key.as_str().to_owned(),
        ))
    }

    /// Returns the scope of the projects with an invitation of `invitee`,
    /// and of the project with the key `key`, if it is given.
    pub(super) fn invited(invitee: u64, key: Option<&str>) -> Self {
        Self::of(Projects::Invited(invitee, key.map(str::to_owned)))
    }

    /// Returns the scope of the project with the key `key`.
    pub(super) fn key(key: &str) -> Self {
        Self::of(Projects::Key(key.to_owned()))
    }

    /// Returns the scope of the projects the account `member` is a member
    /// of.
    pub(super) fn member(member: u64) -> Self {
        Self::of(Projects::Member(member))
    }

    /// Returns the scope of the project `access` names.
    pub(super) fn project(access: &ProjectAccess) -> Self {
        Self::key(access.project.key.as_str())
    }

    /// Returns the scope of the tokens of the account `github_id`.
    pub(super) fn account(github_id: u64) -> Self {
        Self {
            projects: Projects::None,
            roster: false,
            tokens: Tokens::Account(github_id),
            workers: None,
        }
    }

    /// Returns the scope of the roster alone.
    pub(super) fn roster() -> Self {
        Self {
            projects: Projects::None,
            roster: true,
            tokens: Tokens::None,
            workers: None,
        }
    }

    /// Returns the scope of the roster, the projects the roster member `id`
    /// belongs to, and its tokens.
    pub(super) fn roster_member(id: u64) -> Self {
        Self {
            projects: Projects::Member(id),
            roster: true,
            tokens: Tokens::Account(id),
            workers: None,
        }
    }

    /// Returns the scope of the roster and the tokens of the account
    /// `github_id`.
    pub(super) fn roster_account(github_id: u64) -> Self {
        Self {
            projects: Projects::None,
            roster: true,
            tokens: Tokens::Account(github_id),
            workers: None,
        }
    }

    /// Returns the scope of the workers of the account `github_id`.
    pub(super) fn workers(github_id: u64) -> Self {
        Self {
            projects: Projects::None,
            roster: false,
            tokens: Tokens::None,
            workers: Some(github_id),
        }
    }

    /// Returns this scope with the roster and the tokens of the projects'
    /// members added, which name those members by login.
    pub(super) fn with_member_logins(self) -> Self {
        Self {
            roster: true,
            tokens: Tokens::Members,
            ..self
        }
    }

    /// Returns this scope with the workers of the account `github_id`
    /// added, which a claim that names a worker is checked against.
    pub(super) fn with_workers(self, github_id: u64) -> Self {
        Self {
            workers: Some(github_id),
            ..self
        }
    }

    /// Returns the scope of the token whose secret has the hash `hash`.
    pub(super) fn token(hash: &SecretHash) -> Self {
        Self {
            projects: Projects::None,
            roster: false,
            tokens: Tokens::Hash(*hash),
            workers: None,
        }
    }

    /// Returns the scope of `projects` and no token.
    fn of(projects: Projects) -> Self {
        Self {
            projects,
            roster: false,
            tokens: Tokens::None,
            workers: None,
        }
    }

    /// Reads what the scope names.
    pub(super) async fn load(
        &self,
        transaction: &mut Transaction<'static, Sqlite>,
    ) -> Result<State, SqliteError> {
        let connection = &mut **transaction;
        let mut keys = match &self.projects {
            Projects::All => ledger::all_keys(connection).await?,
            Projects::Creation(creator, at_ms, _) => {
                ledger::creator_keys(connection, *creator, activity::day_of(*at_ms)).await?
            }
            Projects::Invited(invitee, _) => ledger::invitation_keys(connection, *invitee).await?,
            Projects::Key(key) => vec![key.clone()],
            Projects::Member(member) => ledger::member_keys(connection, *member).await?,
            Projects::None => Vec::new(),
        };
        if let Projects::Creation(_, _, key) | Projects::Invited(_, Some(key)) = &self.projects {
            keys.push(key.clone());
        }
        keys.sort_unstable();
        keys.dedup();
        let mut state = State::default();
        for key in keys {
            if let Some(ledger) = ledger::load(connection, &key).await? {
                state.projects.insert(ledger.project.id.clone(), ledger);
            }
        }
        state.tokens = match &self.tokens {
            Tokens::Account(github_id) => {
                ledger::load_tokens(connection, ("github_id", &Cell::int(*github_id))).await?
            }
            Tokens::Hash(hash) => {
                ledger::load_tokens(connection, ("hash", &Cell::Blob(hash.as_bytes().to_vec())))
                    .await?
            }
            Tokens::Members => {
                let members: BTreeSet<u64> = state
                    .projects
                    .values()
                    .flat_map(|ledger| ledger.members.keys().copied())
                    .collect();
                let mut tokens = HashMap::new();
                for member in members {
                    tokens.extend(
                        ledger::load_tokens(connection, ("github_id", &Cell::int(member))).await?,
                    );
                }

                tokens
            }
            Tokens::None => HashMap::default(),
        };
        if self.roster {
            (state.roster, state.roster_issued) = ledger::load_roster(connection).await?;
        }
        if let Some(github_id) = self.workers {
            state.workers = ledger::load_workers(connection, github_id).await?;
        }

        Ok(state)
    }
}
