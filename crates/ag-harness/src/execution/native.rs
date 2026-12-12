//! Native resource ownership beneath the shared, cancellation-safe supervisor.

use std::fs::Metadata;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use async_trait::async_trait;
use rustix::process::{Pid, Signal, kill_process_group};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::{Child, ChildStderr, ChildStdout};

use super::contract::{
    BashExecutor, BashProcess, Enforcement, ExecutionAccess, ExecutionCommand, ExecutionError,
    ExecutionPolicy, MainExit, ProcessEvent,
};
use super::output;
use super::wire::{Launch, Notice};
use crate::bash::{BashConfig, Capability, HostCachePin};
use crate::command_journal::CommandCleanupScope;
use crate::sandbox::SandboxUnavailableReason;

pub(super) struct Native {
    pub(super) configuration: BashConfig,
}

impl Native {
    fn bind_for_platform(&self, platform: &str) -> Result<Box<dyn BashProcess>, ExecutionError> {
        if !matches!(platform, "linux" | "macos") {
            return Err(ExecutionError::Unsupported);
        }

        Ok(Box::new(NativeProcess {
            child: None,
            configuration: self.configuration.clone(),
            encoded: Vec::new(),
            finished: false,
            input: None,
            notice: Vec::new(),
            stderr: None,
            stdout: None,
        }))
    }
}

impl BashExecutor for Native {
    fn identity(&self) -> &str {
        crate::bash::NATIVE_EXECUTOR
    }

    fn enforcement(&self) -> Enforcement {
        crate::bash::NATIVE_ENFORCEMENT
    }

    fn supports_hidden_paths(&self) -> bool {
        true
    }

    fn cleanup_scope(&self) -> CommandCleanupScope {
        #[cfg(target_os = "linux")]
        let scope = CommandCleanupScope::PidNamespace;
        #[cfg(not(target_os = "linux"))]
        let scope = CommandCleanupScope::ProcessGroupBestEffort;

        scope
    }

    fn bind(&self) -> Result<Box<dyn BashProcess>, ExecutionError> {
        self.bind_for_platform(std::env::consts::OS)
    }
}

/// Host facts the native availability check depends on.
#[derive(Clone)]
pub(crate) struct Host {
    /// Whether the kernel enforces Landlock write grants (Linux only).
    pub(crate) landlock: bool,
    /// Operating system, as [`std::env::consts::OS`] names it.
    pub(crate) platform: &'static str,
    /// The Seatbelt front end (macOS only).
    pub(crate) seatbelt: PathBuf,
    /// Whether the sandbox confines Unix-socket grants to their paths: on
    /// macOS always, on Linux where Landlock can.
    pub(crate) unix_sockets: bool,
}

impl Host {
    /// Returns the facts of the host this process runs on.
    pub(crate) fn current() -> Self {
        #[cfg(target_os = "linux")]
        let (landlock, unix_sockets) = {
            let abi = super::landlock::abi();
            (
                super::landlock::validate_write_grants(1, abi).is_ok(),
                super::landlock::confines_unix_sockets(abi),
            )
        };
        #[cfg(not(target_os = "linux"))]
        let (landlock, unix_sockets) = (false, cfg!(target_os = "macos"));

        Self {
            landlock,
            platform: std::env::consts::OS,
            seatbelt: PathBuf::from(SEATBELT),
            unix_sockets,
        }
    }

    /// Returns whether this host's sandbox can honor Unix-socket grants in
    /// a policy that does (`network`) or does not grant network access.
    /// Linux opens Unix-domain sockets only without the network grant: the
    /// shared network namespace would let commands listen on abstract
    /// names host programs connect to, such as an X server's.
    pub(crate) fn allows_unix_sockets(&self, network: bool) -> bool {
        self.unix_sockets && !(network && self.platform == "linux")
    }
}

/// Returns the Unix-socket grants a launch carries on a host that can
/// (`confined`) or cannot honor them for its policy. Otherwise every
/// Unix-domain socket stays closed, and the harness warns or refuses the
/// turn before any command runs.
fn launch_sockets(sockets: Vec<PathBuf>, confined: bool) -> Vec<PathBuf> {
    if confined { sockets } else { Vec::new() }
}

/// Executables a native sandbox launch goes through once checked.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NativeLaunch {
    /// Bubblewrap on Linux; `None` on macOS.
    pub(crate) bubblewrap: Option<PathBuf>,
    /// Helper executable the launch starts.
    pub(crate) launcher: PathBuf,
}

