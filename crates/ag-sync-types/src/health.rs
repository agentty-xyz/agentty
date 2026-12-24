//! A project's board health: what its board shows about work that has
//! stopped moving or was started and never finished, and whether its notices
//! arrive, which Sync derives from its own record alone, with no agent and no
//! model.
//!
//! [`board_health`] reads plain observations of the board, so a reader that
//! holds a status, a context, or a stored record of an earlier day derives
//! it alike. A signal reads `watch` or `act` at the thresholds in
//! [`crate::limit`]; the level of the board is the highest of its signals.

use serde::{Deserialize, Serialize};

use crate::limit::{
    HEALTH_BLOCK_ACT_MS, HEALTH_BLOCK_WATCH_MS, HEALTH_CHAIN_ACT, HEALTH_CHAIN_WATCH,
    HEALTH_DRIFT_ACT, HEALTH_DRIFT_WATCH, HEALTH_MILESTONE_QUIET_MS, HEALTH_QUESTION_ACT_MS,
    HEALTH_QUESTION_WATCH_MS, HEALTH_STALE_CLAIMS_ACT, HEALTH_STALE_CLAIMS_WATCH,
    HEALTH_UNDELIVERED_NOTICES_ACT, HEALTH_UNHELD_TASKS_ACT, HEALTH_UNHELD_TASKS_WATCH,
};
use crate::model::Blocked;

/// How a board or one of its signals reads, from best to worst.
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[serde(rename_all = "snake_case")]
pub enum HealthLevel {
    /// Nothing has stopped moving.
    #[default]
    Ok,
    /// Something has been quiet longer than it should: look at it soon.
    Watch,
    /// Something has been quiet far longer than it should: act on it.
    Act,
}

impl HealthLevel {
    /// Returns the level's name, as it is serialized.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Watch => "watch",
            Self::Act => "act",
        }
    }

    /// Returns the level `value` reaches against the thresholds `watch` and
    /// `act`: `act` at or above `act`, `watch` at or above `watch`.
    fn reached(value: u64, watch: u64, act: u64) -> Self {
        if value >= act {
            Self::Act
        } else if value >= watch {
            Self::Watch
        } else {
            Self::Ok
        }
    }
}

/// One thing a board's health reads.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Signal {
    /// A claim quiet for longer than the stale threshold.
    StaleClaims,
    /// A started task that nobody holds and that could start now.
    UnheldTasks,
    /// A block nobody has looked at for long.
    Block,
    /// A person's question left unanswered for long.
    Question,
    /// An open milestone with no activity for long.
    Drift,
    /// A long chain of open tasks.
    Chain,
    /// A notice that Sync gave up on, with none sent since.
    UndeliveredNotices,
}

/// A milestone's latest activity, as [`board_health`] reads it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MilestoneActivity {
    /// When the latest event that names the milestone happened.
    pub last_activity_ms: u64,
    /// The milestone's number.
    pub number: u64,
}

/// What [`board_health`] reads of a board.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Observed<'a> {
    /// Whether the longest chain passes an open checkpoint, so it takes at
    /// least `longest_chain` tasks.
    pub chain_passes_checkpoint: bool,
    /// When each block of an open task began to age, as [`block_ages_from_ms`]
    /// says; a block that is not due for a check yet is left out.
    pub blocked_since_ms: &'a [u64],
    /// How many open tasks are in the longest chain of open work.
    pub longest_chain: u64,
    /// The open milestones that are expected to move now: those that wait
    /// on no open milestone.
    pub milestones: &'a [MilestoneActivity],
    /// How many open milestones have no open task, without the homes of
    /// enabled review schedules.
    pub milestones_without_open_tasks: u64,
    /// When each question to a person that has no recorded answer was set.
    pub questions_since_ms: &'a [u64],
    /// How many held tasks are stale.
    pub stale_claims: u64,
    /// When each open milestone that was started was: the first claim of one
    /// of its tasks.
    pub started_milestones_since_ms: &'a [u64],
    /// When each open task that was ever claimed was first claimed.
    pub started_tasks_since_ms: &'a [u64],
    /// How many notices of the project Sync gave up on after the latest one
    /// it sent.
    pub undelivered_notices: u64,
    /// How many of the started tasks nobody holds and could start now.
    pub unheld_started_tasks: u64,
}

