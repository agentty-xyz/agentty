//! Database turn reservation tests: beginning, reserving, cancelling, and
//! finishing turns, and recovering expired active turns.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use sqlx::sqlite::SqlitePoolOptions;
use tempfile::tempdir;

use super::support::{
    ReservationCommitControl, acquire, active_turn_owner, allow_interrupts, complete_first_turn,
    reject_interrupts, schema, turn, turn_options, wait_for_interrupted_turn,
};
use crate::context::{HistoryTurn, TurnStop};
use crate::gated_store_test::{GatedStore, PauseAt};
use crate::input::TurnInput;
use crate::model::{ModelError, ModelErrorType, ModelMessage, ProviderStatus};
use crate::reservation::TURN_LEASE_SECONDS;
use crate::reservation::tests::fixture::AcquiredTurnFixture as _;
use crate::session::{NewSession, SessionError};
use crate::sqlite_store::{Database, OPEN_OPTIONS, TimestampSource, interrupt_owned_turn};
use crate::store::{AcquiredTurn, StoreBackend as _, TurnAdmission};
use crate::store_fixture::{loaded_turn, unselected_model};
use crate::transcript::{TurnRange, TurnStatus};
use crate::turn::TurnError;

#[tokio::test]
async fn owner_token_migration_preserves_existing_turns() {
    // Arrange
    let temp_dir = tempdir().expect("temporary directory should be created");
    let database_path = temp_dir.path().join("harness.db");
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(OPEN_OPTIONS.connect_options(&database_path))
        .await
        .expect("legacy database should open");
    sqlx::migrate!("./migrations")
        .run_to(2, &pool)
        .await
        .expect("legacy migrations should run");
    sqlx::query(
        r"
INSERT INTO session (id, output_schema, max_history_bytes, created_at, updated_at)
VALUES ('session-a', '{}', 100000, 10, 10)
",
    )
    .execute(&pool)
    .await
    .expect("legacy session should be inserted");
    sqlx::query(
        r"
INSERT INTO session_turn (
    session_id, turn_position, status, error_type, lease_expires_at, created_at, updated_at
)
VALUES ('session-a', 0, 'running', NULL, 310, 10, 10)
",
    )
    .execute(&pool)
    .await
    .expect("legacy turn should be inserted");
    pool.close().await;

    // Act
    let database = Database::open(&database_path)
        .await
        .expect("upgraded database should open");
    let turn = sqlx::query_as::<_, (String, Option<Vec<u8>>)>(
        "SELECT status, owner_token FROM session_turn WHERE session_id = 'session-a'",
    )
    .fetch_one(&database.pool)
    .await
    .expect("upgraded turn should load");

    // Assert
    assert_eq!(turn, ("running".to_string(), None));
}

#[tokio::test]
async fn a_turn_failed_before_its_delivery_was_stored_reads_it_as_unknown() {
    // Arrange: a database at the migration before delivery was stored holds
    // a turn that failed on an overloaded provider.
    let temp_dir = tempdir().expect("temporary directory should be created");
    let database_path = temp_dir.path().join("harness.db");
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(OPEN_OPTIONS.connect_options(&database_path))
        .await
        .expect("legacy database should open");
    sqlx::migrate!("./migrations")
        .run_to(18, &pool)
        .await
        .expect("legacy migrations should run");
    sqlx::query(
        r"
INSERT INTO session (id, output_schema, max_history_bytes, created_at, updated_at)
VALUES ('session-a', '{}', 100000, 10, 10)
",
    )
    .execute(&pool)
    .await
    .expect("legacy session should be inserted");
    sqlx::query(
        r"
INSERT INTO session_turn (
    session_id, turn_position, status, error_type, lease_expires_at, created_at, updated_at
)
VALUES ('session-a', 0, 'failed', 'overloaded', NULL, 10, 12)
",
    )
    .execute(&pool)
    .await
    .expect("legacy turn should be inserted");
    pool.close().await;

    // Act
    let database = Database::open(&database_path)
        .await
        .expect("upgraded database should open");
    let transcript = database
        .load_transcript("session-a", &TurnRange::All)
        .await
        .expect("transcript should load");

    // Assert
    assert_eq!(transcript.len(), 1);
    assert_eq!(transcript[0].status, TurnStatus::Failed);
    assert_eq!(transcript[0].error_type.as_deref(), Some("overloaded"));
    assert_eq!(transcript[0].error_attempts, None);
    assert_eq!(transcript[0].error_retry_wait, None);
}

