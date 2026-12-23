//! A project's roadmap as Sync reads it: what a request asks for, and the
//! plain rows both stores fill for [`ag_sync_types::roadmap::build`], which
//! holds the roadmap's rules.

use std::collections::BTreeMap;

use ag_sync_types::model::{DoneWork, RoadmapScope, TaskState};
use ag_sync_types::roadmap::{DoneTask, LaneMilestone, OpenTask, ReadTime, StateCount};
use ag_sync_types::text as clean;

use crate::domain::milestone::Milestone;
use crate::domain::refusal::Refusal;
use crate::domain::task::{self, Staleness, TaskEntry};

/// What a roadmap's query asks for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Query {
    /// Whether to answer done work, when the query says.
    pub done: Option<DoneWork>,
    /// Which tasks to answer.
    pub scope: RoadmapScope,
}

/// Returns what a roadmap's `query` asks for: the whole project without a
/// `milestone`, `milestone=<number>` for a milestone's, and
/// `done=show` or `done=fold` to decide whether to answer done work. The
/// last of a repeated parameter counts.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] for a `milestone` that is no number, a
/// `done` that is neither `show` nor `fold`, and any other parameter.
pub fn query(query: Option<&str>) -> Result<Query, Refusal> {
    let mut asked = Query {
        done: None,
        scope: RoadmapScope::All,
    };
    for pair in query
        .unwrap_or_default()
        .split('&')
        .filter(|pair| !pair.is_empty())
    {
        if let Some(value) = pair.strip_prefix("milestone=") {
            asked.scope = RoadmapScope::Milestone(
                value
                    .parse()
                    .map_err(|_| Refusal::invalid("milestone must be a milestone's number"))?,
            );
        } else if let Some(value) = pair.strip_prefix("done=") {
            asked.done = Some(
                DoneWork::parse(value)
                    .ok_or_else(|| Refusal::invalid("done must be show or fold"))?,
            );
        } else {
            return Err(Refusal::invalid(
                "a roadmap takes only the milestone and done parameters",
            ));
        }
    }

    Ok(asked)
}

/// Returns `entry`, a done task, as a roadmap reads it, its text cleaned,
/// with the numbers it depends on, ascending.
pub fn done_task(entry: &TaskEntry, mut depends_on: Vec<u64>) -> DoneTask {
    depends_on.sort_unstable();

    DoneTask {
        depends_on,
        kind: entry.task.kind,
        milestone: entry.task.milestone,
        number: entry.task.number,
        repository: entry.task.repository.clone(),
        title: clean::line(&entry.task.title),
    }
}

/// Returns `entry`, an open task, as a roadmap reads it, its text cleaned:
/// with its block, with its holder at `staleness`, and with its latest link
/// when the store gave it one.
pub fn open_task(entry: &TaskEntry, staleness: Staleness) -> OpenTask {
    OpenTask {
        blocked: entry.blocked(),
        holder: entry.hold.as_ref().map(|hold| hold.to_api(staleness)),
        kind: entry.task.kind,
        link: entry.link.as_ref().map(task::clean_link),
        milestone: entry.task.milestone,
        number: entry.task.number,
        repository: entry.task.repository.clone(),
        title: clean::line(&entry.task.title),
    }
}

/// Returns `milestone` as a roadmap's lane names it, its title cleaned.
pub fn lane_milestone(milestone: &Milestone) -> LaneMilestone {
    LaneMilestone {
        depends_on: milestone.depends_on.clone(),
        number: milestone.number,
        position: milestone.position,
        status: milestone.status,
        title: clean::line(&milestone.title),
    }
}

/// Returns how many of `entries` are under each milestone in each state derived
/// at `staleness`, by milestone and then state.
pub fn state_counts(entries: &[TaskEntry], staleness: Staleness) -> Vec<StateCount> {
    let mut counts: BTreeMap<(u64, u8), (TaskState, u64)> = BTreeMap::new();
    for entry in entries {
        let state = entry.state(staleness);
        counts
            .entry((entry.task.milestone, state_rank(state)))
            .or_insert((state, 0))
            .1 += 1;
    }

    counts
        .into_iter()
        .map(|((milestone, _), (state, count))| StateCount {
            count,
            milestone,
            state,
        })
        .collect()
}

/// Returns the time and threshold of `staleness` as a roadmap reads them.
pub fn read_time(staleness: Staleness) -> ReadTime {
    ReadTime {
        read_at_ms: staleness.now_ms,
        stale_after_ms: staleness.stale_after_ms,
    }
}

/// Returns the place of `state` among the states, for a stable order.
fn state_rank(state: TaskState) -> u8 {
    match state {
        TaskState::Unclaimed => 0,
        TaskState::InProgress => 1,
        TaskState::Stale => 2,
        TaskState::Done => 3,
        TaskState::Canceled => 4,
    }
}

#[cfg(test)]
#[path = "roadmap_test.rs"]
mod tests;
