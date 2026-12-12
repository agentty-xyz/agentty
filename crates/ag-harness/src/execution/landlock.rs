//! Landlock write enforcement for Linux write grants: workspace
//! directories, the temporary directory, writable roots, and host caches;
//! and confinement of Unix-socket grants.
//!
//! Bubblewrap mounts keep the workspace read-only and Git metadata that
//! exists at launch immutable, and mount boundaries reject cross-mount hard
//! links and renames on their own; Landlock additionally confines every
//! write of the shell and its descendants to the granted directories, so
//! the remaining mount-writable paths — the sandbox-private tmpfs root,
//! even through symlinks — stay unreachable and rename and link rights stay
//! scoped to each grant.
//! Enforcement requires ABI 3 (Linux 6.2): earlier kernels cannot restrict
//! `truncate`, so write grants fail closed there.
//!
//! Unix-socket grants require ABI 9 (Linux 7.1), whose
//! `LANDLOCK_ACCESS_FS_RESOLVE_UNIX` right limits `connect` and addressed
//! `sendmsg` to the granted socket paths: mounts alone cannot, since
//! connecting needs only write permission on the socket, which a read-only
//! mount keeps. Sockets created inside the sandbox stay reachable. The
//! `LANDLOCK_SCOPE_ABSTRACT_UNIX_SOCKET` scope (ABI 6) also keeps abstract
//! sockets created outside the sandbox unreachable, beside the private
//! network namespace that already hides the host's. Socket grants exclude
//! the network grant: in the host's network namespace commands could listen
//! on abstract names host programs connect to, which no scope prevents.
//! Older kernels leave Unix-domain sockets closed.
//! The kernel API has no libc wrapper, so this module owns the workspace's
//! only unsafe blocks: three raw syscalls on plain values and descriptors
//! held in `OwnedFd`.

use std::io;
#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

#[cfg(target_os = "linux")]
use rustix::fs::{Mode, OFlags};

use super::contract::ExecutionError;
#[cfg(target_os = "linux")]
use super::wire::Launch;

/// `truncate` joined the handled rights in ABI 3; without it a command could
/// empty files it cannot otherwise write.
const REQUIRED_ABI: i64 = 3;

/// `LANDLOCK_ACCESS_FS_RESOLVE_UNIX` joined the handled rights in ABI 9.
const UNIX_SOCKET_ABI: i64 = 9;

const ACCESS_WRITE_FILE: u64 = 1 << 1;
const ACCESS_REMOVE_DIR: u64 = 1 << 4;
const ACCESS_REMOVE_FILE: u64 = 1 << 5;
const ACCESS_MAKE_CHAR: u64 = 1 << 6;
const ACCESS_MAKE_DIR: u64 = 1 << 7;
const ACCESS_MAKE_REG: u64 = 1 << 8;
const ACCESS_MAKE_SOCK: u64 = 1 << 9;
const ACCESS_MAKE_FIFO: u64 = 1 << 10;
const ACCESS_MAKE_BLOCK: u64 = 1 << 11;
const ACCESS_MAKE_SYM: u64 = 1 << 12;
const ACCESS_REFER: u64 = 1 << 13;
const ACCESS_TRUNCATE: u64 = 1 << 14;
/// Connecting, or sending with an address, to a pathname Unix-domain socket
/// created outside the sandbox.
const ACCESS_RESOLVE_UNIX: u64 = 1 << 16;

/// Connecting to an abstract Unix-domain socket created outside the
/// sandbox.
const SCOPE_ABSTRACT_UNIX_SOCKET: u64 = 1;

/// Every write-type right up to the required ABI. Reads and execution stay
/// governed by the launcher mounts.
const GRANT_ACCESS: u64 = ACCESS_WRITE_FILE
    | ACCESS_REMOVE_DIR
    | ACCESS_REMOVE_FILE
    | ACCESS_MAKE_CHAR
    | ACCESS_MAKE_DIR
    | ACCESS_MAKE_REG
    | ACCESS_MAKE_SOCK
    | ACCESS_MAKE_FIFO
    | ACCESS_MAKE_BLOCK
    | ACCESS_MAKE_SYM
    | ACCESS_REFER
    | ACCESS_TRUNCATE;

