//! Unsandboxed executor unit tests for output capture, exit statuses, and
//! process group cleanup and reaping.

use std::collections::VecDeque;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::ExitStatus;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use rustix::io::Errno;
use rustix::process::{Pid, test_kill_process};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use rustix::process::{WaitId, WaitIdOptions, WaitOptions, waitid, waitpid};

#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::UnsandboxedProcess;
use super::{GroupControl, UnsandboxedExecutor, main_exit, signal_group};
use crate::command_journal::CommandCleanupScope;
use crate::execution::contract::{
    BashExecutor, BashProcess, Enforcement, ExecutionCommand, ExecutionError, ExecutionPolicy,
    Grants, MainExit, OutputStream, ProcessEvent,
};

fn policy(workspace: PathBuf, grants: Grants) -> ExecutionPolicy {
    let metadata = workspace.join("admin-root");

    ExecutionPolicy::new(workspace, vec![metadata], grants).expect("policy")
}

fn workspace() -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir().expect("workspace");
    let path = directory
        .path()
        .canonicalize()
        .expect("canonical workspace");

    (directory, path)
}

fn command(source: &str) -> ExecutionCommand {
    ExecutionCommand::new(
        "/bin/bash".into(),
        vec![
            "--noprofile".into(),
            "--norc".into(),
            "-c".into(),
            source.into(),
        ],
        ".".into(),
    )
    .expect("command")
}

async fn drive(process: &mut Box<dyn BashProcess>) -> (Vec<u8>, Vec<u8>, MainExit) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut exit = MainExit::Unavailable;
    let mut stdout_eof = false;
    let mut stderr_eof = false;
    let mut exited = false;
    let mut quiescent = false;
    let mut buffer = [0; 4096];
    while !(stdout_eof && stderr_eof && exited && quiescent) {
        assert!(Instant::now() < deadline, "command made no progress");
        match process.next_event(&mut buffer).await.expect("event") {
            ProcessEvent::Progress => {}
            ProcessEvent::Output(OutputStream::Stdout, length) => {
                stdout.extend_from_slice(&buffer[..length]);
            }
            ProcessEvent::Output(OutputStream::Stderr, length) => {
                stderr.extend_from_slice(&buffer[..length]);
            }
            ProcessEvent::Eof(OutputStream::Stdout) => stdout_eof = true,
            ProcessEvent::Eof(OutputStream::Stderr) => stderr_eof = true,
            ProcessEvent::MainExit(main_exit) => {
                exit = main_exit;
                exited = true;
            }
            ProcessEvent::Quiescent => quiescent = true,
        }
    }

    (stdout, stderr, exit)
}

#[test]
fn executor_states_identity_enforcement_scope_and_inert_binding() {
    // Arrange
    let executor = UnsandboxedExecutor::without_isolation();

    // Act / Assert
    assert_eq!(executor.identity(), "unsandboxed");
    assert_eq!(executor.enforcement(), Enforcement::None);
    assert_eq!(
        executor.cleanup_scope(),
        CommandCleanupScope::ProcessGroupBestEffort
    );
    assert!(executor.bind().is_ok());
}

#[tokio::test]
async fn run_captures_both_streams_exit_and_granted_environment() {
    // Arrange
    let (_directory, workspace) = workspace();
    let policy = policy(
        workspace,
        Grants {
            environment: vec![("MARKER".into(), "granted-value".into())],
            ..Grants::default()
        },
    );
    let command = command("printf \"$MARKER:$PWD\"; printf diagnostics >&2; exit 7");
    let mut process = UnsandboxedExecutor::without_isolation()
        .bind()
        .expect("binding");

    // Act
    process.prepare(&command, &policy).await.expect("prepare");
    process.start().await.expect("start");
    let (stdout, stderr, exit) = drive(&mut process).await;
    let cleanup = process.cleanup().await;

    // Assert
    assert_eq!(
        String::from_utf8_lossy(&stdout),
        format!("granted-value:{}", policy.workspace().display())
    );
    assert_eq!(stderr, b"diagnostics");
    assert_eq!(exit, MainExit::Code(7));
    assert_eq!(cleanup, Ok(()));
    assert_eq!(process.cleanup().await, Ok(()), "cleanup is idempotent");
}

#[tokio::test]
async fn signal_termination_is_reported_separately_from_codes() {
    // Arrange
    let (_directory, workspace) = workspace();
    let policy = policy(workspace, Grants::default());
    let command = command("kill -TERM $$");
    let mut process = UnsandboxedExecutor::without_isolation()
        .bind()
        .expect("binding");

    // Act
    process.prepare(&command, &policy).await.expect("prepare");
    process.start().await.expect("start");
    let (_, _, exit) = drive(&mut process).await;

    // Assert
    assert_eq!(exit, MainExit::Signal(15));
    assert_eq!(process.cleanup().await, Ok(()));
}

