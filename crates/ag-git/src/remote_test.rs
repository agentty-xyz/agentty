//! Reading and checking the remote addresses the host records.

use std::path::Path;
use std::process::Command;

use tempfile::tempdir;

use super::{RemoteAddresses, check_recorded_address, origin_addresses};
use crate::GitError;

fn git(repo: &Path, arguments: &[&str]) {
    let status = Command::new("git")
        .args(arguments)
        .current_dir(repo)
        .status()
        .expect("git runs");
    assert!(status.success(), "a Git setup command failed");
}

#[tokio::test]
async fn a_repository_without_origin_has_no_addresses() {
    // Arrange
    let directory = tempdir().expect("directory");
    git(directory.path(), &["init", "-q"]);
    git(
        directory.path(),
        &["remote", "add", "upstream", "https://example.com/r.git"],
    );

    // Act
    let addresses = origin_addresses(directory.path().to_path_buf()).await;

    // Assert
    assert_eq!(addresses.expect("read"), None);
}

#[tokio::test]
async fn origin_addresses_are_read_with_a_relative_path_made_absolute() {
    // Arrange: `origin` fetches from a relative path and pushes over SSH
    // and to that path.
    let directory = tempdir().expect("directory");
    let local = directory.path().join("local");
    std::fs::create_dir(&local).expect("local");
    git(&local, &["init", "-q"]);
    git(&local, &["remote", "add", "origin", "../origin.git"]);
    git(
        &local,
        &[
            "remote",
            "set-url",
            "--add",
            "--push",
            "origin",
            "git@example.com:o/r.git",
        ],
    );
    git(
        &local,
        &[
            "remote",
            "set-url",
            "--add",
            "--push",
            "origin",
            "../origin.git",
        ],
    );

    // Act
    let addresses = origin_addresses(local.clone())
        .await
        .expect("read")
        .expect("origin");

    // Assert
    let absolute = local.join("../origin.git").to_string_lossy().into_owned();
    assert_eq!(
        addresses,
        RemoteAddresses {
            fetch_url: absolute.clone(),
            push_urls: vec!["git@example.com:o/r.git".to_string(), absolute],
        }
    );
    assert!(addresses.names_local_path());
}

#[tokio::test]
async fn an_origin_address_the_host_does_not_speak_is_an_error() {
    // Arrange
    let directory = tempdir().expect("directory");
    git(directory.path(), &["init", "-q"]);
    git(
        directory.path(),
        &["remote", "add", "origin", "ext::sh -c true"],
    );

    // Act
    let addresses = origin_addresses(directory.path().to_path_buf()).await;

    // Assert
    assert!(matches!(addresses, Err(GitError::OutputParse(_))));
}

#[test]
fn only_paths_on_this_machine_are_local() {
    // Arrange
    let remote = |url: &str| RemoteAddresses {
        fetch_url: url.to_string(),
        push_urls: vec![url.to_string()],
    };

    // Act, Assert
    for url in [
        "https://example.com/r.git",
        "ssh://git@example.com/r.git",
        "git@example.com:o/r.git",
    ] {
        assert!(!remote(url).names_local_path(), "{url} is remote");
    }
    assert!(remote("/srv/r.git").names_local_path());
    assert!(remote("r.git").names_local_path());
}

#[test]
fn recorded_addresses_must_be_spoken_and_absolute_when_local() {
    // Arrange
    let accepted = [
        "https://example.com/r.git",
        "git@example.com:o/r.git",
        "/srv/r.git",
    ];
    let refused = [
        "",
        "r.git",
        "../r.git",
        "http://user:secret@example.com/r.git",
        "file:///srv/r.git",
        "/srv/r.git\n",
        "-upload-pack=x",
    ];

    // Act, Assert
    for url in accepted {
        assert!(check_recorded_address(url).is_ok(), "{url} was refused");
    }
    for url in refused {
        let refusal = check_recorded_address(url);
        assert!(matches!(refusal, Err(GitError::OutputParse(_))));
        assert!(
            !refusal.expect_err("refused").to_string().contains("secret"),
            "a refusal showed a token"
        );
    }
}
