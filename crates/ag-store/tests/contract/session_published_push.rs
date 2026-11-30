//! What a session last pushed to its published branch: recorded with the
//! branch, replaced together with it, and read back for the next push.

use ag_store::{Database, DbError};

const FIRST: &str = "1111111111111111111111111111111111111111";
const SECOND: &str = "2222222222222222222222222222222222222222";

async fn session_database() -> Result<Database, DbError> {
    let database = Database::in_memory().await?;
    let project = database.projects().upsert_project("project", None).await?;
    database
        .sessions()
        .insert_session("session", "gpt-5.6-sol", "main", "Review", project)
        .await?;

    Ok(database)
}

async fn published(database: &Database) -> Result<(Option<String>, Option<String>), DbError> {
    let sessions = database.sessions();

    Ok((
        sessions
            .load_session_published_upstream_ref("session")
            .await?,
        sessions.load_session_published_commit("session").await?,
    ))
}

#[tokio::test]
async fn a_recorded_push_is_read_back_for_the_next_push() -> Result<(), DbError> {
    // Arrange
    let database = session_database().await?;
    let before = published(&database).await?;

    // Act
    database
        .sessions()
        .record_session_published_push("session", "origin/wt/session", FIRST)
        .await?;
    let after = published(&database).await?;

    // Assert
    assert_eq!(before, (None, None));
    assert_eq!(
        after,
        (
            Some("origin/wt/session".to_string()),
            Some(FIRST.to_string())
        )
    );

    Ok(())
}

#[tokio::test]
async fn a_push_under_another_branch_name_replaces_branch_and_commit_together()
-> Result<(), DbError> {
    // Arrange
    let database = session_database().await?;
    database
        .sessions()
        .record_session_published_push("session", "origin/wt/session", FIRST)
        .await?;

    // Act
    database
        .sessions()
        .record_session_published_push("session", "origin/review/topic", SECOND)
        .await?;

    // Assert
    assert_eq!(
        published(&database).await?,
        (
            Some("origin/review/topic".to_string()),
            Some(SECOND.to_string())
        )
    );

    Ok(())
}

#[tokio::test]
async fn a_missing_session_records_and_holds_nothing() -> Result<(), DbError> {
    // Arrange
    let database = session_database().await?;

    // Act
    database
        .sessions()
        .record_session_published_push("missing", "origin/wt/missing", FIRST)
        .await?;
    let commit = database
        .sessions()
        .load_session_published_commit("missing")
        .await?;

    // Assert
    assert_eq!(commit, None);
    assert_eq!(published(&database).await?, (None, None));

    Ok(())
}
