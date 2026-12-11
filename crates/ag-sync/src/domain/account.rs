//! The accounts that act in Sync: the GitHub identity a front end vouches
//! for, on a token or on a request.

use ag_sync_types::limit::LOGIN_MAX_CHARS;
use ag_sync_types::model::Actor;

use crate::domain::refusal::Refusal;
use crate::domain::text;

/// A GitHub account.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Account {
    /// GitHub's stable numeric identifier.
    pub github_id: u64,
    /// The login events name the account by.
    pub github_login: String,
}

impl Account {
    /// Returns the account `github_id` with the login `github_login`, read
    /// from the request field `field`.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] naming `field` when the login is empty
    /// or too long.
    pub fn new(github_id: u64, github_login: &str, field: &str) -> Result<Self, Refusal> {
        Ok(Self {
            github_id,
            github_login: text::line(field, github_login, LOGIN_MAX_CHARS)?,
        })
    }

    /// Returns the account a request acts for.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] naming `actor.github_login` when the
    /// login is empty or too long.
    pub fn from_actor(actor: &Actor) -> Result<Self, Refusal> {
        Self::new(actor.github_id, &actor.github_login, "actor.github_login")
    }
}

#[cfg(test)]
#[path = "account_test.rs"]
mod tests;
