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

use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};

use crate::GitError;
use crate::repo::{
    AsyncGitCommand, AsyncGitCommandRunner, ProcessAsyncGitCommandRunner,
    run_git_command_with_runner,
};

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
    /// `url`, one address, as a screen shows it whole: without the user name
    /// or token it carries, and with each control or invisible format
    /// character a repository's configuration could use to rewrite the
    /// screen or reorder what it shows written out as `\u{..}`, so two
    /// addresses that differ only in such characters look different.
    #[must_use]
    pub fn display_address(url: &str) -> String {
        Self::display_text(&crate::network::redacted_url(url))
    }

    /// `text` as a screen shows it whole: each control or invisible format
    /// character written out as `\u{..}`, so text that differs only in such
    /// characters looks different and none of it rewrites the screen.
    #[must_use]
    pub fn display_text(text: &str) -> String {
        text.chars()
            .map(|character| {
                if character.is_control() || is_invisible_format(character) {
                    character.escape_unicode().to_string()
                } else {
                    character.to_string()
                }
            })
            .collect()
    }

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
    let runner = &ProcessAsyncGitCommandRunner;
    let config = RemoteConfig::read(&repo_path, SESSION_REMOTE, runner).await?;
    if !config.is_configured() {
        return Ok(None);
    }
    let fetch_urls = config
        .urls(&repo_path, SESSION_REMOTE, false, runner)
        .await?;
    let fetch_url = fetch_urls.into_iter().next().unwrap_or_default();
    let fetch_url = spoken_address(&repo_path, SESSION_REMOTE, fetch_url)?;
    let push_urls = push_urls(&repo_path, SESSION_REMOTE, &config, runner).await?;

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
async fn push_urls(
    repo_path: &Path,
    remote: &str,
    config: &RemoteConfig,
    runner: &dyn AsyncGitCommandRunner,
) -> Result<Vec<String>, GitError> {
    config
        .urls(repo_path, remote, true, runner)
        .await?
        .into_iter()
        .map(|url| url.trim().to_string())
        .filter(|url| !url.is_empty())
        .map(|url| spoken_address(repo_path, remote, url))
        .collect()
}

/// What the configuration says about one remote, read by one Git call at the
/// moment it is needed and never kept: a later change to the configuration
/// shows in the next read.
#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct RemoteConfig {
    /// Whether `remote.<name>.vcs` names a remote helper.
    pub(crate) helper: bool,
    /// Whether `remote.<name>.mirror` is set, as Git reads a Boolean.
    pub(crate) mirror: bool,
    /// Whether an address cannot be read from the entries alone: a
    /// `url.<base>.insteadOf` or `pushInsteadOf` rewrites addresses, an
    /// empty value resets a list, or a value holds a line break that Git
    /// names as several addresses, so Git itself names the addresses.
    needs_git: bool,
    /// The `remote.<name>.pushurl` values, in order.
    push_urls: Vec<String>,
    /// The `remote.<name>.url` values, in order.
    urls: Vec<String>,
}

impl RemoteConfig {
    /// Reads what the configuration of `repo_path` says about `remote`,
    /// with the rewriting entries that decide how its addresses read, in one
    /// `git config --get-regexp`.
    ///
    /// # Errors
    /// Returns an error when Git cannot read the configuration.
    pub(crate) async fn read(
        repo_path: &Path,
        remote: &str,
        runner: &dyn AsyncGitCommandRunner,
    ) -> Result<Self, GitError> {
        crate::publish::check_name("remote", remote)?;
        let pattern = format!(
            r"^(remote\.{}\.(url|pushurl|mirror|vcs)|url\..*\.(insteadof|pushinsteadof))$",
            escaped_for_regex(remote)
        );
        let arguments = ["config", "--get-regexp", "-z", &pattern]
            .map(String::from)
            .to_vec();
        let output = runner
            .run(AsyncGitCommand::new(repo_path.to_path_buf(), arguments))
            .await?;
        if output.exit_code == Some(1) {
            return Ok(Self::default());
        }
        if !output.success() {
            return Err(GitError::CommandFailed {
                command: "git config --get-regexp".to_string(),
                stderr: format!(
                    "Git could not read the configuration of remote `{remote}`: {}",
                    crate::repo::command_output_detail(&output.stdout, &output.stderr)
                ),
            });
        }

        Ok(Self::parse(&String::from_utf8_lossy(&output.stdout)))
    }