/// Checks, before any command, that the native sandbox can run
/// `configuration`'s commands in `workspace` on `host` through `helper`.
/// It runs the configured Bash once inside an empty Seatbelt profile on
/// macOS, which fails inside another sandbox, and inside fresh Bubblewrap
/// namespaces on Linux, which fails where unprivileged user namespaces are
/// disabled. It checks whether the sandbox can start, not the policy: a
/// Bash or grant the launch rejects still fails each command closed.
///
/// # Errors
/// Returns what is missing for the native sandbox to run.
pub(crate) async fn probe(
    configuration: &BashConfig,
    helper: Option<&Path>,
    workspace: &Path,
    host: Host,
) -> Result<NativeLaunch, SandboxUnavailableReason> {
    if !matches!(host.platform, "linux" | "macos") {
        return Err(SandboxUnavailableReason::UnsupportedPlatform);
    }
    let launcher = helper.ok_or(SandboxUnavailableReason::HelperMissing)?;
    validate_executable(&LocalInspection, launcher, workspace)
        .await
        .map_err(|_| SandboxUnavailableReason::HelperUntrusted)?;
    let launcher = launcher.to_path_buf();
    let bash = &configuration.snapshot.bash;
    // A Bash the launch rejects cannot tell whether the sandbox starts; its
    // commands fail closed at launch instead of running unsandboxed.
    let trial = validate_executable(&LocalInspection, bash, workspace)
        .await
        .is_ok();
    if host.platform == "macos" {
        validate_executable(&LocalInspection, &host.seatbelt, workspace)
            .await
            .map_err(|_| SandboxUnavailableReason::SeatbeltMissing)?;
        let mut seatbelt = tokio::process::Command::new(&host.seatbelt);
        seatbelt
            .args(["-p", "(version 1)(allow default)"])
            .arg(bash);
        if trial && !runs(seatbelt).await {
            return Err(SandboxUnavailableReason::SeatbeltUnavailable);
        }

        return Ok(NativeLaunch {
            bubblewrap: None,
            launcher,
        });
    }
    let snapshot = &configuration.snapshot;
    let writes = !snapshot.workspace_writes.is_empty()
        || !snapshot.writable_roots.is_empty()
        || !snapshot.host_cache_directories.is_empty()
        || !snapshot.host_cache_files.is_empty()
        || snapshot.temporary_directory.is_some();
    if !host.landlock && writes {
        return Err(SandboxUnavailableReason::LandlockUnavailable);
    }
    let bubblewrap = configuration
        .snapshot
        .linux_bubblewrap
        .clone()
        .unwrap_or_else(|| PathBuf::from(DEFAULT_BUBBLEWRAP));
    validate_executable(&LocalInspection, &bubblewrap, workspace)
        .await
        .map_err(|_| SandboxUnavailableReason::BubblewrapMissing)?;
    let mut namespaces = tokio::process::Command::new(&bubblewrap);
    namespaces
        .args([
            "--unshare-all",
            "--uid",
            "0",
            "--gid",
            "0",
            "--die-with-parent",
            "--ro-bind",
            "/",
            "/",
            "--",
        ])
        .arg(bash);
    if trial && !runs(namespaces).await {
        return Err(SandboxUnavailableReason::UserNamespacesUnavailable);
    }

    Ok(NativeLaunch {
        bubblewrap: Some(bubblewrap),
        launcher,
    })
}

/// Returns whether `command`, which wraps Bash, runs Bash's no-op command
/// successfully within [`PROBE_TIMEOUT`].
async fn runs(mut command: tokio::process::Command) -> bool {
    command
        .args(["--noprofile", "--norc", "-c", ":"])
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    matches!(
        tokio::time::timeout(PROBE_TIMEOUT, command.status()).await,
        Ok(Ok(status)) if status.success()
    )
}

/// Bubblewrap the Linux sandbox uses when the configuration names none.
const DEFAULT_BUBBLEWRAP: &str = "/usr/bin/bwrap";

/// Longest wait for the sandbox's trial run; a stalled sandbox counts as
/// unavailable.
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// The macOS Seatbelt front end, which the operating system ships.
const SEATBELT: &str = "/usr/bin/sandbox-exec";

struct NativeProcess {
    child: Option<Child>,
    configuration: BashConfig,
    encoded: Vec<u8>,
    finished: bool,
    input: Option<BufReader<UnixStream>>,
    notice: Vec<u8>,
    stderr: Option<ChildStderr>,
    stdout: Option<ChildStdout>,
}

/// Filesystem access one command launches with, resolved by
/// [`NativeProcess::prepare`].
#[derive(Default)]
struct Access {
    external_reads: Vec<PathBuf>,
    git_metadata: Vec<PathBuf>,
    /// Resolved hidden paths, the built-in ones included.
    hidden_paths: Vec<PathBuf>,
    /// Unix-domain sockets, resolved when configured.
    unix_sockets: Vec<PathBuf>,
    /// `(device, inode)` identity of each of [`Self::write_files`].
    write_file_nodes: Vec<(u64, u64)>,
    /// Resolved host cache files whose contents commands may write.
    write_files: Vec<PathBuf>,
    write_nodes: Vec<(u64, u64)>,
    writes: Vec<PathBuf>,
}

impl NativeProcess {
    fn launch(
        &self,
        command: &ExecutionCommand,
        policy: &ExecutionPolicy,
        access: Access,
    ) -> Result<Launch, ExecutionError> {
        let arguments = command
            .arguments()
            .iter()
            .map(|value| {
                value
                    .to_str()
                    .map(str::to_owned)
                    .ok_or(ExecutionError::Setup)
            })
            .collect::<Result<_, _>>()?;
        Ok(Launch {
            arguments,
            directory: policy.workspace().join(command.directory()),
            environment: policy
                .environment()
                .iter()
                .map(|(name, value)| {
                    Ok((
                        name.to_str().ok_or(ExecutionError::Setup)?.to_owned(),
                        value.to_str().ok_or(ExecutionError::Setup)?.to_owned(),
                    ))
                })
                .collect::<Result<_, ExecutionError>>()?,
            executable: command.executable().to_path_buf(),
            external_reads: access.external_reads,
            git_metadata: access.git_metadata,
            host_information: policy.exposes_host_information(),
            launcher: self
                .configuration
                .snapshot
                .launcher
                .clone()
                .ok_or(ExecutionError::Unsupported)?,
            linux_bubblewrap: self.configuration.snapshot.linux_bubblewrap.clone(),
            network: policy.allows_network(),
            hidden_paths: access.hidden_paths,
            read_scope: policy.read_scope(),
            system: self.configuration.snapshot.grants(Capability::SystemReads),
            unix_sockets: launch_sockets(
                access.unix_sockets,
                Host::current().allows_unix_sockets(policy.allows_network()),
            ),
            workspace: policy.workspace().to_path_buf(),
            write_file_nodes: access.write_file_nodes,
            write_files: access.write_files,
            write_nodes: access.write_nodes,
            writes: access.writes,
        })
    }
}

