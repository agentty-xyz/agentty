//! Queued-prompt store tests: whole-queue writes in order, readback that
//! skips damaged entries, and failed writes.

use crate::app::session::workflow::queued_message_store::QueuedMessageStore;
use crate::domain::session::{QueuedMessage, SessionHandles, Status};
use crate::domain::turn_prompt::{TurnPrompt, TurnPromptAttachment};
use crate::infra::db::AppRepositories;

#[tokio::test]
async fn saves_write_the_whole_queue_in_order_and_load_reads_it_back() {
    // Arrange
    let db = database_with_session("session").await;
    let handles = SessionHandles::new(Status::InProgress);
    let image_prompt = TurnPrompt {
        attachments: vec![TurnPromptAttachment {
            local_image_path: "/tmp/agentty/image.png".into(),
            placeholder: "[Image #1]".to_string(),
        }],
        ..TurnPrompt::from_text("look at [Image #1]".to_string())
    };
    push(&handles, TurnPrompt::from_text("first".to_string()));
    push(&handles, image_prompt.clone());
    let store = QueuedMessageStore::for_handles(&db, "session", &handles);

    // Act
    store.save().await;
    let saved = QueuedMessageStore::load(&db, "session").await;
    handles.queued_messages.lock().expect("queue").pop_front();
    store.save().await;
    let after_send = QueuedMessageStore::load(&db, "session").await;
    handles.queued_messages.lock().expect("queue").clear();
    store.save().await;

    // Assert
    assert_eq!(
        saved,
        vec![
            TurnPrompt::from_text("first".to_string()),
            image_prompt.clone()
        ]
    );
    assert_eq!(after_send, vec![image_prompt]);
    assert_eq!(
        QueuedMessageStore::load(&db, "session").await,
        Vec::<TurnPrompt>::new()
    );
}

#[tokio::test]
async fn load_skips_damaged_entries_and_a_failed_save_keeps_the_last_queue() {
    // Arrange
    let db = database_with_session("session").await;
    let saved_prompt = serde_json::to_string(&TurnPrompt::from_text("kept".to_string()))
        .expect("serialized prompt");
    db.pending_inputs()
        .replace_queued_messages("session", &["not json".to_string(), saved_prompt])
        .await
        .expect("saved queue");
    let handles = SessionHandles::new(Status::InProgress);
    push(&handles, TurnPrompt::from_text("orphan".to_string()));

    // Act
    QueuedMessageStore::for_handles(&db, "missing", &handles)
        .save()
        .await;

    // Assert
    assert_eq!(
        QueuedMessageStore::load(&db, "session").await,
        vec![TurnPrompt::from_text("kept".to_string())]
    );
    assert_eq!(
        QueuedMessageStore::load(&db, "missing").await,
        Vec::<TurnPrompt>::new()
    );
}

/// Appends `prompt` to the queue in `handles` at the next submission order.
fn push(handles: &SessionHandles, prompt: TurnPrompt) {
    let order = handles.next_queued_work_order();
    handles
        .queued_messages
        .lock()
        .expect("queue")
        .push_back(QueuedMessage::new(order, prompt));
}

/// Opens an in-memory store holding one session row with `session_id`.
async fn database_with_session(session_id: &str) -> AppRepositories {
    let db = AppRepositories::in_memory().await.expect("db should open");
    let project_id = db
        .projects()
        .upsert_project("/tmp/project", None)
        .await
        .expect("project");
    db.sessions()
        .insert_session(session_id, "gpt-6.1-sol", "main", "InProgress", project_id)
        .await
        .expect("session");

    db
}
