//! Usage: what the sources of a task report of the tokens, time, and memory
//! its work took. The rules of a report and of a task's totals live in
//! [`ag_sync_types::usage`], which every reader shares; these functions map
//! their refusals and add what only Sync decides: which earlier report a new
//! one replaces, how many sources an account keeps on a task, and who may
//! remove a report.

use ag_sync_types::limit::USAGE_SOURCES_MAX;
use ag_sync_types::model::{Actor, MemberRole};
use ag_sync_types::usage::{self, SourceUsage, UsageReport};

use crate::domain::account::Account;
use crate::domain::refusal::Refusal;
use crate::domain::roster::same_login;

/// What a report of a task's usage, or the removal of one, did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageChange {
    /// The source's report before the change, which it replaced or removed;
    /// none when the source had none.
    pub earlier: Option<SourceUsage>,
    /// Every report the task has after the change, ordered by the reporting
    /// account's identifier and then by `source`, in byte order.
    pub sources: Vec<SourceUsage>,
    /// The source's report after the change; none after a removal.
    pub stored: Option<SourceUsage>,
}

/// Decides taking `report` from `reporter` at `now_ms`, on a task that has
/// the reports `held`. It replaces the whole earlier report of the same
/// account and `source`, letter case included, if there is one.
///
/// # Errors
///
/// Refuses with [`Refusal::Invalid`] naming the field for a report that
/// [`UsageReport::check`] or [`usage::check_as_of`] refuses, and with
/// [`Refusal::LimitReached`] for a new source of an account that has
/// [`USAGE_SOURCES_MAX`] on the task.
pub fn report(
    held: Vec<SourceUsage>,
    report: UsageReport,
    reporter: &Account,
    now_ms: u64,
) -> Result<UsageChange, Refusal> {
    report.check().map_err(Refusal::Invalid)?;
    let (earlier, mut sources) = split(held, reporter.github_id, &report.source);
    let earlier_ms = earlier.as_ref().and_then(|earlier| earlier.report.as_of_ms);
    usage::check_as_of(report.as_of_ms, earlier_ms, now_ms).map_err(Refusal::Invalid)?;
    let own = sources
        .iter()
        .filter(|kept| kept.reporter.github_id == reporter.github_id)
        .count();
    if own >= USAGE_SOURCES_MAX {
        return Err(Refusal::LimitReached(format!(
            "The account has {USAGE_SOURCES_MAX} sources of usage on this task, its limit; report \
             one of them again, or remove one first"
        )));
    }
    let stored = SourceUsage {
        report,
        reported_at_ms: now_ms,
        reporter: Actor {
            github_id: reporter.github_id,
            github_login: reporter.github_login.clone(),
        },
    };
    sources.push(stored.clone());
    sources.sort_by(|left, right| key(left).cmp(&key(right)));

    Ok(UsageChange {
        earlier,
        sources,
        stored: Some(stored),
    })
}

/// Decides removing the report of `source` by the account `reporter`, from a
/// task that has the reports `held`, as the account `asking`, whose role in
/// the project is `role`. Removing a report that is not there changes
/// nothing.
///
/// # Errors
///
/// Refuses with [`Refusal::NotOwner`] for another account's report, unless
/// the project's owner asks.
pub fn remove(
    held: Vec<SourceUsage>,
    (reporter, source): (u64, &str),
    (asking, role): (u64, MemberRole),
) -> Result<UsageChange, Refusal> {
    if asking != reporter && role != MemberRole::Owner {
        return Err(Refusal::NotOwner);
    }
    let (earlier, sources) = split(held, reporter, source);

    Ok(UsageChange {
        earlier,
        sources,
        stored: None,
    })
}

/// Returns the account that `login` names among the reporters of `source` in
/// `held`, the reports of a task: the one that reported last, since a login
/// can pass from one account to another.
/// Reports outlive a membership, so it may be no member any more.
pub fn reporter(held: &[SourceUsage], source: &str, login: &str) -> Option<u64> {
    held.iter()
        .filter(|usage| {
            usage.report.source == source && same_login(&usage.reporter.github_login, login)
        })
        .max_by_key(|usage| usage.reported_at_ms)
        .map(|usage| usage.reporter.github_id)
}

/// Returns what names a report among those of its task, and orders it.
fn key(usage: &SourceUsage) -> (u64, &str) {
    (usage.reporter.github_id, &usage.report.source)
}

/// Returns the report of `source` by the account `reporter` among `held`, if
/// it is there, and the other ones in their order.
fn split(
    held: Vec<SourceUsage>,
    reporter: u64,
    source: &str,
) -> (Option<SourceUsage>, Vec<SourceUsage>) {
    let (mut named, others): (Vec<SourceUsage>, Vec<SourceUsage>) = held
        .into_iter()
        .partition(|usage| key(usage) == (reporter, source));

    (named.pop(), others)
}

#[cfg(test)]
#[path = "usage_test.rs"]
mod tests;
