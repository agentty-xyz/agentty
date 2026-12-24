//! How the Postgres store keeps a project's recorded decisions and their
//! digests: the statements of `decisions`, `decision_digests`, and
//! `tasks.decided_seq`, and the decoding of their rows. After a decision is
//! inserted, no statement changes anything but its `ended_seq` and its vector.

use ag_sync_types::decision_record::{DecisionBasis, DecisionRecord};
use ag_sync_types::human_input::Topic;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, PgPool};

use crate::domain::decision_record::{
    DecidedTask, DecisionQuery, DigestDecisions, DigestQuery, RecentDecisions, RecentQuery,
};
use crate::domain::earlier_decision::{Compared, EarlierQuery};
use crate::domain::notice::{self, DigestKey, Notice};
use crate::domain::refusal::SyncError;
use crate::embedding::{PendingDecision, Position};
use crate::store::postgres::failure::undecodable;
use crate::store::postgres::record::{self, bound, column, notice_state, topic_of};

/// Returns a statement that reads the rows [`decision_of`] decodes, followed
/// by `$rest`: its filter and order. `$more` names columns it reads besides.
macro_rules! decisions {
    ($rest:literal) => {
        decisions!("", $rest)
    };
    ($more:literal, $rest:literal) => {
        concat!(
            "SELECT seq, task_number, basis, topic, question, options, choice, reason, undo, \
             by_login, by_github_id, session, at_ms, source_seq, ended_seq",
            $more,
            " FROM decisions ",
            $rest
        )
    };
}

/// The columns of `decision_digests n` that [`digest_of`] reads.
macro_rules! digest_columns {
    () => {
        "n.through_seq, n.status, n.outcome, n.attempts, n.due_at_ms, n.created_at_ms, \
         n.updated_at_ms"
    };
}

pub(super) use digest_columns;

/// Returns the decisions of the project whose row is `project` that `query`
/// asks for, the latest first.
pub(super) async fn list(
    connection: &mut PgConnection,
    project: i64,
    query: DecisionQuery,
) -> Result<Vec<DecisionRecord>, SyncError> {
    let rows = sqlx::query(decisions!(
        "WHERE project_id = $1 AND ($2::text IS NULL OR basis = $2) AND ($3::bigint IS NULL OR \
         task_number = $3) AND (NOT $4 OR ended_seq IS NULL) ORDER BY seq DESC LIMIT $5"
    ))
    .bind(project)
    .bind(query.basis.map(DecisionBasis::as_str))
    .bind(query.task.map(bound))
    .bind(query.live)
    .bind(record::limit(query.limit))
    .fetch_all(connection)
    .await?;

    rows.iter().map(decision_of).collect()
}

/// Returns the live decisions of agents of the project whose row is `project`
/// that `query` asks for, the latest first, and how many there are in all.
pub(super) async fn recent(
    connection: &mut PgConnection,
    project: i64,
    query: RecentQuery<'_>,
) -> Result<RecentDecisions, SyncError> {
    let rows = sqlx::query(decisions!(
        ", t.number, t.title, count(*) OVER () AS total",
        "d JOIN tasks t ON t.project_id = d.project_id AND t.number = d.task_number WHERE \
         d.project_id = $1 AND d.basis = 'agent' AND d.ended_seq IS NULL AND d.at_ms >= $2 AND \
         ($3::text IS NULL OR lower(t.created_by COLLATE \"C\") = lower($3 COLLATE \"C\")) ORDER \
         BY d.seq DESC LIMIT $4"
    ))
    .bind(project)
    .bind(bound(query.since_ms))
    .bind(query.creator)
    .bind(record::limit(query.limit))
    .fetch_all(connection)
    .await?;
    let mut recent = RecentDecisions::default();
    for row in &rows {
        recent.total = total_of(row)?;
        recent.listed.push(decided_task_of(row)?);
    }

    Ok(recent)
}

