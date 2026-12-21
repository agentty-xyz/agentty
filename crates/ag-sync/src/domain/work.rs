//! Starting work in a project: whether the start takes over a task, claims
//! an open one that says the same thing, creates one under the closest
//! open milestone, or is refused because another session holds the work or
//! because no open milestone is close enough. Stores fetch and apply; these
//! functions decide, so every store gives the same answer.

use std::cmp::Reverse;

use ag_sync_types::checkpoint;
use ag_sync_types::limit::{
    REPOSITORY_MAX_CHARS, WORK_IN_PROGRESS_TASKS, WORK_REPOSITORY_MIN_CHARS,
    WORK_REPOSITORY_PUNCTUATION,
};
use ag_sync_types::model::{TaskKind, TaskSummary};

use crate::body::StartWork;
use crate::domain::account::Account;
use crate::domain::claim::{self, ClaimDecision, ClaimRequest};
use crate::domain::guard;
use crate::domain::milestone::{self, Milestone};
use crate::domain::project::ProjectKey;
use crate::domain::refusal::Refusal;
use crate::domain::secret::SecretHash;
use crate::domain::task::{Staleness, TaskEntry, TaskStatus, Wording};

/// Checks the repository a start of work names: a host, a `/`, and a path,
/// in the form the `WORK_REPOSITORY_*` limits describe. It does not choose
/// the project; a store records it on the session's task only when it
/// names a repository the project lists, by
/// [`crate::domain::repository::of_session`].
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `repository` when `value` is not 3 to
/// 200 characters of ASCII letters, digits, and the allowed marks, holding a
/// `/` and no empty segment.
pub fn check_repository(value: &str) -> Result<(), Refusal> {
    let allowed = value.bytes().all(|byte| {
        byte.is_ascii_alphanumeric() || WORK_REPOSITORY_PUNCTUATION.as_bytes().contains(&byte)
    });
    let segmented = value.contains('/') && value.split('/').all(|segment| !segment.is_empty());
    let sized = (WORK_REPOSITORY_MIN_CHARS..=REPOSITORY_MAX_CHARS).contains(&value.len());
    if !allowed || !segmented || !sized {
        return Err(Refusal::invalid(format!(
            "repository must be a host, a '/', and a path: {WORK_REPOSITORY_MIN_CHARS} to \
             {REPOSITORY_MAX_CHARS} characters of ASCII letters, digits, '.', '_', '-', '~', ':', \
             and '/', with no empty segment"
        )));
    }

    Ok(())
}

/// How a start of work selects or creates a task.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WorkTarget {
    /// Claims or takes over `number`, ignoring title similarity.
    Takeover(u64),
    /// Explicitly claims open non-checkpoint task `number`.
    Task(u64),
    /// Matches open tasks against `wording`, skipping `not_duplicates`, or
    /// creates a task under the closest open milestone.
    Match {
        /// The numbers of open tasks the caller judged to be other work.
        not_duplicates: Vec<u64>,
        /// The words to match and create by.
        wording: Wording,
    },
}

/// A validated start of work, as a store applies it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Work {
    /// The claim the session takes: on the task a takeover or explicit claim
    /// names, on the open task that says the same thing, or on the task the
    /// start creates.
    pub claim: ClaimRequest,
    /// The session's repository: a host, a `/`, and a path, as
    /// [`check_repository`] allows.
    pub repository: String,
    /// How the start picks its task.
    pub target: WorkTarget,
}

impl Work {
    /// Returns the start `request` asks for, for a claim whose `claim_id`
    /// hashes to `id_hash`, at `staleness`.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] naming the first field outside its
    /// limits.
    pub fn new(
        request: &StartWork,
        id_hash: SecretHash,
        staleness: Staleness,
    ) -> Result<Self, Refusal> {
        let account = Account::from_actor(&request.actor)?;
        check_repository(&request.repository)?;
        if request.task_number.is_some()
            && (request.takeover.is_some() || !request.not_duplicates.is_empty())
        {
            return Err(Refusal::invalid(
                "task_number cannot be combined with takeover or not_duplicates",
            ));
        }
        let target = if let Some(number) = request.task_number {
            WorkTarget::Task(number)
        } else {
            let wording = Wording::new(&request.title, &request.brief)?;
            if let Some(number) = request.takeover {
                WorkTarget::Takeover(number)
            } else {
                WorkTarget::Match {
                    not_duplicates: request.not_duplicates.clone(),
                    wording,
                }
            }
        };
        let claim = ClaimRequest::new(
            account,
            id_hash,
            request.session.as_deref(),
            staleness,
            request.takeover.is_some(),
        )?;

        Ok(Self {
            claim,
            repository: request.repository.clone(),
            target,
        })
    }
}

impl Work {
    /// Returns the task number when the start names a takeover or explicit
    /// task.
    pub fn named_number(&self) -> Option<u64> {
        match self.target {
            WorkTarget::Takeover(number) | WorkTarget::Task(number) => Some(number),
            WorkTarget::Match { .. } => None,
        }
    }
}

/// What a start of work does in its project, as [`decide`] chooses.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Start {
    /// Claims task `number` as `decision` allows.
    Claim {
        /// How the claim goes ahead.
        decision: ClaimDecision,
        /// The task's number.
        number: u64,
    },
    /// Creates the task with `wording` under `milestone` and claims it.
    Create {
        /// The number of the milestone to file the task under.
        milestone: u64,
        /// The task's words.
        wording: Wording,
    },
}

