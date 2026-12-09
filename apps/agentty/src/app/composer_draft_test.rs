//! Composer draft tests: drafts survive an in-process restart with their
//! cursor, saves wait for the interval, and sent, emptied, or deleted
//! drafts leave the store.

use std::time::Duration;

use super::COMPOSER_DRAFT_SAVE_INTERVAL;
use crate::app::App;
use crate::domain::input::InputState;
use crate::infra::db::{ComposerDraftRow, Database};
use crate::presentation::app_mode::AppMode;
use crate::test_support::{prompt_mode_snapshot, test_app_clients};

#[tokio::test]
async fn drafts_survive_a_restart_with_their_cursor() {
    // Arrange
    let (database, base_dir) = database_and_base_dir().await;
    let mut app = app_on(&database, &base_dir).await;
    insert_sessions(&app, &["open", "saved"]).await;
    let mut open_composer = prompt_mode_snapshot("open", "fix the tést");
    open_composer.input.cursor = 4;
    app.mode = open_composer.into_prompt_mode();
    app.save_prompt_progress(prompt_mode_snapshot("saved", "later"));

    // Act
    flush_and_wait(&mut app).await;
    let restarted = app_on(&database, &base_dir).await;

    // Assert
    let restored = |session_id: &str| {
        let snapshot = restarted
            .prompt_progress
            .get(session_id)
            .expect("restored composer");

        (snapshot.input.text().to_string(), snapshot.input.cursor)
    };
    assert_eq!(restored("open"), ("fix the tést".to_string(), 4));
    assert_eq!(restored("saved"), ("later".to_string(), 5));
}

#[tokio::test]
async fn a_restored_cursor_past_the_text_lands_at_its_end() {
    // Arrange
    let (database, base_dir) = database_and_base_dir().await;
    let app = app_on(&database, &base_dir).await;
    insert_sessions(&app, &["session"]).await;
    database
        .pending_inputs()
        .save_composer_draft("session", "abc", 99)
        .await
        .expect("saved draft");

    // Act
    let restarted = app_on(&database, &base_dir).await;

    // Assert
    assert_eq!(
        restarted
            .prompt_progress
            .get("session")
            .expect("restored composer")
            .input
            .cursor,
        3
    );
}

#[tokio::test]
async fn saves_wait_for_the_interval_since_the_last_check() {
    // Arrange
    let (database, base_dir) = database_and_base_dir().await;
    let mut app = app_on(&database, &base_dir).await;
    insert_sessions(&app, &["session"]).await;
    app.mode = prompt_mode_snapshot("session", "draft").into_prompt_mode();
    let now = app.services.clock().now_instant();
    app.composer_drafts.checked_at = Some(now + Duration::from_secs(3600));

    // Act
    app.save_composer_drafts();
    app.services.wait_for_cleanup_tasks(None).await;
    let before_interval = saved_drafts(&database).await;
    app.composer_drafts.checked_at = now.checked_sub(COMPOSER_DRAFT_SAVE_INTERVAL);
    app.save_composer_drafts();
    app.composer_drafts.writer = None;
    app.services.wait_for_cleanup_tasks(None).await;

    // Assert
    assert_eq!(before_interval, Vec::<ag_store::ComposerDraftRow>::new());
    assert_eq!(
        saved_drafts(&database).await,
        vec![ComposerDraftRow {
            cursor: 5,
            session_id: "session".to_string(),
            text: "draft".to_string(),
        }]
    );
}

#[tokio::test]
async fn sent_emptied_and_deleted_drafts_leave_the_store() {
    // Arrange
    let (database, base_dir) = database_and_base_dir().await;
    let mut app = app_on(&database, &base_dir).await;
    insert_sessions(&app, &["sent", "deleted", "kept"]).await;
    app.mode = prompt_mode_snapshot("sent", "send me").into_prompt_mode();
    app.save_prompt_progress(prompt_mode_snapshot("deleted", "delete me"));
    app.save_prompt_progress(prompt_mode_snapshot("kept", "keep me"));
    app.flush_composer_drafts();

    // Act
    if let AppMode::Prompt { input, .. } = &mut app.mode {
        *input = InputState::default();
    }
    app.discard_prompt_progress("deleted").await;
    // This writer starts before the first one ends, so it must wait for it.
    flush_and_wait(&mut app).await;

    // Assert
    let saved = saved_drafts(&database).await;
    assert_eq!(
        saved
            .iter()
            .map(|row| row.session_id.as_str())
            .collect::<Vec<_>>(),
        ["kept"]
    );
}

