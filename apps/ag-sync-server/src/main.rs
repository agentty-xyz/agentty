//! `ag-sync`: the self-hosted Sync server. Agents take, note on, and finish
//! tasks over MCP; this program holds the configuration and the composition
//! of the `ag-sync` core library, which owns every rule.

use std::process::ExitCode;

use ag_sync::BoxError;
use clap::Parser;

use crate::admin::Action;
use crate::config::{Cli, Command, ModelCommand};

mod admin;
mod config;
mod logging;
mod model;
mod serve;
mod signal;

#[cfg(test)]
#[path = "fixture_test_support_test.rs"]
mod fixture;

#[tokio::main]
async fn main() -> ExitCode {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cli = Cli::parse();
    logging::init();

    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(%error, "ag-sync failed");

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
    }
}
