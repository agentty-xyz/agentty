//! A database that holds ideas: the store opens it, works in its projects as
//! in any other, and leaves the rows as they are.

use sqlx::{Connection, PgConnection};

use super::database_test::database_test;
use crate::store::contract::stored_idea_test::{
    IDEA_EVENTS, a_project_that_holds_ideas_is_read_and_changed_as_any_other, before_ideas,
};
use crate::store::contract::support_test::TestResult;
use crate::store::postgres::PostgresStore;

/// Returns every row of an idea, as text.
async fn ideas(connection: &mut PgConnection) -> TestResult<Vec<String>> {
    Ok(
        sqlx::query_scalar("SELECT i::text FROM ideas i ORDER BY id")
            .fetch_all(connection)
            .await?,
    )
}

database_test! {
async fn a_database_that_holds_ideas_is_opened_and_its_ideas_stay(options) -> TestResult {
    // Arrange
    let store = PostgresStore::connect_with(options.clone()).await?;
    before_ideas(&store).await?;
    store.close().await;
    let mut connection = PgConnection::connect_with(&options).await?;
    sqlx::query(
        "INSERT INTO ideas (project_id, id, submitter, text, state, failure, proposal, \
         submitted_at_ms, updated_at_ms, attempts) SELECT p.id, v.id, 'octocat', 'Add search', \
         v.state, v.failure, v.proposal::jsonb, 5, 6, 1 FROM projects p, (VALUES \
         ('idea_1', 'accepted', NULL, '{\"tasks\": []}'), ('idea_2', 'failed', 'Gave up', NULL), \
         ('idea_3', 'rejected', NULL, '{}'), ('idea_4', 'submitted', NULL, NULL), \
         ('idea_5', 'planning', NULL, NULL), ('idea_6', 'proposed', NULL, '{}')) \
         AS v (id, state, failure, proposal)",
    )
    .execute(&mut connection)
    .await?;
    for (seq, (kind, body)) in (3_i64..).zip(IDEA_EVENTS) {
        sqlx::query(
            "INSERT INTO events (project_id, seq, kind, actor, session, body, at_ms) SELECT id, \
             $1, $2, 'octocat', 'planner', $3, 6 FROM projects",
        )
        .bind(seq)
        .bind(kind)
        .bind(body)
        .execute(&mut connection)
        .await?;
    }
    sqlx::query("UPDATE projects SET next_event_seq = 8")
        .execute(&mut connection)
        .await?;
    let before = ideas(&mut connection).await?;

    // Act
    let reopened = PostgresStore::connect_with(options).await?;
    a_project_that_holds_ideas_is_read_and_changed_as_any_other(&reopened).await?;
    reopened.close().await;
    let after = ideas(&mut connection).await?;
    connection.close().await?;

    // Assert
    assert_eq!(before.len(), 6);
    assert_eq!(after, before);

    Ok(())
}
}
