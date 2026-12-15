//! Repository helper tests covering non-interactive git commands, timeouts,
//! URL normalization, and repository root and layout resolution.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};

use opentelemetry::Value;
use opentelemetry_sdk::trace::SpanData;
use tempfile::tempdir;

use crate::error::GitError;
use crate::host_config::{LISTINGS, ListingKey, MAX_UNREAD_INCLUDES};
use crate::repo::{
    AsyncGitCommand, AsyncGitCommandRunner, GIT_COMMAND_TIMEOUT, NETWORK_GIT_COMMAND_TIMEOUT,
    ProcessAsyncGitCommandRunner, apply_non_interactive_environment,
    apply_non_interactive_environment_async, batch_mode_ssh_command, command_output_detail,
    configured_hook_event_keys_async, configured_hook_event_keys_sync, disables_hooks,
    format_git_invocation, host_configuration, main_checkout_working_tree,
    main_checkout_working_tree_sync, main_repo_root, normalize_repo_url, parse_git_directory_paths,
    parse_repo_root, pin_transport_programs, repo_root_from_git_dir_async, resolve_git_dir,
    run_git_command_output_with_env_sync, run_git_command_sync, run_git_command_with_timeout,
    unread_files, unread_listing,
};
use crate::telemetry_support::{SpanCapture, attribute, attribute_keys};

#[test]
fn test_apply_non_interactive_environment_sets_git_prompt_controls() {
    // Arrange
    let mut command = Command::new("git");

    // Act
    apply_non_interactive_environment(&mut command, &["status"], &[]);

    // Assert
    let env_pairs: Vec<(String, String)> = command
        .get_envs()
        .filter_map(|(key, value)| {
            value.map(|resolved_value| {
                (
                    key.to_string_lossy().to_string(),
                    resolved_value.to_string_lossy().to_string(),
                )
            })
        })
        .collect();
    assert!(
        env_pairs
            .iter()
            .any(|(key, value)| key == "GIT_TERMINAL_PROMPT" && value == "0")
    );
    assert!(
        env_pairs
            .iter()
            .any(|(key, value)| key == "GCM_INTERACTIVE" && value == "never")
    );
    assert!(
        env_pairs
            .iter()
            .any(|(key, value)| key == "GIT_SSH_COMMAND" && value.contains("BatchMode=yes"))
    );
    assert!(
        env_pairs
            .iter()
            .any(|(key, value)| key == "GIT_NO_LAZY_FETCH" && value == "1")
    );
}

#[test]
fn host_configuration_appends_isolation_fsmonitor_and_hook_overrides_after_configured_pairs() {
    // Arrange
    let hook_event_keys = [
        OsString::from("hook.lint.event"),
        OsString::from("hook.My Hook.v2.event"),
    ];

    // Act
    let with_hooks_disabled = host_configuration(Some("2".to_string()), true, &hook_event_keys);
    let configuration_reader =
        host_configuration(Some("invalid".to_string()), false, &hook_event_keys);
    let alone = host_configuration(None, false, &[]);

    // Assert
    let pairs = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), OsString::from(value)))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        with_hooks_disabled,
        pairs(&[
            ("GIT_CONFIG_KEY_2", "submodule.recurse"),
            ("GIT_CONFIG_VALUE_2", "false"),
            ("GIT_CONFIG_KEY_3", "commit.status"),
            ("GIT_CONFIG_VALUE_3", "false"),
            ("GIT_CONFIG_KEY_4", "maintenance.worktree-prune.auto"),
            ("GIT_CONFIG_VALUE_4", "0"),
            ("GIT_CONFIG_KEY_5", "i18n.commitEncoding"),
            ("GIT_CONFIG_VALUE_5", "UTF-8"),
            ("GIT_CONFIG_KEY_6", "log.showSignature"),
            ("GIT_CONFIG_VALUE_6", "false"),
            ("GIT_CONFIG_KEY_7", "fetch.all"),
            ("GIT_CONFIG_VALUE_7", "false"),
            ("GIT_CONFIG_KEY_8", "core.fsmonitor"),
            ("GIT_CONFIG_VALUE_8", "false"),
            ("GIT_CONFIG_KEY_9", "core.hooksPath"),
            ("GIT_CONFIG_VALUE_9", "/dev/null"),
            ("GIT_CONFIG_KEY_10", "hook.lint.event"),
            ("GIT_CONFIG_VALUE_10", ""),
            ("GIT_CONFIG_KEY_11", "hook.My Hook.v2.event"),
            ("GIT_CONFIG_VALUE_11", ""),
            ("GIT_CONFIG_COUNT", "12"),
        ])
    );
    let without_hooks_override = pairs(&[
        ("GIT_CONFIG_KEY_0", "submodule.recurse"),
        ("GIT_CONFIG_VALUE_0", "false"),
        ("GIT_CONFIG_KEY_1", "commit.status"),
        ("GIT_CONFIG_VALUE_1", "false"),
        ("GIT_CONFIG_KEY_2", "maintenance.worktree-prune.auto"),
        ("GIT_CONFIG_VALUE_2", "0"),
        ("GIT_CONFIG_KEY_3", "i18n.commitEncoding"),
        ("GIT_CONFIG_VALUE_3", "UTF-8"),
        ("GIT_CONFIG_KEY_4", "log.showSignature"),
        ("GIT_CONFIG_VALUE_4", "false"),
        ("GIT_CONFIG_KEY_5", "fetch.all"),
        ("GIT_CONFIG_VALUE_5", "false"),
        ("GIT_CONFIG_KEY_6", "core.fsmonitor"),
        ("GIT_CONFIG_VALUE_6", "false"),
        ("GIT_CONFIG_COUNT", "7"),
    ]);
    assert_eq!(configuration_reader, without_hooks_override);
    assert_eq!(alone, without_hooks_override);
}

