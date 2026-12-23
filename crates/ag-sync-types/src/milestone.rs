//! The order a project's milestones take by their rank and dependencies,
//! which Sync and its readers both derive: the open
//! milestones each one waits on, each one's effective position, the work
//! order of the open ones, and the task dependencies that run against them.
//! Their changes are decided by [`crate::dependency`], worded for milestones.

use std::collections::{BTreeMap, BTreeSet};

use crate::model::MilestoneStatus;
use crate::roadmap::LaneMilestone;

/// Where to place a milestone relative to another open milestone of the
/// project.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Placement {
    /// Immediately before the milestone with this number.
    Before(u64),
    /// Immediately after the milestone with this number.
    After(u64),
}

impl Placement {
    /// Builds a placement from optional `before` and `after` milestone
    /// numbers.
    ///
    /// # Errors
    ///
    /// Returns a refusal message naming `before` and `after` when both are
    /// given.
    pub fn from_options(before: Option<u64>, after: Option<u64>) -> Result<Option<Self>, String> {
        match (before, after) {
            (None, None) => Ok(None),
            (Some(target), None) => Ok(Some(Self::Before(target))),
            (None, Some(target)) => Ok(Some(Self::After(target))),
            (Some(_), Some(_)) => {
                Err("before and after cannot both be set: name one or neither".to_owned())
            }
        }
    }

    /// Builds a placement requiring one of `before` or `after`, and not
    /// both.
    ///
    /// # Errors
    ///
    /// Returns a refusal message naming `before` and `after` when neither or
    /// both are given.
    pub fn require_one(before: Option<u64>, after: Option<u64>) -> Result<Self, String> {
        Self::from_options(before, after)?.ok_or_else(|| {
            "before or after must be given: name an open milestone to place this one beside"
                .to_owned()
        })
    }

    /// Returns the JSON/MCP field name for this placement.
    pub fn field(self) -> &'static str {
        match self {
            Self::Before(_) => "before",
            Self::After(_) => "after",
        }
    }

    /// Returns the target milestone number.
    pub fn target(self) -> u64 {
        match self {
            Self::Before(number) | Self::After(number) => number,
        }
    }

    /// Returns the body of a `milestone_moved` event appended when a
    /// created milestone is placed (`before M3` or `after M2`).
    pub fn created_event_body(self) -> String {
        format!("{} M{}", self.field(), self.target())
    }
}

/// Why moving a milestone was refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MoveRefused {
    /// No milestone of the project has the number.
    NotFound,
    /// The milestone is closed and cannot move.
    Closed(MilestoneStatus),
    /// The placement names an invalid target, closed target, or itself.
    Invalid(String),
}

/// A validated milestone move: the milestone's current position `from`, its
/// target position `to`, and its 1-based open rank before the move.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MovePlan {
    /// Current 1-based position of the moved milestone.
    pub from: u64,
    /// Target 1-based position of the moved milestone after shifting.
    pub to: u64,
    /// 1-based rank among open milestones before the move.
    pub was_open_rank: usize,
}

impl MovePlan {
    /// Returns the body of the `milestone_moved` event, as `before M3, was
    /// 4th`.
    pub fn event_body(self, placement: Placement) -> String {
        format!(
            "{} M{}, was {}",
            placement.field(),
            placement.target(),
            ordinal(self.was_open_rank)
        )
    }
}

/// Decides the 1-based `position` of a newly created milestone given
/// `placement` and existing `(number, status, position)` triples of the
/// project.
///
/// Unplaced creations go last (`max position + 1`, or `1` when empty). A
/// placed creation targets an open milestone of the project, returning its
/// position for [`Placement::Before`] or one past its position for
/// [`Placement::After`].
///
/// # Errors
///
/// Returns a refusal message naming `before` or `after` when the target is
/// not a milestone of the project or is not open.
pub fn plan_creation_position(
    placement: Option<Placement>,
    milestones: &[(u64, MilestoneStatus, u64)],
) -> Result<u64, String> {
    let Some(place) = placement else {
        let next = milestones
            .iter()
            .map(|(_, _, position)| *position)
            .max()
            .unwrap_or(0)
            + 1;

        return Ok(next);
    };
    let target_position = find_open_target(place, milestones)?;

    Ok(match place {
        Placement::Before(_) => target_position,
        Placement::After(_) => target_position + 1,
    })
}

