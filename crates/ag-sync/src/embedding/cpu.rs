//! The machine's processor time as Linux's `/proc/stat` reports it, and its
//! page faults as `/proc/vmstat` counts them, which the embedder logs for
//! each page it embeds. Time a hypervisor kept the machine from running shows
//! as steal. It holds numbers
//! only.

use std::path::Path;

/// How many ticks `/proc/stat` counts per second: Linux's `USER_HZ`, which
/// its ABI fixes at 100.
const TICKS_PER_SECOND: u64 = 100;

/// Processor time since the machine started, summed over its processors,
/// in milliseconds, with its page faults so far.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Cpu {
    /// Time spent running anything: user, nice, system, interrupts.
    pub(crate) busy_ms: u64,
    /// The part of the busy time spent in the kernel: system and
    /// interrupts.
    pub(crate) system_ms: u64,
    /// Time the machine wanted to run but the hypervisor ran something else.
    pub(crate) steal_ms: u64,
    /// Page faults, or `None` where `/proc/vmstat` does not count them.
    pub(crate) page_faults: Option<u64>,
}

impl Cpu {
    /// Returns this machine's processor time and page faults now, or `None`
    /// where `/proc/stat` is missing.
    pub(crate) fn read() -> Option<Self> {
        Self::from_files(Path::new("/proc/stat"), Path::new("/proc/vmstat"))
    }

    /// Returns the processor time the `stat` file reports on its `cpu`
    /// line, with the `pgfault` count of the `vmstat` file, or `None` when
    /// `stat` cannot be read or has no such line.
    pub(crate) fn from_files(stat: &Path, vmstat: &Path) -> Option<Self> {
        let stat = std::fs::read_to_string(stat).ok()?;
        let ticks: Vec<u64> = stat
            .lines()
            .find_map(|line| line.strip_prefix("cpu "))?
            .split_whitespace()
            .map_while(|field| field.parse().ok())
            .collect();
        // user nice system idle iowait irq softirq steal
        let [user, nice, system, _, _, irq, softirq, steal, ..] = ticks[..] else {
            return None;
        };
        let kernel = [irq, softirq].into_iter().fold(system, u64::saturating_add);
        let page_faults = std::fs::read_to_string(vmstat).ok().and_then(|vmstat| {
            vmstat
                .lines()
                .find_map(|line| line.strip_prefix("pgfault ")?.trim().parse().ok())
        });

        Some(Self {
            busy_ms: milliseconds([nice, kernel].into_iter().fold(user, u64::saturating_add)),
            system_ms: milliseconds(kernel),
            steal_ms: milliseconds(steal),
            page_faults,
        })
    }

    /// Returns what was spent from `before` to `after`, each count zero where
    /// it went back, and nothing unless both readings exist. The page faults
    /// are unknown unless both readings counted them.
    pub(crate) fn spent(before: Option<Self>, after: Option<Self>) -> Spent {
        let (Some(before), Some(after)) = (before, after) else {
            return Spent::default();
        };

        Spent {
            busy_ms: Some(after.busy_ms.saturating_sub(before.busy_ms)),
            system_ms: Some(after.system_ms.saturating_sub(before.system_ms)),
            steal_ms: Some(after.steal_ms.saturating_sub(before.steal_ms)),
            page_faults: after
                .page_faults
                .zip(before.page_faults)
                .map(|(after, before)| after.saturating_sub(before)),
        }
    }
}

/// What two [`Cpu`] readings tell was spent between them, each `None` where
/// it is unknown.
#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct Spent {
    /// Busy time, in milliseconds.
    pub(crate) busy_ms: Option<u64>,
    /// The part of the busy time spent in the kernel, in milliseconds.
    pub(crate) system_ms: Option<u64>,
    /// Steal time, in milliseconds.
    pub(crate) steal_ms: Option<u64>,
    /// Page faults.
    pub(crate) page_faults: Option<u64>,
}

/// Returns `ticks` of `/proc/stat` in milliseconds.
fn milliseconds(ticks: u64) -> u64 {
    ticks.saturating_mul(1_000 / TICKS_PER_SECOND)
}

#[cfg(test)]
#[path = "cpu_test.rs"]
mod tests;
