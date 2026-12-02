//! Bash consumes the shared supervisor over the selected executor and
//! retains its journal and control.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

#[cfg(feature = "native-sandbox")]
use super::contract::BashExecutor;
use super::contract::{
    Enforcement, ExecutionCommand, ExecutionControl, ExecutionError, ExecutionPolicy,
    ExecutionResult, Executor, Grants, Limits, MainExit, ReadScope, Termination,
};
#[cfg(feature = "native-sandbox")]
use super::native::Native;
use super::pipe_status::{PipeStatusProbe, take_statuses};
use super::supervisor::{Monotonic, Supervisor};
use crate::TurnError;
use crate::bash::{BashArguments, BashConfig, BashError, Capability};
use crate::command_journal::{
    CommandCleanupScope, CommandExit, CommandIntent, CommandOutcome, CommandTermination,
};
use crate::command_settlement::Commands;
use crate::reservation::WriteJournal;

/// `PATH` excluded commands search when the host grants none, instead of
/// Bash's compiled default, which ends in the working directory.
const DEFAULT_EXCLUDED_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// Variables of the harness process that excluded commands inherit, besides
/// `LC_*`: identity, locale, and terminal, which the host controls.
const EXCLUDED_HOST_VARIABLES: [&str; 5] = ["HOME", "USER", "LOGNAME", "LANG", "TERM"];

/// Variable that keeps Git from fetching a missing object from a promisor
/// remote, so `git status`, `git diff`, and `git log` never touch the network.
const NO_LAZY_FETCH_VARIABLE: &str = "GIT_NO_LAZY_FETCH";

pub(crate) struct BashTool {
    cleanup_scope: CommandCleanupScope,
    commands: Commands,
    configuration: BashConfig,
    /// Runs the commands the configuration lets leave the sandbox, its
    /// excluded programs and the commands the model asks to run outside it,
    /// without isolation; `None` when it lets none leave or isolates
    /// nothing.
    excluded: Option<Box<BashTool>>,
    executor: Arc<dyn Executor>,
    /// Host read grants followed by the system directories present on this
    /// host when the configuration grants them, resolved once per turn.
    external_reads: Vec<PathBuf>,
    journal: Option<WriteJournal>,
    root: PathBuf,
}

impl BashTool {
    pub(crate) fn new(
        configuration: BashConfig,
        root: PathBuf,
        commands: Commands,
        journal: Option<WriteJournal>,
    ) -> Result<Self, BashError> {
        if !configuration.snapshot.host_information {
            return Err(BashError::Unavailable);
        }
        #[cfg(feature = "native-sandbox")]
        let selected: Arc<dyn BashExecutor> = match &configuration.executor {
            Some(executor) => Arc::clone(executor),
            None => Arc::new(Native {
                configuration: configuration.clone(),
            }),
        };
        // Without the native sandbox, `BashConfig::for_executor` is the only
        // constructor, so the executor is always host-selected.
        #[cfg(not(feature = "native-sandbox"))]
        let selected = configuration
            .executor
            .clone()
            .ok_or(BashError::Unavailable)?;
        let cleanup_scope = selected.cleanup_scope();
        let supervisor =
            Supervisor::new(selected, Arc::new(Monotonic)).map_err(|_| BashError::Unavailable)?;
        let mut external_reads = configuration.snapshot.external_reads.clone();
        if configuration.snapshot.grants(Capability::SystemReads) {
            external_reads.extend(super::system::reads());
        }
        let leaves_sandbox = !configuration.snapshot.excluded_commands.is_empty()
            || configuration
                .snapshot
                .grants(Capability::UnsandboxedRequests);
        let excluded = (leaves_sandbox && configuration.enforcement() != Enforcement::None)
            .then(|| {
                Self::excluded_configuration(&configuration, &root).and_then(|excluded| {
                    Self::new(excluded, root.clone(), commands.clone(), journal.clone())
                })
            })
            .transpose()?
            .map(Box::new);

        Ok(Self {
            cleanup_scope,
            commands,
            configuration,
            excluded,
            executor: Arc::new(supervisor),
            external_reads,
            journal,
            root,
        })
    }