#[test]
fn global_options_with_a_separate_value_are_not_the_subcommand() {
    // Act
    let pinned = pin_transport_programs(&[
        "-C",
        "push",
        "--git-dir",
        "status",
        "--work-tree",
        "log",
        "--namespace",
        "diff",
        "fetch",
        "origin",
    ]);
    let unpinned = pin_transport_programs(&["-C", "fetch", "status"]);

    // Assert
    assert_eq!(
        pinned[8..],
        ["fetch", "--upload-pack=git-upload-pack", "origin"]
    );
    assert_eq!(unpinned, ["-C", "fetch", "status"]);
}

#[test]
fn host_commands_drop_the_command_line_configuration_they_inherit() {
    // Arrange
    let mut command = Command::new("git");
    let mut asynchronous = tokio::process::Command::new("git");

    // Act
    apply_non_interactive_environment(&mut command, &["status"], &[]);
    apply_non_interactive_environment_async(&mut asynchronous, &["status".to_string()], &[]);

    // Assert
    let removed = |command: &Command| {
        command
            .get_envs()
            .any(|(key, value)| key == "GIT_CONFIG_PARAMETERS" && value.is_none())
    };
    assert!(removed(&command));
    assert!(removed(asynchronous.as_std()));
}

#[test]
fn remote_transfers_name_gits_own_programs_for_the_remote_side() {
    // Act
    let fetch = pin_transport_programs(&["-c", "fetch.prune=false", "fetch", "--", "origin"]);
    let ls_remote = pin_transport_programs(&["ls-remote", "--heads", "origin"]);
    let pull = pin_transport_programs(&["pull", "--rebase", "origin", "main"]);
    let push = pin_transport_programs(&["-c", "push.pushOption=", "push", "--porcelain"]);
    let status = pin_transport_programs(&["--literal-pathspecs", "status", "push"]);
    let none = pin_transport_programs::<&str>(&[]);

    // Assert
    assert_eq!(
        fetch,
        [
            "-c",
            "fetch.prune=false",
            "fetch",
            "--upload-pack=git-upload-pack",
            "--",
            "origin"
        ]
    );
    assert_eq!(
        ls_remote,
        [
            "ls-remote",
            "--upload-pack=git-upload-pack",
            "--heads",
            "origin"
        ]
    );
    assert_eq!(
        pull,
        [
            "pull",
            "--upload-pack=git-upload-pack",
            "--rebase",
            "origin",
            "main"
        ]
    );
    assert_eq!(
        push,
        [
            "-c",
            "push.pushOption=",
            "push",
            "--receive-pack=git-receive-pack",
            "--porcelain"
        ]
    );
    assert_eq!(status, ["--literal-pathspecs", "status", "push"]);
    assert_eq!(none, Vec::<String>::new());
}

#[test]
fn a_configuration_git_cannot_list_fails_the_command_before_it_runs() {
    // Arrange
    let directory = tempdir().expect("repository");
    let git = |arguments: &[&str]| {
        Command::new("git")
            .args(arguments)
            .current_dir(directory.path())
            .status()
            .expect("git")
            .success()
    };
    assert!(git(&["init", "-q"]));
    fs::write(directory.path().join(".git/config"), "[core\n").expect("broken configuration");

    // Act
    let sync = run_git_command_sync(directory.path(), &["status"], "status");
    let read = run_git_command_sync(directory.path(), &["config", "--list"], "config");

    // Assert
    assert!(
        matches!(
            &sync,
            Err(GitError::CommandFailed { command, stderr })
                if command == "git status"
                    && stderr.starts_with("Git could not list its configuration: ")
        ),
        "{sync:?}"
    );
    assert!(read.is_err(), "{read:?}");
}

#[tokio::test]
async fn a_configuration_git_cannot_list_fails_the_async_command_before_it_runs() {
    // Arrange
    let directory = tempdir().expect("repository");
    let status = Command::new("git")
        .args(["init", "-q"])
        .current_dir(directory.path())
        .status()
        .expect("git init");
    assert!(status.success());
    fs::write(directory.path().join(".git/config"), "[core\n").expect("broken configuration");
    let command = AsyncGitCommand::new(directory.path().to_path_buf(), vec!["status".to_string()]);

    // Act
    let result = run_git_command_with_timeout(command, GIT_COMMAND_TIMEOUT).await;

    // Assert
    assert!(
        matches!(
            &result,
            Err(GitError::CommandFailed { command, stderr })
                if command == "git status"
                    && stderr.starts_with("Git could not list its configuration: ")
        ),
        "{result:?}"
    );
}