#[tokio::test]
async fn cleanup_terminates_a_running_process_group_and_start_failures_stay_typed() {
    // Arrange
    let (_directory, workspace) = workspace();
    let running = policy(workspace.clone(), Grants::default());
    let mut process = UnsandboxedExecutor::without_isolation()
        .bind()
        .expect("binding");
    process
        .prepare(&command("/bin/sleep 30"), &running)
        .await
        .expect("prepare");
    process.start().await.expect("start");
    let mut unstarted = UnsandboxedExecutor::without_isolation()
        .bind()
        .expect("binding");
    let mut missing = UnsandboxedExecutor::without_isolation()
        .bind()
        .expect("binding");
    let absent = workspace.join("missing-executable");
    missing
        .prepare(
            &ExecutionCommand::new(absent, vec![], ".".into()).expect("command"),
            &policy(workspace, Grants::default()),
        )
        .await
        .expect("prepare");

    // Act
    let started_at = Instant::now();
    let cleanup = process.cleanup().await;

    // Assert
    assert_eq!(cleanup, Ok(()));
    assert!(
        started_at.elapsed() < Duration::from_secs(5),
        "cleanup must not wait for the command deadline"
    );
    assert_eq!(unstarted.cleanup().await, Ok(()), "cleanup before start");
    assert_eq!(unstarted.start().await, Err(ExecutionError::Setup));
    assert_eq!(missing.start().await, Err(ExecutionError::Setup));
    assert_eq!(missing.cleanup().await, Ok(()));
}

#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn cleanup_recovers_when_an_exited_leader_leaves_a_zombie_only_group() {
    // Arrange
    let (mut process, _) = exited_process().await;

    // Act
    let cleanup = process.cleanup().await;
    // Reap the fixture even when running this regression against old code.
    if let Some(child) = &mut process.child {
        child.wait().await.expect("fixture reap");
    }

    // Assert
    assert_eq!(cleanup, Ok(()));
    assert_eq!(process.cleanup().await, Ok(()), "idempotent cleanup");
}

#[tokio::test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn reap_failure_remains_observable() {
    // Arrange: another owner stole the child status; cleanup must not turn
    // the unexpected wait failure into an acknowledged settlement.
    let (mut process, pid) = exited_process().await;
    assert!(
        waitpid(Some(pid), WaitOptions::NOHANG)
            .expect("external reap")
            .is_some()
    );

    // Act
    let cleanup = process.child.reap().await;

    // Assert
    assert_eq!(cleanup, Err(ExecutionError::Cleanup));
    assert!(process.group.is_some());
    assert!(process.child.is_some());
}

struct ScriptedGroup {
    calls: Vec<&'static str>,
    reap: Result<(), ExecutionError>,
    signals: VecDeque<Result<(), Errno>>,
}

#[async_trait]
impl GroupControl for ScriptedGroup {
    fn kill(&mut self, _: Pid) -> Result<(), Errno> {
        self.calls.push("kill");
        self.signals.pop_front().expect("expected signal")
    }

    async fn reap(&mut self) -> Result<(), ExecutionError> {
        self.calls.push("reap");
        self.reap
    }
}

#[tokio::test]
async fn permission_failures_reap_then_retry_without_ignoring_live_groups() {
    // Arrange
    let pid = Pid::from_raw(42).expect("fixture pid");
    let cleanup = Err(ExecutionError::Cleanup);
    for (signals, reap, expected, calls) in [
        (vec![Ok(())], Ok(()), Ok(()), vec!["kill"]),
        (vec![Err(Errno::SRCH)], Ok(()), Ok(()), vec!["kill"]),
        (vec![Err(Errno::INVAL)], Ok(()), cleanup, vec!["kill"]),
        (
            vec![Err(Errno::PERM), Ok(())],
            Ok(()),
            Ok(()),
            vec!["kill", "reap", "kill"],
        ),
        (
            vec![Err(Errno::PERM), Err(Errno::SRCH)],
            Ok(()),
            Ok(()),
            vec!["kill", "reap", "kill"],
        ),
        (
            vec![Err(Errno::PERM), Err(Errno::PERM)],
            Ok(()),
            cleanup,
            vec!["kill", "reap", "kill"],
        ),
        (
            vec![Err(Errno::PERM)],
            cleanup,
            cleanup,
            vec!["kill", "reap"],
        ),
    ] {
        let mut control = ScriptedGroup {
            calls: Vec::new(),
            reap,
            signals: signals.into(),
        };

        // Act
        let result = signal_group(&mut control, pid).await;

        // Assert
        assert_eq!(result, expected);
        assert_eq!(control.calls, calls);
    }
    let mut unstarted = None;
    assert_eq!(unstarted.reap().await, Ok(()));
}