    /// Runs `arguments`: outside the sandbox when the configuration lets
    /// them leave it and `unsandboxed` says the approval handler allowed
    /// that, through the resolved executable of an excluded program, or
    /// else through the shell. A command whose source ends in a pipeline
    /// runs behind a [`PipeStatusProbe`]; an excluded program has no
    /// pipeline, and a shell outside the sandbox has no temporary directory
    /// for the probe.
    pub(crate) async fn execute(
        &self,
        arguments: &BashArguments,
        call_id: &str,
        unsandboxed: bool,
    ) -> Result<CommandOutcome, TurnError> {
        if let Some(excluded) = self.unsandboxed_tool(arguments, unsandboxed) {
            return match self.configuration.excluded_program(arguments.command()) {
                Some((executable, words)) => {
                    let words = words.into_iter().map(OsString::from).collect();

                    Box::pin(excluded.run(
                        executable.to_path_buf(),
                        words,
                        arguments,
                        call_id,
                        None,
                    ))
                    .await
                }
                None => Box::pin(excluded.execute(arguments, call_id, false)).await,
            };
        }
        // The probe's status file needs the turn's temporary directory.
        let probe = self
            .configuration
            .snapshot
            .temporary_directory
            .as_ref()
            .and_then(|_| PipeStatusProbe::for_command(arguments.command()));
        let source = probe.map_or_else(
            || arguments.command().to_string(),
            |probe| probe.wrap(arguments.command()),
        );
        let words = vec![
            "--noprofile".into(),
            "--norc".into(),
            "-c".into(),
            source.into(),
        ];

        // Commands are supervised in a boxed future, keeping each turn's
        // future small.
        Box::pin(self.run(
            self.configuration.snapshot.bash.clone(),
            words,
            arguments,
            call_id,
            probe,
        ))
        .await
    }

    /// Returns the exact argument vector `arguments` runs with outside the
    /// sandbox once approved, or `None` when they stay inside it: an
    /// excluded program's resolved executable and words, or else, for a
    /// command the model asks to run outside the sandbox, the configured
    /// Bash executable and its arguments.
    pub(crate) fn unsandboxed_command(&self, arguments: &BashArguments) -> Option<Vec<String>> {
        self.excluded.as_ref()?;
        if let Some((executable, words)) = self.configuration.excluded_program(arguments.command())
        {
            return Some(
                std::iter::once(executable.to_string_lossy().into_owned())
                    .chain(words)
                    .collect(),
            );
        }
        self.unsandboxed_reason(arguments)?;

        Some(vec![
            self.configuration
                .snapshot
                .bash
                .to_string_lossy()
                .into_owned(),
            "--noprofile".into(),
            "--norc".into(),
            "-c".into(),
            arguments.command().into(),
        ])
    }

