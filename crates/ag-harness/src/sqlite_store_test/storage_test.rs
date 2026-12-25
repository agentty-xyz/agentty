//! Session storage tests: database setup and migrations, persisted data
//! validation, and the message codec.

use std::io;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::Arc;

use sqlx::migrate::MigrateError;
use tempfile::tempdir;

use super::support::{
    SessionTimestampsRow, create_version_one_database, read_call, schema, turn, write_call,
};
use crate::context::HistoryTurn;
use crate::model::{ModelMessage, ModelMetadata};
use crate::request_option::OutputMode;
use crate::session::{NewSession, SessionError};
use crate::sqlite_store::{
    Database, EncodedMessage, SQLITE_BUSY_TIMEOUT, TimestampSource, open_error,
};
use crate::store::{SessionCheckpoint, StoreBackend as _};
use crate::store_fixture::image_input;
use crate::tool::ToolCall;

#[test]
fn open_failures_keep_their_backend_error_as_the_store_source() {
    // Arrange
    let io_error = ag_sqlite::Error::Io(io::Error::other("disk"));
    let locked = ag_sqlite::Error::Sqlx {
        operation: "migrate persistent session database",
        source: sqlx::Error::PoolTimedOut,
    };
    let invalid = ag_sqlite::Error::Migrate {
        operation: "migrate persistent session database",
        source: MigrateError::VersionMissing(7),
    };

    // Act
    let errors = [io_error, locked, invalid].map(open_error);

    // Assert
    assert!(matches!(errors[0], SessionError::Io(_)));
    assert!(matches!(
        &errors[1],
        SessionError::Store {
            operation: "migrate persistent session database",
            source,
        } if matches!(source.downcast_ref(), Some(sqlx::Error::PoolTimedOut))
    ));
    assert!(matches!(
        &errors[2],
        SessionError::Store {
            operation: "migrate persistent session database",
            source,
        } if matches!(source.downcast_ref(), Some(MigrateError::VersionMissing(7)))
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn open_keeps_the_permissions_of_an_existing_database() {
    // Arrange
    let directory = tempdir().expect("temp directory");
    let path = directory.path().join("harness.db");
    let created = Database::open(&path).await.expect("database");
    created.pool.close().await;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o660)).expect("permissions");

    // Act
    let _reopened = Database::open(&path).await.expect("reopened database");

    // Assert
    let metadata = std::fs::metadata(&path).expect("database metadata");
    assert_eq!(metadata.permissions().mode() & 0o777, 0o660);
}

#[tokio::test]
async fn open_failures_name_the_persistent_session_database() {
    // Arrange
    let directory = tempdir().expect("temporary directory should be created");

    // Act
    let result = Database::open(directory.path()).await;

    // Assert
    let error = result
        .err()
        .expect("a directory should not open as a database");
    assert!(
        matches!(
            error,
            SessionError::Store {
                operation: "open persistent session database",
                ..
            }
        ),
        "unexpected error: {error:?}"
    );
}

#[test]
fn session_config_exposes_values_and_system_prompt() {
    // Arrange
    let schema = schema();

    // Act
    let config =
        NewSession::new("session-a", schema.clone()).with_system_prompt("persistent instructions");

    // Assert
    assert_eq!(config.id(), "session-a");
    assert_eq!(config.schema(), Some(&schema));
    assert_eq!(config.system_prompt(), Some("persistent instructions"));
}

#[test]
fn timestamp_source_closure_returns_injected_value() {
    // Arrange
    let timestamp_source = || 123;

    // Act
    let timestamp = timestamp_source.now_timestamp_seconds();

    // Assert
    assert_eq!(timestamp, 123);
}

#[tokio::test]
async fn on_disk_database_creates_parent_and_applies_connection_policy() {
    // Arrange
    let temp_dir = tempdir().expect("temp directory should be created");
    let database_path = temp_dir.path().join("nested/harness.db");
    let timestamp_source: Arc<dyn TimestampSource> = Arc::new(|| 123);

    // Act
    let database = Database::open_with_timestamp_source(&database_path, timestamp_source)
        .await
        .expect("database should open");
    let journal_mode = sqlx::query_scalar::<_, String>("PRAGMA journal_mode")
        .fetch_one(&database.pool)
        .await
        .expect("journal mode should load");
    let foreign_keys = sqlx::query_scalar::<_, i64>("PRAGMA foreign_keys")
        .fetch_one(&database.pool)
        .await
        .expect("foreign key setting should load");
    let synchronous = sqlx::query_scalar::<_, i64>("PRAGMA synchronous")
        .fetch_one(&database.pool)
        .await
        .expect("synchronous setting should load");
    let busy_timeout_ms = sqlx::query_scalar::<_, i64>("PRAGMA busy_timeout")
        .fetch_one(&database.pool)
        .await
        .expect("busy timeout should load");

    // Assert
    assert!(database_path.exists());
    assert_eq!(journal_mode, "wal");
    assert_eq!(foreign_keys, 1);
    assert_eq!(synchronous, 2);
    assert_eq!(
        u128::try_from(busy_timeout_ms).expect("busy timeout is positive"),
        SQLITE_BUSY_TIMEOUT.as_millis()
    );
    assert_eq!(
        database.pool.options().get_acquire_timeout(),
        SQLITE_BUSY_TIMEOUT
    );
    assert_eq!(database.pool.options().get_max_connections(), 4);
}

#[tokio::test]
async fn on_disk_database_supports_sqlite_temporary_paths_without_a_parent() {
    // Arrange
    let database_path = Path::new("");

    // Act
    let result = Database::open(database_path).await;

    // Assert
    assert!(result.is_ok());
}

#[tokio::test]
async fn default_database_constructors_use_system_timestamps() {
    // Arrange
    let temp_dir = tempdir().expect("temp directory should be created");
    let database_path = temp_dir.path().join("harness.db");

    // Act
    let on_disk = Database::open(&database_path)
        .await
        .expect("on-disk database should open");
    let in_memory = Database::open_in_memory()
        .await
        .expect("in-memory database should open");

    // Assert
    assert!(on_disk.timestamp_source.now_timestamp_seconds() > 0);
    assert!(in_memory.timestamp_source.now_timestamp_seconds() > 0);
}

#[tokio::test]
async fn migration_two_backfills_historical_turn_lifecycle_without_data_loss() {
    // Arrange
    let temp_dir = tempdir().expect("temporary directory should be created");
    let database_path = temp_dir.path().join("harness.db");
    let historical_messages = create_version_one_database(&database_path).await;

    // Act
    let database = Database::open(&database_path)
        .await
        .expect("database should upgrade to migration two");
    let loaded = database
        .load_session("session-a")
        .await
        .expect("upgraded session should load");
    let session_row =
        sqlx::query_as::<_, (i64, i64)>("SELECT created_at, updated_at FROM session WHERE id = ?")
            .bind("session-a")
            .fetch_one(database.pool())
            .await
            .expect("upgraded session row should load");
    let turns = sqlx::query_as::<_, (i64, String, Option<String>, Option<i64>, i64, i64)>(
        r"
SELECT turn_position, status, error_type, lease_expires_at, created_at, updated_at
FROM session_turn
WHERE session_id = ?
ORDER BY turn_position
",
    )
    .bind("session-a")
    .fetch_all(database.pool())
    .await
    .expect("backfilled turns should load");
    let messages = sqlx::query_as::<_, (i64, i64, String, String, i64, i64)>(
        r"
SELECT turn_position, message_position, kind, payload, retained_bytes, created_at
FROM session_message
WHERE session_id = ?
ORDER BY turn_position, message_position
",
    )
    .bind("session-a")
    .fetch_all(database.pool())
    .await
    .expect("historical messages should load");

    // Assert
    assert_eq!(session_row, (5, 30));
    assert_eq!(loaded.registration_identity, None);
    assert_eq!(
        turns,
        vec![
            (3, "completed".to_string(), None, None, 10, 11),
            (8, "completed".to_string(), None, None, 20, 21),
        ]
    );
    assert_eq!(
        messages,
        historical_messages
            .into_iter()
            .map(
                |(turn_position, message_position, kind, payload, retained_bytes, created_at)| {
                    (
                        turn_position,
                        message_position,
                        kind.to_string(),
                        payload.to_string(),
                        retained_bytes,
                        created_at,
                    )
                },
            )
            .collect::<Vec<_>>()
    );
    assert_eq!(
        loaded.turns,
        vec![
            (3, HistoryTurn::from(turn("first", "one"))),
            (8, HistoryTurn::from(turn("second", "two"))),
        ]
    );
}

#[tokio::test]
async fn message_lookups_use_the_unique_position_index_only() {
    // Arrange
    let database = Database::open_in_memory()
        .await
        .expect("in-memory database should open");

    // Act
    let indexes = sqlx::query_scalar::<_, String>(
        "SELECT name FROM pragma_index_list('session_message') ORDER BY name",
    )
    .fetch_all(database.pool())
    .await
    .expect("message indexes should load");
    let turn_lookup_plan = sqlx::query_as::<_, (i64, i64, i64, String)>(
        "EXPLAIN QUERY PLAN SELECT id FROM session_message WHERE session_id = ? AND turn_position \
         = ?",
    )
    .bind("session-a")
    .bind(0_i64)
    .fetch_all(database.pool())
    .await
    .expect("turn lookup plan should load")
    .into_iter()
    .map(|(_, _, _, detail)| detail)
    .collect::<Vec<_>>();

    // Assert
    assert_eq!(indexes, ["sqlite_autoindex_session_message_1"]);
    assert_eq!(
        turn_lookup_plan,
        [
            "SEARCH session_message USING COVERING INDEX sqlite_autoindex_session_message_1 \
             (session_id=? AND turn_position=?)"
        ]
    );
}

#[tokio::test]
async fn database_round_trips_every_persistent_message_kind() {
    // Arrange
    let database = Database::open_in_memory_with_timestamp_source(Arc::new(|| 456))
        .await
        .expect("database should open");
    let config =
        NewSession::new("session-a", schema()).with_system_prompt("persistent instructions");
    let metadata = ModelMetadata::new("provider", "model").expect("metadata should be valid");
    database
        .create_session(&config, Some(metadata), 100_000)
        .await
        .expect("session should be created");
    let messages = vec![
        ModelMessage::User("inspect and edit".to_string()),
        ModelMessage::AssistantReasoning {
            content: r#"{"summary":"thinking"}"#.to_string(),
            reasoning_content: "I should inspect before editing.".to_string(),
        },
        ModelMessage::AssistantToolCall(
            read_call("read-one")
                .with_assistant_text(Some("The manifest names the crate.".to_string()))
                .expect("bounded text"),
        ),
        ModelMessage::ToolResult {
            call_id: "read-one".to_string(),
            content: "manifest".to_string(),
            name: "read".to_string(),
        },
        ModelMessage::AssistantToolCalls(vec![
            read_call("read-two")
                .with_assistant_text(Some("Next I read the source.".to_string()))
                .expect("bounded text"),
            write_call("write-one"),
        ]),
        ModelMessage::ToolResult {
            call_id: "read-two".to_string(),
            content: "source".to_string(),
            name: "read".to_string(),
        },
        ModelMessage::ToolResult {
            call_id: "write-one".to_string(),
            content: "written".to_string(),
            name: "write".to_string(),
        },
        ModelMessage::Assistant(r#"{"summary":"done"}"#.to_string()),
    ];

    // Act
    database
        .append_turn("session-a", &messages)
        .await
        .expect("turn should be appended");
    let loaded = database
        .load_session("session-a")
        .await
        .expect("session should load");
    let timestamps = sqlx::query_as!(
        SessionTimestampsRow,
        r#"
SELECT session.created_at AS "session_created_at!: i64",
       session.updated_at AS "session_updated_at!: i64",
       session_message.created_at AS "message_timestamp!: i64"
FROM session
INNER JOIN session_message ON session_message.session_id = session.id
WHERE session.id = ?
LIMIT 1
"#,
        "session-a"
    )
    .fetch_one(&database.pool)
    .await
    .expect("timestamps should load");

    // Assert
    assert_eq!(loaded.provider.as_deref(), Some("provider"));
    assert_eq!(loaded.model.as_deref(), Some("model"));
    assert_eq!(loaded.output, OutputMode::Json(schema()));
    assert_eq!(
        loaded.system_prompt.as_deref(),
        Some("persistent instructions")
    );
    assert_eq!(loaded.turns, vec![(0, HistoryTurn::from(messages))]);
    assert_eq!(timestamps.message_timestamp, 456);
    assert_eq!(timestamps.session_created_at, 456);
    assert_eq!(timestamps.session_updated_at, 456);
}

#[tokio::test]
async fn database_reports_creation_and_loading_errors() {
    // Arrange
    let database = Database::open_in_memory()
        .await
        .expect("database should open");
    let config = NewSession::new("session-a", schema());
    database
        .create_session(&config, None, 100)
        .await
        .expect("session should be created");

    // Act
    let duplicate = database
        .create_session(&config, None, 100)
        .await
        .expect_err("duplicate should fail");
    let empty = database
        .create_session(&NewSession::new(" ", schema()), None, 100)
        .await
        .expect_err("empty identifier should fail");
    let oversized_limit = database
        .create_session(&NewSession::new("session-b", schema()), None, usize::MAX)
        .await
        .expect_err("oversized limit should fail");
    let missing = database
        .load_session("missing")
        .await
        .err()
        .expect("missing session should fail");

    // Assert
    assert!(matches!(duplicate, SessionError::AlreadyExists { .. }));
    assert!(matches!(empty, SessionError::InvalidData { .. }));
    assert!(matches!(oversized_limit, SessionError::InvalidData { .. }));
    assert!(matches!(missing, SessionError::NotFound { .. }));
}

#[tokio::test]
async fn database_rejects_incomplete_or_invalid_registration_identity() {
    // Arrange
    let database = Database::open_in_memory().await.expect("database");
    database
        .create_session(&NewSession::new("session-a", schema()), None, 100_000)
        .await
        .expect("session");

    // Act
    for (key, revision) in [
        (Some("key"), None),
        (None, Some("revision")),
        (Some(""), Some("revision")),
        (Some("key"), Some("")),
    ] {
        sqlx::query(
            "UPDATE session SET registration_key = ?, registration_revision = ? WHERE id = \
             'session-a'",
        )
        .bind(key)
        .bind(revision)
        .execute(database.pool())
        .await
        .expect("corrupt identity");
        let result = database.load_session("session-a").await;

        // Assert
        assert!(matches!(result, Err(SessionError::InvalidData { .. })));
    }
}

#[tokio::test]
async fn database_rejects_an_unsupported_stored_checkpoint_version() {
    // Arrange
    let database = Database::open_in_memory().await.expect("database");
    database
        .create_session(&NewSession::new("session-a", schema()), None, 100_000)
        .await
        .expect("session");
    database
        .append_turn("session-a", &turn("question", "answer"))
        .await
        .expect("turn");
    let checkpoint = SessionCheckpoint::new(
        0,
        0,
        None,
        None,
        serde_json::json!({"context": "c", "decisions": [], "state": "s"}),
    )
    .expect("checkpoint");
    database
        .publish_checkpoint("session-a", &checkpoint)
        .await
        .expect("publish");

    // Act
    sqlx::query("UPDATE session_checkpoint SET version = 2 WHERE session_id = 'session-a'")
        .execute(database.pool())
        .await
        .expect("corrupt version");
    let result = database.load_session("session-a").await;

    // Assert
    assert!(matches!(result, Err(SessionError::InvalidData { .. })));
}

#[tokio::test]
async fn database_rejects_invalid_persisted_schema_and_message_data() {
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
    sqlx::query("UPDATE session SET output_schema = 'not-json' WHERE id = 'session-a'")
        .execute(&database.pool)
        .await
        .expect("schema should be corrupted");

    // Act
    let invalid_schema = database
        .load_session("session-a")
        .await
        .err()
        .expect("invalid schema should fail");
    sqlx::query("UPDATE session SET output_schema = '{}' WHERE id = 'session-a'")
        .execute(&database.pool)
        .await
        .expect("schema should be repaired");
    sqlx::query("UPDATE session_message SET kind = 'unknown' WHERE session_id = 'session-a'")
        .execute(&database.pool)
        .await
        .expect("message kind should be corrupted");
    let invalid_message = database
        .load_session("session-a")
        .await
        .err()
        .expect("invalid message should fail");

    // Assert
    assert!(matches!(invalid_schema, SessionError::InvalidData { .. }));
    assert!(matches!(invalid_message, SessionError::InvalidData { .. }));
}

#[tokio::test]
async fn database_rejects_negative_persisted_byte_counts() {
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
    sqlx::query("PRAGMA ignore_check_constraints = ON")
        .execute(&database.pool)
        .await
        .expect("constraints should be disabled for corruption fixture");
    sqlx::query("UPDATE session SET max_history_bytes = -1 WHERE id = 'session-a'")
        .execute(&database.pool)
        .await
        .expect("history byte limit should be corrupted");

    // Act
    let invalid_limit = database
        .load_session("session-a")
        .await
        .err()
        .expect("negative history byte limit should fail");
    sqlx::query("UPDATE session SET max_history_bytes = 100000 WHERE id = 'session-a'")
        .execute(&database.pool)
        .await
        .expect("history byte limit should be repaired");
    sqlx::query("UPDATE session_message SET retained_bytes = -1 WHERE session_id = 'session-a'")
        .execute(&database.pool)
        .await
        .expect("retained byte count should be corrupted");
    let invalid_message_size = database
        .load_session("session-a")
        .await
        .err()
        .expect("negative retained byte count should fail");

    // Assert
    assert!(matches!(invalid_limit, SessionError::InvalidData { .. }));
    assert!(matches!(
        invalid_message_size,
        SessionError::InvalidData { .. }
    ));
}

#[test]
fn message_codec_round_trips_versioned_image_input() {
    // Arrange
    let input = image_input("look", b"payload", "closely");
    let message = ModelMessage::UserInput(input.clone());

    // Act
    let encoded = EncodedMessage::from_message(&message).expect("encode");
    let decoded = EncodedMessage::into_message(encoded.kind, &encoded.payload).expect("decode");

    // Assert
    assert_eq!(encoded.kind, "user_input");
    assert_eq!(
        encoded.retained_bytes,
        i64::try_from(input.retained_bytes()).expect("retained bytes")
    );
    assert_eq!(decoded, message);
}

#[test]
fn message_decoder_rejects_invalid_stored_image_input() {
    // Arrange
    let stale_version = r#"{"version":9,"blocks":[]}"#;
    let broken_signature =
        r#"{"version":1,"blocks":[{"kind":"image","media_type":"image/png","bytes":"LzlqLw=="}]}"#;

    // Act
    let version = EncodedMessage::into_message("user_input", stale_version);
    let signature = EncodedMessage::into_message("user_input", broken_signature);

    // Assert
    for error in [version, signature] {
        assert!(matches!(
            error.expect_err("invalid stored input"),
            SessionError::InvalidData { reason } if reason.contains("invalid persistent user input")
        ));
    }
}

#[test]
fn message_decoder_rejects_invalid_json_arguments_and_unknown_tools() {
    // Arrange
    let invalid_json = "{";
    let invalid_read =
        r#"{"arguments":{"bogus":true},"id":"call","name":"read","reasoning_content":null}"#;
    let unknown_tool = r#"{"arguments":{},"id":"call","name":"bash","reasoning_content":null}"#;
    let invalid_tool_name =
        r#"{"arguments":"{","id":"call","name":"two words","reasoning_content":null}"#;
    let blank_raw_id = r#"{"arguments":"{","id":" ","name":"grep","reasoning_content":null}"#;
    let blank_bash_id =
        r#"{"arguments":{"command":"ls"},"id":" ","name":"bash","reasoning_content":null}"#;
    let invalid_write =
        r#"{"arguments":{"bogus":true},"id":"call","name":"write","reasoning_content":null}"#;
    let decoded_unknown_tool =
        r#"{"arguments":{},"id":"call","name":"grep","reasoning_content":null}"#;

    // Act
    let malformed = EncodedMessage::into_message("user", invalid_json);
    let invalid_arguments = EncodedMessage::into_message("assistant_tool_call", invalid_read);
    let unknown = EncodedMessage::into_message("assistant_tool_call", unknown_tool);
    let system = EncodedMessage::from_message(&ModelMessage::System("system".to_string()));

    // Assert
    assert!(matches!(malformed, Err(SessionError::InvalidData { .. })));
    assert!(matches!(
        invalid_arguments,
        Err(SessionError::InvalidData { .. })
    ));
    assert!(matches!(unknown, Err(SessionError::InvalidData { .. })));
    for payload in [
        invalid_tool_name,
        blank_raw_id,
        blank_bash_id,
        invalid_write,
        decoded_unknown_tool,
    ] {
        assert!(matches!(
            EncodedMessage::into_message("assistant_tool_call", payload),
            Err(SessionError::InvalidData { .. })
        ));
    }
    assert!(matches!(system, Err(SessionError::InvalidData { .. })));
}

#[test]
fn persisted_malformed_and_unknown_calls_keep_their_raw_arguments() {
    // Arrange
    let calls = [
        ("read", r#"{"path src/": "lib.rs""#),
        ("write", r#"{ "path": "lib.rs" }"#),
        ("bash", "[]"),
        ("read_file", r#"{"file":"lib.rs"}"#),
        ("grep", "{"),
    ]
    .map(|(name, raw)| {
        ToolCall::from_json(format!("{name}-call"), name, raw, Some("why".into()))
            .expect("malformed or unknown call")
    });

    for call in calls {
        // Act
        let message = ModelMessage::AssistantToolCalls(vec![call.clone()]);
        let encoded = EncodedMessage::from_message(&message).expect("encode");
        let decoded = EncodedMessage::into_message(encoded.kind, &encoded.payload).expect("decode");

        // Assert
        assert_eq!(decoded, message);
        let ModelMessage::AssistantToolCalls(decoded) = decoded else {
            std::panic::resume_unwind(Box::new("tool calls expected"));
        };
        assert_eq!(
            decoded[0]
                .malformed_arguments()
                .map(crate::tool::MalformedArguments::raw),
            call.malformed_arguments()
                .map(crate::tool::MalformedArguments::raw)
        );
        assert_eq!(
            decoded[0]
                .unknown_tool()
                .map(crate::tool::UnknownToolCall::raw),
            call.unknown_tool().map(crate::tool::UnknownToolCall::raw)
        );
    }
}

#[test]
fn persisted_bash_calls_preserve_arguments_reasoning_and_validate_input() {
    // Arrange
    let call = ToolCall::from_json(
        "bash-call".into(),
        "bash",
        r#"{"command":"printf done"}"#,
        Some("reasoning".into()),
    )
    .expect("Bash call");
    for message in [
        ModelMessage::AssistantToolCall(call.clone()),
        ModelMessage::AssistantToolCalls(vec![call]),
    ] {
        // Act
        let encoded = EncodedMessage::from_message(&message).expect("encode");
        let decoded = EncodedMessage::into_message(encoded.kind, &encoded.payload).expect("decode");

        // Assert
        assert_eq!(decoded, message);
    }
    let invalid =
        r#"{"id":"bash-call","name":"bash","arguments":{"command":""},"reasoning_content":null}"#;
    assert!(EncodedMessage::into_message("assistant_tool_call", invalid).is_err());
}

#[test]
fn persisted_calls_replay_the_keys_and_order_the_model_sent() {
    // Arrange
    let sent = [
        (
            "read",
            r#"{"action":"file","path":"src/lib.rs","limit":"5"}"#,
        ),
        ("write", r#"{"path":"a.txt","patch":"patch"}"#),
        ("bash", r#"{"timeout":5,"command":"true"}"#),
    ];
    // Payloads stored before the order was kept hold alphabetical keys.
    let legacy = r#"{"arguments":{"limit":5,"path":"src/lib.rs"},"id":"call","name":"read","reasoning_content":null}"#;
    let corrupt =
        r#"{"arguments":{"bogus":true},"id":"call","name":"read","reasoning_content":null}"#;

    for (name, arguments) in sent {
        let call = ToolCall::from_json("call".into(), name, arguments, None).expect("tool call");
        let message = ModelMessage::AssistantToolCall(call);

        // Act
        let encoded = EncodedMessage::from_message(&message).expect("encode");
        let decoded = EncodedMessage::into_message(encoded.kind, &encoded.payload).expect("decode");

        // Assert
        assert!(
            encoded
                .payload
                .contains(&format!(r#""arguments":{arguments}"#)),
            "{}",
            encoded.payload
        );
        assert_eq!(decoded, message);
        let ModelMessage::AssistantToolCall(decoded) = decoded else {
            std::panic::resume_unwind(Box::new("tool call expected"));
        };
        assert_eq!(decoded.arguments_json().expect("arguments"), arguments);
    }
    let decoded_legacy = EncodedMessage::into_message("assistant_tool_call", legacy);
    assert!(matches!(
        decoded_legacy,
        Ok(ModelMessage::AssistantToolCall(call))
            if call.arguments_json().ok().as_deref() == Some(r#"{"limit":5,"path":"src/lib.rs"}"#)
    ));
    assert!(matches!(
        EncodedMessage::into_message("assistant_tool_call", corrupt),
        Err(SessionError::InvalidData { reason })
            if reason.starts_with("invalid persistent read arguments: unknown field `bogus`")
    ));
}

#[test]
fn persisted_calls_store_assistant_text_only_when_present() {
    // Arrange
    let legacy =
        r#"{"arguments":{"command":"ls"},"id":"call","name":"bash","reasoning_content":null}"#;
    let oversized = serde_json::json!({
        "arguments": {"command": "ls"},
        "assistant_text": "x".repeat(ag_router::RESPONSE_CONTENT_LIMIT_BYTES + 1),
        "id": "call",
        "name": "bash",
        "reasoning_content": null
    })
    .to_string();
    let noted = ModelMessage::AssistantToolCall(
        read_call("read-one")
            .with_assistant_text(Some("notes".to_string()))
            .expect("bounded text"),
    );

    // Act
    let decoded_legacy = EncodedMessage::into_message("assistant_tool_call", legacy);
    let encoded_plain =
        EncodedMessage::from_message(&ModelMessage::AssistantToolCall(read_call("read-two")))
            .expect("encode");
    let encoded_noted = EncodedMessage::from_message(&noted).expect("encode");
    let decoded_oversized = EncodedMessage::into_message("assistant_tool_call", &oversized);

    // Assert
    assert!(matches!(
        decoded_legacy,
        Ok(ModelMessage::AssistantToolCall(call)) if call.assistant_text().is_none()
    ));
    assert!(!encoded_plain.payload.contains("assistant_text"));
    assert!(
        encoded_noted
            .payload
            .contains(r#""assistant_text":"notes""#)
    );
    assert_eq!(
        EncodedMessage::into_message(encoded_noted.kind, &encoded_noted.payload).expect("decode"),
        noted
    );
    assert!(matches!(
        decoded_oversized,
        Err(SessionError::InvalidData { .. })
    ));
}

#[test]
fn persisted_calls_store_their_thought_signature_only_when_present() {
    // Arrange
    let legacy =
        r#"{"arguments":{"command":"ls"},"id":"call","name":"bash","reasoning_content":null}"#;
    let oversized = serde_json::json!({
        "arguments": {"command": "ls"},
        "id": "call",
        "name": "bash",
        "reasoning_content": null,
        "thought_signature": {
            "model": "gemini-3-flash",
            "origin": "0a1b2c",
            "provider": "gemini",
            "value": "x".repeat(ag_router::RESPONSE_CONTENT_LIMIT_BYTES + 1)
        }
    })
    .to_string();
    let signature = ag_router::ThoughtSignature::new("gemini", "gemini-3-flash", "0a1b2c", "sig-a");
    let signed = ModelMessage::AssistantToolCalls(vec![
        read_call("read-one")
            .with_thought_signature(Some(signature))
            .expect("bounded signature"),
        read_call("read-two"),
    ]);

    // Act
    let decoded_legacy = EncodedMessage::into_message("assistant_tool_call", legacy);
    let encoded_signed = EncodedMessage::from_message(&signed).expect("encode");
    let decoded_signed =
        EncodedMessage::into_message(encoded_signed.kind, &encoded_signed.payload).expect("decode");
    let decoded_oversized = EncodedMessage::into_message("assistant_tool_call", &oversized);

    // Assert
    assert!(matches!(
        decoded_legacy,
        Ok(ModelMessage::AssistantToolCall(call)) if call.thought_signature().is_none()
    ));
    assert!(encoded_signed.payload.contains(concat!(
        r#""thought_signature":{"model":"gemini-3-flash","origin":"0a1b2c","#,
        r#""provider":"gemini","value":"sig-a"}"#
    )));
    assert!(!encoded_signed.payload.contains("reasoning_details"));
    assert_eq!(
        encoded_signed.payload.matches("thought_signature").count(),
        1
    );
    assert_eq!(decoded_signed, signed);
    assert!(matches!(
        decoded_oversized,
        Err(SessionError::InvalidData { .. })
    ));
}

#[test]
fn persisted_calls_store_their_reasoning_details_only_when_present() {
    // Arrange
    let legacy =
        r#"{"arguments":{"command":"ls"},"id":"call","name":"bash","reasoning_content":null}"#;
    let oversized = serde_json::json!({
        "arguments": {"command": "ls"},
        "id": "call",
        "name": "bash",
        "reasoning_content": null,
        "reasoning_details": {
            "model": "google/gemini-3-flash",
            "origin": "0a1b2c",
            "provider": "openrouter",
            "value": ["x".repeat(ag_router::RESPONSE_CONTENT_LIMIT_BYTES)]
        }
    })
    .to_string();
    // Fields in an order and a number in a form a re-encoding could change.
    let value: serde_json::Value = serde_json::from_str(
        r#"[{"type":"reasoning.encrypted","data":"enc-a","id":"r1","index":0,"weight":1.50}]"#,
    )
    .expect("reasoning state parses");
    let details =
        ag_router::ReasoningDetails::new("openrouter", "google/gemini-3-flash", "0a1b2c", value);
    let detailed = ModelMessage::AssistantToolCalls(vec![
        read_call("read-one")
            .with_reasoning_details(Some(details))
            .expect("bounded reasoning state"),
        read_call("read-two"),
    ]);

    // Act
    let decoded_legacy = EncodedMessage::into_message("assistant_tool_call", legacy);
    let encoded = EncodedMessage::from_message(&detailed).expect("encode");
    let decoded = EncodedMessage::into_message(encoded.kind, &encoded.payload).expect("decode");
    let decoded_oversized = EncodedMessage::into_message("assistant_tool_call", &oversized);

    // Assert
    assert!(matches!(
        decoded_legacy,
        Ok(ModelMessage::AssistantToolCall(call)) if call.reasoning_details().is_none()
    ));
    assert!(encoded.payload.contains(concat!(
        r#""reasoning_details":{"model":"google/gemini-3-flash","origin":"0a1b2c","#,
        r#""provider":"openrouter","value":[{"type":"reasoning.encrypted","data":"enc-a","#,
        r#""id":"r1","index":0,"weight":1.50}]}"#
    )));
    assert_eq!(encoded.payload.matches("reasoning_details").count(), 1);
    assert_eq!(decoded, detailed);
    assert!(matches!(
        decoded_oversized,
        Err(SessionError::InvalidData { .. })
    ));
}