#[tokio::test]
async fn a_turn_failed_on_a_retried_request_keeps_its_attempts_and_wait_in_forks() {
    // Arrange
    let database = Database::open_in_memory()
        .await
        .expect("database should open");
    database
        .create_session(&NewSession::new("session-a", schema()), None, 100_000)
        .await
        .expect("session should be created");
    let acquired = AcquiredTurn::begin(
        Arc::new(database.clone()),
        "session-a",
        &TurnInput::from("prompt"),
        &turn_options(),
        0,
    )
    .await
    .expect("turn should begin");
    let turn_position = acquired.guard.owner().turn_position;
    let exhausted = TurnError::Model(ModelError::classified_request(
        ModelErrorType::Transport,
        ProviderStatus {
            attempts: Some(3),
            retry_wait: Some(Duration::from_millis(2_250)),
            ..ProviderStatus::default()
        },
        std::io::Error::other("connection reset").into(),
    ));
    database
        .fail_turn("session-a", turn_position, &exhausted)
        .await
        .expect("turn should fail");

    // Act
    database
        .fork_session("session-a", turn_position, "session-b")
        .await
        .expect("session should fork");
    let transcripts = [
        database
            .load_transcript("session-a", &TurnRange::All)
            .await
            .expect("transcript should load"),
        database
            .load_transcript("session-b", &TurnRange::All)
            .await
            .expect("fork transcript should load"),
    ];

    // Assert
    for transcript in transcripts {
        assert_eq!(transcript.len(), 1);
        assert_eq!(transcript[0].error_type.as_deref(), Some("transport"));
        assert_eq!(transcript[0].error_attempts, Some(3));
        assert_eq!(
            transcript[0].error_retry_wait,
            Some(Duration::from_millis(2_250))
        );
    }
    drop(acquired);
}

#[tokio::test]
async fn beginning_a_turn_for_a_missing_session_reports_not_found() {
    // Arrange
    let database = Database::open_in_memory()
        .await
        .expect("database should open");

    // Act
    let error = AcquiredTurn::begin(
        Arc::new(database.clone()),
        "missing",
        &TurnInput::from("prompt"),
        &turn_options(),
        0,
    )
    .await
    .err()
    .expect("missing session should fail");

    // Assert
    assert!(matches!(error, SessionError::NotFound { .. }));
}

#[tokio::test]
async fn beginning_a_turn_preserves_non_unique_database_failures() {
    // Arrange
    let database = Database::open_in_memory()
        .await
        .expect("database should open");
    database
        .create_session(&NewSession::new("session-a", schema()), None, 100_000)
        .await
        .expect("session should be created");
    sqlx::query(
        r"
CREATE TRIGGER reject_session_turn
BEFORE INSERT ON session_turn
BEGIN
    SELECT RAISE(ABORT, 'turn rejected');
END
",
    )
    .execute(&database.pool)
    .await
    .expect("trigger should be created");

    // Act
    let error = AcquiredTurn::begin(
        Arc::new(database.clone()),
        "session-a",
        &TurnInput::from("prompt"),
        &turn_options(),
        0,
    )
    .await
    .err()
    .expect("database failure should be preserved");

    // Assert
    assert!(matches!(error, SessionError::Store { .. }));
}

#[tokio::test]
async fn beginning_a_turn_reports_unique_turn_conflicts_as_busy() {
    // Arrange
    let database = Database::open_in_memory()
        .await
        .expect("database should open");
    database
        .create_session(&NewSession::new("session-a", schema()), None, 100_000)
        .await
        .expect("session should be created");
    complete_first_turn(&database).await;
    sqlx::query("CREATE UNIQUE INDEX injected_single_turn_idx ON session_turn (session_id)")
        .execute(&database.pool)
        .await
        .expect("conflicting index should be created");

    // Act
    let error = AcquiredTurn::begin(
        Arc::new(database.clone()),
        "session-a",
        &TurnInput::from("second"),
        &turn_options(),
        0,
    )
    .await
    .err()
    .expect("unique conflict should be reported");

    // Assert
    assert!(matches!(error, SessionError::Busy { id } if id == "session-a"));
}

