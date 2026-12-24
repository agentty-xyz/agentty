//! The count of the notices that never arrived covers every table of notices.

use sqlx::{Connection, PgConnection};

use super::database_test::database_test;
use crate::store::contract::support_test::TestResult;
use crate::store::postgres::PostgresStore;
use crate::store::postgres::notice::UNDELIVERED;

/// Reads the tables that keep how a delivery went: those with an outcome, a
/// count of attempts, and when the next one is due.
const NOTICE_TABLES: &str = "SELECT table_name::text FROM information_schema.columns WHERE \
                             table_schema = 'public' AND column_name IN ('outcome', 'attempts', \
                             'due_at_ms') GROUP BY table_name HAVING count(*) = 3 ORDER BY \
                             table_name";

database_test! {
async fn the_undelivered_notices_are_read_from_every_table_of_notices(options) -> TestResult {
    // Arrange
    PostgresStore::connect_with(options.clone()).await?.close().await;
    let mut connection = PgConnection::connect_with(&options).await?;

    // Act
    let tables: Vec<String> = sqlx::query_scalar(NOTICE_TABLES)
        .fetch_all(&mut connection)
        .await?;
    connection.close().await?;

    // Assert
    assert!(tables.len() >= 4, "{tables:?}");
    for table in &tables {
        assert!(
            UNDELIVERED.contains(&format!(" FROM {table} WHERE project_id = $1")),
            "add `{table}` to the count of the store, and to the memory store's endings"
        );
    }

    Ok(())
}
}
