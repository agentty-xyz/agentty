//! Permissions of an on-disk database and its companion files after an open.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::time::Duration;

use ag_sqlite::{OpenOptions, OperationLabels, open};
use sqlx::Connection as _;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnection, SqliteSynchronous};
use tempfile::tempdir;

/// Result of a test and of its helpers.
type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// Connection policy of a store that keeps its files private.
const PRIVATE: OpenOptions = OpenOptions {
    busy_timeout: Duration::from_secs(5),
    labels: OperationLabels {
        check_migrations: "check test migrations",
        connect: "open test database",
        create: "create test database",
        migrate: "migrate test database",
    },
    max_connections: 4,
    private: true,
    synchronous: SqliteSynchronous::Full,
};

/// Connection policy of a store whose location someone else chose.
const UNCHANGED: OpenOptions = OpenOptions {
    private: false,
    ..PRIVATE
};

#[tokio::test]
async fn a_private_open_keeps_the_database_and_its_companions_private() -> TestResult {
    // Arrange
    let directory = tempdir()?;
    let path = directory.path().join("store.db");
    let _connection = database_in_use(&path, 0o644).await?;

    // Act
    let pool = open(&path, &Migrator::DEFAULT, PRIVATE).await?;

    // Assert
    assert_eq!(modes(&path)?, [0o600; 3]);
    let items = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM item")
        .fetch_one(&pool)
        .await?;
    assert_eq!(items, 1);

    Ok(())
}

#[tokio::test]
async fn a_private_open_creates_a_private_database_and_companions() -> TestResult {
    // Arrange
    let directory = tempdir()?;
    let path = directory.path().join("store.db");

    // Act
    let _pool = open(&path, &Migrator::DEFAULT, PRIVATE).await?;

    // Assert
    assert_eq!(modes(&path)?, [0o600; 3]);

    Ok(())
}

#[tokio::test]
async fn a_private_open_follows_a_link_to_the_database() -> TestResult {
    // Arrange
    let directory = tempdir()?;
    let path = directory.path().join("target.db");
    let link = directory.path().join("store.db");
    let _connection = database_in_use(&path, 0o644).await?;
    std::os::unix::fs::symlink(&path, &link)?;

    // Act
    let _pool = open(&link, &Migrator::DEFAULT, PRIVATE).await?;

    // Assert
    assert_eq!(modes(&path)?, [0o600; 3]);

    Ok(())
}

#[tokio::test]
async fn another_open_keeps_the_permissions() -> TestResult {
    // Arrange
    let directory = tempdir()?;
    let path = directory.path().join("store.db");
    let _connection = database_in_use(&path, 0o660).await?;

    // Act
    let _pool = open(&path, &Migrator::DEFAULT, UNCHANGED).await?;

    // Assert
    assert_eq!(modes(&path)?, [0o660; 3]);

    Ok(())
}

/// Creates a database with one item at `path`, and returns the connection
/// that keeps its `-wal` and `-shm` files in place, all three with `mode`.
async fn database_in_use(path: &Path, mode: u32) -> TestResult<SqliteConnection> {
    let mut connection = SqliteConnection::connect_with(&PRIVATE.connect_options(path)).await?;
    sqlx::raw_sql("CREATE TABLE item (id INTEGER PRIMARY KEY); INSERT INTO item VALUES (1)")
        .execute(&mut connection)
        .await?;
    for file in files(path) {
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode))?;
    }

    Ok(connection)
}

/// Returns the permission bits of the database at `path` and its companions.
fn modes(path: &Path) -> TestResult<Vec<u32>> {
    files(path)
        .iter()
        .map(|file| Ok(std::fs::metadata(file)?.permissions().mode() & 0o777))
        .collect()
}

/// Returns the paths of the database at `path` and its companion files.
fn files(path: &Path) -> [String; 3] {
    ["", "-wal", "-shm"].map(|suffix| format!("{}{suffix}", path.display()))
}