#[tokio::test]
async fn beginning_a_turn_does_not_reserve_when_history_loading_fails() {
    // Arrange
    let database = Database::open_in_memory()
        .await
        .expect("database should open");
    database
        .create_session(&NewSession::new("session-a", schema()), None, 100_000)
        .await
        .expect("session should be created");
    database
        .append_turn("session-a", &turn("question", "answer"))
        .await
        .expect("turn should be appended");
    sqlx::query("UPDATE session_message SET kind = 'unknown' WHERE session_id = 'session-a'")
        .execute(&database.pool)
        .await
        .expect("history should be corrupted");

    // Act
    let error = AcquiredTurn::begin(
        Arc::new(database.clone()),
        "session-a",
        &TurnInput::from("new prompt"),
        &turn_options(),
        0,
    )
    .await
    .err()
    .expect("invalid history should fail acquisition");
    let active_turns = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM session_turn WHERE status IN ('pending', 'running')",
    )
    .fetch_one(&database.pool)
    .await
    .expect("active turn count should load");
    let message_count = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM session_message WHERE session_id = 'session-a'",
    )
    .fetch_one(&database.pool)
    .await
    .expect("message count should load");

    // Assert
    assert!(matches!(error, SessionError::InvalidData { .. }));
    assert_eq!(active_turns, 0);
    assert_eq!(message_count, 2);
}

#[tokio::test]
async fn beginning_a_turn_calculates_the_lease_when_reserving() {
    // Arrange
    let now = Arc::new(AtomicI64::new(10));
    let timestamp_source: Arc<dyn TimestampSource> = {
        let now = Arc::clone(&now);

        Arc::new(move || now.fetch_add(10, Ordering::SeqCst))
    };
    let database = Database::open_in_memory_with_timestamp_source(timestamp_source)
        .await
        .expect("database should open");
    database
        .create_session(&NewSession::new("session-a", schema()), None, 100_000)
        .await
        .expect("session should be created");

    // Act
    let acquired = AcquiredTurn::begin(
        Arc::new(database.clone()),
        "session-a",
        &TurnInput::from("prompt"),
        &turn_options(),
        0,
    )
    .await
    .expect("turn should begin");
    let row = sqlx::query_as::<_, (String, i64, i64, i64)>(
        r"
SELECT status, lease_expires_at, created_at, updated_at
FROM session_turn
WHERE session_id = ? AND turn_position = ?
",
    )
    .bind("session-a")
    .bind(acquired.guard.owner().turn_position)
    .fetch_one(&database.pool)
    .await
    .expect("turn lifecycle should load");

    // Assert
    assert_eq!(row, ("running".to_string(), 330, 30, 30));
}

#[tokio::test]
async fn reserving_a_turn_rejects_a_stale_acquisition_snapshot() {
    // Arrange
    let database = Database::open_in_memory()
        .await
        .expect("database should open");
    database
        .create_session(&NewSession::new("session-a", schema()), None, 100_000)
        .await
        .expect("session should be created");
    let acquisition = database
        .load_turn_acquisition("session-a")
        .await
        .expect("turn acquisition should load");
    database
        .append_turn("session-a", &turn("question", "answer"))
        .await
        .expect("turn should be appended");
    let admission = TurnAdmission::new(TurnInput::from("prompt"), turn_options(), None, 0);

    // Act
    let reserved = database
        .try_reserve("session-a", acquisition, &admission)
        .await
        .expect("reservation should be checked");
    let active_turns = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM session_turn WHERE status IN ('pending', 'running')",
    )
    .fetch_one(&database.pool)
    .await
    .expect("active turn count should load");

    // Assert
    assert!(reserved.is_none());
    assert_eq!(active_turns, 0);
}

#[tokio::test]
async fn reserving_a_turn_for_a_removed_session_reports_not_found() {
    // Arrange
    let database = Database::open_in_memory()
        .await
        .expect("database should open");
    database
        .create_session(&NewSession::new("session-a", schema()), None, 100_000)
        .await
        .expect("session should be created");
    let acquisition = database
        .load_turn_acquisition("session-a")
        .await
        .expect("turn acquisition should load");
    sqlx::query("DELETE FROM session WHERE id = 'session-a'")
        .execute(&database.pool)
        .await
        .expect("session should be removed");
    let admission = TurnAdmission::new(TurnInput::from("prompt"), turn_options(), None, 0);

    // Act
    let result = database
        .try_reserve("session-a", acquisition, &admission)
        .await;

    // Assert
    assert!(matches!(result, Err(SessionError::NotFound { .. })));
}

