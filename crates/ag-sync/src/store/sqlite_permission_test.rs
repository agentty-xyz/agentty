//! File permissions of the `SQLite` store.

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt as _;

use crate::store::sqlite::SqliteStore;

#[tokio::test]
async fn opening_an_existing_file_keeps_its_permissions() {
    // Arrange
    let directory = tempfile::tempdir().expect("directory");
    let path = directory.path().join("sync.db");
    let created = SqliteStore::open(&path).await.expect("new store");
    created.pool.close().await;
    std::fs::set_permissions(&path, Permissions::from_mode(0o660)).expect("permissions");

    // Act
    let _reopened = SqliteStore::open(&path).await.expect("reopened store");

    // Assert
    let metadata = std::fs::metadata(&path).expect("metadata");
    assert_eq!(metadata.permissions().mode() & 0o777, 0o660);
}
