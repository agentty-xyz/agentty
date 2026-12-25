//! What the Postgres store reads of a project's notices over every kind,
//! each of which has a table of its own, and the statements of the stale-claim
//! notices that concern several projects at once.

use std::collections::BTreeMap;

use ag_sync_types::model::EventKind;
use sqlx::{PgConnection, PgPool};

use crate::domain::notice::{self, DueNotice, Notice, NoticeChange, StaleKey};
use crate::domain::project::ProjectId;
use crate::domain::refusal::SyncError;
use crate::domain::{quiet_notice, roster};
use crate::store::postgres::record::{self, bound, column};

/// Counts the failed notices of the project `$1` that ended after its latest
/// sent one, over the notices of every kind, as
/// [`crate::domain::notice::undelivered`] does. A new kind of notice joins the
/// union, so that board health counts it.
pub(super) const UNDELIVERED: &str =
    "WITH ended AS (SELECT status, updated_at_ms FROM question_notices WHERE project_id = $1 \
     UNION ALL SELECT status, updated_at_ms FROM closure_notices WHERE project_id = $1 UNION ALL \
     SELECT status, updated_at_ms FROM stale_claim_notices WHERE project_id = $1 UNION ALL SELECT \
     status, updated_at_ms FROM wait_notices WHERE project_id = $1 UNION ALL SELECT status, \
     updated_at_ms FROM decision_digests WHERE project_id = $1) SELECT count(*) FROM ended WHERE \
     status = 'failed' AND updated_at_ms > COALESCE((SELECT max(updated_at_ms) FROM ended WHERE \
     status = 'sent'), -1)";

/// Returns how many notices of the project whose row is `project` never
/// arrived.
pub(super) async fn count_undelivered(
    connection: &mut PgConnection,
    project: i64,
) -> Result<u64, SyncError> {
    let undelivered: i64 = sqlx::query_scalar(UNDELIVERED)
        .bind(project)
        .fetch_one(connection)
        .await?;

    Ok(undelivered.cast_unsigned())
}

/// Returns the stale-claim notice of the latest quiet of each held task, by the
/// `id` of the project's row and the task's number, for the tasks that have
/// one: of every project, or of the one whose row is `project`, and there of
/// every task or of task `task`.
pub(super) async fn latest_quiet(
    connection: &mut PgConnection,
    project: Option<i64>,
    task: Option<u64>,
) -> Result<BTreeMap<(i64, u64), Notice<StaleKey>>, SyncError> {
    let rows = sqlx::query(concat!(
        "SELECT DISTINCT ON (n.project_id, n.task_number) n.project_id, ",
        record::stale_columns!(),
        " FROM stale_claim_notices n JOIN claims c ON c.project_id = n.project_id AND \
         c.task_number = n.task_number AND c.ended_at_ms IS NULL WHERE NOT n.reminder AND \
         ($1::BIGINT IS NULL OR n.project_id = $1) AND ($2::BIGINT IS NULL OR n.task_number = $2) \
         ORDER BY n.project_id, n.task_number, n.quiet_since_ms DESC"
    ))
    .bind(project)
    .bind(task.map(bound))
    .fetch_all(connection)
    .await?;

    rows.iter()
        .map(|row| {
            let notice = record::stale_of(row)?;

            Ok(((column(row, "project_id")?, notice.key.task), notice))
        })
        .collect()
}

/// Changes the pending ones of the stale-claim notices `keys` as `change` says,
/// in one transaction, and returns how many it changed. It locks the rows in
/// one order, so two processes that change the same notices wait for each
/// other.
pub(super) async fn change_stale(
    pool: &PgPool,
    keys: &[(ProjectId, StaleKey)],
    change: NoticeChange,
    now_ms: u64,
) -> Result<u64, SyncError> {
    let mut keys: Vec<(&str, StaleKey)> = keys
        .iter()
        .map(|(project, key)| (project.key.as_str(), *key))
        .collect();
    keys.sort_unstable();
    let mut transaction = pool.begin().await?;
    let mut count = 0;
    for (project, key) in keys {
        let Some((row, stored)) = lock_stale(&mut transaction, project, key).await? else {
            continue;
        };
        let Some(changed) = stored.changed(change, now_ms) else {
            continue;
        };
        store_stale(&mut transaction, row, &changed).await?;
        count += 1;
    }
    transaction.commit().await?;

    Ok(count)
}

