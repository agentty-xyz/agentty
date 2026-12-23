//! How the Postgres store keeps what the sources of a task report of its
//! usage: the statements of `task_usage`, which hold one row per task,
//! account, and source, and the decoding of its rows. The rows a change reads
//! and writes are under the project's lock, so reports of one source take
//! turns.

use ag_sync_types::model::Actor;
use ag_sync_types::usage::{Basis, Figures, SourceUsage, UsageReport};
use sqlx::PgConnection;
use sqlx::postgres::PgRow;

use crate::domain::refusal::SyncError;
use crate::store::postgres::failure::undecodable;
use crate::store::postgres::record::{bound, column};

/// Returns the reports of task `number` of the project whose row is
/// `project`, ordered by the reporting account and then by source.
pub(super) async fn list(
    connection: &mut PgConnection,
    project: i64,
    number: u64,
) -> Result<Vec<SourceUsage>, SyncError> {
    let rows = sqlx::query(
        "SELECT github_id, source, github_login, label, input_tokens, cached_input_tokens, \
         output_tokens, active_seconds, cpu_seconds, memory_gb_seconds, model, measured_by, \
         basis, as_of_ms, reported_at_ms FROM task_usage WHERE project_id = $1 AND task_number = \
         $2 ORDER BY github_id, source",
    )
    .bind(project)
    .bind(bound(number))
    .fetch_all(connection)
    .await?;

    rows.iter().map(usage_of).collect()
}

/// Stores `usage` as the report of its account and source on task `number`,
/// replacing every column of the one before.
pub(super) async fn store(
    connection: &mut PgConnection,
    project: i64,
    number: u64,
    usage: &SourceUsage,
) -> Result<(), SyncError> {
    let report = &usage.report;
    let figures = &report.figures;
    sqlx::query(
        "INSERT INTO task_usage (project_id, task_number, github_id, source, github_login, label, \
         input_tokens, cached_input_tokens, output_tokens, active_seconds, cpu_seconds, \
         memory_gb_seconds, model, measured_by, basis, as_of_ms, reported_at_ms) VALUES ($1, $2, \
         $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17) ON CONFLICT \
         (project_id, task_number, github_id, source) DO UPDATE SET github_login = \
         excluded.github_login, label = excluded.label, input_tokens = excluded.input_tokens, \
         cached_input_tokens = excluded.cached_input_tokens, output_tokens = \
         excluded.output_tokens, active_seconds = excluded.active_seconds, cpu_seconds = \
         excluded.cpu_seconds, memory_gb_seconds = excluded.memory_gb_seconds, model = \
         excluded.model, measured_by = excluded.measured_by, basis = excluded.basis, as_of_ms = \
         excluded.as_of_ms, reported_at_ms = excluded.reported_at_ms",
    )
    .bind(project)
    .bind(number.cast_signed())
    .bind(usage.reporter.github_id.cast_signed())
    .bind(&report.source)
    .bind(&usage.reporter.github_login)
    .bind(report.label.as_deref())
    .bind(figures.input_tokens.map(u64::cast_signed))
    .bind(figures.cached_input_tokens.map(u64::cast_signed))
    .bind(figures.output_tokens.map(u64::cast_signed))
    .bind(figures.active_seconds.map(u64::cast_signed))
    .bind(figures.cpu_seconds.map(u64::cast_signed))
    .bind(figures.memory_gb_seconds.map(u64::cast_signed))
    .bind(report.model.as_deref())
    .bind(report.measured_by.as_deref())
    .bind(report.basis.map(Basis::as_str))
    .bind(report.as_of_ms.map(u64::cast_signed))
    .bind(usage.reported_at_ms.cast_signed())
    .execute(connection)
    .await?;

    Ok(())
}

/// Deletes the report `usage` of task `number`.
pub(super) async fn delete(
    connection: &mut PgConnection,
    project: i64,
    number: u64,
    usage: &SourceUsage,
) -> Result<(), SyncError> {
    sqlx::query(
        "DELETE FROM task_usage WHERE project_id = $1 AND task_number = $2 AND github_id = $3 AND \
         source = $4",
    )
    .bind(project)
    .bind(bound(number))
    .bind(bound(usage.reporter.github_id))
    .bind(&usage.report.source)
    .execute(connection)
    .await?;

    Ok(())
}

/// Returns the report a row of `task_usage` holds. A basis no rule spells is
/// undecodable.
fn usage_of(row: &PgRow) -> Result<SourceUsage, SyncError> {
    let number = |name: &str| -> Result<Option<u64>, SyncError> {
        let value: Option<i64> = column(row, name)?;

        Ok(value.map(i64::cast_unsigned))
    };
    let github_id: i64 = column(row, "github_id")?;
    let basis: Option<String> = column(row, "basis")?;
    let reported_at_ms: i64 = column(row, "reported_at_ms")?;

    Ok(SourceUsage {
        report: UsageReport {
            as_of_ms: number("as_of_ms")?,
            basis: basis
                .map(|name| Basis::parse(&name).ok_or_else(undecodable))
                .transpose()?,
            figures: Figures {
                active_seconds: number("active_seconds")?,
                cached_input_tokens: number("cached_input_tokens")?,
                cpu_seconds: number("cpu_seconds")?,
                input_tokens: number("input_tokens")?,
                memory_gb_seconds: number("memory_gb_seconds")?,
                output_tokens: number("output_tokens")?,
            },
            label: column(row, "label")?,
            measured_by: column(row, "measured_by")?,
            model: column(row, "model")?,
            source: column(row, "source")?,
        },
        reported_at_ms: reported_at_ms.cast_unsigned(),
        reporter: Actor {
            github_id: github_id.cast_unsigned(),
            github_login: column(row, "github_login")?,
        },
    })
}
