//! Task, hold, and staleness builders shared by the domain suites.

use ag_sync_types::model::TaskKind;

use super::{Hold, Staleness, Task, TaskEntry, TaskStatus};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::account::Account;
use crate::service::test_support::STALE_AFTER_MS;

/// Returns an open task `number` titled `title`, created at
/// [`TEST_NOW_MS`] by `octocat`, under milestone 1.
pub(crate) fn open_task(number: u64, title: &str) -> Task {
    Task {
        review: None,
        research: None,
        research_outcome: None,
        human_input: None,
        human_input_recorded: None,
        first_claimed_at_ms: None,
        acceptance_criteria: Vec::new(),
        criteria_confirmed: false,
        blocked: None,
        found_in: None,
        kind: TaskKind::Task,
        brief: String::new(),
        closed_at_ms: None,
        created_at_ms: TEST_NOW_MS,
        created_by: "octocat".to_owned(),
        created_by_github_id: Some(1),
        decided_seq: None,
        follows_up: None,
        milestone: 1,
        number,
        repository: None,
        result_url: None,
        status: TaskStatus::Open,
        summary: None,
        title: title.to_owned(),
        updated_at_ms: TEST_NOW_MS,
    }
}

/// Returns `task` without a claim.
pub(crate) fn unheld(task: Task) -> TaskEntry {
    TaskEntry {
        hold: None,
        link: None,
        task,
    }
}

/// Returns `task` held by `account`, last active at `active_at_ms`.
pub(crate) fn held(task: Task, account: Account, active_at_ms: u64) -> TaskEntry {
    TaskEntry {
        hold: Some(Hold {
            account,
            claimed_at_ms: active_at_ms,
            last_activity_at_ms: active_at_ms,
            session: Some("api".to_owned()),
            worker: None,
            held_until_ms: None,
        }),
        link: None,
        task,
    }
}

/// Returns `task` held by `account`'s worker `worker`, last active at
/// `active_at_ms`.
pub(crate) fn held_by_worker(
    task: Task,
    account: Account,
    worker: &str,
    active_at_ms: u64,
) -> TaskEntry {
    let mut entry = held(task, account, active_at_ms);
    if let Some(hold) = &mut entry.hold {
        hold.worker = Some(worker.to_owned());
    }

    entry
}

/// Returns the staleness at [`TEST_NOW_MS`] with the default threshold.
pub(crate) fn now() -> Staleness {
    Staleness {
        now_ms: TEST_NOW_MS,
        stale_after_ms: STALE_AFTER_MS,
    }
}
