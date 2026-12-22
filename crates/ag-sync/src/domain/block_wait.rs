//! What a block's wait needs beyond its own text: the member a login names,
//! the time a date names, and whether one member may wait on another once
//! more. Every store decides the last with [`check`] under the project's
//! lock.

use ag_sync_types::limit::PERSON_WAITS_PER_BLOCKER_RECIPIENT;
use ag_sync_types::model::{Actor, Wait};
use ag_sync_types::{calendar, text as clean};

use crate::domain::account::Account;
use crate::domain::refusal::Refusal;
use crate::domain::roster::same_login;

/// What a block waits on and when to check it again, in the caller's words.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Named<'a> {
    /// The date or time to look at the block again.
    pub check_at: Option<&'a str>,
    /// The login of the member a `person` wait names.
    pub member: Option<&'a str>,
    /// `person`, `outside`, or `date`; `outside` when left out.
    pub waits_on: Option<&'a str>,
}

/// A login that a member of a project is known by, and since when.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KnownLogin {
    /// The member, with the login.
    pub account: Account,
    /// When the member was last seen with the login, in Unix epoch
    /// milliseconds.
    pub seen_at_ms: u64,
}

/// What a store reads, under the project's lock, to decide a wait on a
/// member.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Standing {
    /// Whether the account the wait names is a member of the project.
    pub is_member: bool,
    /// How many other open tasks of the project wait on that member through
    /// a block the acting account set last.
    pub others: u64,
}

/// Returns the member of a project that `login`, with or without a leading
/// `@`, names among `known`, the logins of its current members: the one seen
/// with it last, since a login can pass from one account to another.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `member` when no member is known by
/// the login.
pub fn member(login: &str, known: &[KnownLogin]) -> Result<Actor, Refusal> {
    let login = clean::line(login);
    let login = login.strip_prefix('@').unwrap_or(&login);

    known
        .iter()
        .filter(|known| same_login(&known.account.github_login, login))
        .max_by_key(|known| (known.seen_at_ms, known.account.github_id))
        .map(|known| Actor {
            github_id: known.account.github_id,
            github_login: known.account.github_login.clone(),
        })
        .ok_or_else(not_a_member)
}

/// Returns the time `check_at` names, in Unix epoch milliseconds, as
/// [`calendar::instant`] reads it.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `check_at` for any other text.
pub fn check_at(check_at: &str) -> Result<u64, Refusal> {
    calendar::instant(check_at).ok_or_else(|| {
        Refusal::invalid(
            "check_at must be a date, as YYYY-MM-DD, or an RFC 3339 time, such as \
             2026-12-24T09:00:00Z",
        )
    })
}

/// Decides whether `actor` may block a task on the member `wait` names, in a
/// project that stands as `standing`. A member may wait on itself, as an
/// agent does on its own user, as often as it needs. Any other wait passes.
///
/// # Errors
///
/// Refuses with `Invalid` for an account that is no member, and with
/// `LimitReached` past [`PERSON_WAITS_PER_BLOCKER_RECIPIENT`] tasks.
pub fn check(wait: &Wait, actor: &Account, standing: Standing) -> Result<(), Refusal> {
    let Wait::Person {
        github_id,
        github_login,
    } = wait
    else {
        return Ok(());
    };
    if !standing.is_member {
        return Err(not_a_member());
    }
    if *github_id != actor.github_id && standing.others >= PERSON_WAITS_PER_BLOCKER_RECIPIENT {
        return Err(Refusal::LimitReached(format!(
            "You already block {PERSON_WAITS_PER_BLOCKER_RECIPIENT} open tasks on {}, the most \
             one member may block on another: unblock one with unblock_task, or gather what they \
             must do in one blocked task and make this one depend on it with \
             edit_task_dependencies",
            clean::line(github_login)
        )));
    }

    Ok(())
}

/// The refusal of a wait on an account that is no member of the project, or
/// that Sync knows by no login.
fn not_a_member() -> Refusal {
    Refusal::invalid(
        "member must be the login of a current member of this project who has a token, or has \
         filed or holds a task in it; for anyone else, leave waits_on and member out and name the \
         person in reason",
    )
}

#[cfg(test)]
#[path = "block_wait_test.rs"]
mod tests;
