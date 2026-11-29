//! Repository root discovery and branch detection unit tests.

use std::fs;
use std::path::{Path, PathBuf};

use crate::worktree::{detect_git_info_sync, find_git_repo_root_sync, get_git_branch};

#[test]
fn find_git_repo_root_sync_finds_repo_at_current_dir() {
    // Arrange
    let temp_dir = tempfile::tempdir().expect("should create temp dir");
    fs::create_dir(temp_dir.path().join(".git")).expect("should create .git");

    // Act
    let result = find_git_repo_root_sync(temp_dir.path());

    // Assert
    assert_eq!(result, Some(temp_dir.path().to_path_buf()));
}

#[test]
fn find_git_repo_root_sync_walks_up_to_parent() {
    // Arrange
    let temp_dir = tempfile::tempdir().expect("should create temp dir");
    fs::create_dir(temp_dir.path().join(".git")).expect("should create .git");
    let nested = temp_dir.path().join("src").join("lib");
    fs::create_dir_all(&nested).expect("should create nested dirs");

    // Act
    let result = find_git_repo_root_sync(&nested);

    // Assert
    assert_eq!(result, Some(temp_dir.path().to_path_buf()));
}

#[test]
fn find_git_repo_root_sync_returns_none_when_no_git_dir() {
    // Arrange
    // A custom temporary directory may itself be inside a checkout.
    let non_repository_path = Path::new(std::path::MAIN_SEPARATOR_STR);

    // Act
    let result = find_git_repo_root_sync(non_repository_path);

    // Assert — walks up to filesystem root and returns None
    assert!(result.is_none());
}

#[test]
fn find_git_repo_root_sync_stops_at_invalid_git_file() {
    for contents in [
        "not a gitdir file\n",
        "gitdir: missing\n",
        "gitdir: ordinary-file\n",
    ] {
        // Arrange
        let temp_dir = tempfile::tempdir().expect("should create temp dir");
        fs::create_dir(temp_dir.path().join(".git")).expect("should create parent repo");
        let boundary = temp_dir.path().join("fixture");
        let nested = boundary.join("project");
        fs::create_dir_all(&nested).expect("should create nested fixture");
        fs::write(boundary.join(".git"), contents).expect("should write invalid git file");
        fs::write(boundary.join("ordinary-file"), "not a directory")
            .expect("should create non-directory target");

        // Act
        let result = find_git_repo_root_sync(&nested);

        // Assert
        assert_eq!(result, None, "invalid git file: {contents}");
    }
}

#[test]
fn find_git_repo_root_sync_accepts_relative_and_absolute_git_files() {
    for absolute_target in [false, true] {
        // Arrange
        let temp_dir = tempfile::tempdir().expect("should create temp dir");
        let metadata = temp_dir.path().join("metadata");
        let nested = temp_dir.path().join("src");
        fs::create_dir(&metadata).expect("should create metadata directory");
        fs::create_dir(&nested).expect("should create nested directory");
        fs::write(metadata.join("HEAD"), "ref: refs/heads/main\n").expect("should write HEAD");
        let target = if absolute_target {
            metadata
        } else {
            PathBuf::from("metadata")
        };
        fs::write(
            temp_dir.path().join(".git"),
            format!("gitdir: {}\n", target.display()),
        )
        .expect("should write git file");

        // Act
        let result = find_git_repo_root_sync(&nested);

        // Assert
        assert_eq!(result.as_deref(), Some(temp_dir.path()));
    }
}

#[test]
fn get_git_branch_returns_branch_from_ref() {
    // Arrange
    let temp_dir = tempfile::tempdir().expect("should create temp dir");
    let git_dir = temp_dir.path().join(".git");
    fs::create_dir(&git_dir).expect("should create .git");
    fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").expect("should write HEAD");

    // Act
    let result = get_git_branch(temp_dir.path());

    // Assert
    assert_eq!(result, Some("main".to_string()));
}