    /// Returns the `outside_sandbox_reason` of `arguments` when this tool
    /// honours the model's requests to run commands outside the sandbox.
    pub(crate) fn unsandboxed_reason<'a>(&self, arguments: &'a BashArguments) -> Option<&'a str> {
        if !self.honours_unsandboxed_requests() {
            return None;
        }

        arguments.outside_sandbox_reason()
    }

    /// Returns whether the model may ask to run commands outside the
    /// sandbox: the configuration grants it, and its executor enforces
    /// isolation.
    pub(crate) fn honours_unsandboxed_requests(&self) -> bool {
        self.excluded.is_some()
            && self
                .configuration
                .snapshot
                .grants(Capability::UnsandboxedRequests)
    }

    /// Returns whether `arguments` runs under an executor that enforces
    /// isolation, so a failure can come from the sandbox.
    pub(crate) fn enforces(&self, arguments: &BashArguments, unsandboxed: bool) -> bool {
        self.configuration.enforcement() != Enforcement::None
            && self.unsandboxed_tool(arguments, unsandboxed).is_none()
    }

    /// Returns the unsandboxed tool when `arguments` leave the sandbox:
    /// the approval handler allowed it, and they name an excluded program
    /// or carry a request this tool honours.
    fn unsandboxed_tool(&self, arguments: &BashArguments, unsandboxed: bool) -> Option<&Self> {
        let excluded = self.excluded.as_deref().filter(|_| unsandboxed)?;

        (self
            .configuration
            .excluded_program(arguments.command())
            .is_some()
            || self.unsandboxed_reason(arguments).is_some())
        .then_some(excluded)
    }

    /// Returns the configuration excluded commands, and the commands the
    /// model asks to run outside the sandbox, run with: no isolation, no
    /// temporary directory, and only a host-controlled environment: a
    /// `PATH` without relative entries or directories commands can write,
    /// the identity and locale variables of the harness process, and the
    /// values passed for excluded commands.
    ///
    /// # Errors
    /// Returns [`BashError::InvalidPolicy`] when an excluded executable,
    /// the Bash executable of a configuration that grants unsandboxed
    /// requests, or an environment value lies inside the workspace, the
    /// temporary directory, a writable root, or a host cache, where a
    /// command could plant what it names.
    fn excluded_configuration(
        configuration: &BashConfig,
        root: &Path,
    ) -> Result<BashConfig, BashError> {
        let snapshot = &configuration.snapshot;
        let writable = std::iter::once(root.to_path_buf())
            .chain(snapshot.temporary_directory.iter().cloned())
            .chain(snapshot.writable_roots.iter().cloned())
            .chain(snapshot.host_cache_directories.iter().cloned())
            .chain(snapshot.host_cache_files.iter().cloned())
            .flat_map(|path| {
                let resolved = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());

                [path, resolved]
            })
            .collect::<Vec<_>>();
        let inside_writable = |path: &Path| writable.iter().any(|area| path.starts_with(area));
        // The configured shell is given as is; resolve it as a command
        // could reach it.
        let shell = snapshot
            .grants(Capability::UnsandboxedRequests)
            .then_some(&snapshot.bash);
        if snapshot
            .excluded_commands
            .values()
            .chain(shell)
            .any(|executable| {
                inside_writable(executable) || inside_writable(&resolve_nearest(executable))
            })
        {
            return Err(BashError::InvalidPolicy);
        }
        let host_path = configuration
            .environment
            .get("PATH")
            .map_or(DEFAULT_EXCLUDED_PATH, String::as_str);
        // A directory that does not exist yet could be created later inside
        // a writable place, so only existing ones are kept.
        let path = std::env::join_paths(std::env::split_paths(host_path).filter(|directory| {
            directory.is_absolute()
                && !inside_writable(directory)
                && std::fs::canonicalize(directory)
                    .is_ok_and(|resolved| resolved.is_dir() && !inside_writable(&resolved))
        }))
        .unwrap_or_default();
        // `std::env::vars` panics on a value that is not Unicode; skip those.
        let mut environment = std::env::vars_os()
            .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
            .filter(|(name, _)| {
                EXCLUDED_HOST_VARIABLES.contains(&name.as_str()) || name.starts_with("LC_")
            })
            .chain(configuration.excluded_environment.clone())
            .collect::<std::collections::BTreeMap<_, _>>();
        // A value naming a path commands can write would let them plant
        // what the unsandboxed program reads.
        if environment.values().any(|value| {
            std::env::split_paths(value).any(|entry| {
                entry.is_absolute()
                    && (inside_writable(&entry) || inside_writable(&resolve_nearest(&entry)))
            })
        }) {
            return Err(BashError::InvalidPolicy);
        }
        environment.insert("PATH".into(), path.to_string_lossy().into_owned());
        let mut excluded = configuration.unsandboxed();
        excluded.environment = environment;
        excluded.snapshot.environment_names = excluded.environment.keys().cloned().collect();
        excluded.snapshot.temporary_directory = None;

        Ok(excluded)
    }

    /// Runs `executable` with `words`, recording `arguments`' command, not
    /// the words; the capture omits the text of the `probe` the words run
    /// behind.
    async fn run(
        &self,
        executable: PathBuf,
        words: Vec<OsString>,
        arguments: &BashArguments,
        call_id: &str,
        probe: Option<PipeStatusProbe>,
    ) -> Result<CommandOutcome, TurnError> {
        let configuration = &self.configuration.snapshot;
        let policy = ExecutionPolicy::new(
            self.root.clone(),
            vec![self.root.join(".git")],
            self.grants(),
        )
        .map_err(|_| BashError::InvalidPolicy)?;
        let command = ExecutionCommand::new(executable, words, ".".into())
            .map_err(|_| BashError::InvalidArguments)?;
        let limits = Limits::new(
            Instant::now(),
            configuration.timeout,
            configuration.capture_bytes,
        )
        .map_err(|_| BashError::InvalidPolicy)?
        .with_pipe_status(probe);
        let prepared = self
            .executor
            .prepare(command, policy, limits)
            .map_err(|_| BashError::Unavailable)?;
        let control: Arc<dyn ExecutionControl> = prepared.control.into();
        let _cancellation = Cancel(Arc::clone(&control));
        let operation = self.commands.register(control, self.journal.clone());
        let lease = self.commands.retain();
        let intent = CommandIntent {
            call_id: call_id.into(),
            command: arguments.command().into(),
            policy: self.configuration.fingerprint(),
            workspace: self.root.clone(),
        };
        let cleanup_scope = self.cleanup_scope;
        let journal = self.journal.clone();
        let status_file = probe
            .zip(configuration.temporary_directory.as_deref())
            .map(|(probe, directory)| probe.status_file(directory));
        tokio::spawn(async move {
            let _lease = lease;
            let id = match journal.as_ref() {
                Some(journal) => Some(journal.command_intent(&intent).await.map_err(|source| {
                    TurnError::CommandJournal {
                        outcome: None,
                        source: Box::new(source),
                    }
                })?),
                None => None,
            };
            operation.admitted(id);
            let mut result = prepared.execution.run().await;
            let mut outcome = command_outcome(&mut result, cleanup_scope);
            if let Some(status_file) = status_file {
                let exit_code = outcome.exit.exit_code;
                outcome.exit.pipe_status =
                    tokio::task::spawn_blocking(move || take_statuses(&status_file, exit_code))
                        .await
                        .unwrap_or_default();
            }
            operation.observed(outcome.clone());
            operation
                .persist()
                .await
                .map_err(|source| TurnError::CommandJournal {
                    outcome: Some(Box::new(outcome.clone())),
                    source: Box::new(source),
                })?;
            if outcome.cleanup_failed || outcome.execution_failure.is_some() {
                return Err(TurnError::CommandFailed {
                    outcome: Box::new(outcome),
                });
            }

            Ok(outcome)
        })
        .await
        .map_err(|_| BashError::Execution)?
    }

    /// Returns the grants this tool's configuration gives each command: its
    /// granted environment, which never lets Git fetch a missing object, and
    /// its temporary directory.
    fn grants(&self) -> Grants {
        let configuration = &self.configuration.snapshot;

        Grants {
            environment: self
                .configuration
                .environment
                .iter()
                .filter(|(name, _)| name.as_str() != NO_LAZY_FETCH_VARIABLE)
                .map(|(name, value)| (OsString::from(name), OsString::from(value)))
                .chain([(OsString::from(NO_LAZY_FETCH_VARIABLE), OsString::from("1"))])
                .chain(
                    configuration
                        .temporary_directory
                        .iter()
                        .map(|path| (OsString::from("TMPDIR"), path.clone().into_os_string())),
                )
                .collect(),
            external_reads: self.external_reads.clone(),
            host_cache_directories: configuration.host_cache_directories.clone(),
            host_cache_files: configuration.host_cache_files.clone(),
            host_cache_pins: self.configuration.host_cache_pins.clone(),
            host_information: configuration.host_information,
            network: configuration.grants(Capability::Network),
            hidden_paths: configuration.hidden_paths.clone(),
            read_scope: if configuration.grants(Capability::FullDiskRead) {
                ReadScope::FullDisk
            } else {
                ReadScope::Granted
            },
            temporary_directory: configuration.temporary_directory.clone(),
            unix_sockets: configuration.unix_sockets.clone(),
            workspace_writes: configuration.workspace_writes.clone(),
            writable_roots: configuration.writable_roots.clone(),
        }
    }
}