#[tokio::test]
async fn the_next_command_reuses_a_listing_whose_files_are_unchanged() {
    // Arrange: outside any repository, with no system configuration and a
    // global file that does not exist, the listing depends on no file that
    // just changed. The remembered listing names a hook no file defines, so
    // only a reused listing returns it.
    let directory = tempdir().expect("directory");
    let global = directory.path().join("absent-global");
    let overrides = vec![
        (OsString::from("GIT_CONFIG_GLOBAL"), global.into_os_string()),
        (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
    ];
    let key = ListingKey::new(directory.path(), overrides.clone());
    let remembered = LISTINGS.remember(
        key,
        SystemTime::now() + Duration::from_secs(60),
        &[b"command line:\0hook.remembered.event\npre-commit\0".to_vec()],
    );

    // Act
    let reused = configured_hook_event_keys_sync(directory.path(), &overrides);
    let reused_async = configured_hook_event_keys_async(directory.path(), &overrides).await;

    // Assert
    assert_eq!(remembered, [OsString::from("hook.remembered.event")]);
    assert_eq!(reused, Ok(remembered.clone()));
    assert_eq!(reused_async, Ok(remembered));
}

/// Writes a global configuration file in `directory` whose conditional
/// includes, none of which holds, name `valid` files that define a hook and
/// `broken` files Git cannot parse, and returns the environment that makes
/// it the only configuration Git reads.
fn unread_includes(directory: &Path, valid: usize, broken: usize) -> [(String, String); 2] {
    let mut includes = Vec::new();
    for index in 0..valid + broken {
        let name = format!("include-{index}.cfg");
        let content = if index < valid {
            format!("[hook \"h{index}\"]\n\tevent = post-commit\n\tcommand = true\n")
        } else {
            "[hook\n".to_string()
        };
        fs::write(directory.join(&name), content).expect("included file");
        includes.push(format!(
            "[includeIf \"gitdir:/nowhere-{index}/\"]\n\tpath = {name}\n"
        ));
    }
    let global = includes.concat();
    let global_path = directory.join("global");
    fs::write(&global_path, global).expect("global configuration");

    [
        (
            "GIT_CONFIG_GLOBAL".to_string(),
            global_path.to_string_lossy().into_owned(),
        ),
        ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
    ]
}

#[tokio::test]
async fn files_conditional_includes_name_are_listed_even_when_git_skips_them() {
    // Arrange: `GIT_CONFIG` would make the listing read only that file.
    let directory = tempdir().expect("directory");
    let mut overrides = unread_includes(directory.path(), 1, 1)
        .into_iter()
        .map(|(name, value)| (OsString::from(name), OsString::from(value)))
        .collect::<Vec<_>>();
    overrides.push(("GIT_CONFIG".into(), "/dev/null".into()));

    // Act
    let sync = configured_hook_event_keys_sync(directory.path(), &overrides);
    let asynchronous = configured_hook_event_keys_async(directory.path(), &overrides).await;
    let command = run_git_command_output_with_env_sync(directory.path(), &["version"], &overrides);

    // Assert
    assert_eq!(sync, Ok(vec![OsString::from("hook.h0.event")]));
    assert_eq!(asynchronous, Ok(vec![OsString::from("hook.h0.event")]));
    assert!(command.expect("command").status.success());
}

/// Writes a global configuration in `directory` whose conditional
/// includes, neither of which holds, name `a.cfg` and `b.cfg`, where
/// `a.cfg` includes `b.cfg` and `b.cfg` defines a hook, and returns the
/// overrides that make it the only configuration Git reads.
fn included_by_a_file_of_its_round(directory: &Path) -> Vec<(OsString, OsString)> {
    fs::write(directory.join("a.cfg"), "[include]\n\tpath = b.cfg\n").expect("a.cfg");
    fs::write(
        directory.join("b.cfg"),
        "[hook \"b\"]\n\tevent = post-commit\n\tcommand = true\n",
    )
    .expect("b.cfg");
    let global = directory.join("global");
    fs::write(
        &global,
        "[includeIf \"gitdir:/nowhere-a/\"]\n\tpath = a.cfg\n[includeIf \
         \"gitdir:/nowhere-b/\"]\n\tpath = b.cfg\n",
    )
    .expect("global configuration");

    vec![
        ("GIT_CONFIG_GLOBAL".into(), global.into_os_string()),
        ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
    ]
}

#[tokio::test]
async fn a_file_another_unread_file_includes_is_read_with_it() {
    // Arrange: separate directories, so neither call reuses the other's
    // listing.
    let sync_directory = tempdir().expect("sync directory");
    let async_directory = tempdir().expect("async directory");
    let sync_overrides = included_by_a_file_of_its_round(sync_directory.path());
    let async_overrides = included_by_a_file_of_its_round(async_directory.path());

    // Act
    let sync = configured_hook_event_keys_sync(sync_directory.path(), &sync_overrides);
    let asynchronous =
        configured_hook_event_keys_async(async_directory.path(), &async_overrides).await;

    // Assert
    let expected = vec![OsString::from("hook.b.event")];
    assert_eq!(sync, Ok(expected.clone()));
    assert_eq!(asynchronous, Ok(expected));
}

#[cfg(unix)]
#[test]
fn a_file_git_did_not_read_is_skipped_only_when_git_refuses_it() {
    // Arrange
    let exited = |code: i32| Output {
        status: std::os::unix::process::ExitStatusExt::from_raw(code << 8),
        stderr: Vec::new(),
        stdout: b"listing".to_vec(),
    };
    let killed = Output {
        status: std::os::unix::process::ExitStatusExt::from_raw(9),
        stderr: Vec::new(),
        stdout: Vec::new(),
    };

    // Act
    let listed = unread_listing(Ok(exited(0)));
    let refused = unread_listing(Ok(exited(128)));
    let stopped = unread_listing(Ok(killed));
    let unstarted = unread_listing(Err(std::io::Error::other("no process")));

    // Assert
    assert_eq!(listed, Ok(Some(b"listing".to_vec())));
    assert_eq!(refused, Ok(None));
    assert!(stopped.is_err(), "{stopped:?}");
    assert_eq!(unstarted, Err("no process".to_string()));
}

#[test]
fn the_limit_counts_listed_files_and_the_unread_files_of_a_round() {
    // Arrange
    let directory = tempdir().expect("directory");
    let global = directory.path().join("global");
    let listing = |count: usize| {
        let mut bytes = Vec::new();
        for index in 0..count {
            let name = directory.path().join(format!("include-{index}.cfg"));
            fs::write(&name, "").expect("included file");
            let entry = format!(
                "file:{}\0includeif.gitdir:/nowhere-{index}/.path\n{}\0",
                global.display(),
                name.display()
            );
            bytes.extend_from_slice(entry.as_bytes());
        }

        bytes
    };
    let key = ListingKey::new(directory.path(), Vec::new());
    let at_limit = listing(MAX_UNREAD_INCLUDES);
    let over_limit = listing(MAX_UNREAD_INCLUDES + 1);
    let one_listed = BTreeSet::from([directory.path().join("include-0.cfg")]);

    // Act
    let within = unread_files(std::slice::from_ref(&at_limit), &key, &BTreeSet::new());
    let past = unread_files(std::slice::from_ref(&over_limit), &key, &BTreeSet::new());
    let listed_counts = unread_files(&[at_limit], &key, &one_listed);
    let listed_past = unread_files(&[over_limit], &key, &one_listed);

    // Assert
    assert_eq!(within.expect("within the limit").len(), MAX_UNREAD_INCLUDES);
    assert!(
        past.expect_err("past the limit")
            .contains(&format!("includes more than {MAX_UNREAD_INCLUDES} files"))
    );
    assert_eq!(
        listed_counts.expect("one listed, the rest within").len(),
        MAX_UNREAD_INCLUDES - 1
    );
    assert!(listed_past.is_err(), "{listed_past:?}");
}

#[tokio::test]
async fn many_files_git_skips_within_the_limit_let_the_command_run() {
    // Arrange
    let directory = tempdir().expect("directory");
    let environment = unread_includes(directory.path(), 17, 0);

    // Act
    let sync = run_git_command_output_with_env_sync(directory.path(), &["version"], &environment);
    let asynchronous = run_git_command_with_timeout(
        AsyncGitCommand::new(directory.path().to_path_buf(), vec!["version".to_string()])
            .with_environment(environment.to_vec()),
        GIT_COMMAND_TIMEOUT,
    )
    .await;

    // Assert
    assert!(sync.expect("sync command").status.success());
    assert!(asynchronous.expect("async command").success());
}

#[tokio::test]
async fn too_many_files_git_skips_fail_the_command_before_it_runs() {
    // Arrange
    let directory = tempdir().expect("directory");
    let environment = unread_includes(directory.path(), MAX_UNREAD_INCLUDES + 1, 0);

    // Act
    let sync = run_git_command_output_with_env_sync(directory.path(), &["version"], &environment);
    let asynchronous = run_git_command_with_timeout(
        AsyncGitCommand::new(directory.path().to_path_buf(), vec!["version".to_string()])
            .with_environment(environment.to_vec()),
        GIT_COMMAND_TIMEOUT,
    )
    .await;

    // Assert
    let too_many = |stderr: &str| {
        stderr.contains(&format!("includes more than {MAX_UNREAD_INCLUDES} files"))
            && stderr.contains("remove conditional includes")
    };
    assert!(
        matches!(&sync, Err(GitError::CommandFailed { stderr, .. }) if too_many(stderr)),
        "{sync:?}"
    );
    assert!(
        matches!(&asynchronous, Err(GitError::CommandFailed { stderr, .. }) if too_many(stderr)),
        "{asynchronous:?}"
    );
}

#[test]
fn a_directory_git_cannot_start_in_fails_the_listing() {
    // Arrange
    let directory = tempdir().expect("directory");
    let missing = directory.path().join("missing");

    // Act
    let sync = run_git_command_sync(&missing, &["status"], "status");
    let reader = run_git_command_sync(&missing, &["rev-parse", "HEAD"], "rev-parse");

    // Assert
    assert!(
        matches!(&sync, Err(GitError::CommandFailed { command, .. }) if command == "git status"),
        "{sync:?}"
    );
    assert!(
        matches!(
            &reader,
            Err(GitError::CommandFailed { command, .. }) if command == "git rev-parse HEAD"
        ),
        "{reader:?}"
    );
}

#[tokio::test]
async fn a_directory_git_cannot_start_in_fails_the_async_listing() {
    // Arrange
    let directory = tempdir().expect("directory");
    let command =
        AsyncGitCommand::new(directory.path().join("missing"), vec!["status".to_string()]);

    // Act
    let result = run_git_command_with_timeout(command, GIT_COMMAND_TIMEOUT).await;

    // Assert
    assert!(
        matches!(result, Err(GitError::CommandFailed { .. })),
        "{result:?}"
    );
}

#[test]
fn disables_hooks_for_every_subcommand_except_configuration_reads() {
    // Act / Assert
    assert!(!disables_hooks(["config", "-l"]));
    assert!(!disables_hooks(["-c", "a=b", "rev-parse", "HEAD"]));
    assert!(disables_hooks(["status"]));
    assert!(disables_hooks(["push", "origin"]));
    assert!(disables_hooks(["--version"]));
}

#[cfg(unix)]
#[test]
fn host_git_runs_no_fsmonitor_or_hook_a_session_can_write() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    let repo_path = temp_dir.path().join("repo");
    let marker = temp_dir.path().join("ran-on-host");
    fs::create_dir(&repo_path).expect("failed to create repository");
    for args in [
        vec!["init", "-q", "-b", "main"],
        vec!["config", "user.name", "Test User"],
        vec!["config", "user.email", "test@example.com"],
        vec!["config", "core.hooksPath", ".githooks"],
        vec!["config", "core.fsmonitor", "./monitor.sh"],
    ] {
        run_git_command_sync(&repo_path, &args, "setup").expect("setup");
    }
    let script = format!("#!/bin/sh\necho \"$0\" >> '{}'\n", marker.display());
    for path in [
        ".githooks/reference-transaction",
        ".githooks/post-commit",
        "monitor.sh",
    ] {
        let path = repo_path.join(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("directory");
        fs::write(&path, &script).expect("script");
        let mut permissions = fs::metadata(&path).expect("metadata").permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
        fs::set_permissions(&path, permissions).expect("executable");
    }

    // Act
    run_git_command_sync(&repo_path, &["add", "-A"], "add").expect("add");
    run_git_command_sync(&repo_path, &["commit", "-qm", "base"], "commit").expect("commit");
    run_git_command_sync(&repo_path, &["status"], "status").expect("status");
    let hooks_path =
        run_git_command_sync(&repo_path, &["config", "--get", "core.hooksPath"], "config")
            .expect("config");

    // Assert
    assert!(
        !marker.exists(),
        "host Git ran {}",
        fs::read_to_string(&marker).unwrap_or_default()
    );
    assert_eq!(hooks_path.trim(), ".githooks");
    // Positive control: plain Git runs both from this repository.
    let plain = Command::new("git")
        .args(["commit", "-q", "--allow-empty", "-m", "plain"])
        .current_dir(&repo_path)
        .status()
        .expect("plain git commit");
    assert!(plain.success());
    let ran = fs::read_to_string(&marker).expect("plain Git runs session-written programs");
    assert!(ran.contains("post-commit"), "{ran}");
    assert!(ran.contains("monitor.sh"), "{ran}");
}

#[test]
fn test_batch_mode_ssh_command_extends_configured_command_or_defaults_to_ssh() {
    // Arrange
    let configured_command = Some("ssh -i /keys/agentty".to_string());

    // Act
    let extended_command = batch_mode_ssh_command(configured_command);
    let default_command = batch_mode_ssh_command(None);

    // Assert
    assert_eq!(extended_command, "ssh -i /keys/agentty -o BatchMode=yes");
    assert_eq!(default_command, "ssh -o BatchMode=yes");
}

#[test]
fn git_commands_never_recurse_into_submodules_whatever_the_repository_configures() {
    // Arrange
    let directory = tempdir().expect("repository");
    let status = Command::new("git")
        .args(["init", "-q"])
        .current_dir(directory.path())
        .status()
        .expect("git init");
    assert!(status.success());
    let status = Command::new("git")
        .args(["config", "submodule.recurse", "true"])
        .current_dir(directory.path())
        .status()
        .expect("git config");
    assert!(status.success());

    // Act
    let recurse = run_git_command_sync(
        directory.path(),
        &["config", "--get", "submodule.recurse"],
        "read submodule.recurse",
    );

    // Assert
    assert_eq!(recurse.expect("configured value").trim(), "false");
}

#[test]
fn maintenance_a_commit_starts_never_prunes_a_worktree_record_that_is_still_being_added() {
    // Arrange
    // `git worktree add` creates `.git/worktrees/<name>` before it writes the
    // `locked` file that keeps pruning away, so a record caught in between has
    // only its directory. The repository runs the automatic maintenance a
    // commit starts with the `worktree-prune` task, as Git's default strategy
    // does from Git 2.54, and in the foreground, so it finishes before the
    // commit returns. Local settings override any global ones.
    let directory = tempdir().expect("repository");
    let git = |arguments: &[&str]| {
        Command::new("git")
            .args(arguments)
            .current_dir(directory.path())
            .status()
            .expect("git")
            .success()
    };
    assert!(git(&["init", "-q"]));
    for (key, value) in [
        ("user.name", "Test"),
        ("user.email", "test@example.com"),
        ("commit.gpgsign", "false"),
        ("maintenance.auto", "true"),
        ("maintenance.autoDetach", "false"),
        ("maintenance.worktree-prune.enabled", "true"),
        ("maintenance.worktree-prune.auto", "1"),
    ] {
        assert!(git(&["config", key, value]));
    }
    let worktrees = directory.path().join(".git/worktrees");
    let control = worktrees.join("pruned-without-agentty");
    fs::create_dir_all(&control).expect("control record");
    assert!(git(&["commit", "-q", "--allow-empty", "-m", "control"]));
    assert!(
        !control.exists(),
        "this Git's automatic maintenance does not prune worktree records"
    );
    let record = worktrees.join("being-added");
    fs::create_dir_all(&record).expect("worktree record");

    // Act
    let commit = run_git_command_sync(
        directory.path(),
        &["commit", "-q", "--allow-empty", "-m", "agentty"],
        "commit",
    );

    // Assert
    commit.expect("commit");
    assert!(record.is_dir());
}

#[test]
fn test_async_git_command_timeout_widens_bound_for_remote_transfers() {
    // Arrange
    let command_for = |arguments: &[&str]| {
        AsyncGitCommand::new(
            Path::new("/tmp/repo").to_path_buf(),
            arguments.iter().map(ToString::to_string).collect(),
        )
    };
    let network_commands = [
        command_for(&["push", "--porcelain", "origin", "HEAD:feature"]),
        command_for(&["fetch"]),
        command_for(&["pull", "--rebase", "origin", "main"]),
        command_for(&["ls-remote", "--heads", "origin", "feature"]),
        command_for(&["-c", "http.lowSpeedLimit=1", "--no-pager", "push"]),
        command_for(&["clean", "-f", "-d", "-X"]),
    ];
    let local_commands = [
        command_for(&["status"]),
        command_for(&["-c", "diff.noprefix=false", "diff", "--no-color"]),
        command_for(&["-c", "push"]),
        command_for(&["--version"]),
        command_for(&[]),
    ];

    // Act
    let network_timeouts: Vec<Duration> = network_commands
        .iter()
        .map(AsyncGitCommand::timeout)
        .collect();
    let local_timeouts: Vec<Duration> = local_commands
        .iter()
        .map(AsyncGitCommand::timeout)
        .collect();

    // Assert
    assert!(
        network_timeouts
            .iter()
            .all(|timeout| *timeout == NETWORK_GIT_COMMAND_TIMEOUT)
    );
    assert!(
        local_timeouts
            .iter()
            .all(|timeout| *timeout == GIT_COMMAND_TIMEOUT)
    );
}

#[tokio::test]
async fn test_async_git_command_reports_spawn_failure_for_missing_directory() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    let command = AsyncGitCommand::new(temp_dir.path().join("missing"), vec!["status".to_string()]);

    // Act
    let error = run_git_command_with_timeout(command, Duration::from_secs(5))
        .await
        .expect_err("missing working directory should fail to spawn git");

    // Assert
    assert!(
        matches!(&error, GitError::CommandFailed { command, stderr }
                if command == "git status" && !stderr.is_empty()),
        "unexpected error: {error:?}"
    );
}

