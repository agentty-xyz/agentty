//! The reminder of the milestones that are started and unfinished: which
//! ones an answer names when one more is started or created. It refuses and
//! reorders nothing.

use ag_sync_types::limit::STARTED_MILESTONES_SHOWN;

use crate::domain::milestone::Milestone;

/// A started milestone that is still open, as a reminder names it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StartedMilestone {
    /// How many of its open tasks can start now.
    pub can_start: u64,
    /// Its number.
    pub number: u64,
    /// How many of its tasks are open.
    pub open: u64,
    /// When one of its tasks was first claimed, in Unix epoch milliseconds.
    pub since_ms: u64,
    /// Its title, on one line.
    pub title: String,
}

/// The started milestones a reminder names, and how many it leaves out.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StartedMilestones {
    /// At most [`STARTED_MILESTONES_SHOWN`] of them, the fewest open tasks
    /// first.
    pub listed: Vec<StartedMilestone>,
    /// How many more there are.
    pub more: usize,
}

/// Returns whether a claim in the milestone `number` is its first: whether
/// `before`, the project's milestones read before the claim, holds it as not
/// started.
pub fn is_first_claim(before: &[Milestone], number: u64) -> bool {
    before
        .iter()
        .any(|milestone| milestone.number == number && milestone.first_claimed_at_ms.is_none())
}

/// Returns the milestones of `milestones` besides `besides` that are open and
/// started and have a task that can start now: the fewest open tasks first,
/// then by `position`. Each comes with how many of its tasks are open and how
/// many of them can start now.
pub fn others<'milestone>(
    milestones: impl Iterator<Item = (&'milestone Milestone, u64, u64)>,
    besides: u64,
) -> StartedMilestones {
    let mut started: Vec<(u64, StartedMilestone)> = milestones
        .filter(|(milestone, _, can_start)| {
            milestone.is_open() && milestone.number != besides && *can_start > 0
        })
        .filter_map(|(milestone, open, can_start)| {
            let named = StartedMilestone {
                can_start,
                number: milestone.number,
                open,
                since_ms: milestone.first_claimed_at_ms?,
                title: ag_sync_types::text::line(&milestone.title),
            };

            Some((milestone.position, named))
        })
        .collect();
    started.sort_by_key(|(position, milestone)| (milestone.open, *position));
    let more = started.len().saturating_sub(STARTED_MILESTONES_SHOWN);
    started.truncate(STARTED_MILESTONES_SHOWN);

    StartedMilestones {
        listed: started
            .into_iter()
            .map(|(_, milestone)| milestone)
            .collect(),
        more,
    }
}

#[cfg(test)]
#[path = "started_test.rs"]
mod tests;