/// Resolves what one command may access without inspecting the contents of
/// any granted directory: every check is path-level, so its cost does not
/// grow with the workspace or the grants. The sandboxes resolve links at
/// access time, against the granted paths.
///
/// # Errors
/// Returns [`ExecutionError::Unsupported`] for a grant the sandbox cannot
/// honor: a missing path, a read grant overlapping the workspace, a write
/// grant that is not a directory under its own name, a temporary directory
/// or writable root overlapping the workspace or its Git metadata, a
/// writable root that is `/` or contains the home directory, a hidden path
/// containing the workspace, or a Unix-socket grant naming something else.
async fn resolve_access(
    files: &dyn Inspection,
    policy: &ExecutionPolicy,
) -> Result<Access, ExecutionError> {
    let workspace = policy.workspace();
    let repository = git_directories(files, workspace).await?;
    let mut access = Access {
        git_metadata: policy.git_metadata().to_vec(),
        ..Access::default()
    };
    for read in policy.external_reads() {
        let target = files
            .canonicalize(read)
            .await
            .map_err(|_| ExecutionError::Unsupported)?;
        let parent = files
            .canonicalize(read.parent().ok_or(ExecutionError::Unsupported)?)
            .await
            .map_err(|_| ExecutionError::Unsupported)?;
        if overlaps(&target, workspace)
            || parent.starts_with(workspace)
            || overlaps(read, workspace)
        {
            return Err(ExecutionError::Unsupported);
        }
        access.external_reads.push(read.clone());
        if target != *read {
            access.external_reads.push(target);
        }
    }
    if let Some(repository) = &repository {
        for directory in [&repository.admin, &repository.common] {
            access.git_metadata.push(directory.clone());
            if !directory.starts_with(workspace) {
                access.external_reads.push(directory.clone());
            }
        }
    }
    for write in policy.workspace_writes() {
        let path = workspace.join(write);
        let (canonical, node) = directory_identity(files, &path).await?;
        if canonical != path {
            return Err(ExecutionError::Unsupported);
        }
        // Both platforms keep a repository at the top of each write grant
        // read-only; macOS also keeps a missing one from being created.
        access.git_metadata.push(canonical.join(".git"));
        access.writes.push(canonical);
        access.write_nodes.push(node);
    }
    if let Some(temporary) = policy.temporary_directory() {
        let (canonical, node) = root_identity(files, temporary).await?;
        if overlaps(&canonical, workspace)
            || !allowed_temporary_directory(&canonical, &homes(files, policy).await?)
            || access
                .git_metadata
                .iter()
                .any(|git| overlaps(&canonical, git))
        {
            return Err(ExecutionError::Unsupported);
        }
        access.writes.push(canonical);
        access.write_nodes.push(node);
    }
    resolve_outside_grants(files, policy, &mut access).await?;

    Ok(access)
}

/// Resolves the grants outside the workspace that coding sessions add:
/// writable roots, hidden paths, and Unix-domain sockets.
async fn resolve_outside_grants(
    files: &dyn Inspection,
    policy: &ExecutionPolicy,
    access: &mut Access,
) -> Result<(), ExecutionError> {
    let workspace = policy.workspace();
    let homes = homes(files, policy).await?;
    for root in policy.writable_roots() {
        let (canonical, node) = root_identity(files, root).await?;
        // Overlapping the workspace also rules out `/`. A root must not
        // overlap the temporary directory or another root either: only each
        // grant's own path stays in place, so the directories between two
        // nested grants could be moved to redirect the inner one.
        if !allowed_root(&canonical, &homes)
            || overlaps(&canonical, workspace)
            || access
                .git_metadata
                .iter()
                .chain(&access.writes)
                .any(|denied| overlaps(&canonical, denied))
        {
            return Err(ExecutionError::Unsupported);
        }
        access.writes.push(canonical);
        access.write_nodes.push(node);
    }
    // A hidden path inside a writable directory could be read after
    // renaming one of its parents.
    for path in policy.hidden_paths() {
        let resolved = resolve_hidden(files, path).await;
        if workspace.starts_with(&resolved)
            || access
                .writes
                .iter()
                .any(|write| resolved.starts_with(write))
        {
            return Err(ExecutionError::Unsupported);
        }
        access.hidden_paths.push(resolved);
    }
    // The credential stores full-disk reads hide; host caches must stay
    // clear of them even where reads are narrower.
    let mut stores = Vec::new();
    if policy.allows_full_disk_read() || has_host_caches(policy) {
        // A built-in store inside the workspace or a writable directory,
        // such as a `CARGO_HOME` in the temporary directory, belongs to
        // the session.
        for path in builtin_hidden_paths(files, policy, &homes).await? {
            let resolved = resolve_hidden(files, &path).await;
            if workspace.starts_with(&resolved) {
                return Err(ExecutionError::Unsupported);
            }
            let session_owned = resolved.starts_with(workspace)
                || access
                    .writes
                    .iter()
                    .any(|write| resolved.starts_with(write));
            if !session_owned {
                stores.push(resolved);
            }
        }
    }
    if policy.allows_full_disk_read() {
        access.hidden_paths.extend(stores.iter().cloned());
    }
    // Sockets were resolved when configured; one a command could replace
    // would widen the grant.
    for socket in policy.unix_sockets() {
        if socket.starts_with(workspace)
            || access.writes.iter().any(|write| socket.starts_with(write))
        {
            return Err(ExecutionError::Unsupported);
        }
        access.unix_sockets.push(socket.clone());
    }
    if has_host_caches(policy) {
        let protected = access
            .hidden_paths
            .iter()
            .chain(&stores)
            .cloned()
            .collect::<Vec<_>>();
        resolve_host_caches(files, policy, &homes, &protected, access).await?;
    }

    Ok(())
}

