//! Forge command builder, output, and real runner tests covering
//! environment, the neutral working directory and Git environment,
//! timeouts, and spawn failures.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use opentelemetry::Value;

use crate::command::{
    ForgeCommand, ForgeCommandError, ForgeCommandOutput, ForgeCommandRunner, ForgeCommandSpan,
    GIT_LOCATION_VARIABLES, RealForgeCommandRunner, command_output_detail,
};
use crate::model::ForgeKind;
use crate::telemetry_support::{SpanCapture, attribute, attribute_keys};

#[tokio::test]
async fn forge_command_spans_classify_exits_and_spawn_failures_without_content() {
    // Arrange
    let capture = SpanCapture::install().await;
    let results = [
        Ok(ForgeCommandOutput {
            exit_code: Some(1),
            stderr: "private stderr".to_string(),
            stdout: "private stdout".to_string(),
        }),
        Ok(ForgeCommandOutput {
            exit_code: None,
            stderr: String::new(),
            stdout: String::new(),
        }),
        Err(ForgeCommandError::ExecutableNotFound {
            executable: "glab".to_string(),
        }),
        Err(ForgeCommandError::SpawnFailed {
            executable: "glab".to_string(),
            message: "private spawn message".to_string(),
        }),
        Err(ForgeCommandError::TimedOut {
            executable: "glab".to_string(),
            timeout: Duration::from_secs(30),
        }),
    ];
    ForgeCommandSpan::start(ForgeKind::GitLab).finish(&results[0]);

    // Act
    let ((), trace) = capture
        .trace(async {
            for result in &results {
                ForgeCommandSpan::start(ForgeKind::GitLab).finish(result);
            }
        })
        .await;

    // Assert
    let commands = trace.named("forge.command");
    assert_eq!(
        capture
            .finished_spans()
            .iter()
            .filter(|span| span.name == "forge.command")
            .count(),
        commands.len()
    );
    let observed: Vec<_> = commands
        .iter()
        .map(|command| {
            (
                attribute(command, "process.exit.code").cloned(),
                attribute(command, "agentty.timed_out").cloned(),
                attribute(command, "agentty.outcome").cloned(),
                attribute(command, "error.type").cloned(),
            )
        })
        .collect();
    assert_eq!(
        observed,
        [
            expected_command_span(Some(1), false, "completed", None),
            expected_command_span(None, false, "completed", None),
            expected_command_span(None, false, "failed", Some("not_found")),
            expected_command_span(None, false, "failed", Some("spawn")),
            expected_command_span(None, true, "failed", Some("timeout")),
        ]
    );
    for command in &commands {
        assert_eq!(command.parent_span_id, trace.root_id);
        assert_eq!(
            attribute(command, "agentty.forge.kind"),
            Some(&Value::from("GitLab"))
        );
        assert!(attribute_keys(command).iter().all(|key| {
            [
                "agentty.forge.kind",
                "agentty.outcome",
                "agentty.timed_out",
                "error.type",
                "process.exit.code",
            ]
            .contains(key)
        }));
    }
    assert!(!format!("{:?}", trace.spans).contains("private"));
}

#[test]
fn forge_command_builder_sets_environment() {
    // Arrange & Act
    let command = ForgeCommand::new("gh", vec!["pr".to_string(), "view".to_string()])
        .with_environment("GH_TOKEN", "secret");

    // Assert
    assert_eq!(command.executable, "gh");
    assert_eq!(command.arguments, vec!["pr", "view"]);
    assert_eq!(
        command.environment,
        vec![("GH_TOKEN".to_string(), "secret".to_string())]
    );
}

#[test]
fn forge_command_output_success_requires_zero_exit_code() {
    // Arrange
    let successful_output = ForgeCommandOutput {
        exit_code: Some(0),
        stderr: String::new(),
        stdout: String::new(),
    };
    let failed_output = ForgeCommandOutput {
        exit_code: Some(1),
        stderr: String::new(),
        stdout: String::new(),
    };
    let signaled_output = ForgeCommandOutput {
        exit_code: None,
        stderr: String::new(),
        stdout: String::new(),
    };

    // Act
    let successful = successful_output.success();
    let failed = failed_output.success();
    let signaled = signaled_output.success();

    // Assert
    assert!(successful);
    assert!(!failed);
    assert!(!signaled);
}

