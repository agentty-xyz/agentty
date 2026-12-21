//! The operator's commands for the members of the service, their access
//! tokens, and what the owners of projects do. Each opens the store the
//! settings name, runs its use cases of the core, prints its answer, and
//! closes the store; the rules live in the core. A secret is printed only by
//! `token create`, once.

use std::io::Write;
use std::sync::Arc;

use ag_sync::BoxError;
use ag_sync::clock::SystemClock;
use ag_sync::domain::refusal::{Refusal, SyncError};
use ag_sync::entropy::OsEntropy;
use ag_sync::roster::Roster;
use ag_sync::service::SyncService;
use ag_sync_types::model::TaskSummary;
use thiserror::Error;
use tokio::sync::Notify;

use crate::config::{DEFAULT_STALE_AFTER_SECONDS, MemberCommand, TokenCommand};
use crate::operator;
use crate::serve::{StoreChoice, open};

/// What the operator asked for.
pub(crate) enum Action {
    /// A command about members.
    Member(MemberCommand),
    /// A command about tokens.
    Token(TokenCommand),
    /// A command about projects, ideas, decisions, or review schedules, whose
    /// answer is JSON
    /// when the flag is set.
    Operator(operator::Action, bool),
}

/// A request the service refused, with the reason it gave.
#[derive(Debug, Error)]
#[error("{0}")]
pub(crate) struct Refused(pub(crate) String);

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
    let service = SyncService::new(
        Arc::clone(&opened.store),
        Arc::new(SystemClock),
        Arc::new(OsEntropy),
        DEFAULT_STALE_AFTER_SECONDS * 1_000,
        Arc::new(Notify::new()),
    )
    // The operator decides the ideas that a running server's planner
    // proposed, so its commands treat the project as one that plans; the
    // server's own routes and tools decide that.
    .with_planner_wake(Some(Arc::new(Notify::new())));
    let outcome = execute((&roster, &service), action, out, notes).await;
    if let Some(postgres) = opened.postgres {
        postgres.close().await;
    }

    outcome
}

/// Runs `action` on `roster`.
async fn execute(
    (roster, service): (&Roster, &SyncService),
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
        Action::Operator(action, json) => {
            operator::execute((roster, service), action, json, out).await?;
        }
    }

    Ok(())
}

/// Returns why `error` ended a command: the reason of a refusal, and the
/// store's own failure otherwise.
pub(crate) fn reason(error: SyncError) -> BoxError {
    match error {
        SyncError::Refused(refusal) => Box::new(Refused(refusal_text(&refusal))),
        SyncError::Internal(failure) => failure,
    }
}

/// Returns what the operator reads of `refusal`. A refusal no command can
/// cause, such as a member that is not the owner, is worded by the fact that
/// the service refused alone, never by its internals.
fn refusal_text(refusal: &Refusal) -> String {
    match refusal {
        Refusal::Invalid(message)
        | Refusal::AlwaysAsks(message)
        | Refusal::LimitReached(message) => message.clone(),
        Refusal::MemberNotFound => "no member has that login".to_owned(),
        Refusal::ProjectExists => "a project has that key".to_owned(),
        Refusal::AlreadyMember => "that member belongs to the project already".to_owned(),
        Refusal::OwnerCannotLeave => "the owner cannot leave the project".to_owned(),
        Refusal::IdeaNotFound => "the project has no idea with that identifier".to_owned(),
        Refusal::IdeaNotProposed => "the idea has no proposal waiting for the owner".to_owned(),
        Refusal::PossibleDuplicates { blocking, .. } => {
            format!(
                "open tasks may describe the same work: {}",
                tasks(blocking.iter())
            )
        }
        Refusal::PossibleDuplicatesInCall(calls) => {
            let positions: Vec<String> = calls
                .iter()
                .map(|call| {
                    format!(
                        "@{} {} resembles {}",
                        call.position,
                        call.title,
                        tasks(call.blocking.iter().chain(&call.equal))
                    )
                })
                .collect();

            format!(
                "open tasks may describe the same work: {}",
                positions.join("; ")
            )
        }
        _ => "the service refused the request".to_owned(),
    }
}

/// Returns `tasks` as `#number title`, separated by commas.
fn tasks<'task>(tasks: impl Iterator<Item = &'task TaskSummary>) -> String {
    let named: Vec<String> = tasks
        .map(|task| format!("#{} {}", task.number, task.title))
        .collect();

    named.join(", ")
}

#[cfg(test)]
#[path = "admin_test.rs"]
mod tests;
