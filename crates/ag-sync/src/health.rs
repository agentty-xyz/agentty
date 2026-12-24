//! The board health of a project: what its latest state shows about work
//! that has stopped moving or was started and never finished, and whether its
//! notices arrive, derived by [`ag_sync_types::health::board_health`] from the
//! state a read already holds.
//! No agent and no model is involved.

use std::collections::BTreeMap;

use ag_sync_types::health::{
    BoardHealth, MilestoneActivity, Observed, block_ages_from_ms, board_health,
};
use ag_sync_types::human_input::{When, gates};
use ag_sync_types::milestone;
use ag_sync_types::model::TaskState;
use ag_sync_types::review::ReviewSchedule;
use ag_sync_types::roadmap::{RoadmapState, Unmet};

use crate::domain::task::{Staleness, TaskEntry};
use crate::domain::{review, roadmap};
use crate::service::ParallelWork;
use crate::store::Overview;

/// Returns how the board of `overview` reads at `staleness.now_ms`, with
/// the chain of open work that `parallel` derives. A chain that was not read,
/// because the project has more open tasks than a roadmap reads, counts as
/// none, and open tasks that wait on nothing form chains of one. A milestone
/// that is the home of an enabled schedule of `schedules` waits for its next
/// review, so it is not counted among those with no open task.
/// `undelivered_notices` is what [`crate::store::Store::undelivered_notices`]
/// counts. A question counts by
/// [`waits_on_a_person`](crate::domain::task::Task::waits_on_a_person), so one
/// that an agent may decide, or did, raises no level.
pub(crate) fn of(
    overview: &Overview,
    staleness: Staleness,
    parallel: &ParallelWork,
    schedules: &[ReviewSchedule],
    undelivered_notices: u64,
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
        .filter(|entry| entry.task.waits_on_a_person(overview.project.agents_decide))
        .filter_map(|entry| entry.task.human_input.as_ref().map(|input| input.set_at_ms))
        .collect();
    let lanes: Vec<_> = overview
        .milestones
        .iter()
        .map(|entry| roadmap::lane_milestone(&entry.milestone))
        .collect();
    let waits = milestone::waits_on(&lanes);
    let open_milestones = || {
        overview
            .milestones
            .iter()
            .filter(|entry| entry.milestone.is_open())
    };
    let milestones: Vec<MilestoneActivity> = open_milestones()
        .map(|entry| &entry.milestone)
        .filter(|milestone| !waits.contains_key(&milestone.number))
        .map(|milestone| MilestoneActivity {
            last_activity_ms: milestone.updated_at_ms,
            number: milestone.number,
        })
        .collect();
    let started_tasks_since_ms: Vec<u64> = overview
        .open
        .iter()
        .filter_map(|entry| entry.task.first_claimed_at_ms)
        .collect();
    let unheld_started_tasks = overview
        .open
        .iter()
        .filter(|entry| entry.task.first_claimed_at_ms.is_some())
        .filter(|entry| could_start(entry, staleness, overview, &waits))
        .count();
    let started_milestones_since_ms: Vec<u64> = open_milestones()
        .filter_map(|entry| entry.milestone.first_claimed_at_ms)
        .collect();
    let milestones_without_open_tasks = open_milestones()
        .filter(|entry| entry.counts.total() == entry.counts.closed)
        .filter(|entry| !review::is_home(schedules, entry.milestone.number))
        .count();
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
            milestones_without_open_tasks: u64::try_from(milestones_without_open_tasks)
                .unwrap_or(u64::MAX),
            questions_since_ms: &questions_since_ms,
            stale_claims: u64::try_from(stale_claims).unwrap_or(u64::MAX),
            started_milestones_since_ms: &started_milestones_since_ms,
            started_tasks_since_ms: &started_tasks_since_ms,
            undelivered_notices,
            unheld_started_tasks: u64::try_from(unheld_started_tasks).unwrap_or(u64::MAX),
        },
        staleness.now_ms,
    )
}

/// Returns whether nobody holds the open task `entry` and a session could
/// claim and start it at `staleness`: it is not blocked, waits on no task of
/// `overview` and, by `waits`, on no milestone, and needs no answer first.
fn could_start(
    entry: &TaskEntry,
    staleness: Staleness,
    overview: &Overview,
    waits: &BTreeMap<u64, Vec<u64>>,
) -> bool {
    let task = &entry.task;
    let unmet = Unmet {
        milestones: waits.get(&task.milestone).cloned().unwrap_or_default(),
        ..overview
            .unmet
            .get(&task.number)
            .cloned()
            .unwrap_or_default()
    };

    RoadmapState::of(entry.state(staleness), &unmet, task.blocked.is_some()) == RoadmapState::Ready
        && !gates(
            task.human_input.as_ref(),
            task.human_input_recorded.as_ref(),
            When::BeforeStart,
        )
}

#[cfg(test)]
#[path = "health_test.rs"]
mod tests;