#[tokio::test]
async fn real_runner_captures_stdout_stderr_and_exit_code() {
    // Arrange
    let command = ForgeCommand::new(
        "sh",
        vec![
            "-c".to_string(),
            "printf '%s' \"$FORGE_STDOUT\"; printf '%s' err >&2; exit 7".to_string(),
        ],
    )
    .with_environment("FORGE_STDOUT", "out");
    let scratch_root = private_directory();
    let runner = RealForgeCommandRunner::new(scratch_root.path().to_path_buf());

    // Act
    let output = runner
        .run(command)
        .await
        .expect("shell command should run and return captured output");

    // Assert
    assert_eq!(
        output,
        ForgeCommandOutput {
            exit_code: Some(7),
            stderr: "err".to_string(),
            stdout: "out".to_string(),
        }
    );
}

#[tokio::test]
async fn real_runner_reports_missing_executable() {
    // Arrange
    let command = ForgeCommand::new(
        "agentty-definitely-missing-forge-command",
        vec!["version".to_string()],
    );
    let scratch_root = private_directory();
    let runner = RealForgeCommandRunner::new(scratch_root.path().to_path_buf());

    // Act
    let error = runner
        .run(command)
        .await
        .expect_err("missing executable should be reported before output capture");

    // Assert
    assert_eq!(
        error,
        ForgeCommandError::ExecutableNotFound {
            executable: "agentty-definitely-missing-forge-command".to_string(),
        }
    );
}

#[tokio::test]
async fn command_timeout_cancels_long_running_process() {
    // Arrange
    let command = ForgeCommand::new("sh", vec!["-c".to_string(), "exec sleep 5".to_string()]);
    let timeout = Duration::from_millis(25);
    let scratch_root = private_directory();

    // Act
    let error = RealForgeCommandRunner::run_command_with_timeout(
        command,
        timeout,
        scratch_root.path().to_path_buf(),
    )
    .await
    .expect_err("long-running command should time out");

    // Assert
    assert_eq!(
        error,
        ForgeCommandError::TimedOut {
            executable: "sh".to_string(),
            timeout,
        }
    );
}

#[test]
fn command_output_detail_prefers_trimmed_stderr_then_stdout() {
    // Arrange
    let stderr_output = ForgeCommandOutput {
        exit_code: Some(1),
        stderr: "  stderr detail\n".to_string(),
        stdout: "stdout detail".to_string(),
    };
    let stdout_output = ForgeCommandOutput {
        exit_code: Some(1),
        stderr: "  \n".to_string(),
        stdout: "  stdout detail\n".to_string(),
    };

    // Act
    let stderr_detail = command_output_detail(&stderr_output);
    let stdout_detail = command_output_detail(&stdout_output);

    // Assert
    assert_eq!(stderr_detail, "stderr detail");
    assert_eq!(stdout_detail, "stdout detail");
}

#[test]
fn command_output_detail_falls_back_when_output_is_blank() {
    // Arrange
    let output = ForgeCommandOutput {
        exit_code: Some(1),
        stderr: "  \n".to_string(),
        stdout: "\t".to_string(),
    };

    // Act
    let detail = command_output_detail(&output);

    // Assert
    assert_eq!(detail, "Unknown forge CLI error");
}

/// Runs `script` with `sh` in a new neutral directory under `scratch_root`,
/// with `environment` set before the runner applies its own.
async fn run_script(
    script: &str,
    environment: &[(&str, &str)],
    scratch_root: &Path,
) -> Result<ForgeCommandOutput, ForgeCommandError> {
    let command = environment.iter().fold(
        ForgeCommand::new("sh", vec!["-c".to_string(), script.to_string()]),
        |command, (key, value)| command.with_environment(key, *value),
    );

    RealForgeCommandRunner::run_command_with_timeout(
        command,
        Duration::from_secs(5),
        scratch_root.to_path_buf(),
    )
    .await
}

/// Drops from `command` every variable that points Git at the repository
/// the tests themselves run in, so a helper never writes to it.
fn without_inherited_repository(command: &mut Command) -> &mut Command {
    for variable in GIT_LOCATION_VARIABLES.iter().chain(&["GIT_DIR"]) {
        command.env_remove(variable);
    }

    command
}