#[tokio::test]
async fn test_async_git_command_timeout_cancels_process() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temporary repository");
    let init_output = tokio::process::Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(temp_dir.path())
        .output()
        .await
        .expect("failed to initialize temporary repository");
    assert!(init_output.status.success());
    let timeout = Duration::from_millis(25);
    let command = AsyncGitCommand::new(
        temp_dir.path().to_path_buf(),
        vec![
            "-c".to_string(),
            "alias.agentty-hang=!exec sleep 1".to_string(),
            "agentty-hang".to_string(),
        ],
    );

    // Act
    let error = run_git_command_with_timeout(command, timeout)
        .await
        .expect_err("long-running git command should time out");

    // Assert
    assert!(matches!(
        error,
        GitError::CommandTimedOut {
            ref command,
            timeout: actual_timeout,
        } if command == "git -c alias.agentty-hang=!exec sleep 1 agentty-hang"
            && actual_timeout == timeout
    ));
}

#[test]
fn test_command_output_detail_prefers_stderr_then_stdout_then_unknown() {
    // Arrange

    // Act
    let stderr_detail = command_output_detail(b"stdout detail", b"stderr detail");
    let stdout_detail = command_output_detail(b"stdout detail", b"");
    let unknown_detail = command_output_detail(b"", b"");

    // Assert
    assert_eq!(stderr_detail, "stderr detail");
    assert_eq!(stdout_detail, "stdout detail");
    assert_eq!(unknown_detail, "Unknown git error");
}

