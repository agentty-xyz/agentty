//! A file that holds ideas: the store opens it, works in its projects as in
//! any other, and leaves the rows as they are.

use sqlx::SqlitePool;

use crate::domain::refusal::SyncError;
use crate::store::contract::stored_idea_test::{
    IDEA_EVENTS, a_project_that_holds_ideas_is_read_and_changed_as_any_other, before_ideas,
};
use crate::store::contract::support_test::TestResult;
use crate::store::sqlite::{SqliteError, SqliteStore};

/// Returns every row of an idea and of a run that took one, as text.
async fn ideas(pool: &SqlitePool) -> TestResult<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT json_array(project, id, position, idea) FROM idea UNION ALL SELECT \
         json_array(project, idea, since_ms, taken) FROM idea_run ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .map_err(SqliteError::from)?)
}

#[tokio::test]
async fn a_file_that_holds_ideas_is_opened_and_its_ideas_stay() -> TestResult {
    // Arrange
    let directory = tempfile::tempdir().map_err(|error| SyncError::Internal(Box::new(error)))?;
    let path = directory.path().join("sync.db");
    let store = SqliteStore::open(&path).await?;
    before_ideas(&store).await?;
    for statement in [
        "INSERT INTO idea (project, id, position, idea) VALUES ('acme', 'idea_1', 0, \
         '{\"id\":\"idea_1\",\"state\":\"accepted\"}'), ('acme', 'idea_2', 1, \
         '{\"id\":\"idea_2\",\"state\":\"failed\"}')",
        "INSERT INTO idea_run (project, idea, since_ms, taken) VALUES ('acme', 'idea_1', 5, 1)",
    ] {
        sqlx::query(statement)
            .execute(&store.pool)
            .await
            .map_err(SqliteError::from)?;
    }
    for (seq, (kind, body)) in (3_i64..).zip(IDEA_EVENTS) {
        sqlx::query(
            "INSERT INTO event (project, seq, actor, at_ms, body, kind, session) VALUES ('acme', \
             ?, 'octocat', 6, ?, json_quote(?), 'planner')",
        )
        .bind(seq)
        .bind(body)
        .bind(kind)
        .execute(&store.pool)
        .await
        .map_err(SqliteError::from)?;
    }
    let before = ideas(&store.pool).await?;
    store.pool.close().await;

    // Act
    let reopened = SqliteStore::open(&path).await?;
    a_project_that_holds_ideas_is_read_and_changed_as_any_other(&reopened).await?;
    let after = ideas(&reopened.pool).await?;

    // Assert
    assert_eq!(before.len(), 3);
    assert_eq!(after, before);

    Ok(())
}