/// Resolves the host cache grants, the narrow exception to keeping writes
/// out of home directories, after every other grant, so each is checked
/// against all of them and against `protected`, the hidden paths and
/// credential stores.
///
/// # Errors
/// Returns [`ExecutionError::Unsupported`] for a host cache that is missing
/// or of the wrong type, or that [`HostCacheLimits::allows`] refuses.
async fn resolve_host_caches(
    files: &dyn Inspection,
    policy: &ExecutionPolicy,
    homes: &[PathBuf],
    protected: &[PathBuf],
    access: &mut Access,
) -> Result<(), ExecutionError> {
    let mut program_directories = Vec::new();
    for directory in variable_paths(files, policy, "PATH").await {
        program_directories.push(resolve_hidden(files, &directory).await);
    }
    let mut limits = HostCacheLimits {
        homes,
        program_directories,
        protected,
        taken: std::iter::once(policy.workspace())
            .chain(access.writes.iter().map(PathBuf::as_path))
            .chain(access.git_metadata.iter().map(PathBuf::as_path))
            .chain(access.unix_sockets.iter().map(PathBuf::as_path))
            .map(Path::to_path_buf)
            .collect(),
    };
    let pins = policy.host_cache_pins();
    for (index, directory) in policy.host_cache_directories().iter().enumerate() {
        let (canonical, node) = root_identity(files, directory).await?;
        // A cache inside a home cannot contain it; the check is for the
        // home itself and its ancestors, such as `/home`.
        if !pinned(pins.directories.get(index), &canonical, node)
            || homes.iter().any(|home| home.starts_with(&canonical))
            || !limits.claim(&canonical)
        {
            return Err(ExecutionError::Unsupported);
        }
        access.writes.push(canonical);
        access.write_nodes.push(node);
    }
    for (index, file) in policy.host_cache_files().iter().enumerate() {
        let canonical = files
            .canonicalize(file)
            .await
            .map_err(|_| ExecutionError::Unsupported)?;
        let metadata = files
            .metadata(&canonical)
            .await
            .map_err(|_| ExecutionError::Unsupported)?;
        let node = (metadata.dev(), metadata.ino());
        // Writing a file with another link would write that name too.
        if !names_itself(files, file, &canonical).await
            || !pinned(pins.files.get(index), &canonical, node)
            || !metadata.is_file()
            || metadata.nlink() != 1
            || !limits.claim(&canonical)
        {
            return Err(ExecutionError::Unsupported);
        }
        access.write_files.push(canonical);
        access.write_file_nodes.push(node);
    }

    Ok(())
}

/// Returns whether a host cache, resolved now to `canonical` with
/// `(device, inode)` identity `node`, is still what `pin` recorded when it
/// was granted, so a command that replaced it cannot redirect the grant.
fn pinned(pin: Option<&HostCachePin>, canonical: &Path, node: (u64, u64)) -> bool {
    pin.is_some_and(|pin| pin.resolved == canonical && pin.node == node)
}

/// What a resolved host cache must stay clear of.
struct HostCacheLimits<'a> {
    /// The home directories, whose own system-directory overlap is allowed.
    homes: &'a [PathBuf],
    /// The resolved directories on the `PATH` of the harness and the
    /// commands, where planted programs would run.
    program_directories: Vec<PathBuf>,
    /// Hidden paths and credential stores.
    protected: &'a [PathBuf],
    /// The workspace, its Git metadata, the other write grants, the host
    /// caches resolved so far, and the granted sockets.
    taken: Vec<PathBuf>,
}

impl HostCacheLimits<'_> {
    /// Returns whether the resolved `cache` may be granted, as
    /// [`Self::allows`] decides, and, when it may, records it so no later
    /// host cache overlaps it: only each grant's own path stays in place,
    /// so the directories between two nested grants could be moved to
    /// redirect the inner one.
    fn claim(&mut self, cache: &Path) -> bool {
        let allowed = self.allows(cache);
        if allowed {
            self.taken.push(cache.to_path_buf());
        }

        allowed
    }

    /// Returns whether the resolved `cache` overlaps none of the limits, no
    /// system or toolchain directory unless it lies inside a home
    /// directory, such as `/root/.cargo/registry`, lies in no home's
    /// `Library`, which holds the login items and preferences macOS runs
    /// and reads, and has no Git metadata component.
    fn allows(&self, cache: &Path) -> bool {
        let inside_home = self
            .homes
            .iter()
            .any(|home| cache.starts_with(home) && cache != home);
        let system = SYSTEM_DIRECTORIES
            .iter()
            .any(|system| overlaps(cache, Path::new(system)));
        let library = self
            .homes
            .iter()
            .any(|home| cache.starts_with(home.join("Library")));

        (inside_home || !system)
            && !library
            && !has_git_component(cache)
            && !self
                .protected
                .iter()
                .chain(&self.program_directories)
                .chain(&self.taken)
                .any(|limit| overlaps(cache, limit))
    }
}

/// Returns whether `path` has a component naming Git metadata, whatever its
/// case.
fn has_git_component(path: &Path) -> bool {
    path.components().any(|part| {
        part.as_os_str()
            .as_encoded_bytes()
            .eq_ignore_ascii_case(b".git")
    })
}

/// Returns the home directories commands could find credentials in: the
/// account database's, which the host's environment cannot change, then
/// `HOME` of this process and of the commands when they differ.
///
/// # Errors
/// Returns [`ExecutionError::Unsupported`] when the account has no home
/// directory and the policy grants full-disk reads or writable roots, whose
/// protections depend on it.
async fn homes(
    files: &dyn Inspection,
    policy: &ExecutionPolicy,
) -> Result<Vec<PathBuf>, ExecutionError> {
    let account = files.home().await;
    if account.is_none() && (policy.allows_full_disk_read() || grants_outside_writes(policy)) {
        return Err(ExecutionError::Unsupported);
    }
    let mut homes = account.into_iter().collect::<Vec<_>>();
    let temporary = match policy.temporary_directory() {
        Some(temporary) => Some(resolve_hidden(files, temporary).await),
        None => None,
    };
    for home in variable_paths(files, policy, "HOME").await {
        let home = resolve_hidden(files, &home).await;
        // A home inside the workspace or the temporary directory belongs
        // to the session, not to the user.
        let session_owned = home.starts_with(policy.workspace())
            || temporary
                .as_ref()
                .is_some_and(|temporary| home.starts_with(temporary));
        if !session_owned && !homes.contains(&home) {
            homes.push(home);
        }
    }

    Ok(homes)
}

