//! The port for credentials the core cannot check itself: access tokens that
//! the program embedding Sync signs. With none, only the tokens the store
//! holds authenticate.

/// The account a signed access token acts for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TokenIdentity {
    /// The account's identifier.
    pub github_id: u64,
    /// The account's login.
    pub login: String,
}

/// A port that verifies signed access tokens.
pub trait AccessTokens: Send + Sync {
    /// Returns whom `token` acts for at `now_seconds` since the epoch, or
    /// `None` for a token that is not a live signed access token.
    fn verify(&self, token: &str, now_seconds: u64) -> Option<TokenIdentity>;
}

#[cfg(test)]
#[path = "access_test_support_test.rs"]
pub(crate) mod test_support;