/// How a project's board reads at one moment. It is derived, never stored
/// as a rule, and serializes alike wherever it is shown or recorded.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct BoardHealth {
    /// Whether the longest chain passes an open checkpoint, so it takes at
    /// least [`BoardHealth::longest_chain`] tasks.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub chain_passes_checkpoint: bool,
    /// The open milestones that have no activity for longer than
    /// [`HEALTH_MILESTONE_QUIET_MS`], ascending.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drifting_milestones: Vec<u64>,
    /// The highest level any signal reaches.
    pub level: HealthLevel,
    /// How many open tasks the longest chain of open work holds.
    #[serde(default)]
    pub longest_chain: u64,
    /// How many open milestones have no open task, without the homes of
    /// enabled review schedules.
    #[serde(default)]
    pub milestones_without_open_tasks: u64,
    /// The age of the oldest block, in milliseconds: since its check date, or
    /// since the task was first blocked when it has none. Left out when no
    /// open task is blocked without a check date still ahead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_block_age_ms: Option<u64>,
    /// How long the oldest unanswered question has waited, in milliseconds;
    /// left out when none is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_question_age_ms: Option<u64>,
    /// How long ago the open milestone started the longest ago was, in
    /// milliseconds; left out when none is started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_started_milestone_age_ms: Option<u64>,
    /// How long ago the open task first claimed the longest ago was, in
    /// milliseconds; left out when none was ever claimed. A release keeps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_started_task_age_ms: Option<u64>,
    /// How many held tasks are stale.
    #[serde(default)]
    pub stale_claims: u64,
    /// How many open milestones were started: a task of theirs was claimed.
    #[serde(default)]
    pub started_milestones: u64,
    /// How many open tasks were ever claimed, whether held now or not.
    #[serde(default)]
    pub started_tasks: u64,
    /// How many questions to a person have no recorded answer.
    #[serde(default)]
    pub unanswered_questions: u64,
    /// How many notices of the project Sync gave up on after the latest one
    /// it sent; left out when there is none.
    #[serde(default, skip_serializing_if = "is_default")]
    pub undelivered_notices: u64,
    /// How many of [`BoardHealth::started_tasks`] nobody holds and could
    /// start now: not blocked, and waiting on no task, milestone, or answer.
    #[serde(default)]
    pub unheld_started_tasks: u64,
}

impl BoardHealth {
    /// Returns the level `signal` reaches, `ok` for one this board does not
    /// raise.
    pub fn signal_level(&self, signal: Signal) -> HealthLevel {
        match signal {
            Signal::StaleClaims => HealthLevel::reached(
                self.stale_claims,
                HEALTH_STALE_CLAIMS_WATCH,
                HEALTH_STALE_CLAIMS_ACT,
            ),
            Signal::UnheldTasks => HealthLevel::reached(
                self.unheld_started_tasks,
                HEALTH_UNHELD_TASKS_WATCH,
                HEALTH_UNHELD_TASKS_ACT,
            ),
            Signal::Block => self.oldest_block_age_ms.map_or(HealthLevel::Ok, |age| {
                HealthLevel::reached(age, HEALTH_BLOCK_WATCH_MS, HEALTH_BLOCK_ACT_MS)
            }),
            Signal::Question => self.oldest_question_age_ms.map_or(HealthLevel::Ok, |age| {
                HealthLevel::reached(age, HEALTH_QUESTION_WATCH_MS, HEALTH_QUESTION_ACT_MS)
            }),
            Signal::Drift => HealthLevel::reached(
                u64::try_from(self.drifting_milestones.len()).unwrap_or(u64::MAX),
                HEALTH_DRIFT_WATCH,
                HEALTH_DRIFT_ACT,
            ),
            Signal::Chain => {
                HealthLevel::reached(self.longest_chain, HEALTH_CHAIN_WATCH, HEALTH_CHAIN_ACT)
            }
            Signal::UndeliveredNotices => HealthLevel::reached(
                self.undelivered_notices,
                HEALTH_UNDELIVERED_NOTICES_ACT,
                HEALTH_UNDELIVERED_NOTICES_ACT,
            ),
        }
    }

