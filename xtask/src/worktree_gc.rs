//! `worktree-gc`: runs the shared worktree collector of `ag-worktree` on the
//! repository of the current directory and prints its report.

use std::io::{self, Write};

use ag_worktree::Collection;
use clap::Args;

/// Ignored entries a worktree may go with: the coverage reports, the
/// documentation build, Python caches, and Finder files.
const RESTORABLE: [&str; 8] = [
    ".DS_Store",
    ".coverage",
    "__pycache__",
    "coverage.lcov",
    "design-gallery-check.lcov",
    "docs/site/public",
    "merge-queue-pass.lcov",
    "timing-action.lcov",
];

/// What a collection covers beyond landed worktrees.
#[derive(Args)]
pub(crate) struct Options {
    /// Also removes the `target/` of each idle worktree that stays.
    #[arg(long)]
    build_output: bool,
    /// Lists what a collection would do and changes nothing.
    #[arg(long)]
    dry_run: bool,
    /// Never asks GitHub whether a branch's pull request merged.
    #[arg(long)]
    offline: bool,
}

impl Options {
    /// Returns the collection these options ask for, from the current
    /// directory.
    fn collection(&self) -> Collection {
        let mut collection = Collection::new(".");
        collection.build_output = self.build_output;
        collection.dry_run = self.dry_run;
        collection.offline = self.offline;
        collection.restorable = RESTORABLE.map(str::to_owned).to_vec();

        collection
    }
}

/// Collects the worktrees and prints the report.
pub(crate) fn run(options: &Options) -> Result<(), String> {
    write_report(
        &ag_worktree::collect(&options.collection())?,
        &mut io::stdout().lock(),
    )
}

/// Writes the collector's report as its own lines.
fn write_report(report: &str, writer: &mut impl Write) -> Result<(), String> {
    writeln!(writer, "{report}").map_err(|error| format!("Failed to write the report: {error}"))
}

#[cfg(test)]
#[path = "worktree_gc_test.rs"]
mod tests;