#[test]
fn get_git_branch_returns_detached_head_for_commit_hash() {
    // Arrange
    let temp_dir = tempfile::tempdir().expect("should create temp dir");
    let git_dir = temp_dir.path().join(".git");
    fs::create_dir(&git_dir).expect("should create .git");
    fs::write(git_dir.join("HEAD"), "abc1234def5678\n").expect("should write HEAD");

    // Act
    let result = get_git_branch(temp_dir.path());

    // Assert
    assert_eq!(result, Some("HEAD@abc1234".to_string()));
}

#[test]
fn get_git_branch_returns_none_for_unrecognized_content() {
    // Arrange
    let temp_dir = tempfile::tempdir().expect("should create temp dir");
    let git_dir = temp_dir.path().join(".git");
    fs::create_dir(&git_dir).expect("should create .git");
    fs::write(git_dir.join("HEAD"), "unknown\n").expect("should write HEAD");

    // Act
    let result = get_git_branch(temp_dir.path());

    // Assert
    assert!(result.is_none());
}

#[test]
fn get_git_branch_returns_none_when_no_git_dir() {
    // Arrange
    let temp_dir = tempfile::tempdir().expect("should create temp dir");

    // Act
    let result = get_git_branch(temp_dir.path());

    // Assert
    assert!(result.is_none());
}

#[test]
fn detect_git_info_sync_returns_branch_for_repo() {
    // Arrange
    let temp_dir = tempfile::tempdir().expect("should create temp dir");
    let git_dir = temp_dir.path().join(".git");
    fs::create_dir(&git_dir).expect("should create .git");
    fs::write(git_dir.join("HEAD"), "ref: refs/heads/feature\n").expect("should write HEAD");

    // Act
    let result = detect_git_info_sync(temp_dir.path());

    // Assert
    assert_eq!(result, Some("feature".to_string()));
}

#[test]
fn detect_git_info_sync_returns_none_for_non_repo() {
    // Arrange
    // A custom temporary directory may itself be inside a checkout.
    let non_repository_path = Path::new(std::path::MAIN_SEPARATOR_STR);

    // Act
    let result = detect_git_info_sync(non_repository_path);

    // Assert
    assert!(result.is_none());
}

/// Runs `git` in `repo_path` and asserts it succeeds. A failure reports
/// only the exit status, so no path or name in the arguments or in Git's
/// output reaches the message.
fn git(repo_path: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(repo_path)
        .output()
        .expect("git should run");
    assert!(output.status.success(), "git exited with {}", output.status);

    String::from_utf8_lossy(&output.stdout).to_string()
}

/// A repository with one commit and the linked worktree `<base>/wt` on
/// branch `wt/task`, whose record is locked as `lock` and whose directory
/// is then deleted, as a crash in `git worktree add` leaves it.
fn interrupted_worktree(lock: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let temp_dir = tempfile::tempdir().expect("should create temp dir");
    let repo = temp_dir.path().join("repo");
    fs::create_dir(&repo).expect("should create repo");
    git(&repo, &["init", "-q", "-b", "main"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ],
    );
    let worktree = temp_dir.path().join("base").join("wt");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "wt/task",
            &worktree.to_string_lossy(),
            "main",
        ],
    );
    fs::write(repo.join(".git/worktrees/wt/locked"), lock).expect("should lock the record");
    fs::remove_dir_all(&worktree).expect("should delete the worktree");

    (temp_dir, repo, worktree)
}

