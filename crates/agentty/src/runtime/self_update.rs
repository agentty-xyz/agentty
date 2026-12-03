//! `agentty self update`: the application update without the terminal UI.
//!
//! The command runs the update the terminal UI applies in the background,
//! through the same [`VersionTaskRunner`]: it looks up the latest release,
//! says so when this one is current, and otherwise updates through the
//! installer that owns the running binary. Unlike the background update it
//! reports the old and new versions, and why an update did not happen.

use std::io::Write;

use crate::app::task::{RealVersionTaskRunner, VersionTaskRunner};
use crate::infra::version::{UpdateOutcome, VersionError, is_newer_than_current_version};

/// Exit code of a latest release that could not be looked up.
pub const EXIT_LOOKUP_FAILED: u8 = 1;
/// Exit code of an installation that cannot be updated in place.
pub const EXIT_UNSUPPORTED: u8 = 3;
/// Exit code of an installer that failed or did not finish.
pub const EXIT_UPDATE_FAILED: u8 = 4;

/// Most lines of an installer's error output the command shows.
const INSTALLER_OUTPUT_LINES: usize = 20;

/// Updates this Agentty to the latest release. Progress goes to `out`, and
/// the reasons no update happened to `err`.
///
/// Returns the exit code: `0` when the release was installed, is already the
/// latest, or needs no install, [`EXIT_LOOKUP_FAILED`] when the latest
/// release could not be looked up, [`EXIT_UNSUPPORTED`] when the
/// installation cannot be updated in place, and [`EXIT_UPDATE_FAILED`] when
/// its installer failed.
pub async fn update(out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    update_with(&RealVersionTaskRunner, env!("CARGO_PKG_VERSION"), out, err).await
}

/// Runs [`update`] against `runner` for the running `current_version`.
async fn update_with(
    runner: &dyn VersionTaskRunner,
    current_version: &str,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> u8 {
    let Some(latest) = runner.latest_version_tag().await else {
        let _ = writeln!(
            err,
            "Could not look up the latest Agentty version: it needs `npm`, or `curl`, on `PATH` \
             and the npm registry reachable."
        );

        return EXIT_LOOKUP_FAILED;
    };
    if !is_newer_than_current_version(current_version, &latest) {
        let _ = writeln!(
            out,
            "Agentty v{current_version} is already the latest version."
        );

        return 0;
    }
    let _ = writeln!(
        out,
        "Updating Agentty from v{current_version} to {latest}..."
    );
    match runner.run_update().await {
        Ok(UpdateOutcome::Installed) => {
            let _ = writeln!(
                out,
                "Updated Agentty from v{current_version} to {latest}. Restart Agentty to use it."
            );

            0
        }
        Ok(UpdateOutcome::AlwaysLatest) => {
            let _ = writeln!(
                out,
                "This Agentty runs through `npx`, which fetches the latest release on each run, \
                 so there is nothing to install."
            );

            0
        }
        Err(error) => report_failure(&error, err),
    }
}

/// Writes why the update did not happen to `err` and returns the exit code.
fn report_failure(error: &VersionError, err: &mut dyn Write) -> u8 {
    let _ = writeln!(err, "{error}.");
    match error {
        VersionError::UnknownInstallation => EXIT_UNSUPPORTED,
        VersionError::NonZeroExit { stderr, .. } => {
            let lines: Vec<&str> = stderr.lines().collect();
            let shown = &lines[lines.len().saturating_sub(INSTALLER_OUTPUT_LINES)..];
            for line in shown {
                let _ = writeln!(err, "{line}");
            }

            EXIT_UPDATE_FAILED
        }
        VersionError::CommandSpawn { .. }
        | VersionError::CommandTimedOut { .. }
        | VersionError::InstallerStaging { .. }
        | VersionError::ResponseParse { .. } => EXIT_UPDATE_FAILED,
    }
}

#[cfg(test)]
#[path = "self_update_test.rs"]
mod tests;
