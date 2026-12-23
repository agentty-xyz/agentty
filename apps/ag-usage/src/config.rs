//! The command line, and the settings it takes from the environment.

use std::env;
use std::path::PathBuf;

use clap::Parser;

/// The variable that holds the member's token. It has no flag, since a
/// machine's other programs can read a command line.
pub(crate) const TOKEN_VARIABLE: &str = "AGENTTY_SYNC_TOKEN";
/// The milliseconds of a day.
const DAY_MS: u64 = 24 * 60 * 60 * 1_000;

/// Reports what Claude Code runs used on their Sync tasks, counted from
/// Claude Code's records on this machine. It is safe to repeat: a report
/// replaces the earlier one of the same run.
#[derive(Debug, Parser)]
#[command(
    name = "ag-usage",
    version,
    after_help = "The member's Sync token comes from the environment variable AGENTTY_SYNC_TOKEN. \
                  A dry run needs neither it nor a server."
)]
pub(crate) struct Cli {
    /// Report the runs that were active in this many past days.
    #[arg(long, default_value_t = 7, value_name = "DAYS")]
    pub(crate) days: u64,
    /// Print what would be reported, and send nothing.
    #[arg(long)]
    pub(crate) dry_run: bool,
    /// The key of the Sync project to report to. Runs that worked on tasks of
    /// another project are left out.
    #[arg(long, env = "AGENTTY_SYNC_PROJECT", value_name = "KEY")]
    pub(crate) project: String,
    /// The address of Sync's MCP endpoint, such as
    /// `http://127.0.0.1:8788/mcp/acme`.
    #[arg(
        long,
        env = "AGENTTY_SYNC_URL",
        required_unless_present = "dry_run",
        value_name = "URL"
    )]
    pub(crate) server: Option<String>,
    /// The folder to look for records in [default: `projects` in
    /// `$CLAUDE_CONFIG_DIR`, or in `~/.claude`].
    #[arg(long, value_name = "FOLDER")]
    records: Option<PathBuf>,
}

impl Cli {
    /// Returns the folder to look for records in: `--records`, or the one
    /// Claude Code writes to.
    pub(crate) fn records(&self) -> PathBuf {
        self.records.clone().unwrap_or_else(|| {
            env::var_os("CLAUDE_CONFIG_DIR")
                .map(PathBuf::from)
                .or_else(|| env::home_dir().map(|home| home.join(".claude")))
                .unwrap_or_default()
                .join("projects")
        })
    }

    /// Returns the start of the reported days, counted back from `now_ms`.
    pub(crate) fn since_ms(&self, now_ms: u64) -> u64 {
        now_ms.saturating_sub(self.days.saturating_mul(DAY_MS))
    }
}
