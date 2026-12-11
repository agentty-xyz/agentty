use super::super::failure::{DatabaseFailure, undecodable};
use crate::domain::refusal::SyncError;

#[test]
fn every_failure_describes_itself_without_content() {
    // Arrange
    let failures = [
        DatabaseFailure::InvalidUrl,
        DatabaseFailure::Migration,
        DatabaseFailure::Database {
            sqlstate: Some("40001".to_owned()),
        },
        DatabaseFailure::Database { sqlstate: None },
        DatabaseFailure::Undecodable,
    ];

    // Act
    let messages = failures.map(|failure| failure.to_string());

    // Assert
    assert_eq!(
        messages,
        [
            "the database URL is not a Postgres URL",
            "migrating the database failed",
            "the database failed with SQLSTATE 40001",
            "the database failed",
            "the database holds a value the store cannot read",
        ]
    );
}

#[test]
fn an_undecodable_value_is_an_internal_failure() {
    // Act
    let failure = undecodable();

    // Assert
    assert!(
        matches!(&failure, SyncError::Internal(error)
            if error.to_string() == "the database holds a value the store cannot read"),
        "{failure:?}"
    );
}