/// Validates moving milestone `number` according to `placement` across the
/// project's `(number, status, position)` triples, returning `None` when
/// the milestone is already at that place in the open order.
///
/// # Errors
///
/// Returns [`MoveRefused::NotFound`] when `number` is missing,
/// [`MoveRefused::Closed`] when it is not open, and
/// [`MoveRefused::Invalid`] when `placement` targets itself, a missing
/// milestone, or a closed milestone.
pub fn plan_move(
    number: u64,
    placement: Placement,
    milestones: &[(u64, MilestoneStatus, u64)],
) -> Result<Option<MovePlan>, MoveRefused> {
    let Some((_, status, from)) = milestones
        .iter()
        .find(|(candidate, _, _)| *candidate == number)
        .copied()
    else {
        return Err(MoveRefused::NotFound);
    };
    if status != MilestoneStatus::Open {
        return Err(MoveRefused::Closed(status));
    }
    if placement.target() == number {
        return Err(MoveRefused::Invalid(format!(
            "{} cannot name M{number} itself",
            placement.field()
        )));
    }
    let target_pos = find_open_target(placement, milestones).map_err(MoveRefused::Invalid)?;
    let mut open: Vec<(u64, u64)> = milestones
        .iter()
        .filter(|(_, candidate_status, _)| *candidate_status == MilestoneStatus::Open)
        .map(|(candidate, _, position)| (*position, *candidate))
        .collect();
    open.sort_unstable();
    let from_open_idx = open
        .iter()
        .position(|(_, candidate)| *candidate == number)
        .ok_or(MoveRefused::NotFound)?;
    let target_open_idx = open
        .iter()
        .position(|(_, candidate)| *candidate == placement.target())
        .ok_or(MoveRefused::NotFound)?;
    let already_there = match placement {
        Placement::Before(_) => from_open_idx + 1 == target_open_idx,
        Placement::After(_) => target_open_idx + 1 == from_open_idx,
    };
    if already_there {
        return Ok(None);
    }
    let to = match placement {
        Placement::Before(_) if from > target_pos => target_pos,
        Placement::Before(_) => target_pos - 1,
        Placement::After(_) if from > target_pos => target_pos + 1,
        Placement::After(_) => target_pos,
    };

    Ok(Some(MovePlan {
        from,
        to,
        was_open_rank: from_open_idx + 1,
    }))
}

/// Finds `placement`'s target milestone, returning its `position` when it
/// exists and is open.
fn find_open_target(
    placement: Placement,
    milestones: &[(u64, MilestoneStatus, u64)],
) -> Result<u64, String> {
    let field = placement.field();
    let target = placement.target();
    let Some((_, status, target_position)) = milestones
        .iter()
        .find(|(number, _, _)| *number == target)
        .copied()
    else {
        return Err(format!(
            "{field} must be the number of an open milestone of this project; there is no \
             M{target}"
        ));
    };
    if status != MilestoneStatus::Open {
        return Err(format!(
            "{field} must be the number of an open milestone of this project; M{target} is {}",
            status.as_str()
        ));
    }

    Ok(target_position)
}

/// Formats 1-based `rank` as an English ordinal (`1st`, `2nd`, `3rd`, `4th`).
fn ordinal(rank: usize) -> String {
    let suffix = match rank % 100 {
        11..=13 => "th",
        _ => match rank % 10 {
            1 => "st",
            2 => "nd",
            3 => "rd",
            _ => "th",
        },
    };

    format!("{rank}{suffix}")
}

/// Returns, for each milestone of `milestones` that depends on an open
/// milestone, the open milestones it depends on, ascending: what its tasks
/// wait on.
pub fn waits_on(milestones: &[LaneMilestone]) -> BTreeMap<u64, Vec<u64>> {
    let open = open_numbers(milestones);

    milestones
        .iter()
        .filter_map(|milestone| {
            let waits: BTreeSet<u64> = milestone
                .depends_on
                .iter()
                .copied()
                .filter(|number| *number != milestone.number && open.contains(number))
                .collect();

            (!waits.is_empty()).then(|| (milestone.number, waits.into_iter().collect()))
        })
        .collect()
}

/// Returns the effective position of every open milestone of `milestones`:
/// the lowest `position` of its own and of the open milestones that wait
/// on it, directly or through other open milestones.
pub fn effective_positions(milestones: &[LaneMilestone]) -> BTreeMap<u64, u64> {
    let open: BTreeMap<u64, &LaneMilestone> = milestones
        .iter()
        .filter(|milestone| milestone.status == MilestoneStatus::Open)
        .map(|milestone| (milestone.number, milestone))
        .collect();
    let mut positions: BTreeMap<u64, u64> = open
        .values()
        .map(|milestone| (milestone.number, milestone.position))
        .collect();
    for dependent in open.values() {
        let mut seen: BTreeSet<u64> = BTreeSet::from([dependent.number]);
        let mut stack: Vec<u64> = dependent.depends_on.clone();
        while let Some(number) = stack.pop() {
            let Some(reached) = open.get(&number) else {
                continue;
            };
            if !seen.insert(number) {
                continue;
            }
            let position = positions.entry(number).or_insert(reached.position);
            *position = (*position).min(dependent.position);
            stack.extend(reached.depends_on.iter().copied());
        }
    }

    positions
}

/// Where a milestone stands in the order work is taken in: by its effective
/// position, then by its own `position`, which orders the milestones that
/// block the same one.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct MilestoneRank {
    /// Its effective position, as [`effective_positions`] derives it.
    pub effective: u64,
    /// Its own `position`.
    pub position: u64,
}

