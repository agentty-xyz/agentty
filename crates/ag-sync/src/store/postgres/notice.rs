//! What the Postgres store reads of a project's notices over every kind,
//! each of which has a table of its own.

use sqlx::PgConnection;

use crate::domain::refusal::SyncError;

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
