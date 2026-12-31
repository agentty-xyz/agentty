//! Database files on the schema of v0.25.0, for tests that open one with the
//! current version.

use std::path::{Path, PathBuf};

use sqlx::SqlitePool;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use tempfile::TempDir;

use crate::connection::MIGRATOR;

/// The newest migration v0.25.0 applied.
const V0_25_0_MIGRATION: i64 = 150;

/// A database file on the schema of v0.25.0, removed with the value.
pub(super) struct LegacyFile {
    /// Path of the database file.
    pub(super) path: PathBuf,
    /// Keeps the directory until the test ends.
    _directory: TempDir,
}

/// Creates a database file with the migrations of v0.25.0 and runs `seed`.
pub(super) async fn v0_25_0_file(seed: &'static str) -> LegacyFile {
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
        path,
        _directory: directory,
    }
}

/// Opens `path` without migrating it, in the journal mode the app uses.
pub(super) async fn legacy_pool(path: &Path) -> SqlitePool {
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

/// Returns whether the file at `path` holds `text` anywhere, its free space
/// included.
pub(super) fn file_holds(path: &Path, text: &str) -> bool {
    std::fs::read(path)
        .expect("database file")
        .windows(text.len())
        .any(|window| window == text.as_bytes())
}

/// Returns every setting in name order.
pub(super) async fn settings(pool: &SqlitePool) -> Vec<(String, String)> {
    sqlx::query_as("SELECT name, value FROM setting ORDER BY name")
        .fetch_all(pool)
        .await
        .expect("settings")
}