/// Returns the live decisions of agents of the project whose row is `project`
/// that `query` asks for, the oldest first, with how many there are in all and
/// the latest of them.
pub(super) async fn digested(
    connection: &mut PgConnection,
    project: i64,
    query: DigestQuery,
) -> Result<DigestDecisions, SyncError> {
    let rows = sqlx::query(decisions!(
        ", t.number, t.title, count(*) OVER () AS total, max(d.seq) OVER () AS last_seq",
        "d JOIN tasks t ON t.project_id = d.project_id AND t.number = d.task_number WHERE \
         d.project_id = $1 AND d.basis = 'agent' AND d.ended_seq IS NULL AND d.seq > $2 AND d.seq \
         <= $3 ORDER BY d.seq LIMIT $4"
    ))
    .bind(project)
    .bind(bound(query.after_seq))
    .bind(bound(query.through_seq))
    .bind(record::limit(query.limit))
    .fetch_all(connection)
    .await?;
    let mut found = DigestDecisions::default();
    for row in &rows {
        let last_seq: i64 = column(row, "last_seq")?;
        found.last_seq = Some(last_seq.cast_unsigned());
        found.total = total_of(row)?;
        found.listed.push(decided_task_of(row)?);
    }

    Ok(found)
}

/// Returns the decision a row holds, with the number and title of its task.
fn decided_task_of(row: &PgRow) -> Result<DecidedTask, SyncError> {
    let number: i64 = column(row, "number")?;

    Ok(DecidedTask {
        decision: decision_of(row)?,
        number: number.cast_unsigned(),
        title: column(row, "title")?,
    })
}

/// Returns how many decisions there are in all, as each row of a limited read
/// holds.
fn total_of(row: &PgRow) -> Result<u64, SyncError> {
    let total: i64 = column(row, "total")?;

    Ok(total.cast_unsigned())
}

/// Returns the decision `seq` of the project whose row is `project`, if it
/// has it.
pub(super) async fn find(
    connection: &mut PgConnection,
    project: i64,
    seq: u64,
) -> Result<Option<DecisionRecord>, SyncError> {
    let row = sqlx::query(decisions!("WHERE project_id = $1 AND seq = $2"))
        .bind(project)
        .bind(bound(seq))
        .fetch_optional(connection)
        .await?;

    row.as_ref().map(decision_of).transpose()
}

/// Returns how many live rules the project whose row is `project` has.
pub(super) async fn live_rules(
    connection: &mut PgConnection,
    project: i64,
) -> Result<usize, SyncError> {
    let live: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM decisions WHERE project_id = $1 AND basis = 'rule' AND ended_seq IS \
         NULL",
    )
    .bind(project)
    .fetch_one(connection)
    .await?;

    Ok(usize::try_from(live).unwrap_or(usize::MAX))
}

/// Inserts `record`, live, into the project whose row is `project`. The event
/// it names is in the log already.
pub(super) async fn insert(
    connection: &mut PgConnection,
    project: i64,
    record: &DecisionRecord,
) -> Result<(), SyncError> {
    sqlx::query(
        "INSERT INTO decisions (project_id, seq, task_number, basis, topic, question, options, \
         choice, reason, undo, by_login, by_github_id, session, at_ms, source_seq) VALUES ($1, \
         $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
    )
    .bind(project)
    .bind(bound(record.seq))
    .bind(record.task.map(bound))
    .bind(record.basis.as_str())
    .bind(record.topic.map(Topic::as_str))
    .bind(&record.question)
    .bind(&record.options)
    .bind(&record.choice)
    .bind(record.reason.as_deref())
    .bind(record.undo.as_deref())
    .bind(&record.by_login)
    .bind(record.by_github_id.map(bound))
    .bind(record.session.as_deref())
    .bind(bound(record.at_ms))
    .bind(record.source_seq.map(bound))
    .execute(connection)
    .await?;

    Ok(())
}

/// Marks the live decision `seq` of the project whose row is `project` ended
/// by the event `ended_seq`.
pub(super) async fn end(
    connection: &mut PgConnection,
    project: i64,
    seq: u64,
    ended_seq: u64,
) -> Result<(), SyncError> {
    sqlx::query(
        "UPDATE decisions SET ended_seq = $3 WHERE project_id = $1 AND seq = $2 AND ended_seq IS \
         NULL",
    )
    .bind(project)
    .bind(bound(seq))
    .bind(bound(ended_seq))
    .execute(connection)
    .await?;

    Ok(())
}

/// Stores the decision `seq`, or none, as what settles the forecast of task
/// `number` of the project whose row is `project`.
pub(super) async fn settle(
    connection: &mut PgConnection,
    project: i64,
    number: u64,
    seq: Option<u64>,
) -> Result<(), SyncError> {
    sqlx::query("UPDATE tasks SET decided_seq = $3 WHERE project_id = $1 AND number = $2")
        .bind(project)
        .bind(bound(number))
        .bind(seq.map(bound))
        .execute(connection)
        .await?;

    Ok(())
}

