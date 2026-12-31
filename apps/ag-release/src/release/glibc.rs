//! Checks that a built `*-linux-gnu` binary starts on the oldest glibc the
//! release supports.
//!
//! A binary names the glibc versions it needs, and the dynamic loader refuses
//! to start it on a system that lacks one of them. Those versions come from
//! the glibc of the machine that linked the binary, so building on a newer
//! system silently raises the minimum.

use std::ffi::OsString;
use std::path::Path;

use crate::release::config::{GlibcVersion, TABLE};
use crate::release::process::{ProcessCommand, ProcessRunner};
use crate::release::target::Target;

/// Prefix of the version names glibc defines, such as `GLIBC_2.35`.
const VERSION_PREFIX: &str = "GLIBC_";

/// Flag of a version the loader accepts as missing, because the binary uses
/// only weak symbols of it.
const WEAK_FLAG: &str = "WEAK";

/// Fails unless `binary`, built for `target`, starts on glibc `minimum`.
///
/// # Errors
/// Returns an error when `readelf` cannot read the binary, or one naming the
/// newer versions that the binary needs.
pub(crate) fn check(
    process: &dyn ProcessRunner,
    binary: &Path,
    target: Target,
    minimum: GlibcVersion,
) -> Result<(), String> {
    let output = process.output(&ProcessCommand {
        args: vec![
            OsString::from("--version-info"),
            OsString::from("--wide"),
            binary.into(),
        ],
        current_dir: None,
        program: OsString::from("readelf"),
    })?;
    let newer = newer_versions(&String::from_utf8_lossy(&output), minimum);
    if newer.is_empty() {
        return Ok(());
    }

    Err(format!(
        "`{}` needs glibc {}, but `{TABLE}.min-glibc` is {minimum}; build `{target}` on a system \
         with glibc {minimum} or older, or raise `min-glibc`",
        binary.display(),
        newer
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

/// Returns the glibc versions above `minimum` that `version_info`, the output
/// of `readelf --version-info`, lists as needed, in ascending order.
///
/// A needed version is a line such as
/// `0x00a0:   Name: GLIBC_2.43  Flags: none  Version: 30`; the symbol lines
/// put the name in parentheses instead. Labels such as `Name:` are translated,
/// so they are not matched.
fn newer_versions(version_info: &str, minimum: GlibcVersion) -> Vec<GlibcVersion> {
    let mut newer = version_info
        .lines()
        .filter(|line| !line.split_whitespace().any(|word| word == WEAK_FLAG))
        .filter_map(|line| {
            line.split_whitespace()
                .find_map(|word| word.strip_prefix(VERSION_PREFIX))
        })
        .filter_map(GlibcVersion::from_symbol_version)
        .filter(|version| *version > minimum)
        .collect::<Vec<_>>();
    newer.sort_unstable();
    newer.dedup();

    newer
}

#[cfg(test)]
#[path = "glibc_test.rs"]
mod tests;