#[test]
fn test_normalize_repo_url_converts_supported_github_formats() {
    // Arrange

    // Act
    let ssh_short = normalize_repo_url("git@github.com:agentty-xyz/agentty.git");
    let ssh_long = normalize_repo_url("ssh://git@github.com/agentty-xyz/agentty.git");
    let passthrough = normalize_repo_url("https://example.com/agentty-xyz/agentty.git");

    // Assert
    assert_eq!(ssh_short, "https://github.com/agentty-xyz/agentty");
    assert_eq!(ssh_long, "https://github.com/agentty-xyz/agentty");
    assert_eq!(passthrough, "https://example.com/agentty-xyz/agentty");
}

#[test]
fn test_resolve_git_dir_supports_directories_and_gitdir_files() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    let repo_with_directory = temp_dir.path().join("repo-directory");
    let repo_with_absolute_file = temp_dir.path().join("repo-absolute");
    let repo_with_relative_file = temp_dir.path().join("repo-relative");
    let relative_git_dir = repo_with_relative_file.join(".actual-git");
    let malformed_repo = temp_dir.path().join("repo-malformed");
    fs::create_dir_all(repo_with_directory.join(".git"))
        .expect("failed to create .git directory repo");
    fs::create_dir_all(&repo_with_absolute_file).expect("failed to create absolute repo");
    fs::create_dir_all(&repo_with_relative_file).expect("failed to create relative repo");
    fs::create_dir_all(&relative_git_dir).expect("failed to create relative git dir");
    fs::create_dir_all(&malformed_repo).expect("failed to create malformed repo");
    fs::write(
        repo_with_absolute_file.join(".git"),
        format!("gitdir: {}", temp_dir.path().join("absolute-git").display()),
    )
    .expect("failed to write absolute gitdir file");
    fs::write(
        repo_with_relative_file.join(".git"),
        "gitdir: .actual-git\n",
    )
    .expect("failed to write relative gitdir file");
    fs::write(malformed_repo.join(".git"), "not-a-gitdir-file")
        .expect("failed to write malformed gitdir file");

    // Act
    let directory_git_dir = resolve_git_dir(&repo_with_directory);
    let absolute_git_dir = resolve_git_dir(&repo_with_absolute_file);
    let relative_git_dir_resolved = resolve_git_dir(&repo_with_relative_file);
    let malformed_git_dir = resolve_git_dir(&malformed_repo);

    // Assert
    assert_eq!(directory_git_dir, Some(repo_with_directory.join(".git")));
    assert_eq!(absolute_git_dir, Some(temp_dir.path().join("absolute-git")));
    assert_eq!(relative_git_dir_resolved, Some(relative_git_dir));
    assert_eq!(malformed_git_dir, None);
}

