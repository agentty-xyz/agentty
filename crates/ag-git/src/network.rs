//! Network Git commands the host runs for a repository with the
//! repository's own configuration ignored.
//!
//! An agent working in a session can write the repository's configuration,
//! and Git reads it on every network command: a credential helper, an
//! `askPass` program, a proxy, a resolve override, extra headers, an
//! address rewrite, an alternate refs command, or a bundle address would
//! run a program or send the request, and with it the user's credentials,
//! elsewhere. A network command therefore runs in a host-owned, empty bare
//! repository that names the consented address literally and reads and
//! writes objects in the repository's own object directory. The user's
//! global and system configuration still apply, except what is keyed on the
//! repository's folder, so their own credential
//! helper, proxy, and SSH key keep working. Only HTTPS, SSH, and local paths
//! are spoken, so no `ext::` address or remote helper runs a program.
//!
//! The objects come from the repository's common Git directory as the host
//! recorded it, never as a worktree names it now. Git still follows a
//! symbolic link at `objects` or `objects/info` and reads
//! `objects/info/alternates`, all of which an agent can write, and a push
//! would then carry objects of another repository on this machine that the
//! pushed tree names. The host trusts none of them: [`object_store_refusal`]
//! tells the publishing check, and opening a [`NetworkRepository`] refuses
//! such a store again. No alternate object directory the host's environment
//! names reaches a network command either.
//!
//! The address is written into the host-owned repository's configuration,
//! never onto Git's command line, so it never reaches a command string, a
//! span, or an error; Git's own messages are cleared of any user name or
//! token the address carries.

use std::path::{Path, PathBuf};

use tempfile::TempDir;

use crate::GitError;
use crate::repo::{AsyncGitCommand, AsyncGitCommandRunner, run_history_git_command};

/// The name the host-owned repository gives the consented address.
pub(crate) const NETWORK_REMOTE: &str = "agentty";

/// What replaces a user name or token in Git's messages.
const REDACTED: &str = "<redacted>";

/// Configuration every network command runs with: only HTTPS, SSH, and
/// local paths, history read without a commit-graph file, and no
/// maintenance on the repository's objects.
const NETWORK_CONFIGURATION: [&str; 7] = [
    "protocol.allow=never",
    "protocol.https.allow=always",
    "protocol.ssh.allow=always",
    "protocol.file.allow=always",
    "core.commitGraph=false",
    "gc.auto=0",
    "maintenance.auto=false",
];

/// A host-owned bare repository that reaches one address for the
/// repository whose objects it uses, removed when dropped.
pub(crate) struct NetworkRepository {
    /// The host-owned repository.
    directory: TempDir,
    /// The repository's common Git directory, as the host recorded it.
    common_dir: PathBuf,
    /// The repository's own object directory.
    objects: PathBuf,
    /// What the address carries that Git's messages must not show.
    secrets: Vec<String>,
}

impl NetworkRepository {
    /// Prepares a repository reaching `url` with the objects of the common
    /// Git directory `common_dir`, as the host recorded it.
    ///
    /// # Errors
    /// Returns an error for an address
    /// [`crate::remote::check_recorded_address`] refuses, whichever caller
    /// passes it, a `common_dir` that is no longer that real directory or
    /// whose object store [`store_refusal`] refuses, and when Git cannot name
    /// its object format or the host-owned repository cannot be written.
    pub(crate) async fn open(common_dir: PathBuf, url: &str) -> Result<Self, GitError> {
        crate::remote::check_recorded_address(url)?;
        if canonical(&common_dir) != Some(common_dir.clone())
            || store_refusal(&common_dir).is_some()
        {
            return Err(GitError::OutputParse(
                "The repository's objects are not where the host recorded them".to_string(),
            ));
        }
        let objects = common_dir.join("objects");
        let directory = tempfile::Builder::new()
            .prefix("agentty-network-")
            .tempdir()?;
        let quoted = url.replace('\\', "\\\\").replace('"', "\\\"");
        write_host_repository(
            directory.path(),
            &common_dir,
            &format!("[remote \"{NETWORK_REMOTE}\"]\n\turl = \"{quoted}\"\n"),
        )
        .await?;

        Ok(Self {
            directory,
            common_dir,
            objects,
            secrets: secrets(url),
        })
    }

    /// The command running `arguments` in the host-owned repository.
    pub(crate) fn command(&self, arguments: &[&str]) -> AsyncGitCommand {
        let mut command_arguments = NETWORK_CONFIGURATION
            .iter()
            .flat_map(|entry| ["-c".to_string(), (*entry).to_string()])
            .collect::<Vec<_>>();
        command_arguments.extend(arguments.iter().map(|argument| (*argument).to_string()));
        let path = |path: &Path| path.to_string_lossy().into_owned();

        AsyncGitCommand::new(self.directory.path().to_path_buf(), command_arguments)
            .with_environment(vec![
                ("GIT_DIR".to_string(), path(self.directory.path())),
                ("GIT_OBJECT_DIRECTORY".to_string(), path(&self.objects)),
                (
                    "GIT_ALTERNATE_OBJECT_DIRECTORIES".to_string(),
                    String::new(),
                ),
                ("GIT_NO_LAZY_FETCH".to_string(), "1".to_string()),
                ("LC_ALL".to_string(), "C".to_string()),
            ])
    }

