//! The process's and the machine's memory as Linux's `/proc` reports it,
//! which the worker logs after each embedding round, so
//! its fit on a small machine can be read from the logs. It holds numbers
//! only.

use std::path::Path;

/// Memory figures, each in kB and `None` where `/proc` does not report it, as
/// on a system without `/proc`.
#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct Memory {
    /// The machine's memory that new allocations can still get.
    pub(crate) mem_available: Option<u64>,
    /// The machine's memory.
    pub(crate) mem_total: Option<u64>,
    /// The process's peak resident memory.
    pub(crate) vm_hwm: Option<u64>,
    /// The process's resident memory now.
    pub(crate) vm_rss: Option<u64>,
}

impl Memory {
    /// Returns this process's and this machine's memory now.
    pub(crate) fn read() -> Self {
        Self::from_files(Path::new("/proc/self/status"), Path::new("/proc/meminfo"))
    }

    /// Returns the memory the process `status` and `meminfo` files report;
    /// a file that cannot be read reports nothing.
    pub(crate) fn from_files(status: &Path, meminfo: &Path) -> Self {
        let status = std::fs::read_to_string(status).unwrap_or_default();
        let meminfo = std::fs::read_to_string(meminfo).unwrap_or_default();

        Self {
            mem_available: field(&meminfo, "MemAvailable"),
            mem_total: field(&meminfo, "MemTotal"),
            vm_hwm: field(&status, "VmHWM"),
            vm_rss: field(&status, "VmRSS"),
        }
    }
}

/// Returns the kB of the line `<key>: <number> kB` of `text`.
fn field(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        line.strip_prefix(key)?
            .strip_prefix(':')?
            .trim()
            .strip_suffix("kB")?
            .trim()
            .parse()
            .ok()
    })
}

#[cfg(test)]
#[path = "memory_test.rs"]
mod tests;
