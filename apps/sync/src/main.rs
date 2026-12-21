//! `sync-server`: the self-hosted Sync server. Agents take, note on, and finish
//! tasks over MCP; this program holds the configuration and the composition
//! of the `ag-sync` core library, which owns every rule.

use std::process::ExitCode;

use ag_sync::BoxError;
use clap::Parser;

use crate::admin::Action;
use crate::config::{Cli, Command, ModelCommand};
use crate::serve::StoreChoice;

mod admin;
mod config;
mod logging;
mod model;
mod operator;
mod serve;
mod signal;

#[cfg(test)]
#[path = "fixture_test_support_test.rs"]
mod fixture;

#[tokio::main]
async fn main() -> ExitCode {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let cli = Cli::parse();
    logging::init(!matches!(cli.command, Command::Serve(_)));

    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(%error, "sync-server failed");

            ExitCode::FAILURE
        }
    }
}

/// Runs the command the command line names.
///
/// # Errors
///
/// Returns the command's failure, which names no secret.
async fn run(cli: Cli) -> Result<(), BoxError> {
    match cli.command {
        Command::Serve(serve) => serve::run(serve.settings()?).await,
        Command::Model {
            command: ModelCommand::Fetch(fetch),
        } => model::run_fetch(&fetch, model::RELEASED_CHECKSUMS).await,
        Command::Member { storage, command } => {
            admin::run(
                storage.persistent()?,
                Action::Member(command),
                &mut std::io::stdout(),
                &mut std::io::stderr(),
            )
            .await
        }
        Command::Token { storage, command } => {
            admin::run(
                storage.persistent()?,
                Action::Token(command),
                &mut std::io::stdout(),
                &mut std::io::stderr(),
            )
            .await
        }
        Command::Project {
            storage,
            output,
            command,
        } => {
            operate(
                storage.persistent()?,
                Action::Operator(operator::Action::Project(command), output.json),
            )
            .await
        }
        Command::Idea {
            storage,
            output,
            command,
        } => {
            operate(
                storage.persistent()?,
                Action::Operator(operator::Action::Idea(command), output.json),
            )
            .await
        }
        Command::Decision {
            storage,
            output,
            command,
        } => {
            operate(
                storage.persistent()?,
                Action::Operator(operator::Action::Decision(command), output.json),
            )
            .await
        }
        Command::Review {
            storage,
            output,
            command,
        } => {
            operate(
                storage.persistent()?,
                Action::Operator(operator::Action::Review(command), output.json),
            )
            .await
        }
    }
}

/// Runs `action` on the store `choice` names, printing to the terminal.
async fn operate(choice: StoreChoice, action: Action) -> Result<(), BoxError> {
    admin::run(
        choice,
        action,
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    )
    .await
}
