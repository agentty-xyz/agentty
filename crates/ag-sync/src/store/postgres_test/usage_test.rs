//! What the database itself keeps of a task's usage: the constraints that say
//! which rows it may hold, and the rows the store reads back.

use sqlx::{Connection, PgConnection};

use super::database_test::{CHECK_VIOLATION, database_test, sqlstate};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::refusal::SyncError;
use crate::service::test_support::octocat;
use crate::store::Store;
use crate::store::contract::support_test::{TestResult, create_tasks, key, seed};
use crate::store::contract::usage_test::{full, tokens};
use crate::store::postgres::PostgresStore;

/// The SQLSTATE of a foreign key violation.
const FOREIGN_KEY_VIOLATION: &str = "23503";

database_test! {
async fn a_usage_row_keeps_to_its_limits_and_to_a_task_of_its_project(options) -> TestResult {
    // Arrange
    let store = PostgresStore::connect_with(options.clone()).await?;
    seed(&store).await?;
    create_tasks(&store, &["One"]).await?;
    store
        .report_usage(&key()?, 1, full("run-1"), &octocat(), TEST_NOW_MS)
        .await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let refused = [
        "source = ''",
        "source = '-run'",
        "source = repeat('x', 65)",
        "label = 'a b'",
        "measured_by = '/usr/bin/x'",
        "model = 'a b'",
        "model = repeat('x', 101)",
        "input_tokens = -1",
        "input_tokens = 1000000000001",
        "output_tokens = 1000000000001",
        "input_tokens = 5, cached_input_tokens = 6",
        "active_seconds = 1000000001",
        "cpu_seconds = -1",
        "memory_gb_seconds = 1000000001",
        "basis = 'guessed'",
        "as_of_ms = -1",
        "reported_at_ms = -1",
        "github_id = -1",
        "input_tokens = NULL, cached_input_tokens = NULL, output_tokens = NULL, active_seconds = \
         NULL, cpu_seconds = NULL, memory_gb_seconds = NULL",
    ];

    // Act
    let mut states = Vec::new();
    for change in refused {
        states.push((
            change,
            sqlstate(&mut connection, &format!("UPDATE task_usage SET {change}")).await,
        ));
    }
    let elsewhere = sqlstate(&mut connection, "UPDATE task_usage SET task_number = 2").await;
    let read = store.task_usage(&key()?, 1).await?;
    store.close().await;
    connection.close().await?;

    // Assert
    for (change, state) in states {
        assert_eq!(state.as_deref(), Some(CHECK_VIOLATION), "{change}");
    }
    assert_eq!(elsewhere.as_deref(), Some(FOREIGN_KEY_VIOLATION));
    let reports: Vec<_> = read.into_iter().map(|usage| usage.report).collect();
    assert_eq!(reports, [full("run-1")]);

    Ok(())
}
}

database_test! {
async fn a_usage_row_with_a_basis_no_rule_spells_fails_the_read(options) -> TestResult {
    // Arrange
    let store = PostgresStore::connect_with(options.clone()).await?;
    seed(&store).await?;
    create_tasks(&store, &["One"]).await?;
    store
        .report_usage(&key()?, 1, tokens("run-1", 1), &octocat(), TEST_NOW_MS)
        .await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    for statement in [
        "ALTER TABLE task_usage DROP CONSTRAINT task_usage_basis",
        "UPDATE task_usage SET basis = 'guessed'",
    ] {
        sqlx::raw_sql(statement).execute(&mut connection).await?;
    }

    // Act
    let read = store.task_usage(&key()?, 1).await;
    store.close().await;
    connection.close().await?;

    // Assert
    assert!(matches!(read, Err(SyncError::Internal(_))));

    Ok(())
}
}