/// Observes exit without reaping, making the macOS killpg race deterministic
/// rather than depending on output-flood scheduling.
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn exited_process() -> (UnsandboxedProcess, Pid) {
    let child = tokio::process::Command::new("/bin/sh")
        .args(["-c", "exit 0"])
        .process_group(0)
        .spawn()
        .expect("child");
    let group = child.id().expect("unreaped leader");
    let pid = Pid::from_raw(i32::try_from(group).expect("process identifier"))
        .expect("nonzero process identifier");
    let process = UnsandboxedProcess {
        child: Some(child),
        exit_delivered: false,
        group: Some(group),
        launch: None,
        quiescent: false,
        stderr: None,
        stdout: None,
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG,
        )
        .expect("observe exit without reaping")
        .is_none()
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("child becomes a zombie");

    (process, pid)
}

#[tokio::test]
async fn cleanup_signals_the_group_after_the_reaped_main_exit() {
    // Arrange
    let (_directory, workspace) = workspace();
    let policy = policy(workspace, Grants::default());
    let command = command("/bin/sleep 300 >/dev/null 2>&1 & printf %d $!");
    let mut process = UnsandboxedExecutor::without_isolation()
        .bind()
        .expect("binding");
    process.prepare(&command, &policy).await.expect("prepare");
    process.start().await.expect("start");
    let (stdout, _, exit) = drive(&mut process).await;
    let descendant = Pid::from_raw(
        String::from_utf8_lossy(&stdout)
            .trim()
            .parse()
            .expect("numeric descendant pid"),
    )
    .expect("nonzero descendant pid");
    assert_eq!(exit, MainExit::Code(0));
    assert_eq!(
        test_kill_process(descendant),
        Ok(()),
        "the stdio-detached descendant survives the reaped main exit"
    );

    // Act
    process.cleanup().await.expect("cleanup");

    // Assert
    let deadline = Instant::now() + Duration::from_secs(5);
    while test_kill_process(descendant) != Err(rustix::io::Errno::SRCH) {
        assert!(
            Instant::now() < deadline,
            "cleanup must terminate the detached descendant"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn dropping_a_running_process_kills_its_group() {
    // Arrange
    let mut child = tokio::process::Command::new("/bin/sh")
        .args(["-c", "/bin/sleep 300 >/dev/null 2>&1 & echo $!; wait"])
        .process_group(0)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("child");
    let group = child.id().expect("unreaped leader");
    let mut line = String::new();
    tokio::io::AsyncBufReadExt::read_line(
        &mut tokio::io::BufReader::new(child.stdout.take().expect("stdout")),
        &mut line,
    )
    .await
    .expect("descendant pid");
    let descendant = Pid::from_raw(line.trim().parse().expect("numeric descendant pid"))
        .expect("nonzero descendant pid");
    let process = UnsandboxedProcess {
        child: Some(child),
        exit_delivered: false,
        group: Some(group),
        launch: None,
        quiescent: false,
        stderr: None,
        stdout: None,
    };
    assert_eq!(test_kill_process(descendant), Ok(()));

    // Act
    drop(process);

    // Assert
    let deadline = Instant::now() + Duration::from_secs(5);
    while test_kill_process(descendant) != Err(Errno::SRCH) {
        assert!(
            Instant::now() < deadline,
            "dropping the process must kill its group"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn zero_capacity_buffers_are_rejected() {
    // Arrange
    let mut empty: [u8; 0] = [];
    let mut process = UnsandboxedExecutor::without_isolation()
        .bind()
        .expect("binding");

    // Act / Assert
    assert_eq!(
        process.next_event(&mut empty).await.err(),
        Some(ExecutionError::Process)
    );
}

#[tokio::test]
async fn unstarted_processes_report_typed_supervision_errors() {
    // Arrange
    let mut buffer = [0; 16];
    let mut process = UnsandboxedExecutor::without_isolation()
        .bind()
        .expect("binding");

    // Act / Assert
    assert_eq!(
        process.next_event(&mut buffer).await.err(),
        Some(ExecutionError::Process)
    );
}

#[test]
fn main_exit_maps_codes_signals_and_unavailable_statuses() {
    // Act / Assert
    assert_eq!(main_exit(ExitStatus::from_raw(0x0700)), MainExit::Code(7));
    assert_eq!(main_exit(ExitStatus::from_raw(9)), MainExit::Signal(9));
    assert_eq!(
        main_exit(ExitStatus::from_raw(0x137f)),
        MainExit::Unavailable
    );
}