#[tokio::test]
async fn a_lifted_lock_lets_prune_drop_the_record_and_any_lock_reads_as_locked() {
    // Arrange
    let (_interrupted_dir, repo, worktree) = interrupted_worktree("initializing");
    let (_held_dir, held_repo, held) = interrupted_worktree("kept on a USB drive");
    let (_unnamed_dir, unnamed_repo, unnamed) = interrupted_worktree("");

    // Act
    let locks = [
        crate::worktree::worktree_lock(repo.clone(), worktree.clone()).await,
        crate::worktree::worktree_lock(held_repo, held).await,
        crate::worktree::worktree_lock(unnamed_repo, unnamed).await,
        crate::worktree::worktree_lock(repo.clone(), worktree.with_file_name("none")).await,
    ]
    .map(|lock| lock.expect("listing"));
    crate::worktree::unlock_worktree(repo.clone(), worktree.clone())
        .await
        .expect("unlock");
    let after_unlock = crate::worktree::worktree_lock(repo.clone(), worktree.clone())
        .await
        .expect("listing");
    crate::worktree::prune_worktrees(repo.clone())
        .await
        .expect("prune");
    let no_repository =
        crate::worktree::worktree_lock(worktree.with_file_name("none"), worktree.clone()).await;
    let no_record = crate::worktree::unlock_worktree(repo.clone(), worktree).await;

    // Assert
    assert_eq!(
        locks,
        [
            crate::WorktreeLock::Locked("initializing".into()),
            crate::WorktreeLock::Locked("kept on a USB drive".into()),
            crate::WorktreeLock::Locked(String::new()),
            crate::WorktreeLock::Unlocked,
        ]
    );
    assert_eq!(after_unlock, crate::WorktreeLock::Unlocked);
    assert!(no_repository.is_err());
    assert!(no_record.is_err());
    assert!(!git(&repo, &["worktree", "list", "--porcelain"]).contains("wt/task"));
}

#[test]
fn only_the_parsed_worktree_listing_runs_untranslated() {
    // Arrange
    let repo = PathBuf::from("/repository");

    // Act
    let command = crate::worktree::worktree_list_command(repo);

    // Assert
    assert_eq!(
        command.environment,
        [("LC_ALL".to_string(), "C".to_string())]
    );
    assert_eq!(command.arguments, ["worktree", "list", "--porcelain"]);
}

#[tokio::test]
async fn worktree_creation_keeps_the_callers_locale_for_filters_it_runs() {
    // Arrange: a smudge filter records the locale `git worktree add` gives
    // it while checking out.
    let (temp_dir, repo, _worktree) = interrupted_worktree("");
    let probe = temp_dir.path().join("locale.txt");
    fs::write(repo.join(".gitattributes"), "probe.txt filter=probe\n").expect("attributes");
    fs::write(repo.join("probe.txt"), "probe\n").expect("probe file");
    git(
        &repo,
        &[
            "config",
            "filter.probe.smudge",
            &format!(
                "sh -c 'printf %s \"${{LC_ALL-unset}}\" > {}; cat'",
                probe.display()
            ),
        ],
    );
    git(&repo, &["add", ".gitattributes", "probe.txt"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-q",
            "-m",
            "probe",
        ],
    );

    // Act
    crate::worktree::create_worktree(
        repo.clone(),
        temp_dir.path().join("base").join("created"),
        "wt/created".into(),
        "main".into(),
    )
    .await
    .expect("created");

    // Assert
    let seen = fs::read_to_string(&probe).expect("filter ran");
    assert_eq!(
        seen,
        std::env::var("LC_ALL").unwrap_or_else(|_| "unset".to_string())
    );
}

#[tokio::test]
async fn a_moved_checkout_keeps_its_branch_from_deletion() {
    // Arrange: the user moved the worktree away from the path Agentty
    // created it at.
    let temp_dir = tempfile::tempdir().expect("should create temp dir");
    let (_other_dir, repo, _interrupted) = interrupted_worktree("");
    let created = temp_dir.path().join("created");
    crate::worktree::create_worktree(
        repo.clone(),
        created.clone(),
        "wt/moved".into(),
        "main".into(),
    )
    .await
    .expect("created");
    let moved = temp_dir.path().join("moved");
    git(
        &repo,
        &[
            "worktree",
            "move",
            &created.to_string_lossy(),
            &moved.to_string_lossy(),
        ],
    );
    let head = git(&repo, &["rev-parse", "wt/moved"]).trim().to_string();

    // Act
    let elsewhere = crate::worktree::branch_checked_out_elsewhere(
        repo.clone(),
        "wt/moved".into(),
        created.clone(),
    )
    .await
    .expect("listing");
    let at_its_own_path =
        crate::worktree::branch_checked_out_elsewhere(repo.clone(), "wt/moved".into(), moved)
            .await
            .expect("listing");
    let deletion = crate::sync::delete_branch_at(repo.clone(), "wt/moved".into(), head).await;
    let no_repository = crate::worktree::branch_checked_out_elsewhere(
        temp_dir.path().join("none"),
        "wt/moved".into(),
        created,
    )
    .await;

    // Assert
    assert!(elsewhere, "the moved checkout uses the branch");
    assert!(!at_its_own_path, "its own path is not elsewhere");
    assert!(deletion.is_err(), "a checked out branch stays");
    assert!(no_repository.is_err());
    git(&repo, &["rev-parse", "--verify", "wt/moved"]);
}

