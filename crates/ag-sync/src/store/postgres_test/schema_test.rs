//! The baseline creates the schema of Sync's earlier migration history, so a
//! database made from it answers the same queries as one made step by step.
//! `schema_catalog.txt` lists that schema as `schema_catalog.sql` reads it:
//! columns in order with their types, defaults, and collations, constraints,
//! indexes, and the extensions.

use sqlx::{AssertSqlSafe, Connection, PgConnection};

use super::database_test::database_test;
use crate::store::contract::support_test::TestResult;

/// The baseline migration's statements.
const BASELINE: &str = include_str!("../../../migrations/001_baseline.sql");

/// The schema of the earlier migration history.
const EARLIER_SCHEMA: &str = include_str!("schema_catalog.txt");

/// What `schema_catalog.sql` reads, one object per line.
const CATALOG: &str = include_str!("schema_catalog.sql");

/// Returns what [`CATALOG`] reads from the database, as the snapshot writes it.
async fn catalog(connection: &mut PgConnection) -> Result<String, sqlx::Error> {
    let lines: Vec<String> = sqlx::query_scalar(CATALOG).fetch_all(connection).await?;

    Ok(format!("{}\n", lines.join("\n")))
}

database_test! {
async fn the_baseline_creates_the_schema_of_the_earlier_migration_history(options) -> TestResult {
    // Arrange
    let mut connection = PgConnection::connect_with(&options).await?;
    sqlx::raw_sql(AssertSqlSafe(BASELINE))
        .execute(&mut connection)
        .await?;

    // Act
    let created = catalog(&mut connection).await?;

    // Assert
    assert_eq!(created, EARLIER_SCHEMA);

    Ok(())
}
}
