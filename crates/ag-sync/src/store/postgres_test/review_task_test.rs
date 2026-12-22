//! What the database itself keeps of a review task: the constraints that say
//! which rows may hold the review's columns.

use ag_sync_types::model::TaskKind;
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection};

use super::database_test::{CHECK_VIOLATION, database_test, sqlstate};
use crate::domain::refusal::SyncError;
use crate::store::Store;
use crate::store::contract::support_test::{TestResult, key, new_task, seed};
use crate::store::postgres::PostgresStore;

/// Creates task 1, a plain task, in a store of the database `options` names,
/// and returns the store.
async fn filed(options: &PgConnectOptions) -> TestResult<PostgresStore> {
    let store = PostgresStore::connect_with(options.clone()).await?;
    seed(&store).await?;
    store.create_task(&key()?, new_task("Plain")?).await?;

    Ok(store)
}

database_test! {
async fn the_review_columns_belong_to_reviews_alone_and_stay_in_their_limits(options) -> TestResult {
    // Arrange
    let store = filed(&options).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let review = |lens: &str, seq: &str, at: &str, hours: &str| {
        format!(
            "UPDATE tasks SET kind = 'review', review_lens = {lens}, review_since_seq = {seq}, \
             review_since_ms = {at}, review_time_box_hours = {hours} WHERE number = 1"
        )
    };
    let statements = [
        "UPDATE tasks SET kind = 'review' WHERE number = 1".to_owned(),
        "UPDATE tasks SET review_lens = 'docs' WHERE number = 1".to_owned(),
        "UPDATE tasks SET review_lens = 'docs', review_since_seq = 3, review_since_ms = 4, \
         review_time_box_hours = 2 WHERE number = 1"
            .to_owned(),
        review("'taste'", "3", "4", "2"),
        review("'docs'", "-1", "4", "2"),
        review("'docs'", "3", "-1", "2"),
        review("'docs'", "3", "4", "0"),
        review("'docs'", "3", "4", "41"),
        review("'docs'", "3", "NULL", "2"),
    ];

    // Act
    let mut states = Vec::new();
    for statement in &statements {
        states.push(sqlstate(&mut connection, statement).await);
    }
    let fits = sqlstate(
        &mut connection,
        &review("'docs'", "3", "4", "40"),
    )
    .await;
    let read = store.task(&key()?, 1, None).await?;
    sqlx::raw_sql("ALTER TABLE tasks DROP CONSTRAINT tasks_review_fields")
        .execute(&mut connection)
        .await?;
    sqlx::raw_sql("UPDATE tasks SET review_lens = 'taste' WHERE number = 1")
        .execute(&mut connection)
        .await?;
    let undecodable = store.task(&key()?, 1, None).await;
    store.close().await;
    connection.close().await?;

    // Assert
    assert_eq!(states, vec![Some(CHECK_VIOLATION.to_owned()); statements.len()]);
    assert_eq!(fits, None);
    assert_eq!(read.entry.task.kind, TaskKind::Review);
    assert_eq!(
        read.entry.task.review.map(|review| (review.since_seq, review.since_ms, review.time_box_hours)),
        Some((3, 4, 40))
    );
    assert!(matches!(undecodable, Err(SyncError::Internal(_))));

    Ok(())
}
}