    /// Returns the signals that reach `watch` or `act`, with their levels,
    /// in the order a reader is told of them.
    pub fn raised(&self) -> Vec<(Signal, HealthLevel)> {
        [
            Signal::StaleClaims,
            Signal::UnheldTasks,
            Signal::Block,
            Signal::Question,
            Signal::Drift,
            Signal::Chain,
            Signal::UndeliveredNotices,
        ]
        .into_iter()
        .map(|signal| (signal, self.signal_level(signal)))
        .filter(|(_, level)| *level > HealthLevel::Ok)
        .collect()
    }
}

/// Returns when `blocked` began to age at `now_ms`: at its `check_at` once that
/// passed, or when the task was first blocked when it has none. A block whose
/// `check_at` is still ahead was put off on purpose and does not age.
pub fn block_ages_from_ms(blocked: &Blocked, now_ms: u64) -> Option<u64> {
    let ages_from_ms = blocked.check_at_ms.unwrap_or(blocked.since_ms);

    (blocked.check_at_ms.is_none() || ages_from_ms <= now_ms).then_some(ages_from_ms)
}

/// Returns how the board `observed` reads at `now_ms`, in Unix epoch
/// milliseconds: each signal at its thresholds, the level the highest of
/// them. A time later than `now_ms` is an age of 0.
pub fn board_health(observed: &Observed<'_>, now_ms: u64) -> BoardHealth {
    let oldest = |since: &[u64]| {
        since
            .iter()
            .map(|since_ms| now_ms.saturating_sub(*since_ms))
            .max()
    };
    let count = |since: &[u64]| u64::try_from(since.len()).unwrap_or(u64::MAX);
    let mut drifting_milestones: Vec<u64> = observed
        .milestones
        .iter()
        .filter(|milestone| {
            now_ms.saturating_sub(milestone.last_activity_ms) >= HEALTH_MILESTONE_QUIET_MS
        })
        .map(|milestone| milestone.number)
        .collect();
    drifting_milestones.sort_unstable();
    drifting_milestones.dedup();
    let mut health = BoardHealth {
        chain_passes_checkpoint: observed.chain_passes_checkpoint,
        drifting_milestones,
        level: HealthLevel::Ok,
        longest_chain: observed.longest_chain,
        milestones_without_open_tasks: observed.milestones_without_open_tasks,
        oldest_block_age_ms: oldest(observed.blocked_since_ms),
        oldest_question_age_ms: oldest(observed.questions_since_ms),
        oldest_started_milestone_age_ms: oldest(observed.started_milestones_since_ms),
        oldest_started_task_age_ms: oldest(observed.started_tasks_since_ms),
        stale_claims: observed.stale_claims,
        started_milestones: count(observed.started_milestones_since_ms),
        started_tasks: count(observed.started_tasks_since_ms),
        unanswered_questions: count(observed.questions_since_ms),
        undelivered_notices: observed.undelivered_notices,
        unheld_started_tasks: observed.unheld_started_tasks,
    };
    health.level = health
        .raised()
        .into_iter()
        .map(|(_, level)| level)
        .max()
        .unwrap_or_default();

    health
}

/// Returns whether `figure` is its type's default, 0 for a count, so that it
/// is left out.
fn is_default<Figure: Default + PartialEq>(figure: &Figure) -> bool {
    *figure == Figure::default()
}

#[cfg(test)]
#[path = "health_test.rs"]
mod tests;