/// Non-directory rights for the bound `/dev/null` device.
const DEVICE_ACCESS: u64 = ACCESS_WRITE_FILE | ACCESS_TRUNCATE;

/// Rights on one host cache file, such as a lock file: its contents only.
#[cfg(target_os = "linux")]
const FILE_ACCESS: u64 = ACCESS_WRITE_FILE | ACCESS_TRUNCATE;

#[cfg(target_os = "linux")]
const RULE_PATH_BENEATH: u32 = 1;

#[cfg(target_os = "linux")]
const CREATE_RULESET_VERSION: u32 = 1;

/// Fails closed before execution when write grants require Landlock
/// enforcement this kernel cannot provide.
pub(super) fn validate_write_grants(grants: usize, abi: i64) -> Result<(), ExecutionError> {
    if grants > 0 && !enforceable(abi) {
        return Err(ExecutionError::Unsupported);
    }

    Ok(())
}

/// Returns whether a kernel with Landlock ABI `abi` confines Unix-socket
/// grants to their paths, so the sandbox can open Unix-domain sockets.
pub(super) fn confines_unix_sockets(abi: i64) -> bool {
    abi >= UNIX_SOCKET_ABI
}

/// Restricts the calling launcher thread — and through inheritance the shell
/// and all its descendants — to the granted write directories and Unix
/// sockets before any untrusted code runs. Without grants the mounts
/// already enforce the read-only policy, seccomp keeps Unix-domain sockets
/// closed, and no ruleset is installed.
#[cfg(target_os = "linux")]
pub(super) fn confine(configuration: &Launch) -> io::Result<()> {
    let writes = !configuration.writes.is_empty() || !configuration.write_files.is_empty();
    let sockets = !configuration.unix_sockets.is_empty();
    if !writes && !sockets {
        return Ok(());
    }
    // Preparation keeps socket grants apart from the network grant, whose
    // shared network namespace would expose the host's abstract names to
    // listeners.
    if sockets && configuration.network {
        return Err(io::Error::other(
            "Unix-socket grants exclude the network grant",
        ));
    }
    let mut rules = Vec::new();
    for socket in &configuration.unix_sockets {
        match rustix::fs::open(
            socket,
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(anchor) => {
                // A rule on a directory would reach every socket beneath it.
                let stat = rustix::fs::fstat(&anchor)?;
                if rustix::fs::FileType::from_raw_mode(stat.st_mode) != rustix::fs::FileType::Socket
                {
                    return Err(io::Error::other("socket grant is not a socket"));
                }
                rules.push((anchor, ACCESS_RESOLVE_UNIX));
            }
            // A socket missing at launch stays unreachable.
            Err(rustix::io::Errno::NOENT) => {}
            Err(error) => return Err(error.into()),
        }
    }
    for (index, write) in configuration.writes.iter().enumerate() {
        let grant = directory(write)?;
        let stat = rustix::fs::fstat(&grant)?;
        verify_grant_identity(
            configuration.write_nodes.get(index).copied(),
            (stat.st_dev, stat.st_ino),
        )?;
        rules.push((grant, GRANT_ACCESS));
    }
    for (index, write) in configuration.write_files.iter().enumerate() {
        let grant = rustix::fs::open(
            write,
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let stat = rustix::fs::fstat(&grant)?;
        verify_grant_identity(
            configuration.write_file_nodes.get(index).copied(),
            (stat.st_dev, stat.st_ino),
        )?;
        rules.push((grant, FILE_ACCESS));
    }
    if writes {
        let device = rustix::fs::open("/dev/null", OFlags::PATH | OFlags::CLOEXEC, Mode::empty())?;
        rules.push((device, DEVICE_ACCESS));
    }
    let (handled_access_fs, scoped) = ruleset_access(abi(), writes, sockets)?;
    let ruleset = ruleset(handled_access_fs, scoped)?;
    for (anchor, access) in &rules {
        add_rule(&ruleset, anchor, *access)?;
    }
    rustix::thread::set_no_new_privs(true)?;

    restrict(&ruleset)
}

/// Opens the directory at `path` as a rule anchor without following a final
/// link.
#[cfg(target_os = "linux")]
fn directory(path: &std::path::Path) -> io::Result<OwnedFd> {
    Ok(rustix::fs::open(
        path,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?)
}

/// The validated identity of one write grant must match the directory
/// actually mounted at the grant path, so a path swapped for an alias between
/// host validation and launch cannot expose another hierarchy.
fn verify_grant_identity(expected: Option<(u64, u64)>, mounted: (u64, u64)) -> io::Result<()> {
    if expected != Some(mounted) {
        return Err(io::Error::other("write grant identity changed"));
    }

    Ok(())
}

/// Returns the handled file system rights and scopes of the ruleset for
/// write grants (`writes`) and Unix-socket grants (`sockets`) on a kernel
/// with Landlock ABI `abi`.
///
/// # Errors
/// Returns an error when the kernel cannot enforce one of the grants.
fn ruleset_access(abi: i64, writes: bool, sockets: bool) -> io::Result<(u64, u64)> {
    if (writes && !enforceable(abi)) || (sockets && !confines_unix_sockets(abi)) {
        return Err(io::Error::other("Landlock enforcement unavailable"));
    }
    let mut handled_access_fs = 0;
    let mut scoped = 0;
    if writes {
        handled_access_fs |= GRANT_ACCESS;
    }
    if sockets {
        handled_access_fs |= ACCESS_RESOLVE_UNIX;
        scoped |= SCOPE_ABSTRACT_UNIX_SOCKET;
    }

    Ok((handled_access_fs, scoped))
}

fn enforceable(abi: i64) -> bool {
    abi >= REQUIRED_ABI
}

/// Best-available Landlock ABI; a negative value reports unavailability.
#[cfg(target_os = "linux")]
#[expect(unsafe_code, reason = "the Landlock kernel API has no libc wrapper")]
pub(super) fn abi() -> i64 {
    // SAFETY: the version probe passes no pointers and creates nothing.
    unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<libc::c_void>(),
            0usize,
            CREATE_RULESET_VERSION,
        )
    }
}