/// Returns whether `policy` grants writes whose checks depend on the home
/// directories: writable roots or host caches.
fn grants_outside_writes(policy: &ExecutionPolicy) -> bool {
    !policy.writable_roots().is_empty() || has_host_caches(policy)
}

/// Returns whether `policy` shares any of the host's dependency caches.
fn has_host_caches(policy: &ExecutionPolicy) -> bool {
    !policy.host_cache_directories().is_empty() || !policy.host_cache_files().is_empty()
}

/// Returns the absolute paths the variable `name` holds in this process's
/// environment and in the commands', each split into its `:`-separated
/// entries.
async fn variable_paths(
    files: &dyn Inspection,
    policy: &ExecutionPolicy,
    name: &str,
) -> Vec<PathBuf> {
    let command = policy
        .environment()
        .get(std::ffi::OsStr::new(name))
        .cloned();

    files
        .host_variable(name)
        .await
        .into_iter()
        .chain(command)
        .flat_map(|value| std::env::split_paths(&value).collect::<Vec<_>>())
        .filter(|path| path.is_absolute())
        .collect()
}

/// Credential stores that variables move out of the home directory: each
/// variable with the entries it names, or itself when the list is empty.
const RELOCATED_STORES: [(&str, &[&str]); 17] = [
    ("CARGO_HOME", &["credentials", "credentials.toml"]),
    (
        "XDG_CONFIG_HOME",
        &[
            "gh",
            "hub",
            "gcloud",
            "git/credentials",
            "containers/auth.json",
            "google-chrome",
            "chromium",
            "BraveSoftware",
            "microsoft-edge",
        ],
    ),
    (
        "XDG_DATA_HOME",
        &["fish/fish_history", "containers/podman/machine"],
    ),
    ("XDG_RUNTIME_DIR", &["containers/auth.json"]),
    ("GNUPGHOME", &[]),
    ("DOCKER_CONFIG", &["config.json"]),
    ("REGISTRY_AUTH_FILE", &[]),
    ("KUBECONFIG", &[]),
    ("GH_CONFIG_DIR", &[]),
    ("CODEX_HOME", &["auth.json"]),
    ("CLAUDE_CONFIG_DIR", &[".credentials.json"]),
    ("AWS_SHARED_CREDENTIALS_FILE", &[]),
    ("AWS_CONFIG_FILE", &[]),
    ("GOOGLE_APPLICATION_CREDENTIALS", &[]),
    ("NPM_CONFIG_USERCONFIG", &[]),
    ("npm_config_userconfig", &[]),
    ("HISTFILE", &[]),
];

/// Returns the credential stores the variables in [`RELOCATED_STORES`]
/// name in this process's environment or the commands'.
async fn relocated_stores(files: &dyn Inspection, policy: &ExecutionPolicy) -> Vec<PathBuf> {
    let mut stores = Vec::new();
    for (variable, entries) in RELOCATED_STORES {
        for base in variable_paths(files, policy, variable).await {
            if entries.is_empty() {
                stores.push(base);
            } else {
                stores.extend(entries.iter().map(|entry| base.join(entry)));
            }
        }
    }

    stores
}

/// Credential stores inside a home directory that full-disk reads always
/// hide, browser profiles included.
const BUILTIN_HIDDEN_HOME_PATHS: [&str; 45] = [
    "Library/Keychains",
    "Library/Cookies",
    "Library/Application Support/Firefox",
    "Library/Application Support/Google/Chrome",
    "Library/Application Support/Chromium",
    "Library/Application Support/BraveSoftware",
    "Library/Application Support/Microsoft Edge",
    "Library/Thunderbird",
    ".config/BraveSoftware",
    ".config/microsoft-edge",
    ".thunderbird",
    ".m2/settings.xml",
    ".m2/settings-security.xml",
    ".gradle/gradle.properties",
    ".bash_history",
    ".zsh_history",
    ".local/share/fish/fish_history",
    ".python_history",
    ".ssh",
    ".aws",
    ".azure",
    ".gnupg",
    ".config/gh",
    ".config/hub",
    ".config/gcloud",
    ".config/git/credentials",
    ".config/google-chrome",
    ".config/chromium",
    ".mozilla/firefox",
    ".git-credentials",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".gem/credentials",
    ".cargo/credentials",
    ".cargo/credentials.toml",
    ".docker/config.json",
    ".config/containers/auth.json",
    ".local/share/containers/podman/machine",
    ".kube/config",
    ".terraform.d/credentials.tfrc.json",
    ".vault-token",
    ".codex/auth.json",
    ".claude/.credentials.json",
    ".claude.json",
];

/// Returns the paths full-disk reads always hide: the credential stores in
/// each of `homes`, `/run/secrets`, and the parent of the temporary
/// directory, whose other entries belong to other sessions; the session's
/// own directory stays accessible inside it.
///
/// # Errors
/// Returns [`ExecutionError::Unsupported`] when the temporary directory's
/// parent contains the workspace or a home directory, so the other entries
/// could not be hidden.
async fn builtin_hidden_paths(
    files: &dyn Inspection,
    policy: &ExecutionPolicy,
    homes: &[PathBuf],
) -> Result<Vec<PathBuf>, ExecutionError> {
    let mut paths = homes
        .iter()
        .flat_map(|home| BUILTIN_HIDDEN_HOME_PATHS.iter().map(|path| home.join(path)))
        .collect::<Vec<_>>();
    paths.extend(relocated_stores(files, policy).await);
    paths.push(PathBuf::from("/run/secrets"));
    if let Some(temporary) = policy.temporary_directory() {
        let temporary = resolve_hidden(files, temporary).await;
        // A temporary directory has a parent: it cannot be `/`, which
        // contains the workspace.
        let parent = temporary.parent().unwrap_or(&temporary);
        if policy.workspace().starts_with(parent)
            || homes.iter().any(|home| home.starts_with(parent))
        {
            return Err(ExecutionError::Unsupported);
        }
        paths.push(parent.to_path_buf());
    }

    Ok(paths)
}

