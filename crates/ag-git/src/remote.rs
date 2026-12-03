//! The remote a session's pushes and remote reads reach, as the host
//! records it.
//!
//! An agent working in a session can write the repository's configuration,
//! the addresses of its remotes included. The host therefore reads the
//! addresses of [`SESSION_REMOTE`] once, records them, and from then on
//! pushes to and reads from only the recorded addresses: neither the
//! remote's name, nor its address, nor its push address in the
//! configuration decides where a session's branch goes. A push to a local
//! path runs the receiving repository's hooks on this machine, so the host
//! keeps one only when the user's configuration named it before any agent
//! worked in the session.

use std::path::{Path, PathBuf};

use crate::GitError;
use crate::repo::run_git_command;

/// The remote whose recorded addresses a session pushes to and reads from.
pub const SESSION_REMOTE: &str = "origin";

/// Where a remote fetches from and pushes to, as the host recorded it: a
/// local path is absolute, and every address is HTTPS, SSH, or a local
/// path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteAddresses {
    /// The address the remote fetches from.
    pub fetch_url: String,
    /// The addresses a push goes to, in order.
    pub push_urls: Vec<String>,
}

impl RemoteAddresses {
    /// Whether one of the addresses reaches a repository on this machine,
    /// whose hooks a push runs here: a local path, or an SSH address on a
    /// loopback host.
    #[must_use]
    pub fn reaches_this_machine(&self) -> bool {
        self.local_paths().next().is_some()
            || std::iter::once(&self.fetch_url)
                .chain(&self.push_urls)
                .any(|url| is_loopback_host(url))
    }

    /// Whether one of the addresses is a local path inside one of `roots`,
    /// read both as written and as it resolves on disk, so neither `..` nor
    /// a symbolic link leads out of the check.
    #[must_use]
    pub fn has_local_path_under(&self, roots: &[&Path]) -> bool {
        let forms = |path: &Path| {
            let normal = lexically_normal(path);
            let resolved = resolved_on_disk(&normal);

            [normal, resolved]
        };
        let roots = roots
            .iter()
            .flat_map(|root| forms(root))
            .collect::<Vec<_>>();

        self.local_paths().any(|path| {
            forms(path)
                .iter()
                .any(|form| roots.iter().any(|root| form.starts_with(root)))
        })
    }

    /// The addresses that are paths on this machine.
    fn local_paths(&self) -> impl Iterator<Item = &Path> {
        std::iter::once(&self.fetch_url)
            .chain(&self.push_urls)
            .filter(|url| is_local_path(url))
            .map(Path::new)
    }
}

/// Returns the addresses of [`SESSION_REMOTE`] as Git reaches them from
/// `repo_path`, for the host to record, or `None` when the repository has
/// no such remote.
///
/// # Errors
/// Returns an error when Git cannot read them or one is not HTTPS, SSH, or
/// a local path.
pub(crate) async fn origin_addresses(
    repo_path: PathBuf,
) -> Result<Option<RemoteAddresses>, GitError> {
    let key = format!("remote.{SESSION_REMOTE}.url");
    if crate::sync::config_value(&repo_path, &key).await?.is_none() {
        return Ok(None);
    }
    let fetch_url = crate::repo::remote_url(repo_path.clone(), SESSION_REMOTE.to_string()).await?;
    let fetch_url = spoken_address(&repo_path, SESSION_REMOTE, fetch_url)?;
    let push_urls = push_urls(&repo_path, SESSION_REMOTE).await?;

    Ok(Some(RemoteAddresses {
        fetch_url,
        push_urls,
    }))
}

/// The addresses a push to `remote` goes to, in order, as Git reaches them
/// from `repo_path`: refused as a whole when the host does not speak any of
/// them, so nothing is sent.
///
/// # Errors
/// Returns an error when Git cannot name them or one is not HTTPS, SSH, or
/// a local path.
pub(crate) async fn push_urls(repo_path: &Path, remote: &str) -> Result<Vec<String>, GitError> {
    crate::publish::check_name("remote", remote)?;
    let listed = run_git_command(
        repo_path.to_path_buf(),
        ["remote", "get-url", "--push", "--all", remote]
            .map(String::from)
            .to_vec(),
        format!("Git could not name where remote `{remote}` pushes to"),
    )
    .await?;

    listed
        .lines()
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(|url| spoken_address(repo_path, remote, url.to_string()))
        .collect()
}

/// Refuses a recorded address `url` the host does not reach: one that is
/// empty, holds a control character, is not HTTPS, SSH, or a local path,
/// or is a relative path, which the host never records.
///
/// # Errors
/// Returns an error naming the address, without its user name or token.
pub(crate) fn check_recorded_address(url: &str) -> Result<(), GitError> {
    let is_spoken = !url.is_empty()
        && !url.chars().any(char::is_control)
        && crate::publish::is_spoken_address(url);
    if is_spoken && (!is_local_path(url) || Path::new(url).is_absolute()) {
        return Ok(());
    }

    Err(GitError::OutputParse(format!(
        "The remote address `{}` is not one Agentty reaches, so it sent nothing",
        crate::network::printable(&crate::network::redacted_url(url))
    )))
}

/// `url`, an address of `remote`, as the host reaches it: a local path
/// relative to the checkout is made absolute, as Git resolves it from the
/// checkout's root, and an address the host does not speak is refused.
fn spoken_address(repo_path: &Path, remote: &str, url: String) -> Result<String, GitError> {
    if url.is_empty()
        || url.chars().any(char::is_control)
        || !crate::publish::is_spoken_address(&url)
    {
        return Err(GitError::OutputParse(format!(
            "Remote `{remote}` is at `{}`, which is not an HTTPS or SSH address, so Agentty sent \
             nothing",
            crate::network::printable(&crate::network::redacted_url(&url))
        )));
    }
    if !is_local_path(&url) {
        return Ok(url);
    }

    Ok(repo_path.join(url).to_string_lossy().into_owned())
}

/// Whether `url` is a path on this machine: no scheme, and no `host:` before
/// its first `/`, which would make it an SSH address.
fn is_local_path(url: &str) -> bool {
    !url.contains("://") && !url.split('/').next().is_some_and(|head| head.contains(':'))
}

/// `path` with its `.` and `..` components folded away, without reading
/// the filesystem.
fn lexically_normal(path: &Path) -> PathBuf {
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normal.pop();
            }
            other => normal.push(other),
        }
    }

    normal
}

/// `path` with its deepest existing ancestor resolved on disk and the rest
/// appended, so a link leads where it points even to a path not made yet.
fn resolved_on_disk(path: &Path) -> PathBuf {
    path.ancestors()
        .find_map(|ancestor| {
            let resolved = std::fs::canonicalize(ancestor).ok()?;
            let rest = path.strip_prefix(ancestor).ok()?;

            Some(resolved.join(rest))
        })
        .unwrap_or_else(|| path.to_path_buf())
}

/// Whether `url`, an address with a host, names this machine's loopback
/// host.
fn is_loopback_host(url: &str) -> bool {
    if is_local_path(url) {
        return false;
    }
    let authority = match url.split_once("://") {
        Some((_, rest)) => rest.split('/').next().unwrap_or_default(),
        None => url.split(':').next().unwrap_or_default(),
    };
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = match host.strip_prefix('[') {
        Some(bracketed) => bracketed.split(']').next().unwrap_or_default(),
        None => host.split(':').next().unwrap_or_default(),
    };
    let host = host.to_ascii_lowercase();

    host == "localhost"
        || host.ends_with(".localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback() || address.is_unspecified())
}

#[cfg(test)]
#[path = "remote_test.rs"]
mod tests;
