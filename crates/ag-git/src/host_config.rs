//! The configuration host Git reads, listed before a command so the host can
//! switch off the hooks that configuration defines.
//!
//! Git 2.54 runs hooks defined in configuration (`hook.<name>.event` and
//! `hook.<name>.command`) from every scope, whatever `core.hooksPath` says,
//! and offers no switch that turns all of them off. An empty
//! `hook.<name>.event` value clears the events of that one hook, so the host
//! lists the names its command would see and clears each through the
//! command-scope configuration it passes. Files that conditional includes
//! name are listed whether their condition holds or not, since a Git
//! process the command starts in another directory may read them.
//!
//! A listing is reused while every file it depends on keeps its identity and
//! modification time: the files Git read, the files their includes name, and
//! the places a new configuration file would appear.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{self, Metadata};
use std::io::ErrorKind;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use super::repo::resolve_git_dir;

/// Arguments of the listing: every entry Git reads, from every scope and
/// every included file, with the file it came from, separated by NUL bytes.
/// It is a configuration read, so it runs no hook and no other program.
pub(super) const LISTING_ARGUMENTS: [&str; 5] =
    ["config", "--list", "-z", "--show-origin", "--includes"];

/// Environment variable that makes `git config`, and no other subcommand,
/// read one file instead of every scope; the listing runs without it.
pub(super) const LISTING_ONLY_FILE: &str = "GIT_CONFIG";

/// Environment variables, besides those starting with
/// [`CONFIGURATION_VARIABLE_PREFIX`], that decide which configuration files
/// Git reads.
const CONFIGURATION_VARIABLES: [&str; 7] = [
    "GIT_CEILING_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_DIR",
    "GIT_DISCOVERY_ACROSS_FILESYSTEM",
    "GIT_WORK_TREE",
    "HOME",
    "XDG_CONFIG_HOME",
];

/// Prefix of the environment variables that name configuration files or
/// carry configuration entries, such as `GIT_CONFIG_GLOBAL` and
/// `GIT_CONFIG_KEY_<n>`.
const CONFIGURATION_VARIABLE_PREFIX: &str = "GIT_CONFIG";

/// How recently a file may have changed before its listing is not reused:
/// a change within the same timestamp tick as the listing could otherwise
/// leave the file's identity and modification time as they were.
const RECENT_CHANGE: Duration = Duration::from_secs(2);

/// Listings kept at most; past them the cache starts again.
const MAX_LISTINGS: usize = 64;

/// Files that Git did not read but includes name, listed at most for one
/// command; past them the command fails instead of running hooks the host
/// did not list.
pub(super) const MAX_UNREAD_INCLUDES: usize = 256;

/// The listings of every host Git command of this process.
pub(super) static LISTINGS: ListingCache = ListingCache::new();

/// Listings reused while the files they depend on are unchanged.
pub(super) struct ListingCache {
    /// Listings by what they depend on besides files.
    listings: Mutex<BTreeMap<ListingKey, Listing>>,
}

impl ListingCache {
    /// Creates an empty cache.
    const fn new() -> Self {
        Self {
            listings: Mutex::new(BTreeMap::new()),
        }
    }

    /// Returns the configuration keys `hook.<name>.event` of every hook a
    /// listing made before the command names, when no file it depends on
    /// changed since.
    pub(super) fn hook_event_keys(&self, key: &ListingKey) -> Option<Vec<OsString>> {
        let listing = self
            .listings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
            .cloned()?;
        let unchanged = listing
            .stamps
            .iter()
            .all(|(path, stamp)| Stamp::read(path).as_ref() == Some(stamp));

        unchanged.then_some(listing.hook_event_keys)
    }