impl MilestoneRank {
    /// The rank after every other, of a milestone nothing read.
    pub const LAST: Self = Self {
        effective: u64::MAX,
        position: u64::MAX,
    };
}

/// Returns the rank of every milestone of `milestones`: an open one by the
/// [`effective_positions`], and a closed one, which holds up none, by its
/// own `position`.
pub fn ranks(milestones: &[LaneMilestone]) -> BTreeMap<u64, MilestoneRank> {
    let effective = effective_positions(milestones);

    milestones
        .iter()
        .map(|milestone| {
            let rank = MilestoneRank {
                effective: effective
                    .get(&milestone.number)
                    .copied()
                    .unwrap_or(milestone.position),
                position: milestone.position,
            };

            (milestone.number, rank)
        })
        .collect()
}

/// Returns the numbers of the open milestones of `milestones` in work
/// order: again and again, among those whose open dependencies are all
/// taken, the one of the lowest [`MilestoneRank`]. Milestones a cycle leaves
/// over, which the write rules prevent, follow by the same rank.
pub fn work_order(milestones: &[LaneMilestone]) -> Vec<u64> {
    let ranks = ranks(milestones);
    let waits = waits_on(milestones);
    let rank = |number: u64| {
        (
            ranks.get(&number).copied().unwrap_or(MilestoneRank::LAST),
            number,
        )
    };
    let mut remaining: BTreeMap<u64, usize> = open_numbers(milestones)
        .into_iter()
        .map(|number| (number, 0))
        .collect();
    let mut dependents: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    for (number, waited) in &waits {
        if !remaining.contains_key(number) {
            continue;
        }
        for target in waited {
            *remaining.entry(*number).or_default() += 1;
            dependents.entry(*target).or_default().push(*number);
        }
    }
    let mut free: BTreeSet<(MilestoneRank, u64)> = remaining
        .iter()
        .filter(|(_, count)| **count == 0)
        .map(|(number, _)| rank(*number))
        .collect();
    let mut order = Vec::new();
    while let Some((_, number)) = free.pop_first() {
        order.push(number);
        remaining.remove(&number);
        for dependent in dependents.get(&number).into_iter().flatten() {
            let freed = remaining.get_mut(dependent).is_some_and(|count| {
                *count = count.saturating_sub(1);
                *count == 0
            });
            if freed {
                free.insert(rank(*dependent));
            }
        }
    }
    let mut leftover: Vec<(MilestoneRank, u64)> =
        remaining.keys().map(|number| rank(*number)).collect();
    leftover.sort_unstable();
    order.extend(leftover.into_iter().map(|(_, number)| number));

    order
}

/// Which milestones depend on which, directly or through others, over
/// every dependency whatever its milestones' status.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Reach {
    reached: BTreeMap<u64, BTreeSet<u64>>,
}

impl Reach {
    /// Returns what each milestone of `milestones` depends on, directly or
    /// through others.
    pub fn of(milestones: &[LaneMilestone]) -> Self {
        let direct: BTreeMap<u64, &[u64]> = milestones
            .iter()
            .map(|milestone| (milestone.number, milestone.depends_on.as_slice()))
            .collect();
        let reached = direct
            .iter()
            .filter(|(_, depends_on)| !depends_on.is_empty())
            .map(|(number, depends_on)| {
                let mut seen: BTreeSet<u64> = BTreeSet::new();
                let mut stack: Vec<u64> = depends_on.to_vec();
                while let Some(next) = stack.pop() {
                    if seen.insert(next) {
                        stack.extend(direct.get(&next).copied().unwrap_or_default());
                    }
                }

                (*number, seen)
            })
            .collect();

        Self { reached }
    }

    /// Returns whether a task of `milestone` that depends on a task of
    /// `target` runs against the milestones: `target` depends, directly or
    /// through others, on `milestone`.
    pub fn against(&self, milestone: u64, target: u64) -> bool {
        milestone != target
            && self
                .reached
                .get(&target)
                .is_some_and(|reached| reached.contains(&milestone))
    }
}

/// Checks that milestone `number`, which is stored as `status` or is no
/// milestone of the project when `status` is none, takes tasks: only an
/// open one does.
///
/// # Errors
///
/// Returns the refusal's text, which names `milestone`.
pub fn check_filing(number: u64, status: Option<MilestoneStatus>) -> Result<(), String> {
    match status {
        Some(MilestoneStatus::Open) => Ok(()),
        Some(status) => Err(format!(
            "milestone must be the number of an open milestone of this project; M{number} is {}",
            status.as_str()
        )),
        None => Err(format!(
            "milestone must be the number of an open milestone of this project; there is no \
             M{number}"
        )),
    }
}

/// Returns the numbers of the open milestones of `milestones`.
fn open_numbers(milestones: &[LaneMilestone]) -> BTreeSet<u64> {
    milestones
        .iter()
        .filter(|milestone| milestone.status == MilestoneStatus::Open)
        .map(|milestone| milestone.number)
        .collect()
}

#[cfg(test)]
#[path = "milestone_test.rs"]
mod tests;
