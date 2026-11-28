//! Pre-commit hook readiness, execution, and commit-validation unit tests.

use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use tempfile::tempdir;

use super::support::{
    git_command_output, git_command_stdout, run_git_command, setup_test_git_repo,
    write_executable_hook, write_executable_pre_commit_hook,
};
use crate::error::GitError;
use crate::hook_support::HostHooks;
use crate::sync::{commit_all, ensure_pre_commit_hook_ready, run_pre_commit_hook};

#[test]
fn ensure_pre_commit_hook_ready_allows_repositories_without_configuration() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    setup_test_git_repo(temp_dir.path());

    // Act
    let result = ensure_pre_commit_hook_ready(temp_dir.path());

    // Assert
    assert!(result.is_ok());
}

#[test]
fn ensure_pre_commit_hook_ready_rejects_missing_hook() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    setup_test_git_repo(temp_dir.path());
    fs::write(
        temp_dir.path().join(".pre-commit-config.yaml"),
        "repos: []\n",
    )
    .expect("failed to write pre-commit configuration");

    // Act
    let result = ensure_pre_commit_hook_ready(temp_dir.path());

    // Assert
    assert!(matches!(
        result,
        Err(GitError::PreCommitHookMissing { ref config_file })
            if config_file == ".pre-commit-config.yaml"
    ));
}

#[cfg(unix)]
#[test]
fn ensure_pre_commit_hook_ready_accepts_default_executable_hook() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    setup_test_git_repo(temp_dir.path());
    fs::write(
        temp_dir.path().join(".pre-commit-config.yaml"),
        "repos: []\n",
    )
    .expect("failed to write pre-commit configuration");
    let hook_path = temp_dir.path().join(git_command_stdout(
        temp_dir.path(),
        &["rev-parse", "--git-path", "hooks/pre-commit"],
    ));
    write_executable_pre_commit_hook(&hook_path);

    // Act
    let result = ensure_pre_commit_hook_ready(temp_dir.path());

    // Assert
    assert!(result.is_ok());
}

#[cfg(unix)]
#[test]
fn ensure_pre_commit_hook_ready_accepts_custom_executable_hook() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    setup_test_git_repo(temp_dir.path());
    fs::write(
        temp_dir.path().join(".pre-commit-config.yaml"),
        "repos: []\n",
    )
    .expect("failed to write pre-commit configuration");
    let absolute_hooks_path = temp_dir.path().join(".absolute-hooks");
    let absolute_hooks_path_text = absolute_hooks_path.to_string_lossy().into_owned();

    for (configured_hooks_path, hooks_path) in [
        (".custom-hooks", temp_dir.path().join(".custom-hooks")),
        (absolute_hooks_path_text.as_str(), absolute_hooks_path),
    ] {
        run_git_command(
            temp_dir.path(),
            &["config", "core.hooksPath", configured_hooks_path],
        );
        write_executable_pre_commit_hook(&hooks_path.join("pre-commit"));

        // Act
        let result = ensure_pre_commit_hook_ready(temp_dir.path());

        // Assert
        assert!(result.is_ok(), "{configured_hooks_path}: {result:?}");
    }
}

#[test]
fn ensure_pre_commit_hook_ready_reports_unreadable_hooks_path_config() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    setup_test_git_repo(temp_dir.path());
    fs::write(
        temp_dir.path().join(".pre-commit-config.yaml"),
        "repos: []\n",
    )
    .expect("failed to write pre-commit configuration");
    fs::write(temp_dir.path().join(".git").join("config"), "[core\n")
        .expect("failed to corrupt repository configuration");

    // Act
    let result = ensure_pre_commit_hook_ready(temp_dir.path());

    // Assert
    assert!(matches!(
        result,
        Err(GitError::CommandFailed { ref command, ref stderr })
            if command == "git config --path --get core.hooksPath"
                && stderr.contains("bad config")
    ));
}

#[cfg(unix)]
#[test]
fn ensure_pre_commit_hook_ready_rejects_hook_inaccessible_to_owner() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    setup_test_git_repo(temp_dir.path());
    fs::write(
        temp_dir.path().join(".pre-commit-config.yaml"),
        "repos: []\n",
    )
    .expect("failed to write pre-commit configuration");
    let hook_path = temp_dir.path().join(git_command_stdout(
        temp_dir.path(),
        &["rev-parse", "--git-path", "hooks/pre-commit"],
    ));
    fs::write(&hook_path, "#!/bin/sh\nexit 0\n").expect("failed to write pre-commit hook");
    fs::set_permissions(&hook_path, fs::Permissions::from_mode(0o010))
        .expect("failed to set mismatched execute permissions");

    // Act
    let result = ensure_pre_commit_hook_ready(temp_dir.path());

    // Assert
    assert!(matches!(result, Err(GitError::PreCommitHookMissing { .. })));
}