/// Decides what `work` does in the project `key`, whose milestones are
/// `milestones`. For a takeover or explicit task claim, `tasks` holds at
/// least the task it names, if that task exists; otherwise it holds at least
/// every open task of the project.
///
/// An explicit `task_number` claims that open non-checkpoint task under the
/// claim rules. A takeover claims the task it names under the claim rules,
/// whatever its title, unless it is a checkpoint or no task of the project.
/// Otherwise the title is compared with the open tasks that are no
/// checkpoint and that `work`'s `not_duplicates` does not name by the
/// duplicate guard's rule, with the words common to all the open tasks'
/// titles: the start is refused with the most similar of them that a
/// session holds, claims the most similar one when none is held, and creates
/// the task when none is similar, under the open milestone
/// [`milestone::closest`] picks.
///
/// # Errors
///
/// Returns [`Refusal::TaskInProgress`] while another session holds the
/// work, a takeover or explicit claim the claim rules refuse included,
/// [`Refusal::HumanInputRequired`] for a claim or a takeover of a task that
/// a `required` forecast gates before start,
/// [`Refusal::MilestoneRequired`] when it would create the task and no open
/// milestone is close enough, [`Refusal::MilestoneNotFound`] when the held
/// task's milestone is not among `milestones`,
/// [`Refusal::Invalid`] naming `takeover` or `task_number` when missing or
/// a checkpoint, and [`Refusal::TaskClosed`] for a takeover or explicit claim
/// of a closed task.
pub fn decide(
    work: &Work,
    key: &ProjectKey,
    tasks: &[TaskEntry],
    milestones: &[Milestone],
) -> Result<Start, Refusal> {
    let staleness = work.claim.staleness;
    let entry = |number: u64| tasks.iter().find(|entry| entry.task.number == number);
    let in_progress = |held: &TaskEntry| match milestone::named(held.task.milestone, milestones) {
        Ok(found) => Refusal::TaskInProgress {
            milestone: Box::new(found.to_api()),
            project: key.as_str().to_owned(),
            task: Box::new(held.to_summary(staleness)),
        },
        Err(refusal) => refusal,
    };
    let claim_target = |target: &TaskEntry| -> Result<Start, Refusal> {
        let decision =
            claim::decide(target, &work.claim, key).map_err(|refusal| match refusal {
                Refusal::TaskHeld { needs_decision, .. }
                    if !(needs_decision && work.claim.takeover) =>
                {
                    in_progress(target)
                }
                other => other,
            })?;

        Ok(Start::Claim {
            decision,
            number: target.task.number,
        })
    };
    let (not_duplicates, wording) = match &work.target {
        WorkTarget::Takeover(number) => {
            let target = entry(*number).ok_or_else(|| {
                Refusal::invalid(format!(
                    "takeover names #{number}, which is no task of the project"
                ))
            })?;
            checkpoint::check_takeover(*number, target.task.kind).map_err(Refusal::Invalid)?;

            return claim_target(target);
        }
        WorkTarget::Task(number) => {
            let target = entry(*number).ok_or_else(|| {
                Refusal::invalid(format!(
                    "task_number names #{number}, which is no task of the project"
                ))
            })?;
            if target.task.kind == TaskKind::Checkpoint {
                return Err(Refusal::invalid(format!(
                    "task_number cannot claim checkpoint #{number}: plan checkpoints with Sync's \
                     MCP tools"
                )));
            }

            return claim_target(target);
        }
        WorkTarget::Match {
            not_duplicates,
            wording,
        } => (not_duplicates, wording),
    };
    let open = tasks
        .iter()
        .filter(|entry| entry.task.status == TaskStatus::Open);
    let common = guard::common_words(open.clone().map(|entry| entry.task.title.as_str()));
    let candidates = open
        .filter(|entry| {
            entry.task.kind != TaskKind::Checkpoint && !not_duplicates.contains(&entry.task.number)
        })
        .map(|entry| (entry.task.number, entry.task.title.as_str()));
    let similar: Vec<&TaskEntry> = guard::similar(&wording.title, candidates, &common)
        .into_iter()
        .filter_map(entry)
        .collect();
    if let Some(held) = similar.iter().find(|entry| entry.hold.is_some()) {
        return Err(in_progress(held));
    }
    let Some(unclaimed) = similar.first() else {
        return milestone::closest(&wording.title, &wording.brief, milestones)
            .map(|milestone| Start::Create {
                milestone,
                wording: wording.clone(),
            })
            .ok_or_else(|| Refusal::MilestoneRequired {
                project: key.as_str().to_owned(),
            });
    };

    Ok(Start::Claim {
        decision: claim::decide(unclaimed, &work.claim, key)?,
        number: unclaimed.task.number,
    })
}

/// Returns the tasks of `open` other than `number` that a session holds,
/// as a start answers them at `staleness`: latest activity first, the
/// higher number first among equally recent ones, at most
/// [`WORK_IN_PROGRESS_TASKS`].
pub fn others_in_progress(
    open: &[TaskEntry],
    number: u64,
    staleness: Staleness,
) -> Vec<TaskSummary> {
    let mut held: Vec<(u64, &TaskEntry)> = open
        .iter()
        .filter(|entry| entry.task.number != number)
        .filter_map(|entry| {
            entry
                .hold
                .as_ref()
                .map(|hold| (hold.last_activity_at_ms, entry))
        })
        .collect();
    held.sort_by_key(|(active_at_ms, entry)| Reverse((*active_at_ms, entry.task.number)));

    held.into_iter()
        .take(WORK_IN_PROGRESS_TASKS)
        .map(|(_, entry)| entry.to_summary(staleness))
        .collect()
}

#[cfg(test)]
#[path = "work_test.rs"]
mod tests;