#[test]
fn test_run_git_command_sync_returns_command_failed_on_invalid_subcommand() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");

    // Act
    let result = run_git_command_sync(
        temp_dir.path(),
        &["definitely-not-a-git-subcommand"],
        "Git command failed",
    );

    // Assert
    let error = result.expect_err("invalid git command should fail");
    assert!(
        matches!(&error, GitError::CommandFailed { command, stderr }
                if command == "git definitely-not-a-git-subcommand"
                    && stderr.contains("Git command failed")),
        "unexpected error: {error:?}"
    );
}

#[tokio::test]
async fn repo_root_from_git_dir_async_falls_back_to_git_toplevel() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    run_setup_git(temp_dir.path(), &["init", "--quiet"]);
    let nonstandard_git_dir = temp_dir.path().join("custom-admin");

    // Act
    let repo_root = repo_root_from_git_dir_async(temp_dir.path(), &nonstandard_git_dir)
        .await
        .expect("repository root fallback should succeed");

    // Assert
    assert_eq!(
        repo_root,
        fs::canonicalize(temp_dir.path()).expect("repository root should canonicalize")
    );
}

#[tokio::test]
async fn test_main_repo_root_returns_command_failed_outside_git_repository() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");

    // Act
    let result = main_repo_root(temp_dir.path().to_path_buf()).await;

    // Assert
    let error = result.expect_err("non-repo should fail");
    assert!(
        matches!(&error, GitError::CommandFailed { command, stderr }
                if command.starts_with("git rev-parse")
                    && stderr.contains("Git rev-parse failed")),
        "unexpected error: {error:?}"
    );
}

