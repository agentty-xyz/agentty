//! How the Postgres store keeps workers: the statements of `workers`, which
//! hold one row per account and lowercase name, and the decoding of its rows.
//! Adding a worker takes the account's advisory lock, so simultaneous
//! reports of new names count the account's workers one at a time.

use ag_sync_types::worker::{MemoryPressure, WorkerReport};
use sqlx::PgPool;
use sqlx::postgres::PgRow;

use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::worker::{self, Reported};
use crate::store::postgres::failure::undecodable;
use crate::store::postgres::invitation::lock_account;
use crate::store::postgres::record::{self, column};

/// The columns of `workers` that [`reported_of`] reads.
macro_rules! worker_columns {
    () => {
        "name, pool, cores, load_1m, load_5m, load_15m, memory_pressure, disk_free_gb, \
         disk_total_gb, disk_floor_gb, max_slots, repositories, reported_at_ms"
    };
}

/// Stores `report` as the latest of the account's worker of that name in any
/// letter case, taken at `now_ms`, under the account's lock, unless that adds
/// a worker beyond the limit, and returns what is stored.
pub(super) async fn report(
    pool: &PgPool,
    github_id: u64,
    report: WorkerReport,
    now_ms: u64,
) -> Result<Reported, SyncError> {
    let mut transaction = pool.begin().await?;
    lock_account(&mut transaction, github_id).await?;
    let held: Vec<String> = sqlx::query_scalar("SELECT name_key FROM workers WHERE github_id = $1")
        .bind(record::bound(github_id))
        .fetch_all(&mut *transaction)
        .await?;
    if !held.contains(&worker::key(&report.name)) {
        worker::check_room(held.len())?;
    }
    let row = sqlx::query(concat!(
        "INSERT INTO workers (github_id, name, pool, cores, load_1m, load_5m, load_15m, \
         memory_pressure, disk_free_gb, disk_total_gb, disk_floor_gb, max_slots, repositories, \
         reported_at_ms) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14) ON \
         CONFLICT (github_id, name_key) DO UPDATE SET name = excluded.name, pool = excluded.pool, \
         cores = excluded.cores, load_1m = excluded.load_1m, load_5m = excluded.load_5m, load_15m \
         = excluded.load_15m, memory_pressure = excluded.memory_pressure, disk_free_gb = \
         excluded.disk_free_gb, disk_total_gb = excluded.disk_total_gb, disk_floor_gb = \
         excluded.disk_floor_gb, max_slots = excluded.max_slots, repositories = \
         excluded.repositories, reported_at_ms = excluded.reported_at_ms RETURNING ",
        worker_columns!()
    ))
    .bind(record::bound(github_id))
    .bind(&report.name)
    .bind(&report.pool)
    .bind(report.cores.cast_signed())
    .bind(report.load_1m)
    .bind(report.load_5m)
    .bind(report.load_15m)
    .bind(report.memory_pressure.as_str())
    .bind(record::bound(report.disk_free_gb))
    .bind(record::bound(report.disk_total_gb))
    .bind(report.disk_floor_gb.map(record::bound))
    .bind(report.max_slots.cast_signed())
    .bind(&report.repositories)
    .bind(record::bound(now_ms))
    .fetch_one(&mut *transaction)
    .await?;
    let stored = reported_of(&row)?;
    transaction.commit().await?;

    Ok(stored)
}

/// Returns the account's workers, by the lowercase of their names.
pub(super) async fn list(pool: &PgPool, github_id: u64) -> Result<Vec<Reported>, SyncError> {
    let rows = sqlx::query(concat!(
        "SELECT ",
        worker_columns!(),
        " FROM workers WHERE github_id = $1 ORDER BY name_key"
    ))
    .bind(record::bound(github_id))
    .fetch_all(pool)
    .await?;

    rows.iter().map(reported_of).collect()
}

/// Removes the account's worker of that name in any letter case, and only its
/// row, unless it is online at `now_ms`. The row is locked from its read to
/// its removal, so a report that arrives between them is not lost: it waits,
/// and then finds no row to update.
pub(super) async fn remove(
    pool: &PgPool,
    github_id: u64,
    name: &str,
    now_ms: u64,
) -> Result<(), SyncError> {
    let mut transaction = pool.begin().await?;
    lock_account(&mut transaction, github_id).await?;
    let row = sqlx::query(concat!(
        "SELECT ",
        worker_columns!(),
        " FROM workers WHERE github_id = $1 AND name_key = $2 FOR UPDATE"
    ))
    .bind(record::bound(github_id))
    .bind(worker::key(name))
    .fetch_optional(&mut *transaction)
    .await?
    .ok_or(Refusal::WorkerNotFound)?;
    worker::check_removal(&reported_of(&row)?, now_ms)?;
    sqlx::query("DELETE FROM workers WHERE github_id = $1 AND name_key = $2")
        .bind(record::bound(github_id))
        .bind(worker::key(name))
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;

    Ok(())
}

/// Returns the worker a row of `workers` holds.
fn reported_of(row: &PgRow) -> Result<Reported, SyncError> {
    let cores: i32 = column(row, "cores")?;
    let max_slots: i32 = column(row, "max_slots")?;
    let disk_free_gb: i64 = column(row, "disk_free_gb")?;
    let disk_total_gb: i64 = column(row, "disk_total_gb")?;
    let disk_floor_gb: Option<i64> = column(row, "disk_floor_gb")?;
    let pressure: String = column(row, "memory_pressure")?;
    let reported_at_ms: i64 = column(row, "reported_at_ms")?;

    Ok(Reported {
        report: WorkerReport {
            cores: cores.cast_unsigned(),
            disk_floor_gb: disk_floor_gb.map(i64::cast_unsigned),
            disk_free_gb: disk_free_gb.cast_unsigned(),
            disk_total_gb: disk_total_gb.cast_unsigned(),
            load_1m: column(row, "load_1m")?,
            load_5m: column(row, "load_5m")?,
            load_15m: column(row, "load_15m")?,
            max_slots: max_slots.cast_unsigned(),
            memory_pressure: MemoryPressure::parse(&pressure).ok_or(undecodable())?,
            name: column(row, "name")?,
            pool: column(row, "pool")?,
            repositories: column(row, "repositories")?,
        },
        reported_at_ms: reported_at_ms.cast_unsigned(),
    })
}