#[tokio::test]
async fn only_directories_tracked_ignore_rules_name_are_offered_and_cleaned() {
    // Arrange: the tracked `.gitignore` ignores `target/`, `.build/` and
    // `*.log`; the per-clone excludes and the repository's own
    // `core.excludesFile` ignore `.env/` and `.idea/`; an untracked
    // `.gitignore` ignores `scratch/`, and a tool's cache ignores itself.
    // A repository is nested deep inside `.build/`.
    let (temp_dir, repo, _interrupted) = interrupted_worktree("");
    fs::write(repo.join(".gitignore"), "target/\n.build/\n*.log\n").expect("ignore rules");
    git(&repo, &["add", ".gitignore"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-q",
            "-m",
            "ignore",
        ],
    );
    let global = temp_dir.path().join("global-ignore");
    fs::write(&global, ".idea/\n").expect("global rules");
    git(
        &repo,
        &["config", "core.excludesFile", &global.to_string_lossy()],
    );
    fs::write(repo.join(".git/info/exclude"), ".env/\n").expect("per-clone rules");
    for directory in [
        "target/debug",
        ".build/checkouts/dep",
        ".env",
        ".idea",
        "scratch",
        ".cache",
    ] {
        fs::create_dir_all(repo.join(directory)).expect("directory");
    }
    fs::write(repo.join("target/debug/app"), "binary").expect("build output");
    git(&repo.join(".build/checkouts/dep"), &["init", "-q"]);
    fs::write(repo.join(".build/checkouts/dep/lib.rs"), "dep").expect("nested");
    fs::write(repo.join(".env/secret"), "secret").expect("per-clone ignored");
    fs::write(repo.join(".idea/workspace.xml"), "editor").expect("globally ignored");
    fs::write(repo.join("scratch/.gitignore"), "*\n").expect("untracked rules");
    fs::write(repo.join(".cache/.gitignore"), "*\n").expect("self-ignoring cache");
    fs::write(repo.join("run.log"), "log").expect("ignored file");

    // Act
    let mut offered = crate::worktree::tracked_rule_ignored_directories(repo.clone())
        .await
        .expect("listing");
    offered.sort();
    let clean = crate::worktree::clean_ignored(repo.clone(), offered.clone()).await;
    let again = crate::worktree::tracked_rule_ignored_directories(repo.clone())
        .await
        .expect("listing");
    let nothing = crate::worktree::clean_ignored(repo.clone(), Vec::new()).await;
    let missing = crate::worktree::clean_ignored(repo.join("missing"), offered.clone()).await;

    // Assert
    assert_eq!(offered, [".build/", "target/"]);
    assert_eq!(clean.removed, ["target/"], "a nested repository is skipped");
    assert!(clean.is_complete);
    assert!(!repo.join("target").exists());
    assert!(repo.join(".build/checkouts/dep/lib.rs").exists());
    for kept in [
        ".env/secret",
        ".idea/workspace.xml",
        "scratch/.gitignore",
        ".cache/.gitignore",
        "run.log",
        ".gitignore",
    ] {
        assert!(
            repo.join(kept).exists(),
            "only tracked rules' directories go"
        );
    }
    assert_eq!(again, [".build/"]);
    assert_eq!(
        nothing,
        crate::IgnoredClean {
            is_complete: true,
            removed: Vec::new()
        }
    );
    assert!(!missing.is_complete && missing.removed.is_empty());
}

