//! Access tokens: which account an MCP request acts for, and when a token
//! was last used.

use ag_sync_types::limit::TOKEN_NAME_MAX_CHARS;
use ag_sync_types::model::TokenSummary;

use crate::domain::account::Account;
use crate::domain::project::ProjectKey;
use crate::domain::refusal::Refusal;
use crate::domain::secret::SecretHash;
use crate::domain::text;

/// Shortest time between two recorded uses of one token.
pub const LAST_USE_INTERVAL_MS: u64 = 60_000;

/// Lifetime of an ephemeral project-scoped MCP token: one hour.
pub const MCP_TOKEN_TTL_MS: u64 = 60 * 60 * 1000;

/// Name stamped onto ephemeral session MCP tokens (never shown in personal
/// token listings).
const MCP_TOKEN_NAME: &str = "Session MCP";

/// A live token, without its secret.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Token {
    /// The account it acts for.
    pub account: Account,
    /// When it was created, in Unix epoch milliseconds.
    pub created_at_ms: u64,
    /// When it stops working, if it expires.
    pub expires_at_ms: Option<u64>,
    /// Names the token for revocation; it is neither the token nor its
    /// hash.
    pub id: String,
    /// When it last authenticated, if it has.
    pub last_used_at_ms: Option<u64>,
    /// What it is called.
    pub name: String,
    /// The project it is limited to, if any.
    pub project_key: Option<ProjectKey>,
}

impl Token {
    /// Returns a token of `account` named `name`, identified by `id` and
    /// created at `created_at_ms`.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] naming `name` when it is empty or too
    /// long.
    pub fn new(
        account: Account,
        id: String,
        name: &str,
        created_at_ms: u64,
    ) -> Result<Self, Refusal> {
        Ok(Self {
            account,
            created_at_ms,
            expires_at_ms: None,
            id,
            last_used_at_ms: None,
            name: text::line("name", name, TOKEN_NAME_MAX_CHARS)?,
            project_key: None,
        })
    }

    /// Returns an ephemeral token for `account`, pinned to `project_key`
    /// and expiring at `created_at_ms + MCP_TOKEN_TTL_MS`.
    pub fn ephemeral(
        account: Account,
        id: String,
        project_key: ProjectKey,
        created_at_ms: u64,
    ) -> Self {
        Self {
            account,
            created_at_ms,
            expires_at_ms: Some(created_at_ms.saturating_add(MCP_TOKEN_TTL_MS)),
            id,
            last_used_at_ms: None,
            name: MCP_TOKEN_NAME.to_owned(),
            project_key: Some(project_key),
        }
    }

    /// Returns the token as its listing shows it.
    pub fn to_api(&self) -> TokenSummary {
        TokenSummary {
            created_at_ms: self.created_at_ms,
            id: self.id.clone(),
            last_used_at_ms: self.last_used_at_ms,
            name: self.name.clone(),
        }
    }
}

/// The caller identified by a live token during authentication.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthenticatedToken {
    /// The account the token acts for.
    pub account: Account,
    /// The project the token is limited to, if any.
    pub project_key: Option<ProjectKey>,
}

/// A token to store: its record and its secret's hash.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NewToken {
    /// The hash the store keeps in place of the token.
    pub hash: SecretHash,
    /// The token's record.
    pub token: Token,
}

/// Returns whether a use at `now_ms` is recorded, given the last recorded
/// use: at most once every [`LAST_USE_INTERVAL_MS`].
pub fn records_use(last_used_at_ms: Option<u64>, now_ms: u64) -> bool {
    last_used_at_ms.is_none_or(|last_used_at_ms| {
        now_ms.saturating_sub(last_used_at_ms) >= LAST_USE_INTERVAL_MS
    })
}

#[cfg(test)]
#[path = "token_test.rs"]
mod tests;
