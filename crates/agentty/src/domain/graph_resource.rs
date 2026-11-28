//! User-selectable limits on the machine resources graph nodes take: how
//! many writers run at once, and how much disk space stays free.

use std::num::NonZeroUsize;

use ag_session::GraphBlockedReason;

/// Graph nodes that run at once across every session, readers and writers
/// alike, so also the most writers the pool can usefully hold.
pub const GRAPH_DISPATCH_CAPACITY: NonZeroUsize = NonZeroUsize::MIN.saturating_add(7);

/// Bytes in one GiB, the unit of [`DiskSpaceFloor`].
const GIB: u64 = 1 << 30;

/// Graph writer nodes that run at once across every session, each in its own
/// build output.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum GraphWriterLimit {
    /// Half the machine's cores, at least two and at most
    /// [`GRAPH_DISPATCH_CAPACITY`].
    #[default]
    Automatic,
    /// A fixed number of writers, at most [`GRAPH_DISPATCH_CAPACITY`].
    Fixed(NonZeroUsize),
}

impl GraphWriterLimit {
    /// Selectable limits in settings display order.
    pub const ALL: [Self; 5] = [
        Self::Automatic,
        Self::Fixed(NonZeroUsize::MIN),
        Self::Fixed(NonZeroUsize::MIN.saturating_add(1)),
        Self::Fixed(NonZeroUsize::MIN.saturating_add(3)),
        Self::Fixed(GRAPH_DISPATCH_CAPACITY),
    ];
    /// Persisted value of [`Self::Automatic`].
    const AUTOMATIC: &'static str = "auto";

    /// Returns the pool size on a machine with `cores` cores:
    /// `max(2, cores / 2)` for [`Self::Automatic`], never more than the
    /// graph dispatch capacity.
    #[must_use]
    pub fn resolve(self, cores: NonZeroUsize) -> NonZeroUsize {
        let limit = match self {
            Self::Automatic => NonZeroUsize::new((cores.get() / 2).max(2)).unwrap_or(cores),
            Self::Fixed(limit) => limit,
        };

        limit.min(GRAPH_DISPATCH_CAPACITY)
    }

    /// Returns the value shown in settings, the same on every machine.
    #[must_use]
    pub fn label(self) -> String {
        match self {
            Self::Automatic => "Auto".to_string(),
            Self::Fixed(limit) => limit.to_string(),
        }
    }

    /// Returns the persisted value of this limit.
    #[must_use]
    pub fn to_persisted(self) -> String {
        match self {
            Self::Automatic => Self::AUTOMATIC.to_string(),
            Self::Fixed(limit) => limit.to_string(),
        }
    }

    /// Parses a persisted limit: `auto` or a whole number of writers from one
    /// to [`GRAPH_DISPATCH_CAPACITY`].
    ///
    /// Returns `None` for any other value, so callers fall back to
    /// [`GraphWriterLimit::default`].
    #[must_use]
    pub fn parse_persisted(value: &str) -> Option<Self> {
        if value == Self::AUTOMATIC {
            return Some(Self::Automatic);
        }

        value
            .parse::<NonZeroUsize>()
            .ok()
            .filter(|limit| *limit <= GRAPH_DISPATCH_CAPACITY)
            .map(Self::Fixed)
    }
}

/// Free disk space, in GiB, that the host is to keep on the volume of graph
/// worktrees once graph nodes get worktrees of their own: it would create no
/// further worktree below it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DiskSpaceFloor(u64);

impl DiskSpaceFloor {
    /// Selectable floors in settings display order; zero leaves only the
    /// size of the largest existing worktree.
    pub const ALL: [Self; 5] = [Self(0), Self(10), Self(20), Self(50), Self(100)];
    /// Largest floor a persisted value may name, in GiB.
    pub const MAX_GIB: u64 = 1024;

    /// Returns the floor in GiB.
    #[must_use]
    pub fn gib(self) -> u64 {
        self.0
    }

    /// Returns the persisted value of this floor.
    #[must_use]
    pub fn to_persisted(self) -> String {
        self.0.to_string()
    }

    /// Parses a persisted floor: a whole number of GiB from zero to
    /// [`Self::MAX_GIB`].
    ///
    /// Returns `None` for any other value, so callers fall back to
    /// [`DiskSpaceFloor::default`].
    #[must_use]
    pub fn parse_persisted(value: &str) -> Option<Self> {
        value
            .parse::<u64>()
            .ok()
            .filter(|gib| *gib <= Self::MAX_GIB)
            .map(Self)
    }

    /// Decides whether one more graph worktree may be created on a volume
    /// with `free` bytes available, where the largest existing worktree of
    /// the same project measures `largest_sibling` bytes.
    ///
    /// It needs the larger of this floor and twice that sibling, since a new
    /// worktree's build output can grow as large as an existing one's.
    ///
    /// # Errors
    /// Returns [`GraphBlockedReason::DiskSpace`] with the bytes free and
    /// needed when `free` is below that.
    pub fn admit(self, free: u64, largest_sibling: u64) -> Result<(), GraphBlockedReason> {
        let needed = self
            .0
            .saturating_mul(GIB)
            .max(largest_sibling.saturating_mul(2));
        if free < needed {
            return Err(GraphBlockedReason::DiskSpace { free, needed });
        }

        Ok(())
    }
}

impl Default for DiskSpaceFloor {
    /// Keeps 20 GiB free.
    fn default() -> Self {
        Self(20)
    }
}

/// Formats `bytes` in GiB for the user: whole GiB from 10 GiB, otherwise
/// with one decimal.
#[must_use]
pub fn format_gib(bytes: u64) -> String {
    let tenths = u128::from(bytes) * 10 / u128::from(GIB);
    if tenths >= 100 {
        return format!("{} GiB", tenths / 10);
    }

    format!("{}.{} GiB", tenths / 10, tenths % 10)
}

#[cfg(test)]
#[path = "graph_resource_test.rs"]
mod tests;