    /// Returns the configuration keys `hook.<name>.event` of every hook that
    /// `listings`, started at `started`, name, and keeps them for
    /// [`Self::hook_event_keys`] when the files they depend on can be
    /// watched and none changed since shortly before they started.
    pub(super) fn remember(
        &self,
        key: ListingKey,
        started: SystemTime,
        listings: &[Vec<u8>],
    ) -> Vec<OsString> {
        let entries = parse_listings(listings, &key.directory);
        let hook_event_keys = hook_event_keys(&entries);
        let stamps = watched_files(&entries, &key).and_then(|paths| {
            paths
                .into_iter()
                .map(|path| Stamp::read(&path).map(|stamp| (path, stamp)))
                .collect::<Option<Vec<_>>>()
        });
        let settled_since = started.checked_sub(RECENT_CHANGE).unwrap_or(started);
        if let Some(stamps) = stamps
            && !stamps
                .iter()
                .any(|(_, stamp)| stamp.changed_after(settled_since))
        {
            let mut listings = self.listings.lock().unwrap_or_else(PoisonError::into_inner);
            if listings.len() >= MAX_LISTINGS && !listings.contains_key(&key) {
                listings.clear();
            }
            listings.insert(
                key,
                Listing {
                    hook_event_keys: hook_event_keys.clone(),
                    stamps,
                },
            );
        }

        hook_event_keys
    }
}

/// What a listing depends on besides files: the directory Git runs in and
/// the environment that chooses its configuration files.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct ListingKey {
    /// Directory the command runs in.
    directory: PathBuf,
    /// Configuration variables with their values, command overrides first.
    environment: Vec<(OsString, OsString)>,
}

impl ListingKey {
    /// Builds the key of a command running in `directory` with `overrides`
    /// applied over the process environment.
    pub(super) fn new(directory: &Path, overrides: Vec<(OsString, OsString)>) -> Self {
        let mut environment = BTreeMap::new();
        for (name, value) in std::env::vars_os().chain(overrides) {
            if is_configuration_variable(&name) {
                environment.insert(name, value);
            }
        }

        Self {
            directory: directory.to_path_buf(),
            environment: environment.into_iter().collect(),
        }
    }

    /// Returns the value `name` has for the command.
    fn variable(&self, name: &str) -> Option<&OsString> {
        self.environment
            .iter()
            .find(|(variable, _)| variable.as_os_str() == name)
            .map(|(_, value)| value)
    }
}

/// One listing: the hook keys to clear and the files it depends on.
#[derive(Clone, Debug)]
struct Listing {
    /// Configuration keys `hook.<name>.event` of every hook it names.
    hook_event_keys: Vec<OsString>,
    /// Files the listing depends on, as they were when it was taken.
    stamps: Vec<(PathBuf, Stamp)>,
}

/// What the host knows of a file: whether it exists, and which file it is.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Stamp {
    /// Nothing is at the path.
    Absent,
    /// A directory, identified without its times, which change with every
    /// entry added below it.
    Directory {
        /// Device and inode of the directory.
        identity: (u64, u64),
    },
    /// A file, identified with its size and times.
    File {
        /// Time of the last change to the file's data or metadata.
        changed: SystemTime,
        /// Device and inode of the file.
        identity: (u64, u64),
        /// Size in bytes.
        length: u64,
        /// Time of the last change to the file's data.
        modified: SystemTime,
    },
}

impl Stamp {
    /// Reads the stamp of `path`, following symbolic links as Git does, or
    /// `None` when the file cannot be inspected.
    fn read(path: &Path) -> Option<Self> {
        match fs::metadata(path) {
            Ok(metadata) if metadata.is_dir() => Some(Self::Directory {
                identity: identity(&metadata),
            }),
            Ok(metadata) => Some(Self::File {
                changed: changed(&metadata)?,
                identity: identity(&metadata),
                length: metadata.len(),
                modified: metadata.modified().ok()?,
            }),
            Err(error) if error.kind() == ErrorKind::NotFound => Some(Self::Absent),
            Err(_) => None,
        }
    }

    /// Returns whether the file changed after `since`, when a change made
    /// during a listing could keep the stamp the listing saw.
    fn changed_after(&self, since: SystemTime) -> bool {
        match self {
            Self::Absent | Self::Directory { .. } => false,
            Self::File {
                changed, modified, ..
            } => *changed > since || *modified > since,
        }
    }
}

/// One configuration entry of a listing.
#[derive(Debug, Eq, PartialEq)]
struct ConfigurationEntry {
    /// Key as Git prints it: section and variable in lower case, the
    /// subsection as written.
    key: Vec<u8>,
    /// File the entry was read from, or `None` for the command line and
    /// other sources that are not files.
    origin: Option<PathBuf>,
    /// Value, or `None` for a key written without `=`.
    value: Option<Vec<u8>>,
}