/// Stores `on` as whether agents decide in the project whose row is
/// `project`.
pub(super) async fn set_agents_decide(
    connection: &mut PgConnection,
    project: i64,
    on: bool,
) -> Result<(), SyncError> {
    sqlx::query("UPDATE projects SET agents_decide = $2 WHERE id = $1")
        .bind(project)
        .bind(on)
        .execute(connection)
        .await?;

    Ok(())
}

/// Returns at most `limit` live decisions of every project that have no vector
/// `model` made, after `after`, in the order of [`Position`].
pub(super) async fn pending(
    pool: &PgPool,
    model: &str,
    after: Option<&Position>,
    limit: usize,
) -> Result<Vec<PendingDecision>, SyncError> {
    let rows: Vec<(i64, String, i64, String)> = sqlx::query_as(
        "SELECT d.at_ms, p.key, d.seq, d.question FROM decisions d JOIN projects p ON p.id = \
         d.project_id WHERE d.ended_seq IS NULL AND (d.embedding IS NULL OR d.embedding_model <> \
         $1) AND ($2::BIGINT IS NULL OR (d.at_ms, p.key, d.seq) > ($2, $3, $4)) ORDER BY d.at_ms, \
         p.key, d.seq LIMIT $5",
    )
    .bind(model)
    .bind(after.map(|after| bound(after.created_at_ms)))
    .bind(after.map(|after| after.project.as_str()))
    .bind(after.map(|after| bound(after.number)))
    .bind(record::limit(limit))
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|(at_ms, project, seq, question)| PendingDecision {
            position: Position {
                created_at_ms: at_ms.cast_unsigned(),
                number: seq.cast_unsigned(),
                project,
            },
            question,
        })
        .collect())
}

/// Stores `vector`, made by `model`, as the vector of the decision at
/// `position` when it is live, and returns whether it did.
pub(super) async fn embed(
    pool: &PgPool,
    position: &Position,
    (model, vector): (&str, &[f32]),
) -> Result<bool, SyncError> {
    let done = sqlx::query(
        "UPDATE decisions SET embedding = $3::REAL[]::vector, embedding_model = $4 WHERE \
         project_id = (SELECT id FROM projects WHERE key = $1) AND seq = $2 AND ended_seq IS NULL",
    )
    .bind(position.project.as_str())
    .bind(bound(position.number))
    .bind(vector)
    .bind(model)
    .execute(pool)
    .await?;

    Ok(done.rows_affected() == 1)
}

/// Returns the live decisions of the project whose row is `project` that
/// `query` compares a question with: every rule and the newest others up to
/// its limit, the latest first, each with the vector its model made.
pub(super) async fn earlier(
    connection: &mut PgConnection,
    project: i64,
    query: EarlierQuery<'_>,
) -> Result<Vec<Compared>, SyncError> {
    let rows = sqlx::query(decisions!(
        ", CASE WHEN embedding_model = $2 THEN embedding::real[] END AS vector",
        "WHERE project_id = $1 AND ended_seq IS NULL AND (basis = 'rule' OR seq IN (SELECT seq \
         FROM decisions WHERE project_id = $1 AND ended_seq IS NULL AND task_number <> $3 AND \
         (basis = 'person' OR (basis = 'agent' AND at_ms >= $4)) ORDER BY seq DESC LIMIT $5)) \
         ORDER BY seq DESC"
    ))
    .bind(project)
    .bind(query.model)
    .bind(bound(query.task))
    .bind(bound(query.agents_since_ms))
    .bind(record::limit(query.limit))
    .fetch_all(connection)
    .await?;

    rows.iter()
        .map(|row| {
            Ok(Compared {
                decision: decision_of(row)?,
                vector: column(row, "vector")?,
            })
        })
        .collect()
}

/// Inserts the pending digest `digest` of the project whose row is `project`
/// unless it has one through the same decision or a later one, and returns
/// whether it did. The caller holds the project's lock.
pub(super) async fn insert_digest(
    connection: &mut PgConnection,
    project: i64,
    digest: &Notice<DigestKey>,
) -> Result<bool, SyncError> {
    let done = sqlx::query(
        "INSERT INTO decision_digests (project_id, through_seq, status, attempts, due_at_ms, \
         created_at_ms, updated_at_ms) SELECT $1, $2, 'pending', 0, $3, $4, $4 WHERE NOT EXISTS \
         (SELECT 1 FROM decision_digests WHERE project_id = $1 AND through_seq >= $2)",
    )
    .bind(project)
    .bind(bound(digest.key.through_seq))
    .bind(bound(digest.due_at_ms))
    .bind(bound(digest.created_at_ms))
    .execute(connection)
    .await?;

    Ok(done.rows_affected() == 1)
}