    /// Runs Git with `arguments` in the host-owned repository.
    ///
    /// # Errors
    /// Returns an error when Git cannot be started or runs out of time.
    pub(crate) async fn run(&self, arguments: &[&str]) -> Result<NetworkOutput, GitError> {
        let output = crate::repo::ProcessAsyncGitCommandRunner
            .run(self.command(arguments))
            .await?;

        Ok(NetworkOutput {
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: self.redact(String::from_utf8_lossy(&output.stderr).trim()),
            success: output.success(),
        })
    }

    /// Fetches the objects `ids` from the address, negotiating with the
    /// newest commits of the repository's own branches: the host-owned
    /// repository has no refs, and without them the remote would send its
    /// whole history again.
    ///
    /// # Errors
    /// Returns an error when Git cannot list the repository's branches, or
    /// cannot be started or runs out of time.
    pub(crate) async fn fetch(&self, ids: &[&str]) -> Result<NetworkOutput, GitError> {
        let tips = run_history_git_command(
            self.common_dir.clone(),
            [
                "for-each-ref",
                "--sort=-committerdate",
                "--count=64",
                "--format=%(objectname)",
                "refs/heads",
                "refs/remotes",
            ]
            .map(String::from)
            .to_vec(),
            "Git could not list the repository's branches".to_string(),
        )
        .await?;
        let tips = tips
            .lines()
            .map(|tip| format!("--negotiation-tip={tip}"))
            .collect::<Vec<_>>();
        let mut arguments = vec![
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--no-recurse-submodules",
            "--refmap=",
        ];
        arguments.extend(tips.iter().map(String::as_str));
        arguments.extend(["--", NETWORK_REMOTE]);
        arguments.extend(ids);

        self.run(&arguments).await
    }

    /// `text` with what the address carries replaced.
    pub(crate) fn redact(&self, text: &str) -> String {
        self.secrets.iter().fold(text.to_string(), |text, secret| {
            text.replace(secret.as_str(), REDACTED)
        })
    }
}

/// Why the host does not read or push a repository's objects.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ObjectStoreRefusal {
    /// The worktree's common Git directory, canonicalized as `found`, is not
    /// the one the host recorded.
    OtherRepository {
        /// The common Git directory the worktree names now.
        found: PathBuf,
    },
    /// `objects` is a symbolic link or no directory, so it can stand for
    /// another repository's objects.
    LinkedObjects,
    /// `objects/info` is a symbolic link, so it can name another
    /// repository's alternates.
    LinkedObjectsInfo,
    /// `objects/info/alternates` names other object directories.
    Alternates,
    /// `objects/info/http-alternates` names other places to fetch from.
    HttpAlternates,
}

/// Returns why the host does not read or push the objects of the
/// repository or worktree at `repo_path`, whose common Git directory the
/// host recorded as `common_dir`, or `None` when it does.
///
/// # Errors
/// Returns an error when Git cannot name the worktree's common directory.
pub(crate) async fn object_store_refusal(
    repo_path: PathBuf,
    common_dir: PathBuf,
) -> Result<Option<ObjectStoreRefusal>, GitError> {
    let found = PathBuf::from(
        run_history_git_command(
            repo_path,
            ["rev-parse", "--path-format=absolute", "--git-common-dir"]
                .map(String::from)
                .to_vec(),
            "Git could not name the repository's common directory".to_string(),
        )
        .await?
        .trim(),
    );
    let found = canonical(&found).unwrap_or(found);
    if found != common_dir || canonical(&common_dir) != Some(common_dir.clone()) {
        return Ok(Some(ObjectStoreRefusal::OtherRepository { found }));
    }

    Ok(store_refusal(&common_dir))
}

/// Returns the common Git directory of the repository or worktree at
/// `repo_path`, canonicalized, as the host records it.
///
/// # Errors
/// Returns an error when Git cannot name it or it cannot be resolved.
pub(crate) async fn repository_common_dir(repo_path: PathBuf) -> Result<PathBuf, GitError> {
    let common = run_history_git_command(
        repo_path,
        ["rev-parse", "--path-format=absolute", "--git-common-dir"]
            .map(String::from)
            .to_vec(),
        "Git could not name the repository's common directory".to_string(),
    )
    .await?;

    Ok(tokio::fs::canonicalize(common.trim()).await?)
}

/// `path` with every link resolved, or `None` when it cannot be.
fn canonical(path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(path).ok()
}