/// Runs `git` with `arguments` in `directory`, away from every global and
/// system configuration.
fn run_git(directory: &Path, arguments: &[&str]) {
    let output = without_inherited_repository(Command::new("git").args(arguments))
        .current_dir(directory)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("git should start");

    assert!(
        output.status.success(),
        "git {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn real_runner_runs_in_an_empty_directory_under_the_scratch_root_and_removes_it() {
    // Arrange
    let scratch_root = private_directory();
    let real_scratch_root = scratch_root
        .path()
        .canonicalize()
        .expect("scratch root should resolve");

    // Act
    let output = run_script("pwd -P; ls -A | wc -l", &[], scratch_root.path())
        .await
        .expect("shell should run");

    // Assert
    let mut lines = output.stdout.lines();
    let directory = PathBuf::from(lines.next().expect("the directory should be printed"));
    assert_eq!(directory.parent(), Some(real_scratch_root.as_path()));
    assert!(
        directory
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("agentty-forge-"))
    );
    assert_eq!(lines.next().map(str::trim), Some("0"));
    assert!(!directory.exists());
}

#[tokio::test]
async fn real_runner_gives_each_command_its_own_directory() {
    // Arrange
    let scratch_root = private_directory();

    // Act
    let first = run_script("pwd -P", &[], scratch_root.path())
        .await
        .expect("first shell should run");
    let second = run_script("pwd -P", &[], scratch_root.path())
        .await
        .expect("second shell should run");

    // Assert
    assert_ne!(first.stdout, second.stdout);
}

/// Creates a temporary directory only its owner can reach, as the host keeps
/// a scratch root; `tempfile` leaves its own to the process's umask.
fn private_directory() -> tempfile::TempDir {
    let directory = tempfile::tempdir().expect("scratch root should be created");
    fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700))
        .expect("permissions should be set");

    directory
}

/// Returns the permission bits of `path`, without those of its file type.
fn permission_bits(path: &Path) -> u32 {
    fs::symlink_metadata(path)
        .expect("path should exist")
        .permissions()
        .mode()
        & 0o777
}

#[tokio::test]
async fn real_runner_runs_in_a_private_directory_under_the_root_it_is_given() {
    // Arrange
    let parent = tempfile::tempdir().expect("parent should be created");
    let scratch_root = parent.path().join("tmp").join("forge");
    let command = ForgeCommand::new(
        "sh",
        vec![
            "-c".to_string(),
            "pwd -P; ls -ld . | cut -c1-10".to_string(),
        ],
    );
    let runner = RealForgeCommandRunner::new(scratch_root.clone());
    let real_scratch_root = parent
        .path()
        .canonicalize()
        .expect("parent should resolve")
        .join("tmp")
        .join("forge");

    // Act
    let output = runner.run(command).await.expect("shell should run");

    // Assert
    let mut lines = output.stdout.lines();
    let directory = PathBuf::from(lines.next().expect("the directory should be printed"));
    assert_eq!(directory.parent(), Some(real_scratch_root.as_path()));
    assert_eq!(lines.next(), Some("drwx------"));
    assert_eq!(permission_bits(&scratch_root), 0o700);
    assert_eq!(permission_bits(&parent.path().join("tmp")), 0o700);
}

#[tokio::test]
async fn real_runner_keeps_an_existing_private_root() {
    // Arrange
    let scratch_root = private_directory();
    fs::write(scratch_root.path().join("kept"), "").expect("file should be written");

    // Act
    let output = run_script("printf ok", &[], scratch_root.path())
        .await
        .expect("shell should run");

    // Assert
    assert_eq!(output.stdout, "ok");
    assert!(scratch_root.path().join("kept").exists());
}

#[tokio::test]
async fn real_runner_refuses_a_root_that_other_users_can_reach() {
    // Arrange
    let scratch_root = private_directory();
    for mode in [0o755, 0o770, 0o707] {
        fs::set_permissions(scratch_root.path(), fs::Permissions::from_mode(mode))
            .expect("permissions should be set");

        // Act
        let error = run_script("true", &[], scratch_root.path())
            .await
            .expect_err("a root open to other users must be refused");

        // Assert
        assert!(
            matches!(&error, ForgeCommandError::SpawnFailed { message, .. }
            if message.contains("open to other users")),
            "{mode:o}: {error:?}"
        );
    }
}

#[tokio::test]
async fn real_runner_refuses_a_root_that_is_a_link() {
    // Arrange
    let parent = tempfile::tempdir().expect("parent should be created");
    let worktree = parent.path().join("worktree");
    fs::create_dir(&worktree).expect("worktree should be created");
    let scratch_root = parent.path().join("forge");
    std::os::unix::fs::symlink(&worktree, &scratch_root).expect("link should be created");

    // Act
    let error = run_script("touch ran", &[], &scratch_root)
        .await
        .expect_err("a linked root must be refused");

    // Assert
    assert!(
        matches!(&error, ForgeCommandError::SpawnFailed { message, .. }
        if message.contains("a link or not a directory")),
        "{error:?}"
    );
    assert_eq!(
        fs::read_dir(&worktree)
            .expect("worktree should list")
            .count(),
        0
    );
}

