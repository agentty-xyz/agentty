//! User-selectable limits on the machine resources graph nodes take: how
//! many writers run at once, and how much disk space stays free.

use std::num::NonZeroUsize;

use ag_session::{GraphBlockedReason, TaskWorktreeId};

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
    const AUTOMATIC: &str = "auto";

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

/// Free disk space, in GiB, that the host keeps on the volume of graph
/// worktrees: it creates no further standalone worktree below it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DiskSpaceFloor(u64);

impl DiskSpaceFloor {
    /// Selectable floors in settings display order. Zero keeps no fixed
    /// amount free: a new worktree then needs only twice the largest
    /// measured worktree, plus as much again for each one not measured
    /// yet, and nothing for those while none is measured.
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
    /// with `free` bytes available, where the largest measured worktree of
    /// the same project takes `largest_sibling` bytes and `unmeasured` more
    /// of its worktrees are being created or not yet measured.
    ///
    /// It needs the larger of this floor and twice that sibling, since a new
    /// worktree's build output can grow as large as an existing one's, plus
    /// what the unmeasured ones are expected to take once they fill: the
    /// largest sibling each, or, while none is measured, this floor or the
    /// default floor, whichever is less: the floor says how much to keep
    /// free, not how large a worktree grows, so only a floor below the
    /// default lowers that estimate, and a floor of zero reserves nothing.
    /// So nodes that become ready together are not all admitted on one
    /// reading of the free space.
    ///
    /// # Errors
    /// Returns [`GraphBlockedReason::DiskSpace`] with the bytes free and
    /// needed when `free` is below that.
    pub fn admit(
        self,
        free: u64,
        largest_sibling: u64,
        unmeasured: usize,
    ) -> Result<(), GraphBlockedReason> {
        let expected = if largest_sibling == 0 {
            self.0.min(Self::default().0).saturating_mul(GIB)
        } else {
            largest_sibling
        };
        let needed = self
            .0
            .saturating_mul(GIB)
            .max(largest_sibling.saturating_mul(2))
            .saturating_add(expected.saturating_mul(u64::try_from(unmeasured).unwrap_or(u64::MAX)));
        if free < needed {
            return Err(GraphBlockedReason::DiskSpace {
                free,
                needed,
                unmeasured,
            });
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

/// What a directory was measured to take on disk.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MeasuredSize {
    /// Bytes counted.
    pub bytes: u64,
    /// Whether counting stopped early, so it takes at least `bytes`.
    pub is_lower_bound: bool,
}

impl MeasuredSize {
    /// The size for the user, such as `1.4 GiB` or `at least 312 MiB`.
    #[must_use]
    pub fn label(self) -> String {
        let size = format_size(self.bytes);
        if self.is_lower_bound {
            return format!("at least {size}");
        }

        size
    }
}

/// What a session's standalone worktrees take, as the graph inspector
/// shows it and the orchestrator's brief can read it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TaskWorktreeUsage {
    /// Each worktree the session keeps, in any state, with its last
    /// measured size.
    pub worktrees: Vec<(TaskWorktreeId, Option<MeasuredSize>)>,
}

impl TaskWorktreeUsage {
    /// Worktrees the session keeps, in any state.
    #[must_use]
    pub fn used(&self) -> usize {
        self.worktrees.len()
    }

    /// What the worktrees take together, a lower bound when a walk stopped
    /// early or a worktree is not measured yet; `None` while none is
    /// measured.
    #[must_use]
    pub fn total(&self) -> Option<MeasuredSize> {
        let mut measured = self
            .worktrees
            .iter()
            .filter_map(|(_, size)| *size)
            .peekable();
        measured.peek()?;
        let unmeasured = self.worktrees.iter().any(|(_, size)| size.is_none());

        Some(measured.fold(
            MeasuredSize {
                bytes: 0,
                is_lower_bound: unmeasured,
            },
            |total, size| MeasuredSize {
                bytes: total.bytes.saturating_add(size.bytes),
                is_lower_bound: total.is_lower_bound || size.is_lower_bound,
            },
        ))
    }