    /// Whether the remote has an address configured.
    pub(crate) fn is_configured(&self) -> bool {
        !self.urls.is_empty()
    }

    /// Parses the NUL-separated `key\nvalue` entries of `git config
    /// --get-regexp -z`: an entry without a value is a Boolean set to true.
    fn parse(listing: &str) -> Self {
        let mut config = Self::default();
        for entry in listing.split('\0').filter(|entry| !entry.is_empty()) {
            let (key, value) = entry
                .split_once('\n')
                .map_or((entry, None), |(key, value)| (key, Some(value)));
            let variable = key.rsplit_once('.').map_or(key, |(_, variable)| variable);
            if key.starts_with("url.") {
                config.needs_git = true;
                continue;
            }
            let text = value.unwrap_or_default();
            match variable {
                "url" => config.urls.push(text.to_string()),
                "pushurl" => config.push_urls.push(text.to_string()),
                "mirror" => config.mirror = value.is_none_or(is_true),
                _ => config.helper = true,
            }
            config.needs_git |=
                (text.is_empty() || text.contains('\n')) && matches!(variable, "url" | "pushurl");
        }

        config
    }

    /// The addresses a fetch or, with `push`, a push to `remote` reaches,
    /// in order: the configured ones when nothing rewrites them, otherwise
    /// what `git remote get-url --all` names.
    ///
    /// # Errors
    /// Returns an error when Git cannot name them.
    pub(crate) async fn urls(
        &self,
        repo_path: &Path,
        remote: &str,
        push: bool,
        runner: &dyn AsyncGitCommandRunner,
    ) -> Result<Vec<String>, GitError> {
        if !self.needs_git {
            let configured = if push && !self.push_urls.is_empty() {
                &self.push_urls
            } else {
                &self.urls
            };

            return Ok(configured.clone());
        }
        let mut arguments = ["remote", "get-url", "--all"].map(String::from).to_vec();
        if push {
            arguments.push("--push".to_string());
        }
        arguments.push(remote.to_string());
        let listed = run_git_command_with_runner(
            AsyncGitCommand::new(repo_path.to_path_buf(), arguments),
            &format!("Git could not read the addresses of remote `{remote}`"),
            runner,
        )
        .await?;

        Ok(listed.trim().lines().map(String::from).collect())
    }
}

/// Whether `value` is a Boolean Git reads as true: `true`, `yes`, `on`, or a
/// number other than zero, with or without a `k`, `m`, or `g` unit suffix.
fn is_true(value: &str) -> bool {
    let value = value.trim();
    let number = value
        .strip_suffix(['k', 'K', 'm', 'M', 'g', 'G'])
        .unwrap_or(value);

    ["true", "yes", "on"]
        .iter()
        .any(|word| value.eq_ignore_ascii_case(word))
        || number.parse::<i64>().is_ok_and(|number| number != 0)
}

