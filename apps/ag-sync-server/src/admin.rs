//! The operator's commands for the members of the service and their access
//! tokens. Each opens the store the settings name, runs one use case of the
//! core, prints its answer, and closes the store; the rules of members and
//! tokens live in the core. A secret is printed only by `token create`, once.

use std::io::Write;
use std::sync::Arc;

use ag_sync::BoxError;
use ag_sync::clock::SystemClock;
use ag_sync::domain::refusal::{Refusal, SyncError};
use ag_sync::entropy::OsEntropy;
use ag_sync::roster::Roster;
use thiserror::Error;

use crate::config::{MemberCommand, TokenCommand};
use crate::serve::{StoreChoice, open};

/// What the operator asked for.
pub(crate) enum Action {
    /// A command about members.
    Member(MemberCommand),
    /// A command about tokens.
    Token(TokenCommand),
}

/// A request the service refused, with the reason it gave.
#[derive(Debug, Error)]
#[error("{0}")]
pub(crate) struct Refused(String);

/// Runs `action` against the store `choice` names. Answers go to `out`; a
/// token's secret is the only thing `token create` prints there, and the
/// note about it goes to `notes`.
///
/// # Errors
///
/// Returns [`Refused`] with the service's reason for a request it refuses,
/// and otherwise the failure of the store or of writing the answer, which
/// names no secret.
pub(crate) async fn run(
    choice: StoreChoice,
    action: Action,
    out: &mut dyn Write,
    notes: &mut dyn Write,
) -> Result<(), BoxError> {
    let opened = open(choice).await?;
    let roster = Roster::new(
        Arc::clone(&opened.store),
        Arc::new(SystemClock),
        Arc::new(OsEntropy),
    );
    let outcome = execute(&roster, action, out, notes).await;
    if let Some(postgres) = opened.postgres {
        postgres.close().await;
    }

    outcome
}

/// Runs `action` on `roster`.
async fn execute(
    roster: &Roster,
    action: Action,
    out: &mut dyn Write,
    notes: &mut dyn Write,
) -> Result<(), BoxError> {
    match action {
        Action::Member(MemberCommand::Add { login }) => {
            let member = roster.add(&login).await.map_err(reason)?;
            writeln!(out, "{}\t{}", member.id, member.login)?;
        }
        Action::Member(MemberCommand::List) => {
            for member in roster.list().await.map_err(reason)? {
                writeln!(out, "{}\t{}", member.id, member.login)?;
            }
        }
        Action::Member(MemberCommand::Remove { login }) => {
            roster.remove(&login).await.map_err(reason)?;
        }
        Action::Token(TokenCommand::Create { login, name }) => {
            let created = roster.create_token(&login, &name).await.map_err(reason)?;
            writeln!(out, "{}", created.token)?;
            writeln!(
                notes,
                "token {} of {login} is shown above and never again: only its hash is kept",
                created.summary.id
            )?;
        }
        Action::Token(TokenCommand::List { login }) => {
            for token in roster.tokens(&login).await.map_err(reason)?.tokens {
                writeln!(
                    out,
                    "{}\t{}\t{}\t{}",
                    token.id,
                    token.name,
                    token.created_at_ms,
                    token
                        .last_used_at_ms
                        .map_or_else(|| "-".to_owned(), |used| used.to_string())
                )?;
            }
        }
        Action::Token(TokenCommand::Revoke { login, id }) => {
            roster.revoke_token(&login, &id).await.map_err(reason)?;
        }
    }

    Ok(())
}

/// Returns why `error` ended a command: the reason of a refusal, which for
/// these commands is a value outside its rules or a login the roster lacks,
/// and the store's own failure otherwise.
fn reason(error: SyncError) -> BoxError {
    match error {
        SyncError::Refused(Refusal::Invalid(message)) => Box::new(Refused(message)),
        SyncError::Refused(_) => Box::new(Refused("no member has that login".to_owned())),
        SyncError::Internal(failure) => failure,
    }
}

#[cfg(test)]
#[path = "admin_test.rs"]
mod tests;