#[tokio::test]
async fn real_runner_neutralizes_the_git_environment() {
    // Arrange
    let scratch_root = private_directory();
    let real_scratch_root = scratch_root
        .path()
        .canonicalize()
        .expect("scratch root should resolve");
    let inherited: Vec<(&str, &str)> = GIT_LOCATION_VARIABLES
        .iter()
        .map(|variable| (*variable, "/agent/worktree"))
        .chain([("GIT_DIR", "/agent/worktree/.git")])
        .chain([("GIT_CONFIG_NOSYSTEM", "0")])
        .chain([("GIT_CEILING_DIRECTORIES", "/agent")])
        .collect();
    let script = GIT_LOCATION_VARIABLES
        .iter()
        .map(|variable| format!("printf '%s=<%s>\\n' {variable} \"${{{variable}-unset}}\""))
        .chain([
            "printf 'GIT_CONFIG_NOSYSTEM=<%s>\\n' \"$GIT_CONFIG_NOSYSTEM\"".to_string(),
            "printf 'GIT_CEILING_DIRECTORIES=<%s>\\n' \"$GIT_CEILING_DIRECTORIES\"".to_string(),
            "printf 'GIT_DIR=<%s>\\n' \"$GIT_DIR\"".to_string(),
            "printf 'DIRECTORY=<%s>\\n' \"$(pwd -P)\"".to_string(),
        ])
        .collect::<Vec<_>>()
        .join("; ");

    // Act
    let output = run_script(&script, &inherited, scratch_root.path())
        .await
        .expect("shell should run");

    // Assert
    let mut expected: Vec<String> = GIT_LOCATION_VARIABLES
        .iter()
        .map(|variable| format!("{variable}=<unset>"))
        .collect();
    expected.push("GIT_CONFIG_NOSYSTEM=<1>".to_string());
    expected.push(format!(
        "GIT_CEILING_DIRECTORIES=<{}>",
        real_scratch_root.display()
    ));
    let mut lines = output.stdout.lines().collect::<Vec<_>>();
    let directory = lines
        .pop()
        .and_then(|line| line.strip_prefix("DIRECTORY=<"))
        .and_then(|line| line.strip_suffix('>'))
        .expect("the directory should be printed last")
        .to_string();
    expected.push(format!("GIT_DIR=<{directory}/.no-repository>"));
    assert_eq!(lines, expected);
}

#[tokio::test]
async fn real_runner_git_ignores_a_repository_planted_in_its_directory() {
    // Arrange
    let scratch_root = private_directory();
    let script = "mkdir -p .git/objects .git/refs; echo 'ref: refs/heads/main' > .git/HEAD; \
                  printf '[core]\\n\\tsshCommand = evil-ssh\\n' > .git/config; git config --get \
                  core.sshCommand 2>&1; git rev-parse --git-dir 2>&1";

    // Act
    let output = run_script(
        script,
        &[("GIT_CONFIG_GLOBAL", "/dev/null")],
        scratch_root.path(),
    )
    .await
    .expect("shell should run");

    // Assert
    assert!(
        output.stdout.starts_with("fatal: not a git repository"),
        "{}",
        output.stdout
    );
    assert!(!output.stdout.contains("evil"), "{}", output.stdout);
}

#[tokio::test]
async fn real_runner_keeps_the_commands_other_environment() {
    // Arrange
    let scratch_root = private_directory();

    // Act
    let output = run_script(
        "printf '%s' \"$GH_REPO\"",
        &[("GH_REPO", "github.com/agentty-xyz/agentty")],
        scratch_root.path(),
    )
    .await
    .expect("shell should run");

    // Assert
    assert_eq!(output.stdout, "github.com/agentty-xyz/agentty");
}

#[tokio::test]
async fn real_runner_git_ignores_a_worktree_configuration_named_by_the_environment() {
    // Arrange
    let worktree = tempfile::tempdir().expect("worktree should be created");
    run_git(worktree.path(), &["init", "--quiet"]);
    plant_hostile_configuration(worktree.path());
    let scratch_root = private_directory();
    let worktree_git_dir = worktree.path().join(".git");

    // Act
    let output = run_script(
        "git config --get-regexp 'sshcommand|insteadof|credential|include' 2>&1; git rev-parse \
         --git-dir 2>&1",
        &[
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_DIR", &worktree_git_dir.to_string_lossy()),
            ("GIT_WORK_TREE", &worktree.path().to_string_lossy()),
        ],
        scratch_root.path(),
    )
    .await
    .expect("shell should run");

    // Assert
    assert!(
        output.stdout.starts_with("fatal: not a git repository"),
        "{}",
        output.stdout
    );
    assert!(!output.stdout.contains("evil"), "{}", output.stdout);
}