/// Returns every file that an include of `listings` names, that Git did not
/// read, and that is not in `listed`: the targets of conditional includes
/// whose condition does not hold in this directory. It can hold for a Git
/// process the command starts elsewhere, such as the checkout `git worktree
/// add` runs in the new worktree, so the host lists such files as well.
pub(super) fn unread_includes(
    listings: &[Vec<u8>],
    key: &ListingKey,
    listed: &BTreeSet<PathBuf>,
) -> BTreeSet<PathBuf> {
    let entries = parse_listings(listings, &key.directory);
    let home = key.variable("HOME").map(PathBuf::from);
    let read = entries
        .iter()
        .filter_map(|entry| entry.origin.as_ref())
        .collect::<BTreeSet<_>>();

    entries
        .iter()
        .filter(|entry| is_include(&entry.key))
        .filter_map(|entry| {
            include_target(
                entry.value.as_deref()?,
                entry.origin.as_deref(),
                home.as_deref(),
            )
        })
        .filter(|target| !read.contains(target) && !listed.contains(target) && target.is_file())
        .collect()
}

/// Returns whether Git read `file` while making one of `listings`: whether
/// an entry of them comes from it.
pub(super) fn is_read(listings: &[Vec<u8>], key: &ListingKey, file: &Path) -> bool {
    parse_listings(listings, &key.directory)
        .iter()
        .any(|entry| entry.origin.as_deref() == Some(file))
}

/// Parses every listing of one command.
fn parse_listings(listings: &[Vec<u8>], directory: &Path) -> Vec<ConfigurationEntry> {
    listings
        .iter()
        .flat_map(|stdout| parse_listing(stdout, directory))
        .collect()
}

/// Parses a listing made with [`LISTING_ARGUMENTS`] in `directory`, the
/// directory relative origins are resolved against.
fn parse_listing(stdout: &[u8], directory: &Path) -> Vec<ConfigurationEntry> {
    let mut fields = stdout.split(|byte| *byte == 0);
    let mut entries = Vec::new();
    while let (Some(origin), Some(entry)) = (fields.next(), fields.next()) {
        let (key, value) = match entry.iter().position(|byte| *byte == b'\n') {
            Some(newline) => (&entry[..newline], Some(entry[newline + 1..].to_vec())),
            None => (entry, None),
        };
        let origin = origin
            .strip_prefix(b"file:")
            .map(|path| directory.join(path_from_bytes(path)));
        entries.push(ConfigurationEntry {
            key: key.to_vec(),
            origin,
            value,
        });
    }

    entries
}

/// Returns `hook.<name>.event` for every hook name that an event or command
/// key of `entries` defines, each once.
fn hook_event_keys(entries: &[ConfigurationEntry]) -> Vec<OsString> {
    let names = entries
        .iter()
        .filter_map(|entry| {
            let rest = entry.key.strip_prefix(b"hook.")?;

            rest.strip_suffix(b".event")
                .or_else(|| rest.strip_suffix(b".command"))
        })
        .collect::<BTreeSet<_>>();

    names
        .into_iter()
        .map(|name| {
            let mut key = b"hook.".to_vec();
            key.extend_from_slice(name);
            key.extend_from_slice(b".event");

            os_string_from_bytes(key)
        })
        .collect()
}

