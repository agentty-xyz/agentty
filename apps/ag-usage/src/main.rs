//! `ag-usage`: reports what Claude Code runs used on their Sync tasks. It
//! reads the records Claude Code keeps on this machine, counts each response
//! once, finds the task each run worked on, and sends the totals with Sync's
//! `report_usage` tool. It keeps no state: every run counts again and replaces
//! what an earlier run reported.

use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};
use std::{env, io};

use clap::Parser;

use crate::config::{Cli, TOKEN_VARIABLE};

mod attribution;
mod collection;
mod config;
mod record;
mod run;
mod sync;

#[cfg(test)]
#[path = "test_support_test.rs"]
mod test_support;

#[tokio::main]
async fn main() -> ExitCode {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());

    ExitCode::from(
        run::catch_up(
            Cli::parse(),
            env::var(TOKEN_VARIABLE).ok(),
            u64::try_from(now_ms).unwrap_or(u64::MAX),
            (&mut io::stdout(), &mut io::stderr()),
        )
        .await,
    )
}
