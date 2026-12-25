//! Tests of the migration that deletes what remote control stored, on
//! database files as v0.25.0 left them.

use std::path::{Path, PathBuf};

use ag_session::SettingName;
use sqlx::SqlitePool;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use tempfile::TempDir;

use crate::connection::{Database, MIGRATOR};

/// The newest migration v0.25.0 applied.
const V0_25_0_MIGRATION: i64 = 150;
/// The private half of a stored instance key, as v0.25.0 wrote it in hex.
const PRIVATE_KEY: &str = "5ec2e75ec2e75ec2e75ec2e75ec2e75ec2e75ec2e75ec2e75ec2e75ec2e75ec2";
/// The token hash of a paired device.
const DEVICE_TOKEN_HASH: &str = "de71ce0de71ce0de71ce0de71ce0de71ce0de71ce0de71ce0de71ce0de71ce00";

/// A database file on the schema of v0.25.0, removed with the value.
struct LegacyFile {
    /// Keeps the directory until the test ends.
    _directory: TempDir,
    path: PathBuf,
}

/// Creates a database file with the migrations of v0.25.0 and runs `seed`.
async fn v0_25_0_file(seed: &'static str) -> LegacyFile {
    let directory = tempfile::tempdir().expect("database directory");
    let path = directory.path().join("agentty.sqlite");
    let pool = legacy_pool(&path).await;
    let migrations = MIGRATOR
        .iter()
        .filter(|migration| migration.version <= V0_25_0_MIGRATION)
        .cloned()
        .collect::<Vec<_>>();
    Migrator::with_migrations(migrations)
        .run(&pool)
        .await
        .expect("v0.25.0 schema");
    sqlx::raw_sql(seed)
        .execute(&pool)
        .await
        .expect("v0.25.0 rows");
    pool.close().await;

    LegacyFile {
        _directory: directory,
        path,
    }
}

/// Opens `path` without migrating it, in the journal mode the app uses.
async fn legacy_pool(path: &Path) -> SqlitePool {
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(path)
                .journal_mode(SqliteJournalMode::Wal)
                .create_if_missing(true),
        )
        .await
        .expect("legacy pool")
}

/// Returns every setting in name order.
async fn settings(pool: &SqlitePool) -> Vec<(String, String)> {
    sqlx::query_as("SELECT name, value FROM setting ORDER BY name")
        .fetch_all(pool)
        .await
        .expect("settings")
}

/// Returns whether the file at `path` holds `text` anywhere, its free space
/// included.
fn file_holds(path: &Path, text: &str) -> bool {
    std::fs::read(path)
        .expect("database file")
        .windows(text.len())
        .any(|window| window == text.as_bytes())
}

#[tokio::test]
async fn updating_from_v0_25_0_deletes_only_the_remote_control_data() {
    // Arrange
    let file = v0_25_0_file(
        r#"
INSERT INTO remote_device (id, name, token_hash, created_at, last_seen_at)
VALUES ('device', 'Phone',
        'de71ce0de71ce0de71ce0de71ce0de71ce0de71ce0de71ce0de71ce0de71ce00', 1, 2);
INSERT INTO setting (name, value) VALUES
    ('PlatformSignIn',
     '{"access_token":"token","keep_on":true,"platform_url":"https://platform.example"}'),
    ('RemoteInstanceKey',
     '5ec2e75ec2e75ec2e75ec2e75ec2e75ec2e75ec2e75ec2e75ec2e75ec2e75ec2:ab12'),
    ('SyncProject', '{"keep_on":true}'),
    ('Theme', 'green');
INSERT INTO project (id, path) VALUES (1, 'project');
INSERT INTO project_setting (project_id, name, value) VALUES (1, 'SyncProject', 'tools');
INSERT INTO session (id, model, base_branch, status, project_id)
VALUES ('session', 'gpt-6.1-sol', 'main', 'Review', 1);
INSERT INTO session_platform_task (session_id, state, platform_url, title, brief, task_project,
                                   task_number, claim_id)
VALUES ('session', 'resolved', 'https://platform.example', 'Title', 'Brief', 'tools', 7, 'claim');
"#,
    )
    .await;
    let held_before = [PRIVATE_KEY, DEVICE_TOKEN_HASH].map(|text| file_holds(&file.path, text));

    // Act
    let database = Database::open(&file.path).await.expect("updated database");

    // Assert
    let pool = database.pool();
    let remote_tables = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM sqlite_master WHERE tbl_name = 'remote_device'",
    )
    .fetch_one(pool)
    .await
    .expect("schema");
    assert_eq!(remote_tables, 0);
    assert_eq!(
        settings(pool).await,
        [
            (
                "PlatformSignIn",
                r#"{"access_token":"token","platform_url":"https://platform.example"}"#
            ),
            ("SyncProject", r#"{"keep_on":true}"#),
            ("Theme", "green"),
        ]
        .map(|(name, value)| (name.to_string(), value.to_string()))
    );
    let kept = sqlx::query_as::<_, (String, String, String, String, i64, String, String)>(
        r"
SELECT session.id, session.status, project.path, project_setting.value, task.task_number,
       task.claim_id, task.platform_url
FROM session
JOIN project ON project.id = session.project_id
JOIN project_setting ON project_setting.project_id = project.id
JOIN session_platform_task AS task ON task.session_id = session.id
",
    )
    .fetch_all(pool)
    .await
    .expect("kept rows");
    assert_eq!(
        kept,
        [(
            "session".to_string(),
            "Review".to_string(),
            "project".to_string(),
            "tools".to_string(),
            7,
            "claim".to_string(),
            "https://platform.example".to_string(),
        )]
    );
    // Closing the database writes its log back into the file.
    pool.close().await;
    let held_after = [PRIVATE_KEY, DEVICE_TOKEN_HASH].map(|text| file_holds(&file.path, text));
    assert_eq!((held_before, held_after), ([true; 2], [false; 2]));
}

#[tokio::test]
async fn updating_without_a_device_or_key_keeps_a_sign_in_that_holds_no_keep_on() {
    // Arrange: signed out, damaged in two ways, JSON of another shape, and
    // a sign-in without `keep_on`, whose spacing shows it was not rewritten.
    let values = [
        "",
        "not json",
        r#"{"access_token":"token","keep_on":true"#,
        "[true]",
        r#"{ "access_token": "token", "platform_url": "https://platform.example" }"#,
    ];

    for value in values {
        let file = v0_25_0_file("").await;
        let pool = legacy_pool(&file.path).await;
        sqlx::query("INSERT INTO setting (name, value) VALUES ('PlatformSignIn', ?)")
            .bind(value)
            .execute(&pool)
            .await
            .expect("v0.25.0 sign-in");
        pool.close().await;

        // Act
        let database = Database::open(&file.path).await.expect("updated database");

        // Assert
        let kept = database
            .settings()
            .get_setting(SettingName::PlatformSignIn)
            .await
            .expect("sign-in");
        assert_eq!(kept.as_deref(), Some(value));
    }
}

#[tokio::test]
async fn updating_a_database_never_signed_in_adds_no_setting() {
    // Arrange
    let file = v0_25_0_file("").await;

    // Act
    let database = Database::open(&file.path).await.expect("updated database");

    // Assert
    assert_eq!(settings(database.pool()).await, Vec::new());
}