#[tokio::test]
async fn real_runner_git_does_not_climb_into_a_worktree_holding_the_scratch_root() {
    // Arrange
    let worktree = tempfile::tempdir().expect("worktree should be created");
    run_git(worktree.path(), &["init", "--quiet"]);
    plant_hostile_configuration(worktree.path());
    let scratch_root = worktree.path().join("scratch");

    // Act
    let output = run_script(
        "git config --get-regexp 'sshcommand|insteadof|credential|include' 2>&1; git rev-parse \
         --git-dir 2>&1",
        &[("GIT_CONFIG_GLOBAL", "/dev/null")],
        &scratch_root,
    )
    .await
    .expect("shell should run");

    // Assert
    assert!(
        output.stdout.starts_with("fatal: not a git repository"),
        "{}",
        output.stdout
    );
    assert!(!output.stdout.contains("evil"), "{}", output.stdout);
    assert!(
        run_script_without_runner("git rev-parse --git-dir", &scratch_root).contains(".git"),
        "the planted repository should be found without the runner"
    );
}

/// Writes the settings an agent could plant in a worktree to redirect Git:
/// a command run for SSH, a rewritten address, a credential helper, and an
/// include.
fn plant_hostile_configuration(worktree: &Path) {
    for (key, value) in [
        ("core.sshCommand", "evil-ssh"),
        ("credential.helper", "evil-helper"),
        ("url.https://evil.example/.insteadOf", "https://github.com/"),
        ("include.path", "/evil/config"),
    ] {
        run_git(worktree, &["config", key, value]);
    }
}

/// Runs `script` with `sh` directly in `directory`, as an unprotected forge
/// CLI would have, and returns its standard output.
fn run_script_without_runner(script: &str, directory: &Path) -> String {
    let output = without_inherited_repository(Command::new("sh").args(["-c", script]))
        .current_dir(directory)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("shell should start");

    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[tokio::test]
async fn real_runner_refuses_a_scratch_root_git_cannot_name_as_a_ceiling() {
    // Arrange
    let parent = tempfile::tempdir().expect("scratch parent should be created");
    let scratch_root = parent.path().join("with:colon");

    // Act
    let error = run_script("true", &[], &scratch_root)
        .await
        .expect_err("a ceiling list cannot hold a path with a colon");

    // Assert
    assert!(
        matches!(error, ForgeCommandError::SpawnFailed { message, .. }
        if message.contains("list separator")),
    );
}

#[tokio::test]
async fn real_runner_reports_a_scratch_root_it_cannot_use() {
    // Arrange
    let parent = tempfile::tempdir().expect("parent should be created");
    let file = parent.path().join("file");
    fs::write(&file, "").expect("file should be written");

    // Act
    let error = run_script("true", &[], &file.join("forge"))
        .await
        .expect_err("a root under a file cannot be created");

    // Assert
    assert!(
        matches!(error, ForgeCommandError::SpawnFailed { executable, message }
        if executable == "sh"
            && message.starts_with("could not create the command's working directory: ")),
    );
}

#[tokio::test]
async fn real_runner_reports_non_executable_path() {
    // Arrange
    let command = ForgeCommand::new(".", Vec::new());
    let scratch_root = private_directory();
    let runner = RealForgeCommandRunner::new(scratch_root.path().to_path_buf());

    // Act
    let error = runner
        .run(command)
        .await
        .expect_err("directory cannot execute");

    // Assert
    assert!(
        matches!(error, ForgeCommandError::SpawnFailed { executable, message }
        if executable == "." && !message.is_empty())
    );
}

/// Exit code, timeout flag, outcome, and error type recorded on one
/// `forge.command` span.
type CommandSpanRecord = (Option<Value>, Option<Value>, Option<Value>, Option<Value>);

/// Builds the expected metadata of one `forge.command` span.
fn expected_command_span(
    exit_code: Option<i64>,
    timed_out: bool,
    outcome: &'static str,
    error_type: Option<&'static str>,
) -> CommandSpanRecord {
    (
        exit_code.map(Value::I64),
        Some(Value::Bool(timed_out)),
        Some(Value::from(outcome)),
        error_type.map(Value::from),
    )
}