#[tokio::test]
async fn a_worktree_ignoring_only_through_personal_rules_offers_nothing() {
    // Arrange: no tracked `.gitignore`, only per-clone excludes.
    let (_temp_dir, repo, _interrupted) = interrupted_worktree("");
    fs::write(repo.join(".git/info/exclude"), "local/\n").expect("per-clone rules");
    fs::create_dir(repo.join("local")).expect("directory");
    fs::write(repo.join("local/data.db"), "data").expect("local data");

    // Act
    let offered = crate::worktree::tracked_rule_ignored_directories(repo.clone())
        .await
        .expect("listing");
    let unreadable = crate::worktree::tracked_rule_ignored_directories(repo.join("missing")).await;

    // Assert
    assert_eq!(offered, Vec::<String>::new());
    assert!(unreadable.is_err());
    assert!(repo.join("local/data.db").exists());
}

#[tokio::test]
async fn ignore_decisions_git_cannot_give_fail_the_listing_and_a_timeout_stops_the_clean() {
    // Arrange: a tracked rule exists and one candidate is listed, but
    // `check-ignore` fails; a clean runs out of time.
    let mut listing = crate::repo::MockAsyncGitCommandRunner::new();
    listing.expect_run().returning(|command| {
        let output = |exit_code, stdout: &str| crate::repo::AsyncGitCommandOutput {
            exit_code: Some(exit_code),
            stderr: Vec::new(),
            stdout: stdout.as_bytes().to_vec(),
        };
        let result = match command
            .arguments
            .iter()
            .find(|argument| !argument.starts_with('-'))
            .map(String::as_str)
        {
            Some("ls-files")
                if command
                    .arguments
                    .iter()
                    .any(|argument| argument == "--others") =>
            {
                output(0, "target/\0")
            }
            Some("ls-files") => output(0, ".gitignore\0"),
            _ => output(128, ""),
        };
        Box::pin(async move { Ok(result) })
    });
    let mut timing_out = crate::repo::MockAsyncGitCommandRunner::new();
    timing_out.expect_run().returning(|_| {
        Box::pin(async {
            Err(crate::GitError::CommandTimedOut {
                command: "git clean".into(),
                timeout: std::time::Duration::from_secs(1),
            })
        })
    });

    // Act
    let failed =
        crate::worktree::tracked_rule_ignored_directories_with(PathBuf::from("worktree"), &listing)
            .await;
    let clean = crate::worktree::clean_ignored_with(
        PathBuf::from("worktree"),
        vec!["target/".into()],
        &timing_out,
    )
    .await;

    // Assert
    assert!(failed.is_err());
    assert!(!clean.is_complete && clean.removed.is_empty());
}

#[tokio::test]
async fn literal_globbed_negated_quoted_and_linked_directories_are_handled_exactly() {
    // Arrange: the tracked rules ignore `build*/` but not `build-keep/`, and
    // `dé/` and `out/`; `out` is a link to a directory.
    let (_temp_dir, repo, _interrupted) = interrupted_worktree("");
    fs::write(
        repo.join(".gitignore"),
        "build*/\n!build-keep/\ndé/\nout/\n",
    )
    .expect("ignore rules");
    git(&repo, &["add", ".gitignore"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-q",
            "-m",
            "ignore",
        ],
    );
    for directory in ["build*", "build-other", "build-keep", "dé", "real"] {
        fs::create_dir(repo.join(directory)).expect("directory");
        fs::write(repo.join(directory).join("file"), directory).expect("file");
    }
    std::os::unix::fs::symlink(repo.join("real"), repo.join("out")).expect("link");

    // Act
    let mut offered = crate::worktree::tracked_rule_ignored_directories(repo.clone())
        .await
        .expect("listing");
    offered.sort();
    let clean = crate::worktree::clean_ignored(repo.clone(), vec!["build*/".into()]).await;

    // Assert: a quoted path is left out, a negated rule offers nothing, and
    // a link is no directory.
    assert_eq!(offered, ["build*/", "build-other/"]);
    assert_eq!(clean.removed, ["build*/"]);
    assert!(!repo.join("build*").exists());
    assert!(
        repo.join("build-other/file").exists(),
        "the glob matched nothing more"
    );
    assert!(repo.join("build-keep/file").exists());
    assert!(repo.join("dé/file").exists());
    assert!(repo.join("real/file").exists());
}