/// Returns `path` with links resolved, or, when it is missing, its nearest
/// existing ancestor resolved followed by the rest of it, so a rule naming
/// it still matches once it appears.
async fn resolve_hidden(files: &dyn Inspection, path: &Path) -> PathBuf {
    let mut resolved = path.to_path_buf();
    for ancestor in path.ancestors() {
        if let Ok(base) = files.canonicalize(ancestor).await {
            // Joining an empty remainder would add a trailing separator,
            // which no longer names a file.
            resolved = path
                .strip_prefix(ancestor)
                .unwrap_or(Path::new(""))
                .components()
                .fold(base, |resolved, part| resolved.join(part));
            break;
        }
    }

    resolved
}

/// System and toolchain directories a writable root must not overlap.
const SYSTEM_DIRECTORIES: [&str; 17] = [
    "/home/linuxbrew",
    "/bin",
    "/sbin",
    "/usr",
    "/lib",
    "/lib64",
    "/opt",
    "/etc",
    "/private/etc",
    "/System",
    "/Library",
    "/Applications",
    "/nix",
    "/snap",
    "/boot",
    "/root",
    "/var/lib",
];

/// Returns whether the resolved writable root `root` may be granted: it
/// overlaps no home directory, where host tools would later run what a
/// command planted (even caches they claim to verify), and no system or
/// toolchain directory.
fn allowed_root(root: &Path, homes: &[PathBuf]) -> bool {
    !homes.iter().any(|home| overlaps(root, home))
        && !SYSTEM_DIRECTORIES
            .iter()
            .any(|system| overlaps(root, Path::new(system)))
}

/// Returns whether the resolved temporary directory `temporary` may be
/// granted. Unlike a writable root it may lie inside a home directory, as a
/// host's per-session directory usually does, but it must not overlap a
/// system or toolchain directory, contain a home directory, or lie in a
/// home's `Library`, which holds the login items and preferences macOS
/// runs and reads.
fn allowed_temporary_directory(temporary: &Path, homes: &[PathBuf]) -> bool {
    !homes
        .iter()
        .any(|home| home.starts_with(temporary) || temporary.starts_with(home.join("Library")))
        && !SYSTEM_DIRECTORIES
            .iter()
            .any(|system| overlaps(temporary, Path::new(system)))
}

/// Returns whether one of two paths contains the other.
fn overlaps(path: &Path, other: &Path) -> bool {
    path.starts_with(other) || other.starts_with(path)
}

/// Returns the resolved path and `(device, inode)` identity of the
/// directory `path` names.
async fn directory_identity(
    files: &dyn Inspection,
    path: &Path,
) -> Result<(PathBuf, (u64, u64)), ExecutionError> {
    let canonical = files
        .canonicalize(path)
        .await
        .map_err(|_| ExecutionError::Unsupported)?;
    let metadata = files
        .metadata(&canonical)
        .await
        .map_err(|_| ExecutionError::Unsupported)?;
    if !metadata.is_dir() {
        return Err(ExecutionError::Unsupported);
    }

    Ok((canonical, (metadata.dev(), metadata.ino())))
}

/// Returns the resolved path and identity of the directory `path` names,
/// like [`directory_identity`], for a granted root outside the workspace,
/// which must be the directory itself rather than a link to one: commands
/// write beside nothing but inside the root, so a link in its place could
/// only have been left to redirect later grants elsewhere.
///
/// # Errors
/// Returns [`ExecutionError::Unsupported`] when the last component of
/// `path` is a link or the directory cannot be resolved.
async fn root_identity(
    files: &dyn Inspection,
    path: &Path,
) -> Result<(PathBuf, (u64, u64)), ExecutionError> {
    let (canonical, node) = directory_identity(files, path).await?;
    if !names_itself(files, path, &canonical).await {
        return Err(ExecutionError::Unsupported);
    }

    Ok((canonical, node))
}

/// Returns whether `path`, resolved to `canonical`, names the entry itself:
/// its last component is no link and matches the entry's name on disk,
/// letter case included.
async fn names_itself(files: &dyn Inspection, path: &Path, canonical: &Path) -> bool {
    // Policy validation already refuses `/`, the only path without both.
    let parent = files.canonicalize(path.parent().unwrap_or(path)).await.ok();
    let unlinked = parent
        .zip(path.file_name())
        .map(|(parent, name)| parent.join(name));

    unlinked.as_deref() == Some(canonical)
}

/// The workspace repository's resolved Git directories.
struct GitDirectories {
    /// The directory the workspace's `.git` entry names: the repository's
    /// own Git directory, or a linked worktree's administration directory.
    admin: PathBuf,
    /// The common directory `admin/commondir` names, or `admin` itself.
    common: PathBuf,
}

/// Largest `.git` or `commondir` pointer file read.
const MAX_GIT_POINTER_BYTES: u64 = 4096;

/// Resolves the Git directories of the workspace root's `.git` entry: a
/// directory, or a file naming one, whose `commondir` may name another.
/// Returns `None` when the workspace has no `.git` entry.
async fn git_directories(
    files: &dyn Inspection,
    workspace: &Path,
) -> Result<Option<GitDirectories>, ExecutionError> {
    let entry = workspace.join(".git");
    let metadata = match files.metadata(&entry).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(ExecutionError::Setup),
    };
    let admin = if metadata.is_dir() {
        entry
    } else {
        let text = pointer(&entry).await?;
        let target = text
            .trim()
            .strip_prefix("gitdir: ")
            .ok_or(ExecutionError::Unsupported)?;
        workspace.join(target)
    };
    let admin = files
        .canonicalize(&admin)
        .await
        .map_err(|_| ExecutionError::Setup)?;
    let common = admin.join("commondir");
    let common = if files
        .try_exists(&common)
        .await
        .map_err(|_| ExecutionError::Setup)?
    {
        let text = pointer(&common).await?;
        files
            .canonicalize(&admin.join(text.trim()))
            .await
            .map_err(|_| ExecutionError::Setup)?
    } else {
        admin.clone()
    };

    Ok(Some(GitDirectories { admin, common }))
}