/// Records that a call for the stale-claim notices `read` starts at `now_ms`,
/// due again at `due_at_ms`, in one transaction, and returns whether it did:
/// when one of them changed since it was read, it changes none. It locks the
/// rows in the order of [`change_stale`].
pub(super) async fn start_stale(
    pool: &PgPool,
    read: &[DueNotice<StaleKey>],
    due_at_ms: u64,
    now_ms: u64,
) -> Result<bool, SyncError> {
    let mut read: Vec<(&str, Notice<StaleKey>)> = read
        .iter()
        .map(|due| (due.project.key.as_str(), due.notice))
        .collect();
    read.sort_unstable_by_key(|(project, notice)| (*project, notice.key));
    let mut transaction = pool.begin().await?;
    for (project, notice) in read {
        let started = lock_stale(&mut transaction, project, notice.key)
            .await?
            .and_then(|(row, stored)| Some((row, stored.started(&notice, due_at_ms, now_ms)?)));
        let Some((row, started)) = started else {
            transaction.rollback().await?;

            return Ok(false);
        };
        store_stale(&mut transaction, row, &started).await?;
    }
    transaction.commit().await?;

    Ok(true)
}

/// Returns the stale-claim notice `key` of the project with the key `project`,
/// and the project's row, locking the notice's, if there is one.
async fn lock_stale(
    connection: &mut PgConnection,
    project: &str,
    key: StaleKey,
) -> Result<Option<(i64, Notice<StaleKey>)>, SyncError> {
    let row = sqlx::query(concat!(
        "SELECT n.project_id, ",
        record::stale_columns!(),
        " FROM stale_claim_notices n JOIN projects p ON p.id = n.project_id WHERE p.key = $1 AND \
         n.task_number = $2 AND n.quiet_since_ms = $3 AND n.reminder = $4 FOR UPDATE OF n"
    ))
    .bind(project)
    .bind(bound(key.task))
    .bind(bound(key.quiet_since_ms))
    .bind(key.reminder)
    .fetch_optional(connection)
    .await?;

    row.map(|row| Ok((column(&row, "project_id")?, record::stale_of(&row)?)))
        .transpose()
}

/// Stores what the stale-claim notice `notice` of the project whose row is
/// `project` changed: its status, outcome, attempts, due time, and update time.
async fn store_stale(
    connection: &mut PgConnection,
    project: i64,
    notice: &Notice<StaleKey>,
) -> Result<(), SyncError> {
    sqlx::query(
        "UPDATE stale_claim_notices SET status = $5, outcome = $6, attempts = $7, due_at_ms = $8, \
         updated_at_ms = $9 WHERE project_id = $1 AND task_number = $2 AND quiet_since_ms = $3 \
         AND reminder = $4",
    )
    .bind(project)
    .bind(bound(notice.key.task))
    .bind(bound(notice.key.quiet_since_ms))
    .bind(notice.key.reminder)
    .bind(notice.status.as_str())
    .bind(notice.outcome.map(notice::outcome_name))
    .bind(bound(notice.attempts))
    .bind(bound(notice.due_at_ms))
    .bind(bound(notice.updated_at_ms))
    .execute(connection)
    .await?;

    Ok(())
}

/// Returns when the account with the login `login` was last sent a stale-claim
/// notice after `after_ms`, by the rule of [`quiet_notice::holder_login`].
pub(super) async fn stale_sent_ms(
    pool: &PgPool,
    login: &str,
    after_ms: u64,
) -> Result<Option<u64>, SyncError> {
    let sent: Vec<(i64, String)> = sqlx::query_as(
        "SELECT n.updated_at_ms, e.actor FROM stale_claim_notices n CROSS JOIN LATERAL (SELECT \
         actor FROM events WHERE project_id = n.project_id AND task_number = n.task_number AND \
         kind = ANY($2) AND at_ms <= n.quiet_since_ms ORDER BY seq DESC LIMIT 1) e WHERE n.status \
         = 'sent' AND n.updated_at_ms > $1",
    )
    .bind(bound(after_ms))
    .bind(quiet_notice::HOLDING_EVENTS.map(EventKind::as_str))
    .fetch_all(pool)
    .await?;

    Ok(sent
        .into_iter()
        .filter(|(_, holder)| roster::same_login(holder, login))
        .map(|(at_ms, _)| at_ms.cast_unsigned())
        .max())
}
