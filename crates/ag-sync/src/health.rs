//! The board health of a project: what its latest state shows about work
//! that has stopped moving, derived by [`ag_sync_types::health::board_health`]
//! from the state a read already holds. No agent and no model is involved.

use std::collections::BTreeSet;

use ag_sync_types::health::{
    BoardHealth, MilestoneActivity, Observed, block_ages_from_ms, board_health,
};
use ag_sync_types::model::{MilestoneStatus, TaskState};
use ag_sync_types::owner_queue;

use crate::domain::task::Staleness;
use crate::service::ParallelWork;
use crate::store::Overview;

/// Returns how the board of `overview` reads at `staleness.now_ms`, with
/// the chain of open work that `parallel` derives. A chain that was not read,
/// because the project has more open tasks than a roadmap reads, counts as
/// none, and open tasks that wait on nothing form chains of one.
pub(crate) fn of(
    overview: &Overview,
    staleness: Staleness,
    parallel: &ParallelWork,
) -> BoardHealth {
    let stale_claims = overview
        .open
        .iter()
        .filter(|entry| entry.state(staleness) == TaskState::Stale)
        .count();
    let blocked_since_ms: Vec<u64> = overview
        .open
        .iter()
        .filter_map(|entry| block_ages_from_ms(entry.task.blocked.as_ref()?, staleness.now_ms))
        .collect();
    let questions_since_ms: Vec<u64> = overview
        .open
        .iter()
        .filter(|entry| {
            owner_queue::queued(
                entry.task.human_input.as_ref(),
                entry.task.human_input_recorded.as_ref(),
            )
        })
        .filter_map(|entry| entry.task.human_input.as_ref().map(|input| input.set_at_ms))
        .collect();
    let open: BTreeSet<u64> = overview
        .milestones
        .iter()
        .filter(|entry| entry.milestone.status == MilestoneStatus::Open)
        .map(|entry| entry.milestone.number)
        .collect();
    let milestones: Vec<MilestoneActivity> = overview
        .milestones
        .iter()
        .map(|entry| &entry.milestone)
        .filter(|milestone| milestone.status == MilestoneStatus::Open)
        .filter(|milestone| {
            !milestone
                .depends_on
                .iter()
                .any(|number| *number != milestone.number && open.contains(number))
        })
        .map(|milestone| MilestoneActivity {
            last_activity_ms: milestone.updated_at_ms,
            number: milestone.number,
        })
        .collect();
    let (longest_chain, chain_passes_checkpoint) = match parallel {
        ParallelWork::Unread => (0, false),
        ParallelWork::Independent { open } => (u64::from(*open > 0), false),
        ParallelWork::Derived { at_least, figures } => (figures.chain_length, *at_least),
    };

    board_health(
        &Observed {
            blocked_since_ms: &blocked_since_ms,
            chain_passes_checkpoint,
            longest_chain,
            milestones: &milestones,
            questions_since_ms: &questions_since_ms,
            stale_claims: u64::try_from(stale_claims).unwrap_or(u64::MAX),
        },
        staleness.now_ms,
    )
}

#[cfg(test)]
#[path = "health_test.rs"]
mod tests;
