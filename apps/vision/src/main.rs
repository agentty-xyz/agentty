//! `agentty-vision`: Agentty Vision as one program a GitHub Actions job
//! runs. `agentty-vision review` reviews one pull request with a model,
//! posts the review with the job's token, and exits; the `ag-vision` core
//! library owns the prompt, the read-only tools, the agent, and the body.

use std::io;
use std::process::ExitCode;

use clap::Parser;

use crate::config::{Cli, Command};

mod config;
mod event;
mod review;
mod run;
mod summary;

#[cfg(test)]
#[path = "test_support_test.rs"]
mod test_support;

#[tokio::main]
async fn main() -> ExitCode {
    let Command::Review(review) = Cli::parse().command;

    ExitCode::from(run::review(*review, &mut io::stdout(), &mut io::stderr()).await)
}
