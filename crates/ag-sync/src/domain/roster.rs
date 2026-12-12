//! The roster: the people a self-hosted Sync names as its members. A roster
//! member has no GitHub account, so the store issues its identifier, which
//! fills the `github_id` of the account its tokens act for, and an operator
//! names it by its login.

use ag_sync_types::limit::LOGIN_MAX_CHARS;

use crate::domain::account::Account;
use crate::domain::refusal::Refusal;

/// The first identifier the roster issues: above every identifier GitHub
/// gives an account, so a member never acts as an account that a store kept
/// before the roster existed.
pub const FIRST_ID: u64 = 1 << 40;

/// A member of the roster.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RosterMember {
    /// When it was added, in Unix epoch milliseconds.
    pub added_at_ms: u64,
    /// The identifier the store issued, which is never issued again, even
    /// after the member is removed.
    pub id: u64,
    /// What an operator names it by.
    pub login: String,
}

impl RosterMember {
    /// Returns the account its tokens act for.
    pub fn account(&self) -> Account {
        Account {
            github_id: self.id,
            github_login: self.login.clone(),
        }
    }
}

/// Returns `value` as a login: 1 to [`LOGIN_MAX_CHARS`] ASCII letters, digits,
/// hyphens, underscores, and dots, so a login is typed and read the same on
/// every platform.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `login` for any other value.
pub fn login(value: &str) -> Result<String, Refusal> {
    let allowed = |character: char| character.is_ascii_alphanumeric() || "-_.".contains(character);
    if value.is_empty() || value.len() > LOGIN_MAX_CHARS || !value.chars().all(allowed) {
        return Err(Refusal::invalid(format!(
            "login must be 1 to {LOGIN_MAX_CHARS} letters, digits, hyphens, underscores, or dots"
        )));
    }

    Ok(value.to_owned())
}

/// Returns whether two logins name the same member: they differ in no more
/// than letter case.
pub fn same_login(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
}

/// The refusal of a login that a member of the roster holds already.
pub fn login_taken() -> Refusal {
    Refusal::invalid("login is held by another member, whatever its letter case")
}

/// The refusal of removing a member that still belongs to a project.
pub fn still_in_a_project() -> Refusal {
    Refusal::invalid("member still belongs to a project, so it stays on the roster")
}

#[cfg(test)]
#[path = "roster_test.rs"]
mod tests;
