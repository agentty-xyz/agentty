//! The failures of the `SQLite` store.

use crate::domain::refusal::SyncError;

/// A failure of the `SQLite` store. It never carries task text, tokens, or
/// claim ids.
#[derive(Debug, thiserror::Error)]
pub enum SqliteError {
    /// A query or a transaction failed.
    #[error("SQLite operation failed: {0}")]
    Database(#[from] sqlx::Error),

    /// A stored value is not the JSON the store wrote. The failure names no
    /// part of the value, which serde's own message would quote.
    #[error("a stored value is not valid JSON")]
    Json,

    /// A stored row is not what the store wrote.
    #[error("a stored row is malformed")]
    Malformed,

    /// The file could not be opened or migrated.
    #[error("the SQLite file could not be opened: {0}")]
    Open(#[from] ag_sqlite::Error),
}

impl From<serde_json::Error> for SqliteError {
    fn from(_: serde_json::Error) -> Self {
        Self::Json
    }
}

impl From<SqliteError> for SyncError {
    fn from(error: SqliteError) -> Self {
        Self::Internal(Box::new(error))
    }
}
