//! When an account is told of the claims it left alone, and what names the one
//! notice that lists them. The project's stale-claim notices record, for each
//! quiet of a claim, that it was listed; the notice itself spans projects.

use ag_sync_types::limit::{
    CLAIM_RELEASE_MS, CLAIM_WARNING_NOTICE_MS, QUIET_CLAIM_NOTICE_INTERVAL_MS,
    QUIET_CLAIM_NOTICE_MS,
};
use ag_sync_types::model::EventKind;

use crate::domain::event::Event;
use crate::domain::notice::{DueNotice, StaleKey};
use crate::domain::project::ProjectId;
use crate::domain::secret::SecretHash;
use crate::domain::task::{Hold, Staleness};

/// The kinds of the events that say who holds a task from then on.
pub(crate) const HOLDING_EVENTS: [EventKind; 2] =
    [EventKind::TaskClaimed, EventKind::ClaimTakenOver];

const _: () = assert!(QUIET_CLAIM_NOTICE_MS + CLAIM_WARNING_NOTICE_MS <= CLAIM_RELEASE_MS);

/// Returns when the holder of `hold` is due to be told that it is quiet, if
/// nothing touches the claim first: [`QUIET_CLAIM_NOTICE_MS`] into the quiet,
/// and no sooner than the claim is stale after `stale_after_ms`.
pub fn due_at_ms(hold: &Hold, stale_after_ms: u64) -> u64 {
    let staleness = Staleness {
        now_ms: 0,
        stale_after_ms,
    };

    hold.quiet_since_ms()
        .saturating_add(QUIET_CLAIM_NOTICE_MS)
        .max(staleness.stale_at_ms(hold))
}

/// Returns the first moment an account may be told again, after a notice that
/// was sent at `sent_at_ms`.
pub fn allowed_at_ms(sent_at_ms: u64) -> u64 {
    sent_at_ms.saturating_add(QUIET_CLAIM_NOTICE_INTERVAL_MS)
}

/// Returns the login of the account that held the task of the notice `key`
/// through the quiet the notice is about, which began at its
/// `quiet_since_ms`: the actor of the last claim until then among `events`, in
/// the order of the log. A holder who took the task later is another quiet's.
pub fn holder_login(events: &[Event], key: StaleKey) -> Option<&str> {
    events
        .iter()
        .rev()
        .find(|event| {
            event.task == Some(key.task)
                && HOLDING_EVENTS.contains(&event.kind)
                && event.at_ms <= key.quiet_since_ms
        })
        .map(|event| event.actor.as_str())
}

/// Returns the identifier of the notice to the account `github_id` whose first
/// claim is the one `first` names: the hex of a SHA-256 over the account, the
/// project, the task, and the start of the quiet. Each quiet is listed once,
/// so it is unique per notice and a delivery can send under it once.
pub fn id(github_id: u64, project: &ProjectId, first: StaleKey) -> String {
    let name = format!(
        "sync/quiet-claims-notice/v1/{github_id}/{}/{}/{}",
        project.key.as_str(),
        first.task,
        first.quiet_since_ms
    );

    hex::encode(SecretHash::of(&name).as_bytes())
}

/// Splits `pending`, the pending notices of one account's claims, into those
/// the next attempt lists, the longest quiet first, and those that wait for a
/// later one. The claims of an attempt that started are tried again alone: it
/// may have reached the delivery, which then sends nothing more under the same
/// identifier, so a claim that joined them would never be told of.
pub fn batch(
    pending: Vec<DueNotice<StaleKey>>,
) -> (Vec<DueNotice<StaleKey>>, Vec<DueNotice<StaleKey>>) {
    let retried = pending.iter().any(|due| due.notice.attempts > 0);
    let (mut next, waiting): (Vec<_>, Vec<_>) = pending
        .into_iter()
        .partition(|due| !retried || due.notice.attempts > 0);
    next.sort_by(|left, right| {
        (
            left.notice.key.quiet_since_ms,
            &left.project.key,
            left.notice.key,
        )
            .cmp(&(
                right.notice.key.quiet_since_ms,
                &right.project.key,
                right.notice.key,
            ))
    });

    (next, waiting)
}

#[cfg(test)]
#[path = "quiet_notice_test.rs"]
mod tests;