    /// The last measured size of `worktree`, when the session keeps it and
    /// it was measured.
    #[must_use]
    pub fn size_of(&self, worktree: &TaskWorktreeId) -> Option<MeasuredSize> {
        self.worktrees
            .iter()
            .find(|(id, _)| id == worktree)
            .and_then(|(_, size)| *size)
    }
}

/// An ignored directory of a standalone worktree the user may free, with
/// what it takes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReclaimDirectory {
    /// Path relative to the worktree root, ending in `/`.
    pub path: String,
    /// What it was measured to take.
    pub size: MeasuredSize,
}

/// The ignored directories of one standalone worktree the user may free.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReclaimTarget {
    /// Directories to free, largest first.
    pub directories: Vec<ReclaimDirectory>,
    /// The worktree that holds them.
    pub worktree: TaskWorktreeId,
}

/// What freeing a session's ignored worktree directories would delete, as
/// the graph inspector lists it before the user confirms.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ReclaimOffer {
    /// Directories a shorter listing left out, which are not deleted.
    pub omitted: usize,
    /// Worktrees with directories to free.
    pub targets: Vec<ReclaimTarget>,
}

impl ReclaimOffer {
    /// Keeps only what a listing of at most `rows` lines shows, the total
    /// and a note of what was left out included, so nothing deleted was
    /// off screen. Left-out directories count in [`Self::omitted`].
    #[must_use]
    pub fn fit(self, rows: usize) -> Self {
        let directories = self.directory_count();
        // The total always shows; a note follows when anything is left out.
        let full = self.targets.len() + directories + 1;
        if full <= rows {
            return self;
        }
        let mut room = rows.saturating_sub(2);
        let mut targets = Vec::new();
        for mut target in self.targets {
            if room < 2 {
                break;
            }
            target.directories.truncate(room - 1);
            room -= target.directories.len() + 1;
            targets.push(target);
        }
        let kept = Self {
            omitted: 0,
            targets,
        };

        Self {
            omitted: directories - kept.directory_count() + self.omitted,
            ..kept
        }
    }

    /// Directories listed.
    #[must_use]
    pub fn directory_count(&self) -> usize {
        self.targets
            .iter()
            .map(|target| target.directories.len())
            .sum()
    }

    /// What the confirmation's label says it deletes: the number of
    /// directories and worktrees, their total, and that they cannot be
    /// recovered.
    #[must_use]
    pub fn summary(&self) -> String {
        let directories = self.directory_count();
        let worktrees = self.targets.len();

        format!(
            "Type reclaim, then Enter to delete the {directories} {} in {worktrees} {} listed \
             below ({}). They cannot be recovered; they are expected to be build output your \
             tracked .gitignore files name, which a build makes again. Esc keeps them",
            ["directory", "directories"][usize::from(directories != 1)],
            ["worktree", "worktrees"][usize::from(worktrees != 1)],
            self.total().label()
        )
    }

    /// Whether nothing is worth freeing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }

    /// What the listed directories take together.
    #[must_use]
    pub fn total(&self) -> MeasuredSize {
        self.targets
            .iter()
            .flat_map(|target| &target.directories)
            .fold(
                MeasuredSize {
                    bytes: 0,
                    is_lower_bound: false,
                },
                |total, directory| MeasuredSize {
                    bytes: total.bytes.saturating_add(directory.size.bytes),
                    is_lower_bound: total.is_lower_bound || directory.size.is_lower_bound,
                },
            )
    }

    /// The listing the confirmation shows: each worktree's branch with its
    /// directories and their sizes, then the total.
    #[must_use]
    pub fn listing(&self) -> String {
        let mut lines = Vec::new();
        for target in &self.targets {
            lines.push(format!("{}:", target.worktree.branch()));
            lines.extend(
                target
                    .directories
                    .iter()
                    .map(|directory| format!("  {} {}", directory.path, directory.size.label())),
            );
        }
        lines.push(format!("Total: {}", self.total().label()));
        if self.omitted > 0 {
            lines.push(format!(
                "{} more not included; reclaim again for more",
                self.omitted
            ));
        }

        lines.join("\n")
    }
}

/// Formats `bytes` for the user: in MiB below one GiB, otherwise as
/// [`format_gib`] does.
#[must_use]
pub fn format_size(bytes: u64) -> String {
    if bytes < GIB {
        return format!("{} MiB", bytes >> 20);
    }

    format_gib(bytes)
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