#[tokio::test]
async fn run_pre_commit_hook_accepts_missing_hook() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    setup_test_git_repo(temp_dir.path());

    // Act
    let result = run_pre_commit_hook(temp_dir.path().to_path_buf(), HostHooks::shared()).await;

    // Assert
    assert!(result.is_ok(), "{result:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn run_pre_commit_hook_uses_effective_custom_hook() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    setup_test_git_repo(temp_dir.path());
    run_git_command(
        temp_dir.path(),
        &["config", "core.hooksPath", ".custom-hooks"],
    );
    write_executable_hook(
        &temp_dir.path().join(".custom-hooks").join("pre-commit"),
        "#!/bin/sh\nprintf 'ran\\n' > pre-commit-ran\n",
    );

    // Act
    let result = run_pre_commit_hook(temp_dir.path().to_path_buf(), HostHooks::shared()).await;

    // Assert
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        fs::read_to_string(temp_dir.path().join("pre-commit-ran"))
            .expect("pre-commit marker should exist"),
        "ran\n"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn run_pre_commit_hook_returns_hook_failure_output() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    setup_test_git_repo(temp_dir.path());
    let hook_path = temp_dir.path().join(git_command_stdout(
        temp_dir.path(),
        &["rev-parse", "--git-path", "hooks/pre-commit"],
    ));
    write_executable_hook(
        &hook_path,
        "#!/bin/sh\nprintf 'resolved conflict rejected\\n' >&2\nexit 1\n",
    );

    // Act
    let result = run_pre_commit_hook(temp_dir.path().to_path_buf(), HostHooks::shared()).await;

    // Assert
    assert!(matches!(
        result,
        Err(GitError::CommandFailed {
            ref command,
            ref stderr,
        }) if command == "git hook run pre-commit"
            && stderr.contains("resolved conflict rejected")
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn run_pre_commit_hook_stages_into_a_throwaway_index_and_object_directory() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    // Git splits `GIT_ALTERNATE_OBJECT_DIRECTORIES` at colons; the hook's
    // reads of existing objects must not depend on it.
    let repo_path = temp_dir.path().join("repo:with-colon");
    fs::create_dir(&repo_path).expect("failed to create repository directory");
    setup_test_git_repo(&repo_path);
    fs::write(repo_path.join("README.md"), "staged\n").expect("failed to write change");
    run_git_command(&repo_path, &["add", "README.md"]);
    let hook_path = repo_path.join(git_command_stdout(
        &repo_path,
        &["rev-parse", "--git-path", "hooks/pre-commit"],
    ));
    // Stages a file of its own and writes a tree, recording both outside
    // the repository.
    write_executable_hook(
        &hook_path,
        "#!/bin/sh\nset -e\nprintf 'hook\\n' > hook-file.txt\ngit add hook-file.txt\ngit diff \
         --cached --name-only > ../hook-staged\ngit write-tree > ../hook-tree\n",
    );
    let index_path = repo_path.join(".git/index");
    let index_before = fs::read(&index_path).expect("failed to read index");

    // Act
    let result = run_pre_commit_hook(repo_path.clone(), HostHooks::shared()).await;

    // Assert
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        fs::read_to_string(temp_dir.path().join("hook-staged")).expect("hook-staged"),
        "README.md\nhook-file.txt\n"
    );
    assert_eq!(
        fs::read(&index_path).expect("failed to read index"),
        index_before
    );
    let tree = fs::read_to_string(temp_dir.path().join("hook-tree")).expect("hook-tree");
    let tree_lookup = git_command_output(&repo_path, &["cat-file", "-e", tree.trim()]);
    assert!(
        !tree_lookup.status.success(),
        "the hook's tree reached the repository"
    );
}

#[tokio::test]
async fn commit_all_allows_configured_validation_without_hook() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    setup_test_git_repo(temp_dir.path());
    fs::write(
        temp_dir.path().join(".pre-commit-config.yaml"),
        "repos: []\n",
    )
    .expect("failed to write pre-commit configuration");
    fs::write(temp_dir.path().join("README.md"), "changed\n")
        .expect("failed to write worktree change");

    // Act
    let result = commit_all(
        temp_dir.path().to_path_buf(),
        "Change README".to_string(),
        HostHooks::shared(),
    )
    .await;

    // Assert
    assert!(result.is_ok());
    assert_eq!(
        git_command_stdout(temp_dir.path(), &["log", "-1", "--pretty=%s"]),
        "Change README"
    );
}
