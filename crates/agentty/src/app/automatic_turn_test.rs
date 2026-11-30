//! Automatic orchestrator turns: releasing one that never finished, also
//! when the application starts.

use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;

use super::release_automatic_turn;
use crate::app::App;
use crate::app::service::SessionUpdateVersionMap;
use crate::domain::session_message::SessionTranscript;
use crate::infra::db::{AppRepositories, AutomaticTurnRelease};

/// What the chat of `sess1` shows after releasing the automatic turn
/// `auto` through `db`.
async fn released_notice(db: &AppRepositories) -> String {
    let transcript = Arc::new(Mutex::new(SessionTranscript::new(Vec::new())));
    let (sender, _events) = mpsc::unbounded_channel();
    release_automatic_turn(
        db,
        &transcript,
        &sender,
        &SessionUpdateVersionMap::default(),
        ("sess1", "auto"),
        AutomaticTurnRelease::Abandoned,
    )
    .await;

    transcript
        .lock()
        .expect("transcript")
        .replay_text()
        .unwrap_or_default()
}

#[tokio::test]
async fn a_turn_already_released_or_unreadable_says_nothing() {
    // Arrange: no queued turn `auto`, and a store that cannot release.
    let idle = AppRepositories::in_memory().await.expect("db");
    let mut failing = ag_store::MockSessionOrchestrationRepository::new();
    failing
        .expect_release_automatic_turn()
        .returning(|_, _, _| {
            Err(ag_store::DbError::InvalidData {
                entity: "automatic turn",
                reason: "unavailable".into(),
            })
        });
    let broken = idle.with_session_orchestration_repository(Arc::new(failing));

    // Act
    let after_idle = released_notice(&idle).await;
    let after_failure = released_notice(&broken).await;

    // Assert
    assert_eq!(after_idle, "");
    assert_eq!(after_failure, "");
}

#[tokio::test]
async fn startup_releases_the_automatic_turns_a_previous_run_left_queued() {
    // Arrange
    let (db, pool) = AppRepositories::in_memory_with_pool().await.expect("db");
    let project_id = db
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("project");
    db.sessions()
        .insert_session("sess1", "gemini-3.8-flash", "main", "Review", project_id)
        .await
        .expect("session");
    for statement in [
        "INSERT INTO session_orchestration (session_id, enabled_at) VALUES ('sess1', 0)",
        "INSERT INTO session_orchestration_event (session_id, kind, graph_id, execution, \
         is_announced, created_at) VALUES ('sess1', 'node_failed', 'graph', 'x', 1, 1)",
    ] {
        sqlx::query(statement)
            .execute(&pool)
            .await
            .expect("a session with a settlement");
    }
    db.session_orchestration()
        .claim_automatic_turn("sess1", "auto")
        .await
        .expect("claim");

    // Act
    App::release_leftover_automatic_turns(&db)
        .await
        .expect("release");

    // Assert
    let state: String = sqlx::query_scalar(
        "SELECT state FROM session_orchestration_automatic_turn WHERE batch_id = 'auto'",
    )
    .fetch_one(&pool)
    .await
    .expect("the automatic turn");
    assert_eq!(state, "released");
}

#[tokio::test]
async fn a_startup_that_cannot_release_its_automatic_turns_fails() {
    // Arrange
    let mut failing = ag_store::MockSessionOrchestrationRepository::new();
    failing
        .expect_release_unfinished_automatic_turns()
        .returning(|| {
            Err(ag_store::DbError::InvalidData {
                entity: "automatic turn",
                reason: "unavailable".into(),
            })
        });
    let db = AppRepositories::in_memory()
        .await
        .expect("db")
        .with_session_orchestration_repository(Arc::new(failing));

    // Act
    let released = App::release_leftover_automatic_turns(&db).await;

    // Assert
    assert!(released.is_err());
}