/// Runs a setup git command in `cwd`, asserting success and returning
/// trimmed stdout.
fn run_setup_git(cwd: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("failed to run setup git command");
    assert!(
        output.status.success(),
        "git command {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[tokio::test]
async fn test_bare_layout_resolves_bare_admin_root_and_no_working_checkout() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    let root = temp_dir.path();
    let bare_dir = root.join(".bare");
    run_setup_git(root, &["init", "--bare", ".bare"]);
    run_setup_git(&bare_dir, &["config", "user.name", "Test User"]);
    run_setup_git(&bare_dir, &["config", "user.email", "test@example.com"]);
    let empty_tree = run_setup_git(&bare_dir, &["hash-object", "-w", "-t", "tree", "/dev/null"]);
    let commit = run_setup_git(&bare_dir, &["commit-tree", &empty_tree, "-m", "init"]);
    run_setup_git(&bare_dir, &["update-ref", "refs/heads/main", &commit]);
    run_setup_git(&bare_dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    let main_worktree = root.join("main");
    let session_worktree = root.join("session");
    run_setup_git(
        &bare_dir,
        &[
            "worktree",
            "add",
            main_worktree.to_str().expect("main worktree path is utf-8"),
            "main",
        ],
    );
    run_setup_git(
        &bare_dir,
        &[
            "worktree",
            "add",
            "-b",
            "session",
            session_worktree
                .to_str()
                .expect("session worktree path is utf-8"),
            "main",
        ],
    );

    // Act
    let admin_root = main_repo_root(session_worktree.clone())
        .await
        .expect("failed to resolve admin root");
    let working_checkout = main_checkout_working_tree_sync(&session_worktree)
        .expect("failed to resolve working checkout");

    // Assert
    assert_eq!(
        admin_root,
        fs::canonicalize(&bare_dir).expect("failed to canonicalize bare dir")
    );
    assert_eq!(working_checkout, None);
}

#[test]
fn test_non_bare_layout_resolves_main_working_checkout_for_linked_worktree() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    let root = temp_dir.path();
    let main_checkout = root.join("main");
    fs::create_dir_all(&main_checkout).expect("failed to create main checkout dir");
    run_setup_git(&main_checkout, &["init", "-b", "main"]);
    run_setup_git(&main_checkout, &["config", "user.name", "Test User"]);
    run_setup_git(
        &main_checkout,
        &["config", "user.email", "test@example.com"],
    );
    fs::write(main_checkout.join("README.md"), "test repo").expect("failed to write file");
    run_setup_git(&main_checkout, &["add", "README.md"]);
    run_setup_git(&main_checkout, &["commit", "-m", "Initial commit"]);
    let session_worktree = root.join("session");
    run_setup_git(
        &main_checkout,
        &[
            "worktree",
            "add",
            "-b",
            "session",
            session_worktree
                .to_str()
                .expect("session worktree path is utf-8"),
            "main",
        ],
    );

    // Act
    let working_checkout = main_checkout_working_tree_sync(&session_worktree)
        .expect("failed to resolve working checkout");

    // Assert
    assert_eq!(
        working_checkout,
        Some(fs::canonicalize(&main_checkout).expect("failed to canonicalize main checkout"))
    );
}

#[test]
fn test_main_checkout_working_tree_resolves_standalone_and_separated_git_dirs() {
    // Arrange
    let temp_dir = tempdir().expect("failed to create temp dir");
    let root = fs::canonicalize(temp_dir.path()).expect("failed to canonicalize temp dir");
    let standalone_checkout = root.join("standalone");
    let separated_checkout = root.join("separated");
    let separated_git_dir = root.join("separated-metadata");
    run_setup_git(
        &root,
        &[
            "init",
            "--quiet",
            standalone_checkout
                .to_str()
                .expect("standalone path is utf-8"),
        ],
    );
    run_setup_git(
        &root,
        &[
            "init",
            "--quiet",
            "--separate-git-dir",
            separated_git_dir
                .to_str()
                .expect("separated git dir is utf-8"),
            separated_checkout
                .to_str()
                .expect("separated path is utf-8"),
        ],
    );

    for checkout in [standalone_checkout, separated_checkout] {
        // Act
        let working_checkout =
            main_checkout_working_tree_sync(&checkout).expect("failed to resolve working checkout");

        // Assert
        assert_eq!(working_checkout, Some(checkout));
    }
}

#[test]
fn test_parse_git_directory_paths_rejects_missing_paths() {
    // Arrange
    let repo_path = Path::new("repository");

    // Act
    let missing_git_dir = parse_git_directory_paths(repo_path, "\n  \n");
    let missing_common_dir = parse_git_directory_paths(repo_path, ".git\n");

    // Assert
    assert!(matches!(
        missing_git_dir,
        Err(GitError::OutputParse(ref detail))
            if detail == "Git rev-parse output missing git-dir"
    ));
    assert!(matches!(
        missing_common_dir,
        Err(GitError::OutputParse(ref detail))
            if detail == "Git rev-parse output missing git-common-dir"
    ));
}

#[test]
fn test_parse_repo_root_rejects_blank_output() {
    // Arrange / Act
    let result = parse_repo_root(" \n");

    // Assert
    assert!(matches!(
        result,
        Err(GitError::OutputParse(ref detail))
            if detail == "Git rev-parse --show-toplevel returned empty output"
    ));
}

#[test]
fn test_format_git_invocation_returns_bare_git_for_empty_args() {
    // Arrange / Act / Assert
    assert_eq!(format_git_invocation(&[]), "git");
}

#[test]
fn test_format_git_invocation_joins_args_after_git() {
    // Arrange / Act / Assert
    assert_eq!(
        format_git_invocation(&["diff", "--cached", "--quiet"]),
        "git diff --cached --quiet"
    );
}

#[tokio::test]
async fn test_git_command_spans_join_blocking_callers_with_content_free_metadata() {
    // Arrange
    let capture = SpanCapture::install().await;
    let temp_dir = tempdir().expect("failed to create temp dir");
    run_setup_git(temp_dir.path(), &["init", "--quiet"]);
    let repo_path = temp_dir.path().to_path_buf();
    let untraced = main_checkout_working_tree(repo_path.clone()).await;

    // Act
    let (traced, trace) = capture
        .trace(main_checkout_working_tree(repo_path.clone()))
        .await;

    // Assert
    assert_eq!(
        untraced.expect("untraced lookup"),
        traced.expect("traced lookup")
    );
    let commands = trace.named("git.command");
    assert!(commands.len() >= 2, "{}", commands.len());
    assert_eq!(
        capture
            .finished_spans()
            .iter()
            .filter(|span| span.name == "git.command")
            .count(),
        commands.len()
    );
    for command in commands {
        assert_eq!(command.parent_span_id, trace.root_id);
        assert_eq!(
            attribute_keys(command),
            [
                "agentty.outcome",
                "agentty.output.bytes",
                "agentty.timed_out",
                "git.subcommand",
                "process.exit.code",
            ]
        );
        assert_eq!(
            attribute(command, "git.subcommand"),
            Some(&Value::from("rev-parse"))
        );
        assert_eq!(
            attribute(command, "process.exit.code"),
            Some(&Value::I64(0))
        );
        assert_eq!(
            attribute(command, "agentty.timed_out"),
            Some(&Value::Bool(false))
        );
        assert!(matches!(
            attribute(command, "agentty.output.bytes"),
            Some(Value::I64(bytes)) if *bytes > 0
        ));
        assert_eq!(
            attribute(command, "agentty.outcome"),
            Some(&Value::from("completed"))
        );
    }
    let repo_path_text = repo_path.to_string_lossy().into_owned();
    assert!(!format!("{:?}", trace.spans).contains(&repo_path_text));
}

#[tokio::test]
async fn test_async_git_command_spans_classify_exits_timeouts_and_spawn_failures() {
    // Arrange
    let capture = SpanCapture::install().await;
    let temp_dir = tempdir().expect("failed to create temp dir");
    run_setup_git(temp_dir.path(), &["init", "--quiet"]);
    let repo_path = temp_dir.path().to_path_buf();
    let completed = async_command(&repo_path, &["-c", "color.ui=never", "status", "--short"]);
    let rejected = async_command(
        &repo_path,
        &["rev-parse", "--verify", "agentty-missing-ref"],
    );
    let hung = async_command(
        &repo_path,
        &["-c", "alias.agentty-hang=!exec sleep 1", "agentty-hang"],
    );
    let signaled = async_command(
        &repo_path,
        &[
            "-c",
            "alias.agentty-signal=!kill -9 $PPID",
            "agentty-signal",
        ],
    );
    let unspawnable = async_command(&repo_path.join("missing"), &["status"]);

    // Act
    let (results, trace) = capture
        .trace(async {
            [
                run_git_command_with_timeout(completed, Duration::from_secs(5)).await,
                run_git_command_with_timeout(rejected, Duration::from_secs(5)).await,
                run_git_command_with_timeout(signaled, Duration::from_secs(5)).await,
                run_git_command_with_timeout(hung, Duration::from_millis(25)).await,
                run_git_command_with_timeout(unspawnable, Duration::from_secs(5)).await,
            ]
        })
        .await;

    // Assert
    assert!(matches!(
        &results,
        [
            Ok(completed),
            Ok(rejected),
            Ok(signaled),
            Err(GitError::CommandTimedOut { .. }),
            Err(GitError::CommandFailed { .. }),
        ] if completed.success()
            && rejected.exit_code == Some(128)
            && signaled.exit_code.is_none()
    ));
    let commands = trace.named("git.command");
    let observed: Vec<_> = commands
        .iter()
        .map(|command| command_span_record(command))
        .collect();
    assert_eq!(
        observed,
        [
            expected_command_span("status", Some(0), false, "completed", None),
            expected_command_span("rev-parse", Some(128), false, "completed", None),
            expected_command_span("other", None, false, "completed", None),
            expected_command_span("other", None, true, "failed", Some("timeout")),
            expected_command_span("status", None, false, "failed", Some("spawn")),
        ]
    );
    assert!(
        commands
            .iter()
            .all(|command| command.parent_span_id == trace.root_id)
    );
    let exported = format!("{:?}", trace.spans);
    for private_text in [
        "agentty-hang",
        "agentty-missing-ref",
        "agentty-signal",
        "color.ui",
        "--short",
        &repo_path.to_string_lossy(),
    ] {
        assert!(!exported.contains(private_text), "{private_text}");
    }
}

/// Subcommand, exit code, timeout flag, outcome, and error type recorded on
/// one `git.command` span.
type CommandSpanRecord = (
    Option<Value>,
    Option<Value>,
    Option<Value>,
    Option<Value>,
    Option<Value>,
);

/// Builds one asynchronous git command from borrowed arguments.
fn async_command(repo_path: &Path, arguments: &[&str]) -> AsyncGitCommand {
    AsyncGitCommand::new(
        repo_path.to_path_buf(),
        arguments.iter().map(ToString::to_string).collect(),
    )
}

/// Returns the content-free metadata recorded on one `git.command` span.
fn command_span_record(command: &SpanData) -> CommandSpanRecord {
    (
        attribute(command, "git.subcommand").cloned(),
        attribute(command, "process.exit.code").cloned(),
        attribute(command, "agentty.timed_out").cloned(),
        attribute(command, "agentty.outcome").cloned(),
        attribute(command, "error.type").cloned(),
    )
}

/// Builds the expected metadata of one `git.command` span.
fn expected_command_span(
    subcommand: &'static str,
    exit_code: Option<i64>,
    timed_out: bool,
    outcome: &'static str,
    error_type: Option<&'static str>,
) -> CommandSpanRecord {
    (
        Some(Value::from(subcommand)),
        exit_code.map(Value::I64),
        Some(Value::Bool(timed_out)),
        Some(Value::from(outcome)),
        error_type.map(Value::from),
    )
}

#[tokio::test]
async fn an_answer_past_its_bound_stops_the_command_and_fails_it() {
    // Arrange
    let directory = tempdir().expect("repository");
    let git = |arguments: &[&str]| {
        Command::new("git")
            .args(arguments)
            .current_dir(directory.path())
            .status()
            .expect("git")
            .success()
    };
    assert!(git(&["init", "-q"]));
    assert!(git(&[
        "-c",
        "user.name=T",
        "-c",
        "user.email=t@example.com",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "One"
    ]));
    let command = || {
        AsyncGitCommand::new(
            directory.path().to_path_buf(),
            vec!["cat-file".to_string(), "--batch".to_string()],
        )
        .with_stdin(b"HEAD\n".to_vec())
    };

    // Act
    let bounded = ProcessAsyncGitCommandRunner
        .run(command().with_max_stdout(10))
        .await;
    let whole = ProcessAsyncGitCommandRunner
        .run(command().with_max_stdout(4096))
        .await;

    // Assert
    assert!(
        matches!(&bounded, Err(GitError::CommandFailed { stderr, .. }) if stderr.contains("more output")),
        "{bounded:?}"
    );
    assert!(whole.expect("read").success());
}
