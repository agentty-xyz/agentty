//! Pending-input tests: composer draft round-trip and clearing, queued
//! prompt order and replacement, and session cascade.

use crate::{ComposerDraftRow, Database};

#[tokio::test]
async fn composer_drafts_round_trip_and_an_empty_draft_clears() {
    // Arrange
    let database = database_with_sessions().await;
    let pending_inputs = database.pending_inputs();
    pending_inputs
        .save_composer_draft("session", "first", 2)
        .await
        .expect("first draft");
    pending_inputs
        .save_composer_draft("other", "keep me", 7)
        .await
        .expect("other draft");

    // Act
    pending_inputs
        .save_composer_draft("session", "fix the tést", 9)
        .await
        .expect("replaced draft");
    let saved = pending_inputs
        .load_composer_drafts()
        .await
        .expect("saved drafts");
    pending_inputs
        .save_composer_draft("other", "", 0)
        .await
        .expect("emptied draft");
    let after_emptying = pending_inputs
        .load_composer_drafts()
        .await
        .expect("drafts after emptying");

    // Assert
    assert_eq!(
        saved,
        vec![
            draft("other", "keep me", 7),
            draft("session", "fix the tést", 9),
        ]
    );
    assert_eq!(after_emptying, vec![draft("session", "fix the tést", 9)]);
}

#[tokio::test]
async fn queued_messages_keep_their_order_and_are_replaced_whole() {
    // Arrange
    let database = database_with_sessions().await;
    let pending_inputs = database.pending_inputs();
    pending_inputs
        .replace_queued_messages("session", &prompts(&["third", "first", "second"]))
        .await
        .expect("queued prompts");
    pending_inputs
        .replace_queued_messages("other", &prompts(&["other"]))
        .await
        .expect("other queue");

    // Act
    let saved = pending_inputs
        .load_queued_messages("session")
        .await
        .expect("saved queue");
    pending_inputs
        .replace_queued_messages("session", &prompts(&["second"]))
        .await
        .expect("shorter queue");
    let shortened = pending_inputs
        .load_queued_messages("session")
        .await
        .expect("shortened queue");
    pending_inputs
        .replace_queued_messages("session", &[])
        .await
        .expect("cleared queue");

    // Assert
    assert_eq!(saved, prompts(&["third", "first", "second"]));
    assert_eq!(shortened, prompts(&["second"]));
    assert_eq!(
        pending_inputs
            .load_queued_messages("session")
            .await
            .expect("cleared queue"),
        Vec::<String>::new()
    );
    assert_eq!(
        pending_inputs
            .load_queued_messages("other")
            .await
            .expect("other queue"),
        prompts(&["other"])
    );
}

#[tokio::test]
async fn pending_input_needs_a_session_and_goes_with_it() {
    // Arrange
    let database = database_with_sessions().await;
    let pending_inputs = database.pending_inputs();
    pending_inputs
        .save_composer_draft("session", "draft", 5)
        .await
        .expect("draft");
    pending_inputs
        .replace_queued_messages("session", &prompts(&["queued"]))
        .await
        .expect("queue");

    // Act
    let missing_draft = pending_inputs
        .save_composer_draft("missing", "draft", 0)
        .await;
    let missing_queue = pending_inputs
        .replace_queued_messages("missing", &prompts(&["queued"]))
        .await;
    database
        .sessions()
        .delete_session("session")
        .await
        .expect("session deletion");

    // Assert
    assert!(missing_draft.is_err());
    assert!(missing_queue.is_err());
    assert_eq!(
        pending_inputs.load_composer_drafts().await.expect("drafts"),
        Vec::<ComposerDraftRow>::new()
    );
    assert_eq!(
        pending_inputs
            .load_queued_messages("session")
            .await
            .expect("queue"),
        Vec::<String>::new()
    );
}

async fn database_with_sessions() -> Database {
    let database = Database::in_memory().await.expect("database");
    let project = database
        .projects()
        .upsert_project("project", None)
        .await
        .expect("project");
    for session in ["session", "other"] {
        database
            .sessions()
            .insert_session(session, "gpt-6.1-sol", "main", "Review", project)
            .await
            .expect("session");
    }

    database
}

fn draft(session_id: &str, text: &str, cursor: i64) -> ComposerDraftRow {
    ComposerDraftRow {
        cursor,
        session_id: session_id.to_string(),
        text: text.to_string(),
    }
}

fn prompts(prompts: &[&str]) -> Vec<String> {
    prompts.iter().map(ToString::to_string).collect()
}