#[tokio::test]
async fn cancelling_turn_acquisition_leaves_no_active_turn() {
    // Arrange
    let directory = tempdir().expect("temporary directory should be created");
    let mut database = Database::open(&directory.path().join("harness.db"))
        .await
        .expect("database should open");
    database
        .create_session(&NewSession::new("session-a", schema()), None, 100_000)
        .await
        .expect("session should be created");
    let commit_control = Arc::new(ReservationCommitControl::paused());
    database.reservation_observer = commit_control.clone();
    let mut blocker = database
        .pool
        .begin()
        .await
        .expect("blocking transaction should begin");
    sqlx::query("UPDATE session SET updated_at = updated_at WHERE id = 'session-a'")
        .execute(&mut *blocker)
        .await
        .expect("blocking transaction should hold the writer lock");

    // Act
    let cancellation = tokio::time::timeout(
        Duration::from_millis(50),
        AcquiredTurn::begin(
            Arc::new(database.clone()),
            "session-a",
            &TurnInput::from("cancelled"),
            &turn_options(),
            0,
        ),
    )
    .await;
    blocker
        .rollback()
        .await
        .expect("blocking transaction should roll back");
    commit_control.wait_for_commit().await;
    commit_control.release();
    wait_for_interrupted_turn(&database, 0).await;
    let acquired = AcquiredTurn::begin(
        Arc::new(database.clone()),
        "session-a",
        &TurnInput::from("replacement"),
        &turn_options(),
        0,
    )
    .await
    .expect("replacement turn should begin immediately");

    // Assert
    assert!(cancellation.is_err());
    assert_eq!(acquired.guard.owner().turn_position, 1);
}

#[tokio::test]
async fn cancelling_after_commit_recovers_the_owned_turn_once_acknowledged() {
    // Arrange
    let directory = tempdir().expect("temporary directory should be created");
    let database_path = directory.path().join("harness.db");
    let mut database = Database::open(&database_path)
        .await
        .expect("database should open");
    database
        .create_session(&NewSession::new("session-a", schema()), None, 100_000)
        .await
        .expect("session should be created");
    let mut replacement_database = Database::open(&database_path)
        .await
        .expect("replacement database should open");
    let commit_control = Arc::new(ReservationCommitControl::paused());
    database.reservation_observer = commit_control.clone();
    replacement_database.reservation_observer = commit_control.clone();

    // Act
    let cancelled_database = database.clone();
    let cancellation = tokio::spawn(async move {
        AcquiredTurn::begin(
            Arc::new(cancelled_database.clone()),
            "session-a",
            &TurnInput::from("cancelled"),
            &turn_options(),
            0,
        )
        .await
    });
    commit_control.wait_for_commit().await;
    cancellation.abort();
    let cancelled = cancellation.await;
    commit_control.release();
    wait_for_interrupted_turn(&replacement_database, 0).await;
    let acquired = acquire(
        Arc::new(replacement_database.clone()),
        "session-a",
        "replacement",
    )
    .await
    .expect("replacement turn should begin immediately");
    let turns = sqlx::query_as::<_, (i64, String)>(
        r"
SELECT turn_position, status
FROM session_turn
WHERE session_id = 'session-a'
ORDER BY turn_position
",
    )
    .fetch_all(&replacement_database.pool)
    .await
    .expect("turn states should load");

    // Assert
    assert!(matches!(cancelled, Err(error) if error.is_cancelled()));
    assert_eq!(acquired.guard.owner().turn_position, 1);
    assert_eq!(
        turns,
        vec![(0, "interrupted".to_string()), (1, "running".to_string())]
    );
}

#[tokio::test]
async fn registered_cancelled_owner_preserves_its_reason_during_recovery() {
    // Arrange
    let database = Database::open_in_memory()
        .await
        .expect("database should open");
    database
        .create_session(&NewSession::new("session-a", schema()), None, 100_000)
        .await
        .expect("session should be created");
    complete_first_turn(&database).await;
    let store = Arc::new(GatedStore::new(database.clone(), PauseAt::Completion));
    let abandoned = AcquiredTurn::begin(
        store.clone(),
        "session-a",
        &TurnInput::from("abandoned"),
        &turn_options(),
        0,
    )
    .await
    .expect("turn should begin");
    reject_interrupts(&database).await;
    drop(abandoned);
    store.interrupted.notified().await;
    allow_interrupts(&database).await;

    // Act
    let replacement = acquire(store, "session-a", "replacement")
        .await
        .expect("replacement turn should begin");
    let turns = sqlx::query_as::<_, (i64, String, Option<String>)>(
        r"
SELECT turn_position, status, error_type
FROM session_turn
WHERE session_id = 'session-a'
ORDER BY turn_position
",
    )
    .fetch_all(&database.pool)
    .await
    .expect("turn states should load");

    // Assert
    assert_eq!(replacement.guard.owner().turn_position, 2);
    assert_eq!(
        turns,
        vec![
            (0, "completed".to_string(), None),
            (1, "interrupted".to_string(), Some("cancelled".to_string())),
            (2, "running".to_string(), None),
        ]
    );
}

