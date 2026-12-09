//! Queued-prompt store tests: whole-queue writes in order, readback that
//! skips damaged entries, failed reads and writes that warn the user once,
//! and unread stored prompts that writes leave alone.

use tokio::sync::mpsc;

use crate::app::AppEvent;
use crate::app::session::workflow::queued_message_store::{
    QUEUE_SAVE_FAILED_NOTICE, QUEUE_UNREAD_NOTICE, QueuedMessageStore,
};
use crate::domain::session::{QueuedMessage, SessionHandles, Status};
use crate::domain::turn_prompt::{TurnPrompt, TurnPromptAttachment};
use crate::infra::db::{AppRepositories, Database};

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
    let (store, mut notices) = store_for(&db, "session", &handles);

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
        Some(vec![
            TurnPrompt::from_text("first".to_string()),
            image_prompt.clone()
        ])
    );
    assert_eq!(after_send, Some(vec![image_prompt]));
    assert_eq!(
        QueuedMessageStore::load(&db, "session").await,
        Some(Vec::new())
    );
    assert_eq!(notices_text(&mut notices), Vec::<String>::new());
}

#[tokio::test]
async fn load_skips_damaged_entries_and_reports_a_failed_read() {
    // Arrange
    let database = Database::in_memory().await.expect("db should open");
    let db = AppRepositories::from(database.clone());
    insert_session(&db, "session").await;
    let saved_prompt = serde_json::to_string(&TurnPrompt::from_text("kept".to_string()))
        .expect("serialized prompt");
    db.pending_inputs()
        .replace_queued_messages("session", &["not json".to_string(), saved_prompt])
        .await
        .expect("saved queue");

    // Act
    let readable = QueuedMessageStore::load(&db, "session").await;
    sqlx::query("DROP TABLE session_queued_message")
        .execute(database.pool())
        .await
        .expect("dropped table");
    let unreadable = QueuedMessageStore::load(&db, "session").await;

    // Assert
    assert_eq!(
        readable,
        Some(vec![TurnPrompt::from_text("kept".to_string())])
    );
    assert_eq!(unreadable, None);
}

#[tokio::test]
async fn failed_saves_warn_once_until_a_save_succeeds() {
    // Arrange
    let db = database_with_session("session").await;
    let handles = SessionHandles::new(Status::InProgress);
    push(&handles, TurnPrompt::from_text("orphan".to_string()));
    let (store, mut notices) = store_for(&db, "missing", &handles);

    // Act
    store.save().await;
    store.save().await;
    let warned_after_failures = handles.queued_message_save_lock.lock().await.is_warned;
    insert_session(&db, "missing").await;
    store.save().await;
    let warned_after_success = handles.queued_message_save_lock.lock().await.is_warned;

    // Assert
    assert_eq!(notices_text(&mut notices), [QUEUE_SAVE_FAILED_NOTICE]);
    assert!(warned_after_failures);
    assert!(!warned_after_success);
    assert_eq!(
        QueuedMessageStore::load(&db, "missing").await,
        Some(vec![TurnPrompt::from_text("orphan".to_string())])
    );
}

#[tokio::test]
async fn saves_leave_unread_stored_prompts_alone_and_warn_once() {
    // Arrange
    let db = database_with_session("session").await;
    let stored = serde_json::to_string(&TurnPrompt::from_text("stored".to_string()))
        .expect("serialized prompt");
    db.pending_inputs()
        .replace_queued_messages("session", &[stored])
        .await
        .expect("saved queue");
    let handles = SessionHandles::new(Status::Review);
    handles.queued_message_save_lock.lock().await.is_unread = true;
    push(&handles, TurnPrompt::from_text("new".to_string()));
    let (store, mut notices) = store_for(&db, "session", &handles);

    // Act
    store.save().await;
    store.save().await;

    // Assert
    assert_eq!(
        QueuedMessageStore::load(&db, "session").await,
        Some(vec![TurnPrompt::from_text("stored".to_string())])
    );
    assert_eq!(notices_text(&mut notices), [QUEUE_UNREAD_NOTICE]);
}

/// Returns the store copy of the queue in `handles` for `session_id`, with
/// the receiver of the notices it sends.
fn store_for(
    db: &AppRepositories,
    session_id: &str,
    handles: &SessionHandles,
) -> (QueuedMessageStore, mpsc::UnboundedReceiver<AppEvent>) {
    let (app_event_tx, app_event_rx) = mpsc::unbounded_channel();
    let store = QueuedMessageStore::new(
        db,
        &app_event_tx,
        session_id,
        &handles.queued_messages,
        &handles.queued_message_save_lock,
    );

    (store, app_event_rx)
}

/// Returns the texts of the session notices sent so far.
fn notices_text(notices: &mut mpsc::UnboundedReceiver<AppEvent>) -> Vec<String> {
    let mut texts = Vec::new();
    while let Ok(event) = notices.try_recv() {
        if let AppEvent::SessionWorkflowNoticeWritten { notice, .. } = event {
            texts.push(notice);
        }
    }

    texts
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
    insert_session(&db, session_id).await;

    db
}

/// Stores one session row with `session_id`.
async fn insert_session(db: &AppRepositories, session_id: &str) {
    let project_id = db
        .projects()
        .upsert_project("/tmp/project", None)
        .await
        .expect("project");
    db.sessions()
        .insert_session(session_id, "gpt-6.1-sol", "main", "InProgress", project_id)
        .await
        .expect("session");
}