#[cfg(target_os = "linux")]
#[repr(C)]
struct RulesetAttribute {
    handled_access_fs: u64,
    /// Network rights (ABI 4), which mounts and seccomp govern instead.
    handled_access_net: u64,
    /// Scopes (ABI 6). Older kernels accept the larger attribute while the
    /// fields they lack stay zero.
    scoped: u64,
}

#[cfg(target_os = "linux")]
#[repr(C, packed)]
struct PathBeneathAttribute {
    allowed_access: u64,
    parent_fd: RawFd,
}

#[cfg(target_os = "linux")]
#[expect(unsafe_code, reason = "the Landlock kernel API has no libc wrapper")]
fn ruleset(handled_access_fs: u64, scoped: u64) -> io::Result<OwnedFd> {
    let attribute = RulesetAttribute {
        handled_access_fs,
        handled_access_net: 0,
        scoped,
    };
    // SAFETY: the attribute outlives the call and its exact size is passed.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &raw const attribute,
            size_of::<RulesetAttribute>(),
            0u32,
        )
    };
    let fd = RawFd::try_from(fd).map_err(io::Error::other)?;
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a nonnegative result is a newly created descriptor we own.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

#[cfg(target_os = "linux")]
#[expect(unsafe_code, reason = "the Landlock kernel API has no libc wrapper")]
fn add_rule(ruleset: &OwnedFd, parent: &OwnedFd, allowed_access: u64) -> io::Result<()> {
    let attribute = PathBeneathAttribute {
        allowed_access,
        parent_fd: parent.as_raw_fd(),
    };
    // SAFETY: the attribute outlives the call; both descriptors stay open.
    let result = unsafe {
        libc::syscall(
            libc::SYS_landlock_add_rule,
            ruleset.as_raw_fd(),
            RULE_PATH_BENEATH,
            &raw const attribute,
            0u32,
        )
    };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }

    Ok(())
}

#[cfg(target_os = "linux")]
#[expect(unsafe_code, reason = "the Landlock kernel API has no libc wrapper")]
fn restrict(ruleset: &OwnedFd) -> io::Result<()> {
    // SAFETY: applies the open ruleset descriptor to the calling thread.
    let result =
        unsafe { libc::syscall(libc::SYS_landlock_restrict_self, ruleset.as_raw_fd(), 0u32) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }

    Ok(())
}

#[cfg(test)]
#[path = "landlock_test.rs"]
mod tests;
