//! What happens when the `check_at` of a block passes: a block that waits on
//! a date ends by itself, and the member a block waits on is told, within how
//! often a member may be told. What a block may wait on is
//! [`ag_sync_types::block`]'s.

use ag_sync_types::block::{Change, Request};
use ag_sync_types::limit::{WAIT_NOTICE_MIN_GAP_MS, WAIT_NOTICES_PER_RECIPIENT_DAY};
use ag_sync_types::model::{Blocked, Wait};

use crate::domain::notice::WaitKey;
use crate::domain::project::{ProjectId, ProjectKey};
use crate::domain::roster;
use crate::domain::task::{Task, TaskStatus};

/// The label of the session a block ends in by itself, which its event
/// carries.
pub const SESSION: &str = "block date";

/// The body of the `task_unblocked` of a block that ended by itself, which
/// tells it from one a person or an agent ended.
pub const DATE_PASSED_BODY: &str = "Unblocked automatically: its date passed.";

/// How far back the notices a member was sent count against the next one: a
/// day, which the minimum gap of one task's notices lies within.
pub const SENT_WINDOW_MS: u64 = 24 * 60 * 60 * 1_000;

const _: () = assert!(WAIT_NOTICE_MIN_GAP_MS <= SENT_WINDOW_MS);

/// An open task whose block waits on a member or on a date, and that Sync has
/// yet to act on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NextWait {
    /// When Sync acts on it: the block's `check_at`, in Unix epoch
    /// milliseconds.
    pub check_at_ms: u64,
    /// The project the task belongs to.
    pub project: ProjectId,
    /// The GitHub identifier of the member the block waits on; none for a
    /// block that waits on a date.
    pub recipient_github_id: Option<u64>,
    /// The task's number.
    pub task: u64,
}

impl NextWait {
    /// Returns what Sync has yet to do for `task` of `project`, if its block
    /// waits on a member or a date. Whether the member was already told of
    /// the date is the store's to know.
    pub fn of(project: &ProjectId, task: &Task) -> Option<Self> {
        if task.status != TaskStatus::Open {
            return None;
        }
        let blocked = task.blocked.as_ref()?;
        let recipient_github_id = match &blocked.waits_on {
            Wait::Person { github_id, .. } => Some(*github_id),
            Wait::Date => None,
            Wait::Outside => return None,
        };

        Some(Self {
            check_at_ms: blocked.check_at_ms?,
            project: project.clone(),
            recipient_github_id,
            task: task.number,
        })
    }
}

/// An open task whose block waits on a member.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PersonWait {
    /// The block, which waits on a person.
    pub blocked: Blocked,
    /// The login of the account that set the block last, or of the task's
    /// creator when no event says who did.
    pub blocked_by: String,
    /// The task's number.
    pub task: u64,
}

/// Some of the waits on members of a project, and how many more there are.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PersonWaits {
    /// How many waits the limit left out.
    pub more: usize,
    /// The waits, the earliest `check_at` first, then by task number.
    pub waits: Vec<PersonWait>,
}

impl PersonWaits {
    /// Returns the first `limit` of `waits`, ordered, with how many more
    /// there are.
    fn first(mut waits: Vec<PersonWait>, limit: usize) -> Self {
        waits.sort_by_key(|wait| (wait.blocked.check_at_ms, wait.task));
        let more = waits.len().saturating_sub(limit);
        waits.truncate(limit);

        Self { more, waits }
    }
}

/// The waits on members that concern one account.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AccountWaits {
    /// The blocks that wait on the account, whoever set them.
    pub on_account: PersonWaits,
    /// The blocks the account set that wait on another member.
    pub on_others: PersonWaits,
}

impl AccountWaits {
    /// Returns those of `waits` that concern the account `github_id` with the
    /// login `login`, in any letter case, at most `limit` of each kind. A
    /// block between two other members concerns it in neither way.
    pub fn of(
        waits: impl IntoIterator<Item = PersonWait>,
        (github_id, login): (u64, &str),
        limit: usize,
    ) -> Self {
        let (on_account, others): (Vec<PersonWait>, Vec<PersonWait>) =
            waits.into_iter().partition(|wait| {
                matches!(
                    &wait.blocked.waits_on,
                    Wait::Person { github_id: waited_on, .. } if *waited_on == github_id
                )
            });
        let on_others = others
            .into_iter()
            .filter(|wait| roster::same_login(&wait.blocked_by, login))
            .collect();

        Self {
            on_account: PersonWaits::first(on_account, limit),
            on_others: PersonWaits::first(on_others, limit),
        }
    }
}

/// A wait notice a member was sent.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SentWait {
    /// The key of the project the notice was about.
    pub project: ProjectKey,
    /// When it was sent, in Unix epoch milliseconds.
    pub sent_at_ms: u64,
    /// The task the notice was about.
    pub task: u64,
}

/// Returns how the block of `task` ends by itself at `now_ms`, or `None` when
/// it does not: the task is closed or not blocked, its block waits on
/// something other than a date, or the date is still ahead.
pub fn date_passed(task: &Task, now_ms: u64) -> Option<Change> {
    let blocked = task.blocked.as_ref()?;
    if task.status != TaskStatus::Open
        || blocked.waits_on != Wait::Date
        || blocked.check_at_ms? > now_ms
    {
        return None;
    }

    Request::Unblock(Some(DATE_PASSED_BODY.to_owned())).decide(Some(blocked), now_ms)
}

/// Returns the block of `task` when the wait notice `key` applies to it: the
/// task is open, and its block waits on that member until that date.
pub fn awaited_block(task: &Task, key: WaitKey) -> Option<&Blocked> {
    let blocked = task.blocked.as_ref()?;
    let waits_on_the_member = matches!(
        &blocked.waits_on,
        Wait::Person { github_id, .. } if *github_id == key.recipient_github_id
    );

    (task.status == TaskStatus::Open
        && waits_on_the_member
        && blocked.check_at_ms == Some(key.check_at_ms))
    .then_some(blocked)
}

/// Returns the first moment from `now_ms` on at which a member may be told of
/// the block of task `task` of the project `project`, when `sent` are the
/// notices the member was sent within [`SENT_WINDOW_MS`]: at least
/// [`WAIT_NOTICE_MIN_GAP_MS`] after the last notice about the same task, and
/// never more than [`WAIT_NOTICES_PER_RECIPIENT_DAY`] in a day over every
/// project.
pub fn allowed_at(sent: &[SentWait], project: &ProjectKey, task: u64, now_ms: u64) -> u64 {
    let after_gap = sent
        .iter()
        .filter(|notice| notice.task == task && &notice.project == project)
        .map(|notice| notice.sent_at_ms + WAIT_NOTICE_MIN_GAP_MS)
        .max();
    let mut times: Vec<u64> = sent.iter().map(|notice| notice.sent_at_ms).collect();
    times.sort_unstable_by(|left, right| right.cmp(left));
    let after_day = usize::try_from(WAIT_NOTICES_PER_RECIPIENT_DAY - 1)
        .ok()
        .and_then(|oldest| times.get(oldest))
        .map(|sent_at_ms| sent_at_ms + SENT_WINDOW_MS);

    now_ms
        .max(after_gap.unwrap_or(0))
        .max(after_day.unwrap_or(0))
}

#[cfg(test)]
#[path = "wait_test.rs"]
mod tests;
