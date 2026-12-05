//! `major.minor.patch` versions read from forge CLIs and servers.

use std::fmt;

/// One version reduced to its `major.minor.patch` core, so `18.1.1-ee`,
/// `17.0.0-pre`, and `15.6.0` compare by their numbers alone.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct ToolVersion {
    major: u64,
    minor: u64,
    patch: u64,
}

impl ToolVersion {
    /// Builds one version from its three numbers.
    pub(crate) const fn new(major: u64, minor: u64, patch: u64) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// Reads one version token: three dot-separated numbers, then nothing or
    /// a suffix that starts with `-` or `+`, such as `18.1.1-ee`. A leading
    /// `v` is allowed.
    pub(crate) fn parse(token: &str) -> Option<Self> {
        let token = token.strip_prefix('v').unwrap_or(token);
        let core = token.split(['-', '+']).next()?;
        let mut numbers = core.split('.');
        let version = Self::new(
            parse_number(numbers.next()?)?,
            parse_number(numbers.next()?)?,
            parse_number(numbers.next()?)?,
        );

        numbers.next().is_none().then_some(version)
    }

    /// Reads the first whitespace-separated token of `text` that is a
    /// version, such as `1.133.0` in `glab 1.133.0 (093bdd1b8)`.
    pub(crate) fn find_in(text: &str) -> Option<Self> {
        text.split_whitespace().find_map(Self::parse)
    }
}

impl fmt::Display for ToolVersion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Reads one run of ASCII digits, refusing signs, spaces, and overflow.
fn parse_number(digits: &str) -> Option<u64> {
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }

    digits.parse().ok()
}

#[cfg(test)]
#[path = "forge_version_test.rs"]
mod tests;
