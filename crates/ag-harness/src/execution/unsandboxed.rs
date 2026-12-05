//! Explicitly selected Bash execution without OS-level isolation.

use std::os::unix::process::ExitStatusExt;
use std::process::Stdio;

use async_trait::async_trait;
use rustix::process::{Pid, Signal, kill_process_group};
use tokio::process::{Child, ChildStderr, ChildStdout};

use super::contract::{
    BashExecutor, BashProcess, Enforcement, ExecutionCommand, ExecutionError, ExecutionPolicy,
    MainExit, ProcessEvent,
};
use super::output;
use crate::command_journal::CommandCleanupScope;

/// Bash executor that runs commands with no isolation of its own, for hosts
/// that already execute inside a container, VM, or equivalent boundary.
///
/// The executor applies only launch configuration: the policy working
/// directory and the granted environment. It enforces no filesystem, network,
/// host-information, or Git-metadata boundary, and read or write grants are
/// not checked. The harness still validates policy values, persists command
/// intent before spawning, and supervises the deadline and output budget.
/// The harness also runs native configurations through it where the native
/// sandbox cannot run, unless the host chose
/// `crate::sandbox::IfUnavailable::Refuse`, and reports each such run.
pub struct UnsandboxedExecutor(());

impl UnsandboxedExecutor {
    /// Constructs the executor. The name states the contract: commands run
    /// with the harness process's own operating-system access.
    #[must_use]
    pub fn without_isolation() -> Self {
        Self(())
    }
}

impl BashExecutor for UnsandboxedExecutor {
    fn identity(&self) -> &'static str {
        "unsandboxed"
    }

    fn enforcement(&self) -> Enforcement {
        Enforcement::None
    }

    fn cleanup_scope(&self) -> CommandCleanupScope {
        CommandCleanupScope::ProcessGroupBestEffort
    }

    fn bind(&self) -> Result<Box<dyn BashProcess>, ExecutionError> {
        Ok(Box::new(UnsandboxedProcess {
            child: None,
            exit_delivered: false,
            group: None,
            launch: None,
            quiescent: false,
            stderr: None,
            stdout: None,
        }))
    }
}

struct UnsandboxedProcess {
    child: Option<Child>,
    exit_delivered: bool,
    group: Option<u32>,
    launch: Option<tokio::process::Command>,
    quiescent: bool,
    stderr: Option<ChildStderr>,
    stdout: Option<ChildStdout>,
}

#[async_trait]
impl BashProcess for UnsandboxedProcess {
    async fn prepare(
        &mut self,
        command: &ExecutionCommand,
        policy: &ExecutionPolicy,
    ) -> Result<(), ExecutionError> {
        let mut launch = tokio::process::Command::new(command.executable());
        launch
            .args(command.arguments())
            .current_dir(policy.workspace().join(command.directory()))
            .env_clear()
            .envs(policy.environment())
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        self.launch = Some(launch);

        Ok(())
    }

    async fn start(&mut self) -> Result<(), ExecutionError> {
        let mut launch = self.launch.take().ok_or(ExecutionError::Setup)?;
        let mut child = launch.spawn().map_err(|_| ExecutionError::Setup)?;
        // The spawned leader is its own process group. Its identifier must
        // survive the reap in `next_event`, where the child stops reporting
        // one, so cleanup can still signal detached descendants.
        self.group = child.id();
        self.stdout = child.stdout.take();
        self.stderr = child.stderr.take();
        self.child = Some(child);

        Ok(())
    }

    async fn next_event(&mut self, buffer: &mut [u8]) -> Result<ProcessEvent, ExecutionError> {
        let capacity = buffer.len().min(4096);
        if capacity == 0 {
            return Err(ExecutionError::Process);
        }
        if self.exit_delivered && !self.quiescent {
            // The process-group scope is best effort: the main exit is the
            // only completion this executor can acknowledge.
            self.quiescent = true;

            return Ok(ProcessEvent::Quiescent);
        }
        tokio::select! {
            result = output::next_event(&mut self.stdout, &mut self.stderr, buffer), if self.stdout.is_some() || self.stderr.is_some() => result,
            status = async { self.child.as_mut().ok_or(ExecutionError::Process)?.wait().await.map_err(|_| ExecutionError::Process) }, if self.child.is_some() && !self.exit_delivered => {
                self.exit_delivered = true;
                Ok(ProcessEvent::MainExit(main_exit(status?)))
            }
            // Driving an unstarted or fully acknowledged process disables
            // every branch; report a typed error instead of a select panic.
            else => Err(ExecutionError::Process)
        }
    }

    async fn cleanup(&mut self) -> Result<(), ExecutionError> {
        self.launch = None;
        self.stdout = None;
        self.stderr = None;
        if let Some(id) = self.group {
            let pid = Pid::from_raw(i32::try_from(id).map_err(|_| ExecutionError::Cleanup)?)
                .ok_or(ExecutionError::Cleanup)?;
            signal_group(&mut self.child, pid).await?;
            self.group = None;
        }
        if let Some(child) = &mut self.child {
            child.wait().await.map_err(|_| ExecutionError::Cleanup)?;
            self.child = None;
        }

        Ok(())
    }
}

impl Drop for UnsandboxedProcess {
    /// Kills the process group of a command dropped before its cleanup ran,
    /// such as one a host abandons at its shutdown deadline, so the group
    /// does not outlive the host. Only a leader not yet reaped keeps the
    /// group identifier from being reused, so a group whose leader was
    /// reaped is left to `cleanup`.
    fn drop(&mut self) {
        if let (Some(group), Some(child)) = (self.group, &self.child)
            && child.id().is_some()
            && let Some(pid) = i32::try_from(group).ok().and_then(Pid::from_raw)
        {
            let _ = kill_process_group(pid, Signal::KILL);
        }
    }
}

/// Signals the saved group even after reaping its leader. A macOS group
/// containing only an exiting/zombie leader can reject killpg with EPERM.
/// Waiting and retrying distinguishes that race from a live permission
/// failure; the supervisor's existing cleanup deadline bounds the wait.
async fn signal_group(control: &mut impl GroupControl, pid: Pid) -> Result<(), ExecutionError> {
    let mut signal = control.kill(pid);
    if signal == Err(rustix::io::Errno::PERM) {
        control.reap().await?;
        signal = control.kill(pid);
    }
    match signal {
        Ok(()) | Err(rustix::io::Errno::SRCH) => Ok(()),
        Err(_) => Err(ExecutionError::Cleanup),
    }
}

/// Process operations injected for deterministic cleanup ordering and errors.
#[async_trait]
trait GroupControl: Send {
    fn kill(&mut self, pid: Pid) -> rustix::io::Result<()>;
    async fn reap(&mut self) -> Result<(), ExecutionError>;
}

#[async_trait]
impl GroupControl for Option<Child> {
    fn kill(&mut self, pid: Pid) -> rustix::io::Result<()> {
        kill_process_group(pid, Signal::KILL)
    }

    async fn reap(&mut self) -> Result<(), ExecutionError> {
        if let Some(child) = self {
            child.wait().await.map_err(|_| ExecutionError::Cleanup)?;
        }

        Ok(())
    }
}

fn main_exit(status: std::process::ExitStatus) -> MainExit {
    status.code().map_or_else(
        || {
            status
                .signal()
                .map_or(MainExit::Unavailable, MainExit::Signal)
        },
        MainExit::Code,
    )
}

#[cfg(test)]
#[path = "unsandboxed_test.rs"]
mod tests;