/// Returns `path` with its nearest existing ancestor resolved, links, `..`,
/// and the file system's own letter case included, followed by the rest of
/// it, so a path that does not exist yet still compares as where it would
/// be created.
fn resolve_nearest(path: &Path) -> PathBuf {
    path.ancestors()
        .find_map(|ancestor| {
            let base = std::fs::canonicalize(ancestor).ok()?;

            Some(
                path.strip_prefix(ancestor)
                    .unwrap_or(Path::new(""))
                    .components()
                    .fold(base, |resolved, part| resolved.join(part)),
            )
        })
        // `/` always resolves, so an absolute path never reaches this.
        .unwrap_or_default()
}

struct Cancel(Arc<dyn ExecutionControl>);

impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Normalizes `result` once its streams ended.
fn command_outcome(
    result: &mut ExecutionResult,
    cleanup_scope: CommandCleanupScope,
) -> CommandOutcome {
    result.output.finish();
    let stdout = result.output.stdout();
    let stderr = result.output.stderr();
    let exit_code = if let MainExit::Code(code) = result.main_exit {
        Some(code)
    } else {
        None
    };
    let signal = if let MainExit::Signal(signal) = result.main_exit {
        Some(signal)
    } else {
        None
    };

    CommandOutcome {
        cleanup_failed: result.cleanup_failure.is_some(),
        cleanup_scope,
        execution_failure: result.execution_failure.map(|error| match error {
            ExecutionError::Unsupported => BashError::Unavailable,
            ExecutionError::Setup | ExecutionError::Process | ExecutionError::Supervision => {
                BashError::Execution
            }
            ExecutionError::Cleanup | ExecutionError::CleanupUnconfirmed => BashError::Cleanup,
        }),
        exit: CommandExit::new(exit_code, signal).with_termination(match result.termination {
            Termination::Completed => CommandTermination::Completed,
            Termination::Deadline => CommandTermination::Deadline,
            Termination::Cancelled => CommandTermination::Cancelled,
            Termination::Failed => CommandTermination::Failed,
        }),
        stderr: String::from_utf8_lossy(&stderr.head).into_owned(),
        stderr_omitted_bytes: stderr.omitted_bytes,
        stderr_tail: String::from_utf8_lossy(&stderr.tail).into_owned(),
        stdout: String::from_utf8_lossy(&stdout.head).into_owned(),
        stdout_omitted_bytes: stdout.omitted_bytes,
        stdout_tail: String::from_utf8_lossy(&stdout.tail).into_owned(),
        truncated: result.output.truncated(),
    }
}

#[cfg(test)]
#[path = "tool_test.rs"]
mod tests;
