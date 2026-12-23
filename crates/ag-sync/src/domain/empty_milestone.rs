//! Open milestones that have no open task although none closed: the last one
//! moved away, a review schedule stopped keeping the milestone open, or it
//! never had a task. [`EmptyMilestone::why`] says what keeps each open, which
//! a project's context lists, and [`EmptyMilestone::check_at_ms`] when Sync
//! files the closing check one misses. Sync never closes one by itself.
//!
//! The home of an enabled review schedule waits for its next review, so a
//! store leaves it out.

use std::collections::BTreeSet;

use ag_sync_types::limit::CLOSING_CHECK_QUIET_MS;
use ag_sync_types::model::EventKind;

use crate::domain::closing_check;
use crate::domain::event::Event;
use crate::domain::milestone::Milestone;
use crate::domain::project::ProjectId;
use crate::domain::task::{Task, TaskStatus};

/// What a store reads of an open milestone that has no open task and is the
/// home of no enabled review schedule.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EmptyMilestone {
    /// Whether at least one of its tasks is done.
    pub any_done: bool,
    /// The login of the account that created it.
    pub created_by: String,
    /// Whether it has acceptance criteria.
    pub has_criteria: bool,
    /// The latest of its tasks to close, the higher number of two that closed
    /// at once; `None` when it has no task.
    pub latest_closed: Option<LatestClosed>,
    /// Its number.
    pub number: u64,
    /// Its rank within the project.
    pub position: u64,
    /// The latest of the changes that [`Self::check_at_ms`] counts from, in
    /// Unix epoch milliseconds: an event that names it or one of its tasks,
    /// and a move of a task out of it.
    pub quiet_since_ms: u64,
    /// When it was last reopened, in Unix epoch milliseconds, if ever.
    pub reopened_at_ms: Option<u64>,
    /// What it is called.
    pub title: String,
}

impl EmptyMilestone {
    /// Returns what `milestone` reads as when it is open and none of `tasks`,
    /// every task of its project, is open under it, by `events`, the
    /// project's log, oldest first.
    pub fn of(milestone: &Milestone, tasks: &[Task], events: &[Event]) -> Option<Self> {
        let number = milestone.number;
        let own: Vec<&Task> = tasks
            .iter()
            .filter(|task| task.milestone == number)
            .collect();
        if !milestone.is_open() || own.iter().any(|task| task.status == TaskStatus::Open) {
            return None;
        }
        let latest_closed = own
            .iter()
            .filter_map(|task| Some((task.closed_at_ms?, task.number)))
            .max()
            .map(|(at_ms, task)| LatestClosed {
                at_ms,
                is_check: closing_check::is_check(task, number, events),
                number: task,
            });
        let reopened_at_ms = events
            .iter()
            .rev()
            .find(|event| {
                event.kind == EventKind::MilestoneReopened && event.milestone == Some(number)
            })
            .map(|event| event.at_ms);
        let quiet_since_ms = own
            .iter()
            .map(|task| task.updated_at_ms)
            .chain(left_at_ms(number, events))
            .fold(milestone.updated_at_ms, u64::max);

        Some(Self {
            any_done: own.iter().any(|task| task.status == TaskStatus::Done),
            created_by: milestone.created_by.clone(),
            has_criteria: !milestone.acceptance_criteria.is_empty(),
            latest_closed,
            number,
            position: milestone.position,
            quiet_since_ms,
            reopened_at_ms,
            title: milestone.title.clone(),
        })
    }

    /// Returns why the milestone is open with no open task: the first of the
    /// reasons of [`Why`] that applies.
    pub fn why(&self) -> Why {
        let Some(latest) = self.latest_closed else {
            return Why::NoTask;
        };
        if self
            .reopened_at_ms
            .is_some_and(|reopened_at_ms| reopened_at_ms >= latest.at_ms)
        {
            return Why::Reopened;
        }
        if latest.is_check {
            return Why::CheckEnded(latest.number);
        }
        if !self.any_done {
            return Why::AllCanceled;
        }
        if !self.has_criteria {
            return Why::NoCriteria;
        }

        Why::CheckMissing {
            due_at_ms: self.quiet_since_ms.saturating_add(CLOSING_CHECK_QUIET_MS),
        }
    }

    /// Returns when Sync files the milestone's closing check, in Unix epoch
    /// milliseconds, if nothing changes it first, or `None` when the milestone
    /// gets none.
    pub fn check_at_ms(&self) -> Option<u64> {
        match self.why() {
            Why::CheckMissing { due_at_ms } => Some(due_at_ms),
            _ => None,
        }
    }
}

/// The latest of a milestone's tasks to close.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LatestClosed {
    /// When it closed, in Unix epoch milliseconds.
    pub at_ms: u64,
    /// Whether it is the milestone's closing check, by
    /// [`closing_check::is_check`].
    pub is_check: bool,
    /// Its number.
    pub number: u64,
}

/// Why an open milestone has no open task, in the order the reasons are
/// tried.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Why {
    /// It has no task.
    NoTask,
    /// It was reopened, and none of its tasks closed since.
    Reopened,
    /// Its closing check, this task, was the last to close and did not close
    /// it: it was canceled, or did not confirm the milestone's criteria.
    CheckEnded(u64),
    /// All of its tasks were canceled.
    AllCanceled,
    /// It has no criteria that a closing check could compare.
    NoCriteria,
    /// It has criteria and a done task, but no closing check, which Sync files
    /// at `due_at_ms`, in Unix epoch milliseconds, unless it changes first.
    CheckMissing {
        /// When Sync files the check.
        due_at_ms: u64,
    },
}

/// A milestone of any project that misses its closing check, with when Sync
/// files it if nothing changes the milestone first.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NextCheck {
    /// When Sync files the check, in Unix epoch milliseconds.
    pub at_ms: u64,
    /// The milestone's number.
    pub milestone: u64,
    /// The project the milestone belongs to.
    pub project: ProjectId,
}

/// Returns the `limit` earliest checks that `milestones`, each with its
/// project, miss, by time, then by project key and milestone number.
pub fn earliest_checks(
    milestones: impl IntoIterator<Item = (ProjectId, EmptyMilestone)>,
    limit: usize,
) -> Vec<NextCheck> {
    let mut checks: Vec<NextCheck> = milestones
        .into_iter()
        .filter_map(|(project, milestone)| {
            Some(NextCheck {
                at_ms: milestone.check_at_ms()?,
                milestone: milestone.number,
                project,
            })
        })
        .collect();
    checks.sort_by(|left, right| {
        (left.at_ms, &left.project.key, left.milestone).cmp(&(
            right.at_ms,
            &right.project.key,
            right.milestone,
        ))
    });
    checks.truncate(limit);

    checks
}

/// Returns when a task last moved out of milestone `number` by `events`,
/// oldest first, if one did. The event of the move names only the milestone
/// the task went to.
fn left_at_ms(number: u64, events: &[Event]) -> Option<u64> {
    let mut inside = BTreeSet::new();
    let mut left_at_ms = None;
    for event in events.iter().filter(|event| {
        matches!(
            event.kind,
            EventKind::TaskCreated | EventKind::TaskMilestoneSet
        )
    }) {
        if event.milestone == Some(number) {
            inside.extend(event.task);
        } else if event.task.is_some_and(|task| inside.remove(&task)) {
            left_at_ms = left_at_ms.max(Some(event.at_ms));
        }
    }

    left_at_ms
}

#[cfg(test)]
#[path = "empty_milestone_test.rs"]
mod tests;