#[tokio::test]
async fn failing_or_completing_a_turn_that_is_not_running_reports_ownership_loss() {
    // Arrange
    let database = Database::open_in_memory()
        .await
        .expect("database should open");
    database
        .create_session(&NewSession::new("session-a", schema()), None, 100_000)
        .await
        .expect("session should be created");
    let acquired = AcquiredTurn::begin(
        Arc::new(database.clone()),
        "session-a",
        &TurnInput::from("prompt"),
        &turn_options(),
        0,
    )
    .await
    .expect("turn should begin");
    let turn_position = acquired.guard.owner().turn_position;
    database
        .fail_turn(
            "session-a",
            turn_position,
            &TurnError::Model(ModelError::InvalidResponse),
        )
        .await
        .expect("turn should fail");

    // Act
    let error = database
        .complete_turn("session-a", turn_position, &[])
        .await
        .expect_err("non-running turn should fail");
    let repeated_failure = database
        .fail_turn(
            "session-a",
            turn_position,
            &TurnError::Model(ModelError::InvalidResponse),
        )
        .await
        .expect_err("repeated turn failure should fail");

    // Assert
    assert!(matches!(error, SessionError::OwnershipLost { .. }));
    assert!(matches!(
        repeated_failure,
        SessionError::OwnershipLost { .. }
    ));
}

#[tokio::test]
async fn database_recovers_expired_active_turns_as_interrupted() {
    // Arrange
    let now = Arc::new(AtomicI64::new(10));
    let timestamp_source: Arc<dyn TimestampSource> = {
        let now = Arc::clone(&now);

        Arc::new(move || now.load(Ordering::SeqCst))
    };
    let database = Database::open_in_memory_with_timestamp_source(timestamp_source)
        .await
        .expect("database should open");
    database
        .create_session(&NewSession::new("session-a", schema()), None, 100_000)
        .await
        .expect("session should be created");
    complete_first_turn(&database).await;
    let mut abandoned = AcquiredTurn::begin(
        Arc::new(database.clone()),
        "session-a",
        &TurnInput::from("abandoned"),
        &turn_options(),
        0,
    )
    .await
    .expect("turn should begin");
    abandoned.guard.disarm();
    now.store(10 + TURN_LEASE_SECONDS + 1, Ordering::SeqCst);

    // Act
    let loaded = database
        .load_session("session-a")
        .await
        .expect("session should load");
    let replacement = AcquiredTurn::begin(
        Arc::new(database.clone()),
        "session-a",
        &TurnInput::from("replacement"),
        &turn_options(),
        0,
    )
    .await
    .expect("replacement turn should begin");
    let status = sqlx::query_scalar::<_, String>(
        "SELECT status FROM session_turn WHERE session_id = ? AND turn_position = ?",
    )
    .bind("session-a")
    .bind(abandoned.guard.owner().turn_position)
    .fetch_one(&database.pool)
    .await
    .expect("turn status should load");

    // Assert
    assert_eq!(
        loaded.turns,
        vec![
            (0, loaded_turn(turn("first", "first"))),
            (
                1,
                HistoryTurn {
                    messages: vec![ModelMessage::User("abandoned".to_string())],
                    model: Some(unselected_model()),
                    stop: Some(TurnStop::default()),
                }
            ),
        ]
    );
    assert_eq!(status, "interrupted");
    assert_eq!(
        replacement.guard.owner().turn_position,
        abandoned.guard.owner().turn_position + 1
    );
}