/// `text` with every character a POSIX extended regular expression reads as
/// an operator written out literally.
fn escaped_for_regex(text: &str) -> String {
    text.chars()
        .flat_map(|character| {
            let escaped = "\\.[]{}()*+?^$|".contains(character).then_some('\\');

            escaped.into_iter().chain(std::iter::once(character))
        })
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

/// Whether `url`, an address with a host, names this machine: an empty host,
/// which SSH connects to locally, `localhost` or a name under `.localhost`
/// with or without its trailing dot, or an address that is loopback or
/// unspecified in any spelling the resolver reads, such as `127.1`,
/// `0x7f.1`, `2130706433`, or `::ffff:127.0.0.1`.
///
/// A host with a `/` is refused too: no host name has one, and an SSH client
/// reads a host that starts with `ssh://` as an address of its own. An IPv6
/// address on the loopback interface's zone is this machine as well.
///
/// A name that only resolves to loopback, such as one under a wildcard DNS
/// service, and an address of one of the machine's other network interfaces
/// are not recognized: the host does not resolve names or list interfaces
/// here, since the address it would check is not the one SSH resolves later.
fn is_loopback_host(url: &str) -> bool {
    let host = host_of(url).to_ascii_lowercase();
    let host = host.strip_suffix('.').unwrap_or(&host);

    if host.is_empty() || host.contains('/') || host == "localhost" || host.ends_with(".localhost")
    {
        return true;
    }
    if host.contains(':') {
        let (address, zone) = host.split_once('%').unwrap_or((host, ""));
        if zone == "1" || zone.starts_with("lo") {
            return true;
        }

        return lenient_ipv6(address)
            .parse::<Ipv6Addr>()
            .is_ok_and(|address| address.is_loopback() || is_this_machine_ipv4(address.to_ipv4()));
    }

    is_this_machine_ipv4(inet_aton(host)) || is_this_machine_ipv4(decimal_quad(host))
}

/// Whether `address`, if there is one, is the unspecified address or in
/// `127.0.0.0/8`, both of which a connection reaches this machine at.
fn is_this_machine_ipv4(address: Option<Ipv4Addr>) -> bool {
    address.is_some_and(|address| address.is_loopback() || address.is_unspecified())
}

/// The host a client connects to for `url`: the one curl reads for an HTTP
/// address, and the one the SSH client receives from Git for every other.
fn host_of(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest))
            if ["http", "https"]
                .iter()
                .any(|web| scheme.eq_ignore_ascii_case(web)) =>
        {
            curl_host(rest)
        }
        Some((_, rest)) => ssh_host(&percent_decoded(rest), '/'),
        None => ssh_host(url, ':'),
    }
}

/// The host curl connects to for the part of an HTTP address after its
/// scheme: the authority ends at the first `/`, `?`, or `#`, and only the
/// host is percent-decoded, after the authority is split.
fn curl_host(rest: &str) -> String {
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = match host.strip_prefix('[') {
        Some(bracketed) => bracketed.split(']').next().unwrap_or_default(),
        None => host.split(':').next().unwrap_or_default(),
    };

    percent_decoded(host)
}

/// The host SSH is started with for `address`, which Git reads as it does in
/// its `connect.c`: `address` is the part of an `ssh://` address after its
/// scheme, already percent-decoded and ending its host at a `/`, or a whole
/// scp-like address, ending its host at a `:`. A leading or `@`-led bracket
/// ends the host at its closing bracket, whatever follows, a numeric port is
/// dropped from an unbracketed host, and SSH takes the host after the last
/// `@`.
fn ssh_host(address: &str, separator: char) -> String {
    let start = bracket_span(address).map_or(0, |(_, close)| close + 1);
    let host_and_port = match address.get(start..).and_then(|tail| tail.find(separator)) {
        Some(offset) => address.get(..start + offset).unwrap_or(address),
        None => address,
    };
    let host = match bracket_span(host_and_port) {
        Some((open, close)) => format!(
            "{}{}",
            host_and_port.get(..open).unwrap_or_default(),
            host_and_port.get(open + 1..close).unwrap_or_default()
        ),
        None => match host_and_port.split_once(':') {
            Some((name, port)) if port.is_empty() || is_port(port) => name.to_string(),
            _ => host_and_port.to_string(),
        },
    };

    match host.rsplit_once('@') {
        Some((_, host)) => host.to_string(),
        None => host,
    }
}

/// The byte positions of the `[` and `]` that Git reads as the brackets of
/// an IPv6 host in `text`: those after the first `@[`, or else at its start.
fn bracket_span(text: &str) -> Option<(usize, usize)> {
    let open = text.find("@[").map_or(0, |at| at + 1);
    let inside = text.get(open..)?.strip_prefix('[')?;
    let close = open + 1 + inside.find(']')?;

    Some((open, close))
}

/// Whether `text` is a port as Git reads it with `strtol`: optional leading
/// white space and sign, then digits only, below 65536.
fn is_port(text: &str) -> bool {
    let text = text.trim_start_matches(|character| matches!(character, ' ' | '\t'..='\r'));
    let (negative, digits) = match text.strip_prefix('-') {
        Some(digits) => (true, digits),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };

    !digits.is_empty()
        && digits.bytes().all(|byte| byte.is_ascii_digit())
        && digits
            .parse::<u32>()
            .is_ok_and(|port| port < 65536 && (!negative || port == 0))
}

