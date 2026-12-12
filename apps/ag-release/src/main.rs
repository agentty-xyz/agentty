//! Release command-line tool: plans, builds, and packages GitHub releases of a
//! Cargo workspace's binaries, and decides and runs the published-crate checks.

mod cargo_environment;
mod release;
mod release_gate;
mod semver_check;

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use tracing::error;

/// Command-line entry point for release tasks.
#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

/// Supported release subcommands.
#[derive(Subcommand)]
enum Command {
    /// Plans, builds, and packages GitHub releases of the workspace's
    /// binaries, and generates their release workflow.
    #[command(flatten)]
    Release(release::Command),
    /// Writes whether a change moves the workspace version or edits an input
    /// of the published-crate release checks.
    ReleaseGate(release_gate::Options),
    /// Runs `cargo semver-checks` for the published library crates that have
    /// a crates.io release.
    SemverChecks(semver_check::Options),
}

/// Runs the selected release command and returns the process exit code.
fn main() -> ExitCode {
    tracing_subscriber::fmt::init();

    let result = match Cli::parse().command {
        // The release commands report their own errors.
        Command::Release(command) => return release::run(&command),
        Command::ReleaseGate(options) => release_gate::run(&options),
        Command::SemverChecks(options) => semver_check::run(&options),
    };

    if let Err(err) = result {
        error!("{err}");

        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}