#[async_trait]
impl BashProcess for NativeProcess {
    async fn prepare(
        &mut self,
        command: &ExecutionCommand,
        policy: &ExecutionPolicy,
    ) -> Result<(), ExecutionError> {
        let snapshot = &self.configuration.snapshot;
        if !policy.exposes_host_information() {
            return Err(ExecutionError::Unsupported);
        }
        // Linux write grants rely on Landlock rules applied inside the
        // launcher; kernels without the required ABI fail closed here.
        #[cfg(target_os = "linux")]
        super::landlock::validate_write_grants(write_grants(policy), super::landlock::abi())?;
        if policy.requested_access(command.executable()) == ExecutionAccess::Denied {
            return Err(ExecutionError::Unsupported);
        }
        validate_executable(
            &LocalInspection,
            snapshot
                .launcher
                .as_deref()
                .ok_or(ExecutionError::Unsupported)?,
            policy.workspace(),
        )
        .await?;
        validate_executable(&LocalInspection, command.executable(), policy.workspace()).await?;
        if cfg!(target_os = "linux") {
            validate_executable(
                &LocalInspection,
                snapshot
                    .linux_bubblewrap
                    .as_deref()
                    .ok_or(ExecutionError::Unsupported)?,
                policy.workspace(),
            )
            .await?;
        }
        #[cfg(target_os = "macos")]
        validate_executable(&LocalInspection, Path::new(SEATBELT), policy.workspace()).await?;
        // Resolving every grant awaits many path checks; keep its state off
        // the stack of the turns that prepare commands.
        let access = Box::pin(resolve_access(&LocalInspection, policy)).await?;
        let launch = self.launch(command, policy, access)?;
        self.encoded = serde_json::to_vec(&launch).map_err(|_| ExecutionError::Setup)?;
        if self.encoded.len() > 1024 * 1024 {
            return Err(ExecutionError::Setup);
        }
        self.encoded.push(b'\n');

        Ok(())
    }

    async fn start(&mut self) -> Result<(), ExecutionError> {
        let (parent, child) =
            std::os::unix::net::UnixStream::pair().map_err(|_| ExecutionError::Setup)?;
        parent
            .set_nonblocking(true)
            .map_err(|_| ExecutionError::Setup)?;
        self.input = Some(BufReader::new(
            UnixStream::from_std(parent).map_err(|_| ExecutionError::Setup)?,
        ));
        let child: OwnedFd = child.into();
        let launcher = self
            .configuration
            .snapshot
            .launcher
            .as_deref()
            .ok_or(ExecutionError::Setup)?;
        let mut command = tokio::process::Command::new(launcher);
        command
            .arg(super::launcher::HELPER_ARGUMENT)
            .env_clear()
            .current_dir("/")
            .process_group(0)
            .stdin(Stdio::from(child))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        self.child = Some(command.spawn().map_err(|_| ExecutionError::Setup)?);
        let child = self.child.as_mut().ok_or(ExecutionError::Setup)?;
        self.stdout = child.stdout.take();
        self.stderr = child.stderr.take();
        self.input
            .as_mut()
            .ok_or(ExecutionError::Setup)?
            .get_mut()
            .write_all(&self.encoded)
            .await
            .map_err(|_| ExecutionError::Setup)?;
        #[cfg(not(target_os = "linux"))]
        self.encoded.clear();

        Ok(())
    }

    async fn next_event(&mut self, buffer: &mut [u8]) -> Result<ProcessEvent, ExecutionError> {
        let capacity = buffer.len().min(4096);
        if capacity == 0 {
            return Err(ExecutionError::Process);
        }
        let input = self.input.as_mut().ok_or(ExecutionError::Process)?;
        tokio::select! {
            result = output::next_event(&mut self.stdout, &mut self.stderr, buffer), if self.stdout.is_some() || self.stderr.is_some() => result,
            result = input.read_until(b'\n', &mut self.notice), if !self.finished => {
                if result.map_err(|_| ExecutionError::Process)? == 0 || self.notice.len() > 256 {
                    return Err(ExecutionError::Process);
                }
                let notice = serde_json::from_slice(&self.notice).map_err(|_| ExecutionError::Process)?;
                self.notice.clear();
                match notice {
                    Notice::Configure if cfg!(target_os = "linux") && !self.encoded.is_empty() => {
                        input.get_mut().write_all(&self.encoded).await.map_err(|_| ExecutionError::Process)?;
                        self.encoded.clear();
                        Ok(ProcessEvent::Progress)
                    }
                    Notice::MainExit { code, signal } => Ok(ProcessEvent::MainExit(code.map(MainExit::Code).or_else(|| signal.map(MainExit::Signal)).unwrap_or(MainExit::Unavailable))),
                    Notice::Finished => {
                        self.finished = true;
                        input.get_mut().write_all(b"x").await.map_err(|_| ExecutionError::Process)?;
                        Ok(ProcessEvent::Quiescent)
                    }
                    Notice::Configure | Notice::Failed => Err(ExecutionError::Process),
                }
            }
        }
    }

