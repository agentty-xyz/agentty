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
    assert!(addresses.reaches_this_machine());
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
fn local_paths_and_loopback_hosts_reach_this_machine() {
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
        assert!(!remote(url).reaches_this_machine(), "{url} is remote");
    }
    assert!(remote("/srv/r.git").reaches_this_machine());
    assert!(remote("r.git").reaches_this_machine());
    for url in [
        "ssh://localhost/r.git",
        "ssh://git@LOCALHOST:22/r.git",
        "git@127.0.0.1:o/r.git",
        "ssh://[::1]/r.git",
        "ssh://0.0.0.0/r.git",
        "https://dev.localhost/r.git",
    ] {
        assert!(remote(url).reaches_this_machine(), "{url} is this machine");
    }
    let mixed = RemoteAddresses {
        fetch_url: "https://example.com/r.git".to_string(),
        push_urls: vec![
            "/srv/r.git".to_string(),
            "git@example.com:o/r.git".to_string(),
        ],
    };
    assert_eq!(
        mixed.local_paths().collect::<Vec<_>>(),
        [std::path::Path::new("/srv/r.git")]
    );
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

#[test]
fn a_local_path_under_a_root_is_found_through_parents_and_links() {
    // Arrange
    let directory = tempfile::tempdir().expect("directory");
    let root = directory.path().join("project");
    let outside = directory.path().join("outside");
    std::fs::create_dir_all(&root).expect("root");
    std::fs::create_dir_all(&outside).expect("outside");
    let link = outside.join("into-project");
    std::os::unix::fs::symlink(&root, &link).expect("link");
    let remote = |url: &Path| RemoteAddresses {
        fetch_url: "https://example.com/r.git".to_string(),
        push_urls: vec![url.to_string_lossy().into_owned()],
    };
    let roots = [root.as_path()];

    // Act, Assert
    assert!(remote(&root.join(".git/planted.git")).has_local_path_under(&roots));
    assert!(remote(&outside.join("../project/planted.git")).has_local_path_under(&roots));
    assert!(remote(&link.join("planted.git")).has_local_path_under(&roots));
    assert!(!remote(&outside.join("origin.git")).has_local_path_under(&roots));
    assert!(!remote(Path::new("planted.git")).has_local_path_under(&roots));
    assert!(
        remote(Path::new("project/planted.git")).has_local_path_under(&[Path::new("./project")])
    );
}
