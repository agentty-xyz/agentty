//! Restart command resolution, process replacement, and exit tests.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use super::{
    ExecProcessReplacer, Exit, MockProcessReplacer, ProcessReplacer, RestartCommand,
    is_executable_file,
};

/// Resolves `argv` with fixed launch facts and an executable check that
/// accepts only `executables`.
fn resolve(argv: &[&str], current_exe: Option<&str>, executables: &[&str]) -> RestartCommand {
    let executables = executables.iter().map(PathBuf::from).collect::<Vec<_>>();

    RestartCommand::resolve(
        argv.iter().map(OsString::from).collect(),
        Some(Path::new("/launch")),
        Some(OsStr::new("/missing:relative:/opt/homebrew/bin")),
        current_exe.map(PathBuf::from),
        |candidate| executables.iter().any(|executable| executable == candidate),
    )
}

#[test]
fn absolute_program_is_kept_with_its_arguments() {
    // Arrange, Act
    let command = resolve(
        &["/usr/local/bin/agentty", "--no-update"],
        Some("/proc/1/exe (deleted)"),
        &[],
    );

    // Assert
    assert_eq!(command.executable(), Path::new("/usr/local/bin/agentty"));
    assert_eq!(command.program(), OsStr::new("/usr/local/bin/agentty"));
    assert_eq!(command.arguments(), [OsString::from("--no-update")]);
}

#[test]
fn relative_program_joins_the_launch_directory() {
    // Arrange, Act
    let command = resolve(&["./target/agentty"], None, &[]);

    // Assert
    assert_eq!(command.executable(), Path::new("/launch/./target/agentty"));
    assert_eq!(command.program(), OsStr::new("./target/agentty"));
    assert_eq!(command.arguments(), [] as [OsString; 0]);
}

#[test]
fn bare_program_is_found_on_path_without_resolving_links() {
    // Arrange, Act
    let command = resolve(
        &["agentty", "--otlp-endpoint", "https://example.test"],
        Some("/opt/homebrew/Cellar/agentty/0.1.0/bin/agentty"),
        &["relative/agentty", "/opt/homebrew/bin/agentty"],
    );

    // Assert
    assert_eq!(command.executable(), Path::new("/opt/homebrew/bin/agentty"));
    assert_eq!(command.program(), OsStr::new("agentty"));
    assert_eq!(command.arguments().len(), 2);
}

#[test]
fn unresolvable_program_falls_back_to_current_exe_then_to_itself() {
    // Arrange, Act
    let with_current_exe = resolve(&["agentty"], Some("/real/agentty"), &[]);
    let without_current_exe = resolve(&["agentty"], None, &[]);
    let without_argv = resolve(&[], Some("/real/agentty"), &[]);
    let without_search_path =
        RestartCommand::resolve(vec![OsString::from("agentty")], None, None, None, |_| true);
    let without_launch_directory = RestartCommand::resolve(
        vec![OsString::from("bin/agentty")],
        None,
        None,
        None,
        |_| true,
    );

    // Assert
    assert_eq!(with_current_exe.executable(), Path::new("/real/agentty"));
    assert_eq!(without_current_exe.executable(), Path::new("agentty"));
    assert_eq!(without_argv.executable(), Path::new("/real/agentty"));
    assert_eq!(without_argv.program(), OsStr::new(""));
    assert_eq!(without_search_path.executable(), Path::new("agentty"));
    assert_eq!(
        without_launch_directory.executable(),
        Path::new("bin/agentty")
    );
}

#[test]
fn capture_resolves_this_process_to_an_absolute_existing_file() {
    // Arrange, Act
    let command = RestartCommand::capture();

    // Assert
    assert!(command.executable().is_absolute());
    assert!(command.executable().is_file());
    assert_eq!(
        command.arguments(),
        std::env::args_os().skip(1).collect::<Vec<_>>()
    );
}

#[test]
fn executable_file_check_needs_a_file_with_an_execute_bit() {
    // Arrange
    let directory = tempfile::tempdir().expect("directory");
    let plain = directory.path().join("plain");
    let runnable = directory.path().join("runnable");
    std::fs::write(&plain, "").expect("plain file");
    std::fs::write(&runnable, "").expect("runnable file");
    std::fs::set_permissions(&runnable, std::fs::Permissions::from_mode(0o700))
        .expect("execute bit");

    // Act, Assert
    assert!(is_executable_file(&runnable));
    assert!(!is_executable_file(&plain));
    assert!(!is_executable_file(directory.path()));
    assert!(!is_executable_file(&directory.path().join("missing")));
}

#[test]
fn exec_replacer_returns_the_error_when_the_executable_is_gone() {
    // Arrange
    let directory = tempfile::tempdir().expect("directory");
    let command = RestartCommand::resolve(
        vec![
            directory.path().join("agentty").into_os_string(),
            OsString::from("--no-update"),
        ],
        None,
        None,
        None,
        |_| false,
    );

    // Act
    let error = ExecProcessReplacer.replace(&command);

    // Assert
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
}

#[test]
fn exit_code_ends_the_process_without_replacing_it() {
    // Arrange
    let command = RestartCommand::capture();
    let mut replacer = MockProcessReplacer::new();
    replacer.expect_replace().times(0);
    let mut stderr = Vec::new();

    // Act
    let code = Exit::Code(ExitCode::from(3)).finish_with(&command, &replacer, &mut stderr);

    // Assert
    assert_eq!(code, ExitCode::from(3));
    assert_eq!(stderr, b"");
}

#[test]
fn restart_runs_the_launch_executable_with_its_arguments() {
    // Arrange
    let command = RestartCommand::capture();
    let expected = command.clone();
    let mut replacer = MockProcessReplacer::new();
    replacer
        .expect_replace()
        .times(1)
        .withf(move |replaced| *replaced == expected)
        .returning(|_| io::Error::from(io::ErrorKind::Interrupted));
    let mut stderr = Vec::new();

    // Act
    let code = Exit::Restart.finish_with(&command, &replacer, &mut stderr);

    // Assert
    assert_eq!(code, ExitCode::FAILURE);
    assert!(command.executable().is_absolute());
}

#[test]
fn failed_restart_prints_the_error_and_exits_with_failure() {
    // Arrange
    let command = RestartCommand::capture();
    let mut replacer = MockProcessReplacer::new();
    replacer
        .expect_replace()
        .returning(|_| io::Error::from(io::ErrorKind::NotFound));
    let mut stderr = Vec::new();

    // Act
    let code = Exit::Restart.finish_with(&command, &replacer, &mut stderr);

    // Assert
    let message = String::from_utf8(stderr).expect("utf-8 error");
    assert_eq!(code, ExitCode::FAILURE);
    assert!(message.starts_with("Failed to restart Agentty from `"));
    assert!(message.contains(&command.executable().display().to_string()));
    assert!(message.ends_with("Start it again to use the installed version.\n"));
}

#[test]
fn finish_returns_the_exit_code_through_the_real_replacer() {
    // Arrange
    let command = RestartCommand::capture();

    // Act
    let code = Exit::SUCCESS.finish(&command);

    // Assert
    assert_eq!(code, ExitCode::SUCCESS);
}