/// Returns every digest of the project whose row is `project`, by the last
/// decision each covers.
pub(super) async fn digests(
    connection: &mut PgConnection,
    project: i64,
) -> Result<Vec<Notice<DigestKey>>, SyncError> {
    let rows = sqlx::query(concat!(
        "SELECT ",
        digest_columns!(),
        " FROM decision_digests n WHERE n.project_id = $1 ORDER BY n.through_seq"
    ))
    .bind(project)
    .fetch_all(connection)
    .await?;

    rows.iter().map(digest_of).collect()
}

/// Returns the digest `key` of the project whose row is `project`, if it has
/// it.
pub(super) async fn find_digest(
    connection: &mut PgConnection,
    project: i64,
    key: DigestKey,
) -> Result<Option<Notice<DigestKey>>, SyncError> {
    let row = sqlx::query(concat!(
        "SELECT ",
        digest_columns!(),
        " FROM decision_digests n WHERE n.project_id = $1 AND n.through_seq = $2"
    ))
    .bind(project)
    .bind(bound(key.through_seq))
    .fetch_optional(connection)
    .await?;

    row.as_ref().map(digest_of).transpose()
}

/// Stores what `digest` changed: its status, outcome, attempts, due time, and
/// update time.
pub(super) async fn store_digest(
    connection: &mut PgConnection,
    project: i64,
    digest: &Notice<DigestKey>,
) -> Result<(), SyncError> {
    sqlx::query(
        "UPDATE decision_digests SET status = $3, outcome = $4, attempts = $5, due_at_ms = $6, \
         updated_at_ms = $7 WHERE project_id = $1 AND through_seq = $2",
    )
    .bind(project)
    .bind(bound(digest.key.through_seq))
    .bind(digest.status.as_str())
    .bind(digest.outcome.map(notice::outcome_name))
    .bind(bound(digest.attempts))
    .bind(bound(digest.due_at_ms))
    .bind(bound(digest.updated_at_ms))
    .execute(connection)
    .await?;

    Ok(())
}

/// Returns the digest a row of [`digest_columns`] holds. A status or an
/// outcome no rule spells is undecodable.
pub(super) fn digest_of(row: &PgRow) -> Result<Notice<DigestKey>, SyncError> {
    let through_seq: i64 = column(row, "through_seq")?;

    notice_state(
        row,
        DigestKey {
            through_seq: through_seq.cast_unsigned(),
        },
    )
}

/// Returns the basis stored as `name`. A name no rule spells is undecodable.
pub(super) fn basis_of(name: &str) -> Result<DecisionBasis, SyncError> {
    DecisionBasis::parse(name).ok_or_else(undecodable)
}

/// Returns the decision a row of a [`decisions`] statement holds.
fn decision_of(row: &PgRow) -> Result<DecisionRecord, SyncError> {
    let at_ms: i64 = column(row, "at_ms")?;
    let basis: String = column(row, "basis")?;
    let by_github_id: Option<i64> = column(row, "by_github_id")?;
    let ended_seq: Option<i64> = column(row, "ended_seq")?;
    let seq: i64 = column(row, "seq")?;
    let source_seq: Option<i64> = column(row, "source_seq")?;
    let task: Option<i64> = column(row, "task_number")?;
    let topic: Option<String> = column(row, "topic")?;

    Ok(DecisionRecord {
        at_ms: at_ms.cast_unsigned(),
        basis: basis_of(&basis)?,
        by_github_id: by_github_id.map(i64::cast_unsigned),
        by_login: column(row, "by_login")?,
        choice: column(row, "choice")?,
        ended_seq: ended_seq.map(i64::cast_unsigned),
        options: column(row, "options")?,
        question: column(row, "question")?,
        reason: column(row, "reason")?,
        seq: seq.cast_unsigned(),
        session: column(row, "session")?,
        source_seq: source_seq.map(i64::cast_unsigned),
        task: task.map(i64::cast_unsigned),
        topic: topic.as_deref().map(topic_of).transpose()?,
        undo: column(row, "undo")?,
    })
}
