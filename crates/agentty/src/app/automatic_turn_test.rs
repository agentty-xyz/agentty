//! Automatic orchestrator turns: releasing one that never finished.

use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;

use super::release_automatic_turn;
use crate::app::service::SessionUpdateVersionMap;
use crate::domain::session_message::SessionTranscript;
use crate::infra::db::AppRepositories;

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
        "sess1",
        "auto",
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
    failing.expect_release_automatic_turn().returning(|_, _| {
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