#[tokio::test]
async fn interruption_rolls_back_when_the_session_update_fails() {
    for expired in [false, true] {
        // Arrange
        let database = Database::open_in_memory()
            .await
            .expect("database should open");
        database
            .create_session(&NewSession::new("session-a", schema()), None, 100_000)
            .await
            .expect("session should be created");
        complete_first_turn(&database).await;
        let mut acquired = AcquiredTurn::begin(
            Arc::new(database.clone()),
            "session-a",
            &TurnInput::from("abandoned"),
            &turn_options(),
            0,
        )
        .await
        .expect("turn should begin");
        acquired.guard.disarm();
        let owner =
            active_turn_owner(&database, "session-a", acquired.guard.owner().turn_position).await;
        sqlx::query("UPDATE session_turn SET lease_expires_at = 0 WHERE status = 'running'")
            .execute(&database.pool)
            .await
            .expect("lease should expire");
        sqlx::query(
            r"
CREATE TRIGGER reject_session_update
BEFORE UPDATE OF updated_at ON session
BEGIN
    SELECT RAISE(ABORT, 'injected session failure');
END
",
        )
        .execute(&database.pool)
        .await
        .expect("failure trigger should be created");

        // Act
        let failed = if expired {
            database.recover_stale_turns("session-a").await.is_err()
        } else {
            let mut transaction = database
                .pool
                .begin()
                .await
                .expect("transaction should begin");
            let result = interrupt_owned_turn(&mut transaction, &owner, 20).await;
            transaction
                .rollback()
                .await
                .expect("transaction should roll back");

            result.is_err()
        };
        let status = sqlx::query_scalar::<_, String>(
            "SELECT status FROM session_turn WHERE turn_position = 1",
        )
        .fetch_one(&database.pool)
        .await
        .expect("status should load");

        // Assert
        assert!(failed);
        assert_eq!(status, "running");
    }
}

#[tokio::test]
async fn delayed_or_unowned_cleanup_preserves_the_turn_outcome() {
    // Arrange
    let database = Database::open_in_memory()
        .await
        .expect("database should open");
    database
        .create_session(&NewSession::new("session-a", schema()), None, 100_000)
        .await
        .expect("session should be created");
    complete_first_turn(&database).await;
    let mut acquired = AcquiredTurn::begin(
        Arc::new(database.clone()),
        "session-a",
        &TurnInput::from("pending"),
        &turn_options(),
        0,
    )
    .await
    .expect("turn should begin");
    acquired.guard.disarm();
    let owner =
        active_turn_owner(&database, "session-a", acquired.guard.owner().turn_position).await;
    let mut wrong_owner = owner.clone();
    wrong_owner.token = vec![0];
    let mut transaction = database
        .pool
        .begin()
        .await
        .expect("transaction should begin");

    // Act
    interrupt_owned_turn(&mut transaction, &wrong_owner, 20)
        .await
        .expect("unowned cleanup should succeed");
    transaction
        .commit()
        .await
        .expect("transaction should commit");
    let active = database
        .load_session("session-a")
        .await
        .expect("session should load");
    database
        .complete_turn("session-a", acquired.guard.owner().turn_position, &[])
        .await
        .expect("turn should complete");
    let mut transaction = database
        .pool
        .begin()
        .await
        .expect("transaction should begin");
    interrupt_owned_turn(&mut transaction, &owner, 30)
        .await
        .expect("delayed cleanup should succeed");
    transaction
        .commit()
        .await
        .expect("transaction should commit");
    let completed = database
        .load_session("session-a")
        .await
        .expect("session should load");

    // Assert
    assert_eq!(active.turns.len(), 1);
    assert_eq!(completed.turns.len(), 2);
}

#[tokio::test]
async fn transcripts_and_forks_recover_a_turn_whose_lease_expired() {
    // Arrange
    let now = Arc::new(AtomicI64::new(10));
    let timestamp_source: Arc<dyn TimestampSource> = {
        let now = Arc::clone(&now);

        Arc::new(move || now.load(Ordering::SeqCst))
    };
    let database = Database::open_in_memory_with_timestamp_source(timestamp_source)
        .await
        .expect("database should open");
    database
        .create_session(&NewSession::new("session-a", schema()), None, 100_000)
        .await
        .expect("session should be created");
    let acquired = AcquiredTurn::begin(
        Arc::new(database.clone()),
        "session-a",
        &TurnInput::from("prompt"),
        &turn_options(),
        0,
    )
    .await
    .expect("turn should begin");
    let running = database
        .load_transcript("session-a", &TurnRange::All)
        .await
        .expect("transcript should load");
    now.store(11 + TURN_LEASE_SECONDS, Ordering::SeqCst);

    // Act
    let transcript = database
        .load_transcript("session-a", &TurnRange::All)
        .await
        .expect("transcript should load");
    let fork = database.fork_session("session-a", 0, "session-b").await;

    // Assert
    assert_eq!(running, Vec::new(), "a live turn is not settled");
    assert_eq!(transcript.len(), 1);
    assert_eq!(transcript[0].status, TurnStatus::Interrupted);
    assert_eq!(transcript[0].error_type.as_deref(), Some("interrupted"));
    assert!(fork.is_ok(), "the recovered turn can be forked at");
    drop(acquired);
}
