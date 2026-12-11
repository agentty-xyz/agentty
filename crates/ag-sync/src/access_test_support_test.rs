//! A fake of the signed-token port: tokens it signs itself.

use super::{AccessTokens, TokenIdentity};

/// The access tokens of the fake: `fake.<github_id>.<login>.<until>`, live
/// while the time in seconds is before `until`.
pub(crate) struct FakeAccessTokens;

impl FakeAccessTokens {
    /// Returns a token for the account `github_id` with `login`, live until
    /// `until_seconds`.
    pub(crate) fn token(github_id: u64, login: &str, until_seconds: u64) -> String {
        format!("fake.{github_id}.{login}.{until_seconds}")
    }
}

impl AccessTokens for FakeAccessTokens {
    fn verify(&self, token: &str, now_seconds: u64) -> Option<TokenIdentity> {
        let mut parts = token.split('.');
        let (Some("fake"), Some(github_id), Some(login), Some(until), None) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return None;
        };
        let until: u64 = until.parse().ok()?;
        let github_id: u64 = github_id.parse().ok()?;

        (now_seconds < until).then(|| TokenIdentity {
            github_id,
            login: login.to_owned(),
        })
    }
}
