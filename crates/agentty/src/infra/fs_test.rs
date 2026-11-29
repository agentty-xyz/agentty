//! `RealFsClient` filesystem operation and startup worktree cleanup scan
//! tests.

use std::os::unix::fs::PermissionsExt;

use tempfile::tempdir;

use super::RealFsClient;
use crate::infra::fs::{FsClient, FsError};

#[tokio::test]
async fn prefix_read_reports_open_and_read_errors() {
    // Arrange
    let directory = tempdir().expect("temporary directory");

    // Act
    let missing = RealFsClient
        .read_file_prefix(directory.path().join("missing"), 65_537)
        .await;
    let unreadable = RealFsClient
        .read_file_prefix(directory.path().to_path_buf(), 65_537)
        .await;

    // Assert
    assert!(
        matches!(missing, Err(FsError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound)
    );
    assert!(unreadable.is_err());
}

#[tokio::test]
async fn available_space_measures_the_volume_and_reports_missing_paths() {
    // Arrange
    let directory = tempdir().expect("temporary directory");

    // Act
    let available = RealFsClient
        .available_space(directory.path().to_path_buf())
        .await;
    let missing = RealFsClient
        .available_space(directory.path().join("missing"))
        .await;

    // Assert
    assert!(available.expect("volume statistics") > 0);
    assert!(
        matches!(missing, Err(FsError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound)
    );
}

#[tokio::test]
async fn startup_cleanup_scans_worktrees_without_following_links() {
    // Arrange
    let root = tempdir().expect("worktrees");
    let worktree = root.path().join("session");
    let archive = worktree.join(".agentty-replay-orphan");
    std::fs::create_dir_all(&archive).expect("archive");
    std::fs::write(archive.join(".gitignore"), "*\n").expect("marker");
    std::fs::write(archive.join("history.md"), "private").expect("history");
    let elsewhere = tempdir().expect("outside root");
    let linked_archive = elsewhere.path().join(".agentty-replay-keep");
    std::fs::create_dir(&linked_archive).expect("archive");
    std::fs::write(linked_archive.join(".gitignore"), "*\n").expect("marker");
    std::os::unix::fs::symlink(elsewhere.path(), root.path().join("linked"))
        .expect("worktree symlink");
    let file = root.path().join("file");
    std::fs::write(&file, "preserve").expect("file");

    // Act
    RealFsClient
        .cleanup_agent_artifacts(root.path().to_owned())
        .await
        .expect("cleanup");
    let missing = RealFsClient
        .cleanup_agent_artifacts(root.path().join("missing"))
        .await;
    let invalid = RealFsClient.cleanup_agent_artifacts(file.clone()).await;

    // Assert
    assert_eq!(
        std::fs::read_to_string(archive.join("history.md")).expect("preserved history"),
        "private"
    );
    assert!(linked_archive.exists());
    assert!(file.exists());
    assert!(missing.is_ok());
    assert!(invalid.is_err());
}

/// Verifies `RealFsClient::create_dir_all()` creates missing parents and
/// surfaces failures when a path component is a file.
#[tokio::test]
async fn test_real_fs_client_create_dir_all_creates_nested_directories() {
    // Arrange
    let temp_dir = tempdir().expect("create temp dir");
    let nested_path = temp_dir.path().join("parent").join("child");
    let file_path = temp_dir.path().join("file");
    std::fs::write(&file_path, "content").expect("write file");
    let fs_client = RealFsClient;

    // Act
    let created = fs_client.create_dir_all(nested_path.clone()).await;
    let blocked = fs_client.create_dir_all(file_path.join("child")).await;

    // Assert
    assert!(created.is_ok());
    assert!(nested_path.is_dir());
    assert!(blocked.is_err());
}

/// Verifies `RealFsClient::read_file()` reads bytes through the async
/// filesystem adapter.
#[tokio::test]
async fn test_real_fs_client_read_file_reads_existing_file() {
    // Arrange
    let temp_dir = tempdir().expect("create temp dir");
    let file_path = temp_dir.path().join("example.txt");
    tokio::fs::write(&file_path, b"hello world")
        .await
        .expect("write file");
    let fs_client = RealFsClient;

    // Act
    let content = fs_client
        .read_file(file_path)
        .await
        .expect("read existing file");

    // Assert
    assert_eq!(content, b"hello world");
}

/// Verifies `RealFsClient::read_file()` surfaces read failures through the
/// async boundary.
#[tokio::test]
async fn test_real_fs_client_read_file_returns_error_for_missing_file() {
    // Arrange
    let temp_dir = tempdir().expect("create temp dir");
    let file_path = temp_dir.path().join("missing.txt");
    let fs_client = RealFsClient;

    // Act
    let error = fs_client
        .read_file(file_path)
        .await
        .expect_err("missing file should error");

    // Assert
    let message = error.to_string();
    assert!(message.contains("No such file") || message.contains("cannot find the path"));
}

/// Verifies `RealFsClient::write_file()` replaces existing file contents and
/// surfaces write failures through the async boundary.
#[tokio::test]
async fn test_real_fs_client_write_file_replaces_contents_and_reports_errors() {
    // Arrange
    let temp_dir = tempdir().expect("create temp dir");
    let file_path = temp_dir.path().join("example.txt");
    tokio::fs::write(&file_path, b"previous contents")
        .await
        .expect("write file");
    let fs_client = RealFsClient;

    // Act
    let write_result = fs_client
        .write_file(file_path.clone(), b"new".to_vec())
        .await;
    let missing_parent_result = fs_client
        .write_file(temp_dir.path().join("missing").join("file.txt"), Vec::new())
        .await;

    // Assert
    assert!(write_result.is_ok());
    assert_eq!(
        tokio::fs::read(&file_path).await.expect("read file"),
        b"new"
    );
    assert!(matches!(
        missing_parent_result,
        Err(FsError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound
    ));
}

/// Verifies `RealFsClient::remove_file()` ignores missing files but surfaces
/// other removal failures.
#[tokio::test]
async fn test_real_fs_client_remove_file_ignores_missing_files_only() {
    // Arrange
    let temp_dir = tempdir().expect("create temp dir");
    let fs_client = RealFsClient;

    // Act
    let missing_result = fs_client
        .remove_file(temp_dir.path().join("missing.txt"))
        .await;
    let directory_result = fs_client.remove_file(temp_dir.path().to_path_buf()).await;

    // Assert
    assert!(missing_result.is_ok());
    assert!(matches!(
        directory_result,
        Err(FsError::Io(error)) if error.kind() != std::io::ErrorKind::NotFound
    ));
    assert!(temp_dir.path().exists());
}

/// Verifies `RealFsClient::is_file()` distinguishes files from
/// directories.
#[tokio::test]
async fn test_real_fs_client_is_file_returns_true_only_for_regular_files() {
    // Arrange
    let temp_dir = tempdir().expect("create temp dir");
    let file_path = temp_dir.path().join("example.txt");
    tokio::fs::write(&file_path, b"hello world")
        .await
        .expect("write file");
    let fs_client = RealFsClient;

    // Act
    let file_exists = fs_client.is_file(file_path);
    let directory_exists = fs_client.is_file(temp_dir.path().to_path_buf());

    // Assert
    assert!(file_exists);
    assert!(!directory_exists);
}

/// Verifies `RealFsClient::is_symlink()` reports the link itself instead of
/// the directory it points to.
#[tokio::test]
async fn test_real_fs_client_is_symlink_does_not_follow_links() {
    // Arrange
    let temp_dir = tempdir().expect("create temp dir");
    let target = temp_dir.path().join("target");
    let link = temp_dir.path().join("link");
    std::fs::create_dir(&target).expect("create target");
    std::os::unix::fs::symlink(&target, &link).expect("create link");
    let fs_client = RealFsClient;

    // Act
    let link_is_symlink = fs_client.is_symlink(link);
    let target_is_symlink = fs_client.is_symlink(target);

    // Assert
    assert!(link_is_symlink);
    assert!(!target_is_symlink);
}

/// Verifies `RealFsClient::canonicalize()` resolves files to absolute
/// paths through the async filesystem boundary.
#[tokio::test]
async fn test_real_fs_client_canonicalize_returns_absolute_file_path() {
    // Arrange
    let temp_dir = tempdir().expect("create temp dir");
    let file_path = temp_dir.path().join("example.txt");
    tokio::fs::write(&file_path, b"hello world")
        .await
        .expect("write file");
    let fs_client = RealFsClient;

    // Act
    let canonicalized_path = fs_client
        .canonicalize(file_path.clone())
        .await
        .expect("canonicalize file");

    // Assert
    assert_eq!(
        canonicalized_path,
        std::fs::canonicalize(file_path).expect("std canonicalize should succeed")
    );
}

/// Verifies `RealFsClient::exists()` reports any existing filesystem
/// entry, including directories.
#[tokio::test]
async fn test_real_fs_client_exists_returns_true_for_directories() {
    // Arrange
    let temp_dir = tempdir().expect("create temp dir");
    let fs_client = RealFsClient;

    // Act
    let directory_exists = fs_client.exists(temp_dir.path().to_path_buf());
    let missing_path_exists = fs_client.exists(temp_dir.path().join("missing"));

    // Assert
    assert!(directory_exists);
    assert!(!missing_path_exists);
}

#[tokio::test]
async fn directory_size_counts_files_without_following_links_and_stops_at_its_bound() {
    // Arrange: a tree with files, a link to a large file outside it, and a
    // link at the top.
    let directory = tempdir().expect("temp dir");
    let tree = directory.path().join("tree");
    std::fs::create_dir_all(tree.join("nested/deeper")).expect("tree");
    std::fs::write(tree.join("a.txt"), "12345").expect("file");
    std::fs::write(tree.join("nested/deeper/b.txt"), "123").expect("file");
    let outside = directory.path().join("outside.bin");
    std::fs::write(&outside, vec![0_u8; 4096]).expect("outside");
    std::os::unix::fs::symlink(&outside, tree.join("nested/link")).expect("link");
    std::os::unix::fs::symlink(&tree, directory.path().join("tree-link")).expect("link");
    let client = RealFsClient;

    // Act
    let full = client
        .directory_size(tree.clone(), 100)
        .await
        .expect("counted");
    let bounded = client
        .directory_size(tree.clone(), 1)
        .await
        .expect("counted");
    let through_link = client
        .directory_size(directory.path().join("tree-link"), 100)
        .await
        .expect("counted");
    let missing = client.directory_size(tree.join("missing"), 100).await;

    // Assert
    assert_eq!(
        full,
        super::DirectorySize {
            holds_repository: false,
            bytes: 8,
            is_lower_bound: false
        }
    );
    assert!(bounded.is_lower_bound && bounded.bytes <= 8);
    assert_eq!(through_link, super::DirectorySize::default());
    assert!(missing.is_err());
}

#[tokio::test]
async fn directory_size_marks_an_unreadable_directory_as_a_lower_bound() {
    // Arrange
    let directory = tempdir().expect("temp dir");
    let locked = directory.path().join("locked");
    std::fs::create_dir(&locked).expect("dir");
    std::fs::write(locked.join("hidden.txt"), "hidden").expect("file");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).expect("lock");

    // Act
    let size = RealFsClient
        .directory_size(directory.path().to_path_buf(), 100)
        .await
        .expect("counted");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).expect("unlock");

    // Assert
    assert!(size.is_lower_bound);
}

#[tokio::test]
async fn directory_size_notices_a_bare_repository_anywhere_inside() {
    // Arrange: `deps/mirror.git` has a bare repository's layout; `plain`
    // has only some of its parts.
    let directory = tempdir().expect("temp dir");
    let mirror = directory.path().join("with/deps/mirror.git");
    std::fs::create_dir_all(mirror.join("objects")).expect("objects");
    std::fs::create_dir_all(mirror.join("refs")).expect("refs");
    std::fs::write(mirror.join("HEAD"), "ref: refs/heads/main\n").expect("head");
    let plain = directory.path().join("plain");
    std::fs::create_dir_all(plain.join("objects")).expect("objects");
    std::fs::write(plain.join("HEAD"), "not a repository").expect("head");

    // Act
    let holding = RealFsClient
        .directory_size(directory.path().join("with"), 100)
        .await
        .expect("counted");
    let clear = RealFsClient
        .directory_size(plain, 100)
        .await
        .expect("counted");

    // Assert
    assert!(holding.holds_repository);
    assert!(!clear.holds_repository);
}
