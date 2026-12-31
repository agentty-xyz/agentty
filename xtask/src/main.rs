//! Workspace maintenance command-line tasks.

mod affected_clippy;
mod api_doc;
mod cargo_environment;
mod check_coverage;
mod check_execution_boundary;
mod check_instruction;
mod check_inventory;
mod check_manifest;
mod check_migration;
mod check_module_router;
mod check_standard;
mod design_token;
mod e2e_container;
mod file_system;
mod forge_text;
mod format_changed;
mod own_feature;
mod paused_clock;
mod repository;
mod slow_test;
mod timing;
mod validation;
mod worktree_gc;

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use tracing::error;

/// Command-line entry point for workspace maintenance tasks.
#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

/// Supported maintenance subcommands.
#[derive(Subcommand)]
enum Command {
    /// Writes the tables between `api-docs` markers in the documentation
    /// pages that opt in, from committed JSON Schemas; with `--check`, fails
    /// when one is stale.
    ApiDocs(api_doc::Options),
    /// Runs strict Clippy, or `cargo check` with `--check`, for the packages
    /// changed files can affect.
    Clippy(affected_clippy::Options),
    /// Reports every uncovered line and function in an LCOV report.
    #[command(name = "check-coverage")]
    Coverage(check_coverage::Options),
    /// Validates that model execution flows only through worker-owned crates.
    #[command(name = "check-execution-boundary")]
    ExecutionBoundary,
    /// Validates instruction references, aliases, and documented hook names.
    #[command(name = "check-instructions")]
    Instructions,
    /// Validates that the instruction inventory lists every guide, skill, and
    /// template with its current hash and a case, and that no Rust source
    /// writes a note to a model inline.
    #[command(name = "check-inventory")]
    Inventory,
    /// Validates that `apps/` packages build binaries and `crates/` packages
    /// are libraries that build no undeclared binary and depend on no app.
    #[command(name = "check-layout")]
    Layout,
    /// Validates that member manifests inherit workspace dependencies, do not
    /// enable Tokio's `full` feature, enable `test-util` where sources use
    /// Tokio's paused clock, and avoid banned dependencies.
    #[command(name = "check-manifests")]
    Manifests,
    /// Validates SQL migration names and numbering across workspace crates and
    /// rejects edits to migrations that exist at the branch fork point.
    #[command(name = "check-migrations")]
    Migrations,
    /// Validates that module files paired with a same-named directory only
    /// declare child modules and re-exports.
    #[command(name = "check-module-routers")]
    ModuleRouters,
    /// Type-checks the tests of each package that changed files can affect
    /// with only the features its own manifest selects.
    #[command(name = "check-own-features")]
    OwnFeatures(own_feature::Options),
    /// Validates that `standards.toml` names existing exports, that
    /// exported instructions, skills, and rules name nothing only this
    /// workspace has, and that every shared tool is pinned and locked.
    #[command(name = "check-standards")]
    Standards,
    /// Compares repeated CI timing artifacts with matching provenance.
    CompareTimings(timing::Options),
    /// Generates the design token stylesheets from `design/tokens.json`; with
    /// `--check`, fails when one is stale. Both modes fail when a
    /// hand-written stylesheet names a raw colour or a declared colour pair
    /// misses its contrast minimum.
    DesignTokens(design_token::Options),
    /// Runs Agentty E2E tests in the pinned image, one local run at a time.
    E2eContainer,
    /// Runs the live check of the forge text cleaners against a private
    /// throwaway GitHub repository: `collect` sends the corpus and saves what
    /// GitHub did, `classify` writes the observations.
    ForgeText(forge_text::Options),
    /// Formats Rust files changed since the branch fork point.
    Fmt(format_changed::Options),
    /// Reports slow tests in a nextest `JUnit` report and checks a duration
    /// threshold against an allowlist.
    SlowTests(slow_test::Options),
    /// Runs cataloged checks with package selection and target coordination.
    Validate(validation::Options),
    /// Collects the agent worktrees under `.claude/worktrees/` whose work has
    /// landed and reports the rest.
    #[command(name = "worktree-gc")]
    WorktreeGc(worktree_gc::Options),
}

/// Runs the selected maintenance command and returns the process exit code.
fn main() -> ExitCode {
    tracing_subscriber::fmt::init();

    let cli = Cli::parse();
    let result = match cli.command {
        Some(Command::ApiDocs(options)) => api_doc::run(&options),
        Some(Command::Clippy(options)) => affected_clippy::run(&options),
        Some(Command::Coverage(options)) => check_coverage::run(&options),
        Some(Command::ExecutionBoundary) => check_execution_boundary::run(),
        Some(Command::Instructions) => check_instruction::run(),
        Some(Command::Inventory) => check_inventory::run(),
        Some(Command::Layout) => ag_layout::check_workspace(),
        Some(Command::Manifests) => check_manifest::run(),
        None | Some(Command::Migrations) => check_migration::run(),
        Some(Command::ModuleRouters) => check_module_router::run(),
        Some(Command::OwnFeatures(options)) => own_feature::run(&options),
        Some(Command::Standards) => check_standard::run(),
        Some(Command::CompareTimings(options)) => timing::run(&options),
        Some(Command::DesignTokens(options)) => design_token::run(&options),
        Some(Command::E2eContainer) => e2e_container::run(),
        Some(Command::ForgeText(options)) => forge_text::run(&options),
        Some(Command::Fmt(options)) => format_changed::run(&options),
        Some(Command::SlowTests(options)) => slow_test::run(&options),
        Some(Command::Validate(options)) => validation::run(options),
        Some(Command::WorktreeGc(options)) => worktree_gc::run(&options),
    };

    if let Err(err) = result {
        error!("{err}");

        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}