/// `text` with each `%XX` escape replaced by its byte, as Git decodes an
/// `ssh://` address; a malformed escape stays as written.
fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        let escaped = bytes
            .get(index + 1..index + 3)
            .filter(|pair| byte == b'%' && pair.iter().all(u8::is_ascii_hexdigit))
            .and_then(|pair| std::str::from_utf8(pair).ok())
            .and_then(|pair| u8::from_str_radix(pair, 16).ok());
        if let Some(value) = escaped {
            decoded.push(value);
            index += 3;
        } else {
            decoded.push(byte);
            index += 1;
        }
    }

    String::from_utf8_lossy(&decoded).into_owned()
}

/// `address`, an IPv6 address, with the leading zeros of each group and of
/// each part of an embedded IPv4 address removed, so that `Ipv6Addr` reads
/// the spellings the BSD resolvers accept, such as `::ffff:127.0.0.01` and
/// `::00001`.
fn lenient_ipv6(address: &str) -> String {
    let unpadded = |text: &str| {
        let trimmed = text.trim_start_matches('0');

        if trimmed.is_empty() { "0" } else { trimmed }.to_string()
    };

    address
        .split(':')
        .map(|group| {
            if group.is_empty() {
                String::new()
            } else {
                group.split('.').map(unpadded).collect::<Vec<_>>().join(".")
            }
        })
        .collect::<Vec<_>>()
        .join(":")
}

/// `host` as the macOS resolver reads a dotted quad of four decimal numbers
/// with leading zeros, such as `0127.0.0.1`, where `inet_aton` reads octal.
fn decimal_quad(host: &str) -> Option<Ipv4Addr> {
    let octets = host
        .split('.')
        .map(|part| {
            part.bytes()
                .all(|byte| byte.is_ascii_digit())
                .then(|| part.parse::<u8>().ok())
                .flatten()
        })
        .collect::<Option<Vec<u8>>>()?;

    <[u8; 4]>::try_from(octets).ok().map(Ipv4Addr::from)
}

/// `host` as `inet_aton` reads an IPv4 address: one to four parts joined by
/// dots, each decimal, octal with a leading `0`, or hexadecimal with `0x`
/// and possibly no digits, the last one filling all the bytes the others
/// leave.
fn inet_aton(host: &str) -> Option<Ipv4Addr> {
    let numbers = host
        .split('.')
        .map(inet_number)
        .collect::<Option<Vec<u32>>>()?;
    let (last, leading) = numbers.split_last()?;
    if leading.len() > 3 {
        return None;
    }
    let mut octets = [0_u8; 4];
    for (octet, part) in octets.iter_mut().zip(leading) {
        *octet = u8::try_from(*part).ok()?;
    }
    let last = last.to_be_bytes();
    let (overflow, tail) = last.split_at(leading.len());
    if overflow.iter().any(|&byte| byte != 0) {
        return None;
    }
    octets.get_mut(leading.len()..)?.copy_from_slice(tail);

    Some(Ipv4Addr::from(octets))
}

/// One part of an address `inet_aton` reads, wrapping at 32 bits as the BSD
/// resolvers do for an address of one number, so `4294967296` still reads as
/// the address it wraps to.
fn inet_number(part: &str) -> Option<u32> {
    let (digits, radix) = match part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
        Some(hexadecimal) => (hexadecimal, 16),
        None => match part.strip_prefix('0').filter(|octal| !octal.is_empty()) {
            Some(octal) => (octal, 8),
            None => (part, 10),
        },
    };
    if digits.is_empty() && radix != 16 {
        return None;
    }

    digits.chars().try_fold(0_u32, |number, digit| {
        let digit = digit.to_digit(radix)?;

        Some(number.wrapping_mul(radix).wrapping_add(digit))
    })
}

/// Whether `character` is a format character that draws nothing but changes
/// how the text around it reads: a zero-width character, a direction mark,
/// an embedding or override, an isolate, a soft hyphen, a line or paragraph
/// separator, a tag character, or the byte-order mark.
fn is_invisible_format(character: char) -> bool {
    matches!(
        character,
        '\u{ad}'
            | '\u{61c}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{2029}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}'
            | '\u{feff}'
            | '\u{e0000}'..='\u{e007f}'
    )
}

#[cfg(test)]
#[path = "remote_test.rs"]
mod tests;