/// Returns every file a listing depends on, or `None` when an include names
/// a file the host cannot locate, so the listing is never reused.
///
/// These are the files the entries came from, the files their includes
/// name, whether Git read them or not, and the places where a new global,
/// repository, or worktree configuration file would appear.
fn watched_files(entries: &[ConfigurationEntry], key: &ListingKey) -> Option<Vec<PathBuf>> {
    let home = key.variable("HOME").map(PathBuf::from);
    let mut paths = BTreeSet::new();
    for entry in entries {
        if let Some(origin) = &entry.origin {
            paths.insert(origin.clone());
        }
        if is_include(&entry.key) {
            let target = include_target(
                entry.value.as_deref()?,
                entry.origin.as_deref(),
                home.as_deref(),
            )?;
            paths.insert(target);
        }
    }
    if let Some(global) = key.variable("GIT_CONFIG_GLOBAL") {
        paths.insert(PathBuf::from(global));
    } else {
        let configuration_home = key
            .variable("XDG_CONFIG_HOME")
            .filter(|directory| !directory.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|home| home.join(".config")));
        paths.extend(configuration_home.map(|directory| directory.join("git").join("config")));
        paths.extend(home.as_ref().map(|home| home.join(".gitconfig")));
    }
    if let Some(system) = key.variable("GIT_CONFIG_SYSTEM") {
        paths.insert(PathBuf::from(system));
    }
    let git_dir = resolve_git_dir(&key.directory).unwrap_or_else(|| key.directory.clone());
    let common_dir = fs::read_to_string(git_dir.join("commondir")).map_or_else(
        |_| git_dir.clone(),
        |common| git_dir.join(common.trim_end()),
    );
    paths.insert(key.directory.join(".git"));
    paths.insert(git_dir.join("config.worktree"));
    paths.insert(common_dir.join("config"));

    Some(paths.into_iter().collect())
}

/// Returns whether `key` is an `include.path` or `includeIf.<condition>.path`
/// entry.
fn is_include(key: &[u8]) -> bool {
    key == b"include.path" || (key.starts_with(b"includeif.") && key.ends_with(b".path"))
}

/// Resolves the file an include names as Git does: `~/` from `home`, and a
/// relative path from the directory of the file holding the include.
/// Returns `None` for a form the host does not resolve, such as `~user/` or
/// `%(prefix)/`.
fn include_target(value: &[u8], origin: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    if value == b"~" {
        return home.map(Path::to_path_buf);
    }
    if let Some(rest) = value.strip_prefix(b"~/") {
        return home.map(|home| home.join(path_from_bytes(rest)));
    }
    if value.starts_with(b"~") || value.starts_with(b"%(") {
        return None;
    }
    let path = path_from_bytes(value);
    if path.is_absolute() {
        return Some(path);
    }

    origin?.parent().map(|directory| directory.join(path))
}

/// Returns whether the environment variable `name` decides which
/// configuration Git reads.
fn is_configuration_variable(name: &OsString) -> bool {
    name.to_str().is_some_and(|name| {
        name.starts_with(CONFIGURATION_VARIABLE_PREFIX) || CONFIGURATION_VARIABLES.contains(&name)
    })
}

/// Returns the path whose bytes Git printed.
fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    PathBuf::from(os_string_from_bytes(bytes.to_vec()))
}

/// Returns the platform string of `bytes`, keeping bytes that are not UTF-8
/// where the platform can.
#[cfg(unix)]
fn os_string_from_bytes(bytes: Vec<u8>) -> OsString {
    std::os::unix::ffi::OsStringExt::from_vec(bytes)
}

/// Returns the platform string of `bytes`, keeping bytes that are not UTF-8
/// where the platform can.
#[cfg(not(unix))]
fn os_string_from_bytes(bytes: Vec<u8>) -> OsString {
    String::from_utf8_lossy(&bytes).into_owned().into()
}

/// Returns the device and inode of a file.
#[cfg(unix)]
fn identity(metadata: &Metadata) -> (u64, u64) {
    (metadata.dev(), metadata.ino())
}

/// Returns the device and inode of a file, which this platform does not
/// report.
#[cfg(not(unix))]
fn identity(_metadata: &Metadata) -> (u64, u64) {
    (0, 0)
}

/// Returns when a file's data or metadata last changed, a time no process
/// can set.
#[cfg(unix)]
fn changed(metadata: &Metadata) -> Option<SystemTime> {
    let seconds = u64::try_from(metadata.ctime()).ok()?;
    let nanoseconds = u32::try_from(metadata.ctime_nsec()).ok()?;

    SystemTime::UNIX_EPOCH.checked_add(Duration::new(seconds, nanoseconds))
}

/// Returns when a file's data last changed, the closest time this platform
/// reports.
#[cfg(not(unix))]
fn changed(metadata: &Metadata) -> Option<SystemTime> {
    metadata.modified().ok()
}

#[cfg(test)]
#[path = "host_config_test.rs"]
mod tests;
