//! What the migration that drops ideas does to a file that holds some.

use std::sync::Arc;

use sqlx::SqlitePool;

use crate::domain::refusal::SyncError;
use crate::store::contract::dropped_idea_test::{
    IDEA_EVENTS, a_project_whose_ideas_are_gone_is_read_and_changed_across_the_gaps,
};
use crate::store::contract::support_test::{TestResult, create_tasks, seed};
use crate::store::sqlite::{SqliteError, SqliteStore};

/// Takes a migrated file back to the version before the migration, with an
/// idea in each state, a planning run, and room for the events of ideas.
const BEFORE_THE_DROP: [&str; 6] = [
    "CREATE TABLE idea (project TEXT NOT NULL, id TEXT NOT NULL, position INTEGER NOT NULL, idea \
     TEXT NOT NULL, PRIMARY KEY (project, id)) STRICT",
    "CREATE TABLE idea_run (project TEXT NOT NULL, idea TEXT NOT NULL, since_ms INTEGER NOT NULL, \
     taken INTEGER NOT NULL, PRIMARY KEY (project, idea)) STRICT",
    "DELETE FROM _sqlx_migrations WHERE description = 'drop ideas'",
    "INSERT INTO idea (project, id, position, idea) VALUES ('acme', 'idea_1', 0, \
     '{\"state\":\"accepted\"}'), ('acme', 'idea_2', 1, '{\"state\":\"failed\"}'), ('acme', \
     'idea_3', 2, '{\"state\":\"rejected\"}'), ('acme', 'idea_4', 3, \
     '{\"state\":\"submitted\"}'), ('acme', 'idea_5', 4, '{\"state\":\"planning\"}'), ('acme', \
     'idea_6', 5, '{\"state\":\"proposed\"}')",
    "INSERT INTO idea_run (project, idea, since_ms, taken) VALUES ('acme', 'idea_5', 5, 1)",
    "UPDATE event SET seq = 8 WHERE seq = 3",
];

/// Returns the names of the tables of ideas and the kinds of their events that
/// the file holds.
async fn left_of_ideas(pool: &SqlitePool) -> TestResult<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT name FROM sqlite_schema WHERE name LIKE '%idea%' AND type = 'table' UNION ALL \
         SELECT kind FROM event WHERE kind LIKE '%idea%' ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .map_err(SqliteError::from)?)
}

/// Returns every milestone, task, and event that names no idea, as text.
async fn kept(pool: &SqlitePool) -> TestResult<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT json_array(number, title, goal, status, position, updated_at_ms) FROM milestone \
         UNION ALL SELECT json_array(number, title, brief, status, milestone, updated_at_ms) FROM \
         task UNION ALL SELECT json_array(seq, kind, body, actor, at_ms, milestone, task) FROM \
         event WHERE kind NOT LIKE '%idea%' ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .map_err(SqliteError::from)?)
}

#[tokio::test]
async fn the_migration_deletes_ideas_alone_and_the_next_event_follows_the_last_one_kept()
-> TestResult {
    // Arrange
    let directory = tempfile::tempdir().map_err(|error| SyncError::Internal(Box::new(error)))?;
    let path = directory.path().join("sync.db");
    let store = SqliteStore::open(&path).await?;
    seed(&store).await?;
    create_tasks(&store, &["One", "Two"]).await?;
    for statement in BEFORE_THE_DROP {
        sqlx::query(statement)
            .execute(&store.pool)
            .await
            .map_err(SqliteError::from)?;
    }
    for (seq, kind, body) in IDEA_EVENTS {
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
    let held = left_of_ideas(&store.pool).await?;
    let before = kept(&store.pool).await?;
    store.pool.close().await;

    // Act
    let migrated = SqliteStore::open(&path).await?;
    let left = left_of_ideas(&migrated.pool).await?;
    let after = kept(&migrated.pool).await?;

    // Assert: the last event was an idea's, and its `seq` is taken again.
    assert_eq!(held.len(), 2 + IDEA_EVENTS.len());
    assert_eq!(left, Vec::<String>::new());
    assert_eq!(before.len(), 6);
    assert_eq!(after, before);

    a_project_whose_ideas_are_gone_is_read_and_changed_across_the_gaps(Arc::new(migrated), 9).await
}