    async fn cleanup(&mut self) -> Result<(), ExecutionError> {
        self.stdout = None;
        self.stderr = None;
        let Some(child) = &mut self.child else {
            return Ok(());
        };
        if self.finished || cfg!(target_os = "linux") {
            if let Some(input) = &mut self.input {
                let _ = input.get_mut().write_all(b"x").await;
                let _ = input.get_mut().shutdown().await;
            }
        } else if let Some(id) = child.id() {
            let pid = Pid::from_raw(i32::try_from(id).map_err(|_| ExecutionError::Cleanup)?)
                .ok_or(ExecutionError::Cleanup)?;
            match kill_process_group(pid, Signal::KILL) {
                Ok(()) | Err(rustix::io::Errno::SRCH) => {}
                Err(_) => return Err(ExecutionError::Cleanup),
            }
        }
        let status = child.wait().await.map_err(|_| ExecutionError::Cleanup)?;
        if cfg!(target_os = "linux") && !status.success() && !self.finished {
            return Err(ExecutionError::CleanupUnconfirmed);
        }
        self.child = None;
        self.input = None;

        Ok(())
    }
}

impl Drop for NativeProcess {
    /// Kills the launcher's process group when the process is dropped before
    /// its cleanup ran, such as at a host's shutdown deadline, so the group
    /// does not outlive the host. A reaped launcher is left alone, since its
    /// group identifier may already be reused.
    fn drop(&mut self) {
        if let Some(id) = self.child.as_ref().and_then(Child::id)
            && let Some(pid) = i32::try_from(id).ok().and_then(Pid::from_raw)
        {
            let _ = kill_process_group(pid, Signal::KILL);
        }
    }
}

#[async_trait]
trait Inspection: Send + Sync {
    async fn canonicalize(&self, path: &Path) -> io::Result<PathBuf>;
    async fn metadata(&self, path: &Path) -> io::Result<Metadata>;
    async fn try_exists(&self, path: &Path) -> io::Result<bool>;
    /// The resolved home directory of this process's user, if known.
    async fn home(&self) -> Option<PathBuf>;
    /// The value of this process's environment variable `name`.
    async fn host_variable(&self, name: &str) -> Option<std::ffi::OsString>;
}

struct LocalInspection;

#[async_trait]
impl Inspection for LocalInspection {
    async fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        tokio::fs::canonicalize(path).await
    }

    async fn home(&self) -> Option<PathBuf> {
        let home = account_home()?;

        Some(tokio::fs::canonicalize(&home).await.unwrap_or(home))
    }

    async fn host_variable(&self, name: &str) -> Option<std::ffi::OsString> {
        std::env::var_os(name)
    }

    async fn metadata(&self, path: &Path) -> io::Result<Metadata> {
        tokio::fs::metadata(path).await
    }

    async fn try_exists(&self, path: &Path) -> io::Result<bool> {
        tokio::fs::try_exists(path).await
    }
}

/// Returns the home directory the account database records for this
/// process's user, which, unlike `HOME`, the host's environment cannot
/// change.
#[expect(
    unsafe_code,
    reason = "the account database has no safe standard-library interface"
)]
fn account_home() -> Option<PathBuf> {
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut found = std::ptr::null_mut();
    // SAFETY: every pointer refers to live, writable storage of the length
    // passed, and the call writes only within it.
    let status = unsafe {
        libc::getpwuid_r(
            rustix::process::getuid().as_raw(),
            entry.as_mut_ptr(),
            buffer.as_mut_ptr(),
            buffer.len(),
            &raw mut found,
        )
    };

    // Only a successful lookup that answers with `entry` initialized it.
    (status == 0 && std::ptr::eq(found, entry.as_ptr()))
        // SAFETY: the lookup initialized `entry`, as checked above.
        .then(|| unsafe { entry.assume_init_ref() }.pw_dir)
        .filter(|directory| !directory.is_null())
        .map(|directory| {
            // SAFETY: a non-null directory of an initialized entry is a
            // NUL-terminated string inside `buffer`, which is still alive.
            let directory = unsafe { std::ffi::CStr::from_ptr(directory) };

            PathBuf::from(std::ffi::OsStr::from_bytes(directory.to_bytes()))
        })
}

async fn validate_executable(
    files: &dyn Inspection,
    path: &Path,
    workspace: &Path,
) -> Result<(), ExecutionError> {
    let canonical = files
        .canonicalize(path)
        .await
        .map_err(|_| ExecutionError::Unsupported)?;
    let parent = files
        .canonicalize(path.parent().ok_or(ExecutionError::Unsupported)?)
        .await
        .map_err(|_| ExecutionError::Unsupported)?;
    let metadata = files
        .metadata(path)
        .await
        .map_err(|_| ExecutionError::Unsupported)?;
    if !path.is_absolute()
        || path.starts_with(workspace)
        || canonical.starts_with(workspace)
        || parent.starts_with(workspace)
        || metadata.permissions().mode() & 0o6000 != 0
        || !metadata.is_file()
        || metadata.permissions().mode() & 0o111 == 0
    {
        return Err(ExecutionError::Unsupported);
    }

    Ok(())
}

/// Returns the number of directories a command can write, which Linux
/// confines with Landlock.
#[cfg(target_os = "linux")]
fn write_grants(policy: &ExecutionPolicy) -> usize {
    policy.workspace_writes().len()
        + policy.writable_roots().len()
        + policy.host_cache_directories().len()
        + policy.host_cache_files().len()
        + usize::from(policy.temporary_directory().is_some())
}

/// Reads one Git pointer file, such as a `.git` file or `commondir`.
async fn pointer(path: &Path) -> Result<String, ExecutionError> {
    String::from_utf8(bounded_bytes(path, MAX_GIT_POINTER_BYTES).await?)
        .map_err(|_| ExecutionError::Unsupported)
}

/// Reads the file at `path`, refusing one longer than `limit` bytes.
async fn bounded_bytes(path: &Path, limit: u64) -> Result<Vec<u8>, ExecutionError> {
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|_| ExecutionError::Setup)?;
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| ExecutionError::Setup)?;
    if bytes.len() as u64 > limit {
        return Err(ExecutionError::Unsupported);
    }

    Ok(bytes)
}

#[cfg(test)]
#[path = "native_test.rs"]
mod tests;