#[tokio::test]
async fn failed_reads_and_writes_leave_the_app_running() {
    // Arrange
    let (database, base_dir) = database_and_base_dir().await;
    let mut app = app_on(&database, &base_dir).await;
    app.mode = prompt_mode_snapshot("missing", "no session").into_prompt_mode();

    // Act
    flush_and_wait(&mut app).await;
    sqlx::query("DROP TABLE session_composer_draft")
        .execute(database.pool())
        .await
        .expect("dropped table");
    let restarted = app_on(&database, &base_dir).await;

    // Assert
    assert!(restarted.prompt_progress.is_empty());
}

#[tokio::test]
async fn restored_image_placeholders_read_as_not_kept_and_the_cursor_follows() {
    // Arrange
    let (database, base_dir) = database_and_base_dir().await;
    let app = app_on(&database, &base_dir).await;
    insert_sessions(&app, &["session"]).await;
    database
        .pending_inputs()
        .save_composer_draft("session", "see [Image #1] and [Image #2] now", 12)
        .await
        .expect("saved draft");

    // Act
    let restarted = app_on(&database, &base_dir).await;

    // Assert
    let input = &restarted
        .prompt_progress
        .get("session")
        .expect("restored composer")
        .input;
    assert_eq!(
        input.text(),
        "see [image 1 not kept] and [image 2 not kept] now"
    );
    // The cursor sat inside the first placeholder, so it lands after it.
    assert_eq!(input.cursor, 22);
}

#[test]
fn not_kept_images_move_the_cursor_with_the_text_before_it() {
    // Arrange
    let text = "[Image #3] tail";

    // Act
    let before = super::mark_images_not_kept(text, 0);
    let after = super::mark_images_not_kept(text, 12);
    let past_end = super::mark_images_not_kept(text, 99);
    let plain = super::mark_images_not_kept("[Image #] text", 4);

    // Assert
    assert_eq!(before, ("[image 3 not kept] tail".to_string(), 0));
    assert_eq!(after, ("[image 3 not kept] tail".to_string(), 20));
    assert_eq!(past_end, ("[image 3 not kept] tail".to_string(), 23));
    assert_eq!(plain, ("[Image #] text".to_string(), 4));
}

/// Hands the changed drafts to the writer and waits until it wrote them.
async fn flush_and_wait(app: &mut App) {
    app.flush_composer_drafts();
    app.services.wait_for_cleanup_tasks(None).await;
}

/// Opens one shared in-memory store and the base directory both launches use.
async fn database_and_base_dir() -> (Database, tempfile::TempDir) {
    let database = Database::in_memory()
        .await
        .expect("failed to open in-memory db");
    let base_dir = tempfile::tempdir().expect("failed to create temp dir");

    (database, base_dir)
}

/// Starts one launch of the app on `database`, as a restart would.
async fn app_on(database: &Database, base_dir: &tempfile::TempDir) -> App {
    let base_path = base_dir.path().to_path_buf();

    App::new_with_clients(
        base_path.clone(),
        base_path,
        None,
        database.clone(),
        test_app_clients(),
    )
    .await
    .expect("failed to build app")
}

/// Stores one session row per id in the app's active project.
async fn insert_sessions(app: &App, session_ids: &[&str]) {
    for session_id in session_ids {
        app.services
            .db()
            .sessions()
            .insert_session(
                session_id,
                "gpt-6.1-sol",
                "main",
                "Review",
                app.active_project_id(),
            )
            .await
            .expect("session");
    }
}

/// Returns every draft in the store.
async fn saved_drafts(database: &Database) -> Vec<ComposerDraftRow> {
    database
        .pending_inputs()
        .load_composer_drafts()
        .await
        .expect("saved drafts")
}
