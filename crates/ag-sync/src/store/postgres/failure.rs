//! Database failures, described without anything they carried. `sqlx`
//! errors may hold the connection URL, a statement's parameters, or a
//! stored value, and a failure is logged, so none of it is kept: every
//! `sqlx` error becomes a [`DatabaseFailure`] that keeps only its
//! `SQLSTATE`.

use std::borrow::Cow;
use std::error::Error;
use std::fmt::{self, Display, Formatter};

use sqlx::error::DatabaseError;

use crate::domain::refusal::SyncError;

/// Why the Postgres store failed.
#[derive(Debug, Eq, PartialEq)]
pub enum DatabaseFailure {
    /// The database URL is not a Postgres URL.
    InvalidUrl,
    /// Applying the embedded migrations failed.
    Migration,
    /// Connecting or a statement failed, with the `SQLSTATE` code when the
    /// database answered one, which names the condition and nothing else.
    Database {
        /// The `SQLSTATE` code of the database's answer, if it gave one.
        sqlstate: Option<String>,
    },
    /// The database holds a value no store writes.
    Undecodable,
}

impl From<sqlx::Error> for DatabaseFailure {
    /// Keeps only the `SQLSTATE` of `error`.
    fn from(error: sqlx::Error) -> Self {
        Self::Database {
            sqlstate: error
                .as_database_error()
                .and_then(DatabaseError::code)
                .map(Cow::into_owned),
        }
    }
}

impl Display for DatabaseFailure {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl => formatter.write_str("the database URL is not a Postgres URL"),
            Self::Migration => formatter.write_str("migrating the database failed"),
            Self::Database {
                sqlstate: Some(sqlstate),
            } => write!(formatter, "the database failed with SQLSTATE {sqlstate}"),
            Self::Database { sqlstate: None } => formatter.write_str("the database failed"),
            Self::Undecodable => {
                formatter.write_str("the database holds a value the store cannot read")
            }
        }
    }
}

impl Error for DatabaseFailure {}

impl From<DatabaseFailure> for SyncError {
    fn from(failure: DatabaseFailure) -> Self {
        Self::Internal(Box::new(failure))
    }
}

impl From<sqlx::Error> for SyncError {
    /// Returns the content-free failure of `error`, so the Postgres store
    /// answers every `sqlx` error with `?`.
    fn from(error: sqlx::Error) -> Self {
        DatabaseFailure::from(error).into()
    }
}

/// Returns the failure of a stored value no store writes.
pub(crate) fn undecodable() -> SyncError {
    DatabaseFailure::Undecodable.into()
}