/// Why the object store of the common Git directory `common_dir` is not
/// one the host reads or pushes from: `objects` must be a real directory,
/// `objects/info` no link, and neither alternates file present, in any
/// form, a link included.
fn store_refusal(common_dir: &Path) -> Option<ObjectStoreRefusal> {
    let objects = common_dir.join("objects");
    let is_real_directory = |path: &Path| {
        path.symlink_metadata()
            .is_ok_and(|metadata| metadata.is_dir())
    };
    if !is_real_directory(&objects) {
        return Some(ObjectStoreRefusal::LinkedObjects);
    }
    let info = objects.join("info");
    if info
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.file_type().is_symlink())
    {
        return Some(ObjectStoreRefusal::LinkedObjectsInfo);
    }

    [
        ("alternates", ObjectStoreRefusal::Alternates),
        ("http-alternates", ObjectStoreRefusal::HttpAlternates),
    ]
    .into_iter()
    .find(|(name, _)| info.join(name).symlink_metadata().is_ok())
    .map(|(_, refusal)| refusal)
}

/// What a network command answered: its output, its error output with the
/// address's secrets removed, and whether it succeeded.
pub(crate) struct NetworkOutput {
    /// Standard output.
    pub(crate) stdout: String,
    /// Standard error, without the user name or token the address carries.
    pub(crate) stderr: String,
    /// Whether Git exited successfully.
    pub(crate) success: bool,
}

/// Runs Git with `arguments` against `url`, with the objects of the common
/// Git directory `common_dir`, through a [`NetworkRepository`].
///
/// # Errors
/// Returns what [`NetworkRepository::open`] returns, and an error when Git
/// cannot be started or runs out of time.
pub(crate) async fn run_at(
    common_dir: PathBuf,
    url: &str,
    arguments: &[&str],
) -> Result<NetworkOutput, GitError> {
    NetworkRepository::open(common_dir, url)
        .await?
        .run(arguments)
        .await
}

/// `text` without control characters and cut to
/// [`crate::REMOTE_LINES_MAX_CHARS`] characters: what a remote or the
/// repository's configuration wrote is shown, never obeyed by a terminal.
pub(crate) fn printable(text: &str) -> String {
    text.chars()
        .map(|character| if character == '\n' { ' ' } else { character })
        .filter(|character| !character.is_control())
        .take(crate::REMOTE_LINES_MAX_CHARS)
        .collect()
}

/// `url` without the user name or token it carries, for a message.
pub(crate) fn redacted_url(url: &str) -> String {
    secrets(url).iter().fold(url.to_string(), |url, secret| {
        url.replace(secret.as_str(), REDACTED)
    })
}

/// Writes a host-owned bare repository at `directory` in the object format
/// of the common Git directory `common_dir`, whose only configuration
/// beyond its format is `configuration`.
///
/// # Errors
/// Returns an error when Git cannot name the object format, names one
/// Agentty does not know, or the repository cannot be written.
pub(crate) async fn write_host_repository(
    directory: &Path,
    common_dir: &Path,
    configuration: &str,
) -> Result<(), GitError> {
    let format = run_history_git_command(
        common_dir.to_path_buf(),
        vec!["rev-parse".to_string(), "--show-object-format".to_string()],
        "Git could not name the repository's object format".to_string(),
    )
    .await?;
    write_repository(directory, format.trim(), configuration)
}

/// Writes a bare repository at `directory` in the object `format` whose
/// only configuration beyond its format is `configuration`.
fn write_repository(directory: &Path, format: &str, configuration: &str) -> Result<(), GitError> {
    let extensions = match format {
        "sha1" => "\trepositoryformatversion = 0\n",
        "sha256" => "\trepositoryformatversion = 1\n[extensions]\n\tobjectFormat = sha256\n",
        _ => {
            return Err(GitError::OutputParse(
                "Git named an object format Agentty does not know".to_string(),
            ));
        }
    };
    std::fs::create_dir(directory.join("refs"))?;
    std::fs::create_dir(directory.join("objects"))?;
    std::fs::write(directory.join("HEAD"), "ref: refs/heads/main\n")?;
    std::fs::write(
        directory.join("config"),
        format!("[core]\n\tbare = true\n{extensions}{configuration}"),
    )?;

    Ok(())
}

/// What an address `url` of any scheme but SSH carries before its host, a
/// user name or a token, whole and its password alone, so a message shows
/// neither. An SSH address's user is a login name, not a credential.
fn secrets(url: &str) -> Vec<String> {
    let Some((scheme, rest)) = url.split_once("://") else {
        return Vec::new();
    };
    if scheme.eq_ignore_ascii_case("ssh") {
        return Vec::new();
    }
    let authority = rest.split('/').next().unwrap_or_default();
    let Some((userinfo, _)) = authority.rsplit_once('@') else {
        return Vec::new();
    };
    let password = userinfo
        .split_once(':')
        .map(|(_, password)| password)
        .filter(|password| !password.is_empty());

    std::iter::once(userinfo)
        .filter(|userinfo| !userinfo.is_empty())
        .chain(password)
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
#[path = "network_test.rs"]
mod tests;
