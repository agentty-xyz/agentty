//! How the Postgres store reads and writes the domain's values: the
//! statements that read projects, milestones, task entries, and events, and
//! the decoding of their rows. A project's milestones, tasks, claims, and
//! events name it by the `id` of its row, and tasks and events name a
//! milestone by the `id` of its row, which only the store sees; callers name
//! a project by its owner and key with the account that asks, which
//! [`member_project!`] requires to be its member, and a milestone by its
//! number.
//!
//! The port passes numbers and times as `u64`, and the schema keeps them as
//! `BIGINT`s that are never negative. A stored value is written with
//! [`i64::cast_signed`], so one beyond `i64::MAX` would turn negative and be
//! refused by the schema's checks instead of changing silently; a bound that
//! only selects rows, such as a task number or a limit, saturates with
//! [`bound`] instead.

use std::collections::{BTreeMap, HashMap};

use ag_sync_types::calibration::{Closed, FORECAST_EVENT_KINDS};
use ag_sync_types::health::BoardHealth;
use ag_sync_types::human_input::{Kind, Level, Topic, When};
use ag_sync_types::idea::{Idea, IdeaState};
use ag_sync_types::model::{
    Blocked, EventKind, HumanInput, HumanInputRecorded, MilestoneStatus, Spike, SpikeOutcome,
    StandingDecision, TaskKind, TaskLink, TaskState, Wait,
};
use ag_sync_types::proposal::Proposal;
use ag_sync_types::review::{
    Commit, Finding, Lens, Outcome, ReviewRecord, ReviewSchedule, ReviewTask, Schedule, Severity,
    sort as sort_schedules,
};
use ag_sync_types::roadmap::{ReadDependency, Unmet};
use ag_sync_types::timing::window_start_ms;
use sqlx::postgres::PgRow;
use sqlx::types::Json;
use sqlx::{Decode, PgConnection, Postgres, Row, Type};

use crate::domain::account::Account;
use crate::domain::activity::TaskTimes;
use crate::domain::empty_milestone::{EmptyMilestone, LatestClosed};
use crate::domain::event::Event;
use crate::domain::milestone::Milestone;
use crate::domain::notice::{self, ClosureKey, Notice, NoticeKey, NoticeStatus, StaleKey, WaitKey};
use crate::domain::project::{Holdings, Project, ProjectAccess, ProjectId, ProjectKey};
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::review::Reviewed;
use crate::domain::task::{Hold, Staleness, Task, TaskEntry, TaskStatus};
use crate::domain::wait::{AccountWaits, PersonWait};
use crate::domain::{closing_check, dependency, idea};
use crate::notice::NoticeOutcome;
use crate::store::postgres::failure::undecodable;
use crate::store::{Counts, DoneLife, FinishedSpike, MilestoneEntry, TIMING_EVENT_KINDS};

/// The column of a `tasks t` row that reads when the task was first
/// claimed: the earliest `task_claimed` event that names it, so nothing but
/// the log stores it.
macro_rules! first_claimed {
    () => {
        "(SELECT min(e.at_ms) FROM events e WHERE e.project_id = t.project_id AND e.task_number = \
         t.number AND e.kind = 'task_claimed') AS first_claimed_at_ms"
    };
}

pub(crate) use first_claimed;

/// Returns the columns of a task's forecast and recorded input, without a
/// trailing comma.
macro_rules! human_input {
    () => {
        "t.human_input_level, t.human_input_kind, t.human_input_when, t.human_input_what, \
         t.human_input_topic, t.human_input_set_at_ms, t.human_input_text, t.human_input_by, \
         t.human_input_at_ms, t.human_input_decision, t.decided_seq"
    };
}

pub(crate) use human_input;

/// Returns the columns of a spike's experiment and outcome and of a review's
/// lens, point, and time box, without a trailing comma.
macro_rules! spike {
    () => {
        "t.spike_hypothesis, t.spike_signal, t.spike_time_box_hours, t.spike_out_of_scope, \
         t.spike_outcome, t.review_lens, t.review_since_seq, t.review_since_ms, \
         t.review_time_box_hours"
    };
}

pub(crate) use spike;

/// The columns of `tasks t` that hold a task's block and what it waits on.
macro_rules! blocked {
    () => {
        "t.blocked_reason, t.blocked_at_ms, t.blocked_waits_on, t.blocked_waits_on_github_id, \
         t.blocked_waits_on_github_login, t.blocked_check_at_ms"
    };
}

pub(crate) use blocked;

/// The columns of `claims c` that [`hold_of`] reads.
macro_rules! holder {
    () => {
        "c.github_id AS holder_github_id, c.github_login AS holder_github_login, c.session AS \
         holder_session, c.claimed_at_ms AS holder_claimed_at_ms, c.last_activity_at_ms AS \
         holder_last_activity_at_ms, c.worker AS holder_worker, c.held_until_ms AS \
         holder_held_until_ms"
    };
}

pub(crate) use holder;

/// Returns a statement that reads task entries, each task with its live
/// claim, followed by `$rest`: its filter and order.
macro_rules! entries {
    ($rest:literal) => {
        concat!(
            "SELECT t.project_id, t.number, (SELECT m.number FROM milestones m WHERE m.id = \
             t.milestone_id) AS milestone_number, t.title, t.brief, t.acceptance_criteria, \
             t.criteria_confirmed, t.status, t.summary, t.result_url, t.created_by, \
             t.created_by_github_id, t.created_at_ms, t.updated_at_ms, t.closed_at_ms, \
             t.follows_up, t.kind, t.found_in_target, t.found_in_label, t.repository, ",
            $crate::store::postgres::record::blocked!(),
            ", ",
            $crate::store::postgres::record::spike!(),
            ", ",
            $crate::store::postgres::record::human_input!(),
            ", ",
            $crate::store::postgres::record::first_claimed!(),
            ", ",
            $crate::store::postgres::record::holder!(),
            " FROM tasks t LEFT JOIN claims c ON c.project_id = t.project_id AND c.task_number = \
             t.number AND c.ended_at_ms IS NULL ",
            $rest
        )
    };
}

pub(crate) use entries;

/// Returns a statement that reads tasks with their live claims but without
/// their briefs, criteria, summaries, and results, followed by `$rest`: its
/// tables, filter, and order.
macro_rules! lines {
    ($rest:literal) => {
        concat!(
            "SELECT t.number, (SELECT m.number FROM milestones m WHERE m.id = t.milestone_id) AS \
             milestone_number, t.title, '' AS brief, '{}'::text[] AS acceptance_criteria, \
             t.criteria_confirmed, t.status, NULL::text AS summary, NULL::text AS result_url, \
             t.created_by, t.created_by_github_id, t.created_at_ms, t.updated_at_ms, \
             t.closed_at_ms, t.follows_up, t.kind, t.found_in_target, t.found_in_label, \
             t.repository, ",
            blocked!(),
            ", ",
            spike!(),
            ", ",
            human_input!(),
            ", ",
            first_claimed!(),
            ", ",
            holder!(),
            $rest
        )
    };
}

/// Returns a statement that reads events, followed by `$rest`: its filter
/// and order.
macro_rules! events {
    ($rest:literal) => {
        concat!(
            "SELECT seq, task_number, (SELECT m.number FROM milestones m WHERE m.id = \
             events.milestone_id) AS milestone_number, kind, actor, session, body, at_ms FROM \
             events ",
            $rest
        )
    };
}

pub(crate) use events;

/// Returns a statement that reads milestones, each with the numbers of the
/// milestones it depends on, ascending, followed by `$rest`: its filter and
/// order.
macro_rules! milestones {
    ($rest:literal) => {
        concat!(
            "SELECT project_id, id, number, position, title, goal, acceptance_criteria, \
             criteria_confirmed, status, created_by, created_at_ms, updated_at_ms, closed_at_ms, \
             ARRAY(SELECT d.number FROM milestone_dependencies md JOIN milestones d ON d.id = \
             md.depends_on_id WHERE md.milestone_id = milestones.id ORDER BY d.number) AS \
             depends_on, (SELECT min(e.at_ms) FROM tasks t JOIN events e ON e.project_id = \
             t.project_id AND e.task_number = t.number AND e.kind = 'task_claimed' WHERE \
             t.milestone_id = milestones.id) AS first_claimed_at_ms FROM milestones ",
            $rest
        )
    };
}

/// Returns `value` as a bound that selects rows, saturating at `i64::MAX`,
/// which no stored number reaches.
pub(crate) fn bound(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// Returns `limit` as a `LIMIT`, saturating at `i64::MAX`.
pub(crate) fn limit(limit: usize) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX)
}

/// The columns of `standing_decisions` that [`decision_of`] reads.
macro_rules! decision_columns {
    () => {
        "topic, text, set_by, set_at_ms"
    };
}

pub(crate) use decision_columns;

/// The statement that selects the records of `review_records`, `$filter` being
/// the clause that picks them.
macro_rules! review_records {
    ($filter:literal) => {
        concat!(
            "SELECT id, lens, task_number, at_ms, clean, commits, still_open, board FROM \
             review_records ",
            $filter
        )
    };
}

/// The columns of `review_schedules rs` joined to `milestones m` that
/// [`review_schedule_of`] reads, up to the filter.
macro_rules! review_schedules {
    ($filter:literal) => {
        concat!(
            "SELECT rs.lens, rs.enabled, rs.every_days, rs.on_dependency_change, \
             rs.time_box_hours, rs.scope, m.number AS milestone, rs.next_due_at_ms, \
             rs.updated_by, rs.updated_at_ms FROM review_schedules rs JOIN milestones m ON \
             m.project_id = rs.project_id AND m.id = rs.milestone_id ",
            $filter
        )
    };
}

/// Returns every review schedule of the project whose row is `project`,
/// ordered by lens.
pub(crate) async fn review_schedules(
    connection: &mut PgConnection,
    project: i64,
) -> Result<Vec<ReviewSchedule>, SyncError> {
    let rows = sqlx::query(review_schedules!("WHERE rs.project_id = $1"))
        .bind(project)
        .fetch_all(connection)
        .await?;
    let mut schedules = rows
        .iter()
        .map(review_schedule_of)
        .collect::<Result<Vec<_>, _>>()?;
    sort_schedules(&mut schedules);

    Ok(schedules)
}

/// Returns the review schedule of `lens` of the project whose row is
/// `project`, if it keeps one.
pub(crate) async fn review_schedule(
    connection: &mut PgConnection,
    project: i64,
    lens: Lens,
) -> Result<Option<ReviewSchedule>, SyncError> {
    let row = sqlx::query(review_schedules!(
        "WHERE rs.project_id = $1 AND rs.lens = $2"
    ))
    .bind(project)
    .bind(lens.as_str())
    .fetch_optional(connection)
    .await?;

    row.as_ref().map(review_schedule_of).transpose()
}

/// Returns the latest `limit` records of the project's `lens` whose row is
/// `project`, newest first, each with its findings.
pub(crate) async fn review_records(
    connection: &mut PgConnection,
    project: i64,
    lens: Lens,
    limit: i64,
) -> Result<Vec<ReviewRecord>, SyncError> {
    let rows = sqlx::query(review_records!(
        "WHERE project_id = $1 AND lens = $2 ORDER BY id DESC LIMIT $3"
    ))
    .bind(project)
    .bind(lens.as_str())
    .bind(limit)
    .fetch_all(&mut *connection)
    .await?;

    records_with_findings(connection, project, &rows).await
}

/// Returns the latest record of each lens of the project whose row is
/// `project` that has one, in the order of the lenses, each with its
/// findings.
pub(crate) async fn latest_review_records(
    connection: &mut PgConnection,
    project: i64,
) -> Result<Vec<ReviewRecord>, SyncError> {
    let rows = sqlx::query(review_records!(
        "WHERE project_id = $1 AND id IN (SELECT max(id) FROM review_records WHERE project_id = \
         $1 GROUP BY lens)"
    ))
    .bind(project)
    .fetch_all(&mut *connection)
    .await?;
    let mut records = records_with_findings(connection, project, &rows).await?;
    records.sort_by_key(|record| Lens::ALL.iter().position(|lens| *lens == record.lens));

    Ok(records)
}

/// Returns the tasks that the findings of the project's records name and that
/// are still open, each with the lens of the record: ascending by task.
pub(crate) async fn open_review_tasks(
    connection: &mut PgConnection,
    project: i64,
) -> Result<Vec<(Lens, u64)>, SyncError> {
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT DISTINCT r.lens, f.task_number FROM review_findings f JOIN review_records r ON \
         r.project_id = f.project_id AND r.id = f.record_id JOIN tasks t ON t.project_id = \
         f.project_id AND t.number = f.task_number WHERE f.project_id = $1 AND t.status = 'open' \
         ORDER BY f.task_number",
    )
    .bind(project)
    .fetch_all(connection)
    .await?;

    rows.into_iter()
        .map(|(lens, task)| {
            Ok((
                Lens::parse(&lens).ok_or_else(undecodable)?,
                task.cast_unsigned(),
            ))
        })
        .collect()
}

/// Returns the records that `rows` of [`review_records!`] hold, in their
/// order, with the findings that `review_findings` keeps for them.
async fn records_with_findings(
    connection: &mut PgConnection,
    project: i64,
    rows: &[PgRow],
) -> Result<Vec<ReviewRecord>, SyncError> {
    let mut ids: Vec<i64> = Vec::with_capacity(rows.len());
    for row in rows {
        ids.push(column(row, "id")?);
    }
    let found = sqlx::query(
        "SELECT record_id, severity, title, outcome, task_number FROM review_findings WHERE \
         project_id = $1 AND record_id = ANY($2) ORDER BY record_id, position",
    )
    .bind(project)
    .bind(&ids)
    .fetch_all(connection)
    .await?;
    let mut findings: HashMap<i64, Vec<Finding>> = HashMap::new();
    for row in &found {
        let record: i64 = column(row, "record_id")?;
        findings.entry(record).or_default().push(finding_of(row)?);
    }

    rows.iter()
        .zip(ids)
        .map(|(row, id)| review_record_of(row, findings.remove(&id).unwrap_or_default()))
        .collect()
}

/// Returns the finding a row of `review_findings` holds.
fn finding_of(row: &PgRow) -> Result<Finding, SyncError> {
    let severity: String = column(row, "severity")?;
    let outcome: String = column(row, "outcome")?;
    let task: i64 = column(row, "task_number")?;
    let task = task.cast_unsigned();

    Ok(Finding {
        outcome: finding_outcome_from(&outcome, task)?,
        severity: severity_of(&severity)?,
        title: column(row, "title")?,
    })
}

/// Returns the outcome named `name` of a finding about `task`, as
/// `review_findings` keeps it. A name no outcome spells is undecodable.
pub(crate) fn finding_outcome_from(name: &str, task: u64) -> Result<Outcome, SyncError> {
    match name {
        "filed" => Ok(Outcome::Filed(task)),
        "still_open" => Ok(Outcome::StillOpen(task)),
        "proposed" => Ok(Outcome::Proposed(task)),
        _ => Err(undecodable()),
    }
}

/// Returns the record a row of `review_records` holds, which
/// [`review_records!`] selects, with its `findings`.
fn review_record_of(row: &PgRow, findings: Vec<Finding>) -> Result<ReviewRecord, SyncError> {
    let lens: String = column(row, "lens")?;
    let at_ms: i64 = column(row, "at_ms")?;
    let task: Option<i64> = column(row, "task_number")?;
    let commits: Json<Vec<Commit>> = column(row, "commits")?;
    let still_open: Json<Vec<u64>> = column(row, "still_open")?;
    let board: Option<Json<BoardHealth>> = column(row, "board")?;

    Ok(ReviewRecord {
        at_ms: at_ms.cast_unsigned(),
        board: board.map(|Json(board)| board),
        clean: column(row, "clean")?,
        commits: commits.0,
        findings,
        lens: Lens::parse(&lens).ok_or_else(undecodable)?,
        still_open: still_open.0,
        task: task.map(i64::cast_unsigned),
    })
}

/// Returns the last finished review of `lens` of the project whose row is
/// `project`: its task, and the time and `seq` of the event that finished
/// it.
pub(crate) async fn last_review(
    connection: &mut PgConnection,
    project: i64,
    lens: Lens,
) -> Result<Option<Reviewed>, SyncError> {
    let row: Option<(i64, i64, i64)> = sqlx::query_as(
        "SELECT e.task_number, e.seq, e.at_ms FROM events e JOIN tasks t ON t.project_id = \
         e.project_id AND t.number = e.task_number WHERE e.project_id = $1 AND e.kind = \
         'task_finished' AND t.kind = 'review' AND t.review_lens = $2 AND t.status = 'done' ORDER \
         BY e.seq DESC LIMIT 1",
    )
    .bind(project)
    .bind(lens.as_str())
    .fetch_optional(connection)
    .await?;

    Ok(row.map(|(task, seq, at_ms)| Reviewed {
        at_ms: at_ms.cast_unsigned(),
        seq: seq.cast_unsigned(),
        task: task.cast_unsigned(),
    }))
}

/// The columns of `ideas i` joined to `projects p` that [`idea_of`] reads.
macro_rules! idea_columns {
    () => {
        "p.key, i.id, i.submitter, i.text, i.state, i.failure, i.proposal, i.submitted_at_ms"
    };
}

pub(crate) use idea_columns;

/// The columns of `projects p` that [`stored_of`] and [`project_of`] read.
macro_rules! project_columns {
    () => {
        "p.id, p.key, p.name, p.repositories, p.created_at_ms, p.owner_github_id, \
         p.created_by_github_id, p.agents_decide, p.next_event_seq"
    };
}

/// Returns a statement that reads `$columns` of the project `projects p`
/// whose owner is `$1` and key `$2` when the account `$3` is one of its
/// members, its row of `project_members m` joined, followed by `$rest`.
/// It is the one check of membership: every read's lookup and
/// [`crate::store::postgres::ledger::Ledger::lock`] use it, so no query
/// reaches a project the asking account is not a member of, except through
/// that account's own pending invitation, as `store/postgres/invitation.rs`
/// describes for reading, accepting, and declining one.
macro_rules! member_project {
    ($columns:expr, $rest:literal) => {
        concat!(
            "SELECT ",
            $columns,
            " FROM projects p JOIN project_members m ON m.project_id = p.id AND m.github_id = $3 \
             WHERE p.owner_github_id = $1 AND p.key = $2",
            $rest
        )
    };
}

pub(crate) use member_project;

/// Returns a statement that reads `$columns` of every project `projects p`
/// that the account `$1` is a member of, whoever owns it, its row of
/// `project_members m` joined, followed by `$rest`.
macro_rules! projects_joined {
    ($columns:expr, $rest:literal) => {
        concat!(
            "SELECT ",
            $columns,
            " FROM projects p JOIN project_members m ON m.project_id = p.id AND m.github_id = $1",
            $rest
        )
    };
}

pub(crate) use projects_joined;

/// Binds the owner, key, and asking account of `access` as `$1`, `$2`,
/// and `$3` of a [`member_project!`] statement.
pub(crate) fn bind_access<'query>(
    query: sqlx::query::Query<'query, Postgres, sqlx::postgres::PgArguments>,
    access: &'query ProjectAccess,
) -> sqlx::query::Query<'query, Postgres, sqlx::postgres::PgArguments> {
    query
        .bind(bound(access.project.owner))
        .bind(access.project.key.as_str())
        .bind(bound(access.member))
}

/// A project with what only the store keeps of it.
pub(crate) struct Stored {
    /// The `id` of its row, by which its tasks, claims, and events name it.
    pub(crate) id: i64,
    /// The `seq` of its latest event, or 0 before the first.
    pub(crate) latest_seq: u64,
    pub(crate) project: Project,
}

/// Returns the project `access` names, if there is one that its account is
/// a member of.
pub(crate) async fn project(
    connection: &mut PgConnection,
    access: &ProjectAccess,
) -> Result<Option<Stored>, SyncError> {
    let row = bind_access(sqlx::query(member_project!(project_columns!(), "")), access)
        .fetch_optional(connection)
        .await?;

    row.as_ref().map(stored_of).transpose()
}

/// Returns the project `access` names, when its account is a member of it.
///
/// # Errors
///
/// Refuses with `ProjectNotFound`.
pub(crate) async fn existing_project(
    connection: &mut PgConnection,
    project: &ProjectAccess,
) -> Result<Stored, SyncError> {
    self::project(connection, project)
        .await?
        .ok_or(SyncError::Refused(Refusal::ProjectNotFound))
}

/// Returns the open milestones of every project the account `member` is a
/// member of, by the `id` of its project's row, in one statement.
pub(crate) async fn joined_open_milestones(
    connection: &mut PgConnection,
    member: u64,
) -> Result<HashMap<i64, Vec<Milestone>>, SyncError> {
    let rows = sqlx::query(milestones!(
        "WHERE status = 'open' AND project_id IN (SELECT project_id FROM project_members WHERE \
         github_id = $1)"
    ))
    .bind(bound(member))
    .fetch_all(connection)
    .await?;
    let mut open: HashMap<i64, Vec<Milestone>> = HashMap::new();
    for row in &rows {
        let project: i64 = column(row, "project_id")?;
        open.entry(project).or_default().push(milestone_of(row)?);
    }

    Ok(open)
}

/// Returns the one project with `key`, which `projects_key` keeps to one,
/// when the account `member` is one of its members.
pub(crate) async fn project_by_key(
    connection: &mut PgConnection,
    member: u64,
    key: &ProjectKey,
) -> Result<Option<Project>, SyncError> {
    let row = sqlx::query(concat!(
        "SELECT ",
        project_columns!(),
        " FROM projects p JOIN project_members m ON m.project_id = p.id AND m.github_id = $1 \
         WHERE p.key = $2"
    ))
    .bind(bound(member))
    .bind(key.as_str())
    .fetch_optional(connection)
    .await?;

    row.as_ref().map(project_of).transpose()
}

/// Stores the new, empty `project` with its owner as its `owner` member,
/// added by itself when the project was created, in one statement, and
/// returns whether it did: not when a project of any account has its key.
/// Of two creations of one key, the later waits on `projects_key` for the
/// earlier and stores nothing when that one commits.
pub(crate) async fn insert_project(
    connection: &mut PgConnection,
    project: &Project,
) -> Result<bool, SyncError> {
    let inserted = sqlx::query(
        "WITH project AS (INSERT INTO projects (owner_github_id, key, name, repositories, \
         created_at_ms, created_by_github_id, agents_decide) VALUES ($1, $2, $3, $4, $5, $6, $7) \
         ON CONFLICT (key) DO NOTHING RETURNING id, owner_github_id, created_at_ms) INSERT INTO \
         project_members (project_id, github_id, role, added_by, added_at_ms) SELECT id, \
         owner_github_id, 'owner', owner_github_id, created_at_ms FROM project",
    )
    .bind(project.id.owner.cast_signed())
    .bind(project.id.key.as_str())
    .bind(&project.name)
    .bind(&project.repositories)
    .bind(project.created_at_ms.cast_signed())
    .bind(project.created_by.cast_signed())
    .bind(project.agents_decide)
    .execute(connection)
    .await?;

    Ok(inserted.rows_affected() == 1)
}

/// Returns what the account `github_id` has when an agent creates a project
/// for it at `at_ms`. The caller holds the account's lock, so no other
/// creation by an agent for the account changes it before this one ends.
pub(crate) async fn holdings(
    connection: &mut PgConnection,
    github_id: u64,
    at_ms: u64,
) -> Result<Holdings, SyncError> {
    let (from_ms, to_ms) = idea::day_of(at_ms);
    let row = sqlx::query(
        "SELECT (SELECT count(*) FROM projects WHERE owner_github_id = $1) AS owned, (SELECT \
         count(*) FROM projects WHERE created_by_github_id = $1 AND created_at_ms >= $2 AND \
         created_at_ms < $3) AS created_that_day",
    )
    .bind(bound(github_id))
    .bind(bound(from_ms))
    .bind(bound(to_ms))
    .fetch_one(connection)
    .await?;
    let created_that_day: i64 = column(&row, "created_that_day")?;
    let owned: i64 = column(&row, "owned")?;

    Ok(Holdings {
        created_that_day: usize::try_from(created_that_day).unwrap_or(usize::MAX),
        owned: usize::try_from(owned).unwrap_or(usize::MAX),
    })
}

/// Returns task `number` of the project whose row is `project` with its
/// live claim, if there is such a task.
pub(crate) async fn entry(
    connection: &mut PgConnection,
    project: i64,
    number: u64,
) -> Result<Option<TaskEntry>, SyncError> {
    let row = sqlx::query(entries!("WHERE t.project_id = $1 AND t.number = $2"))
        .bind(project)
        .bind(bound(number))
        .fetch_optional(connection)
        .await?;

    row.as_ref().map(entry_of).transpose()
}

/// Returns the tasks of the project whose row is `project` that follow up
/// task `number`, with their live claims: the open ones first, each by
/// number, at most `limit`, and how many it left out.
pub(crate) async fn follow_ups(
    connection: &mut PgConnection,
    project: i64,
    number: u64,
    limit: usize,
) -> Result<(Vec<TaskEntry>, u64), SyncError> {
    let rows = sqlx::query(entries!(
        "WHERE t.project_id = $1 AND t.follows_up = $2 ORDER BY t.status <> 'open', t.number \
         LIMIT $3"
    ))
    .bind(project)
    .bind(bound(number))
    .bind(self::limit(limit))
    .fetch_all(&mut *connection)
    .await?;
    let total: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tasks WHERE project_id = $1 AND follows_up = $2")
            .bind(project)
            .bind(bound(number))
            .fetch_one(connection)
            .await?;
    let entries = rows.iter().map(entry_of).collect::<Result<Vec<_>, _>>()?;
    let answered = u64::try_from(entries.len()).unwrap_or(u64::MAX);

    Ok((entries, total.cast_unsigned().saturating_sub(answered)))
}

/// Returns the `limit` most recently finished spikes of the project whose
/// row is `project` whose milestone is open, the latest first, each with
/// how many tasks follow it up: two statements, the second only for those
/// spikes.
pub(crate) async fn recent_spike_outcomes(
    connection: &mut PgConnection,
    project: i64,
    limit: usize,
) -> Result<Vec<FinishedSpike>, SyncError> {
    let rows = sqlx::query(entries!(
        "WHERE t.project_id = $1 AND t.spike_outcome IS NOT NULL AND EXISTS (SELECT 1 FROM \
         milestones m WHERE m.id = t.milestone_id AND m.status = 'open') ORDER BY t.closed_at_ms \
         DESC, t.number DESC LIMIT $2"
    ))
    .bind(project)
    .bind(self::limit(limit))
    .fetch_all(&mut *connection)
    .await?;
    let entries = rows.iter().map(entry_of).collect::<Result<Vec<_>, _>>()?;
    let numbers: Vec<i64> = entries
        .iter()
        .map(|entry| bound(entry.task.number))
        .collect();
    let counts: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT follows_up, count(*) FROM tasks WHERE project_id = $1 AND follows_up = ANY($2) \
         GROUP BY follows_up",
    )
    .bind(project)
    .bind(numbers)
    .fetch_all(connection)
    .await?;
    let counts: BTreeMap<u64, u64> = counts
        .into_iter()
        .map(|(number, count)| (number.cast_unsigned(), count.cast_unsigned()))
        .collect();

    Ok(entries
        .into_iter()
        .map(|entry| FinishedSpike {
            follow_ups: counts.get(&entry.task.number).copied().unwrap_or_default(),
            entry,
        })
        .collect())
}

/// Returns the tasks of the project whose row is `project` that task
/// `number` depends on, with their live claims, by number.
pub(crate) async fn dependency_entries(
    connection: &mut PgConnection,
    project: i64,
    number: u64,
) -> Result<Vec<TaskEntry>, SyncError> {
    let rows = sqlx::query(entries!(
        "WHERE t.project_id = $1 AND t.number IN (SELECT d.depends_on FROM task_dependencies d \
         WHERE d.project_id = $1 AND d.task_number = $2) ORDER BY t.number"
    ))
    .bind(project)
    .bind(bound(number))
    .fetch_all(connection)
    .await?;

    rows.iter().map(entry_of).collect()
}

/// Returns the tasks of the project whose row is `project` that depend on
/// task `number`, with their live claims: by number, at most `limit`, and
/// how many it left out.
pub(crate) async fn dependents(
    connection: &mut PgConnection,
    project: i64,
    number: u64,
    limit: usize,
) -> Result<(Vec<TaskEntry>, u64), SyncError> {
    let rows = sqlx::query(entries!(
        "WHERE t.project_id = $1 AND t.number IN (SELECT d.task_number FROM task_dependencies d \
         WHERE d.project_id = $1 AND d.depends_on = $2) ORDER BY t.number LIMIT $3"
    ))
    .bind(project)
    .bind(bound(number))
    .bind(self::limit(limit))
    .fetch_all(&mut *connection)
    .await?;
    let total: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM task_dependencies WHERE project_id = $1 AND depends_on = $2",
    )
    .bind(project)
    .bind(bound(number))
    .fetch_one(connection)
    .await?;
    let entries = rows.iter().map(entry_of).collect::<Result<Vec<_>, _>>()?;
    let answered = u64::try_from(entries.len()).unwrap_or(u64::MAX);

    Ok((entries, total.cast_unsigned().saturating_sub(answered)))
}

/// Returns the open tasks of the project whose row is `project` with their
/// live claims, by number.
pub(crate) async fn open_entries(
    connection: &mut PgConnection,
    project: i64,
) -> Result<Vec<TaskEntry>, SyncError> {
    let rows = sqlx::query(entries!(
        "WHERE t.project_id = $1 AND t.status = 'open' ORDER BY t.number"
    ))
    .bind(project)
    .fetch_all(connection)
    .await?;

    rows.iter().map(entry_of).collect()
}

/// Returns the waits of the project whose row is `project` that concern the
/// account `github_id` with the login `login`, as [`AccountWaits::of`] picks
/// and orders them, at most `limit` of each kind.
pub(crate) async fn account_waits(
    connection: &mut PgConnection,
    project: i64,
    (github_id, login): (u64, &str),
    limit: usize,
) -> Result<AccountWaits, SyncError> {
    let rows = sqlx::query(concat!(
        "SELECT t.* FROM (SELECT t.number, ",
        blocked!(),
        ", w.blocked_by, w.on_account, count(*) OVER (PARTITION BY w.on_account) AS total, \
         row_number() OVER (PARTITION BY w.on_account ORDER BY t.blocked_check_at_ms, t.number) \
         AS place FROM tasks t CROSS JOIN LATERAL (SELECT t.blocked_waits_on_github_id = $2 AS \
         on_account, COALESCE((SELECT e.actor FROM events e WHERE e.project_id = t.project_id AND \
         e.task_number = t.number AND e.kind = 'task_blocked' ORDER BY e.seq DESC LIMIT 1), \
         t.created_by) AS blocked_by) w WHERE t.project_id = $1 AND t.status = 'open' AND \
         t.blocked_waits_on = 'person' AND (w.on_account OR lower(w.blocked_by COLLATE \"C\") = \
         lower($3 COLLATE \"C\"))) t WHERE t.place <= $4 ORDER BY t.place"
    ))
    .bind(project)
    .bind(bound(github_id))
    .bind(login)
    .bind(self::limit(limit))
    .fetch_all(connection)
    .await?;
    let mut found = AccountWaits::default();
    for row in &rows {
        let number: i64 = column(row, "number")?;
        let total: i64 = column(row, "total")?;
        let side = if column(row, "on_account")? {
            &mut found.on_account
        } else {
            &mut found.on_others
        };
        side.more = usize::try_from(total)
            .unwrap_or(usize::MAX)
            .saturating_sub(limit);
        side.waits.push(PersonWait {
            blocked: blocked_of(row)?.ok_or_else(undecodable)?,
            blocked_by: column(row, "blocked_by")?,
            task: number.cast_unsigned(),
        });
    }

    Ok(found)
}

/// Returns every task of the project whose row is `project` that a session
/// holds, with its live claim, by number. A status shows none of a task's
/// brief, summary, and result, so they are not read: the brief is empty and
/// the others are `None`.
pub(crate) async fn held_entries(
    connection: &mut PgConnection,
    project: i64,
) -> Result<Vec<TaskEntry>, SyncError> {
    let rows = sqlx::query(lines!(
        " FROM claims c JOIN tasks t ON t.project_id = c.project_id AND t.number = c.task_number \
         WHERE c.project_id = $1 AND c.ended_at_ms IS NULL AND t.status = 'open' ORDER BY t.number"
    ))
    .bind(project)
    .fetch_all(connection)
    .await?;

    rows.iter().map(entry_of).collect()
}

/// Returns the tasks [`held_entries`] returns that the account `github_id`
/// holds.
pub(crate) async fn held_by(
    connection: &mut PgConnection,
    project: i64,
    github_id: u64,
) -> Result<Vec<TaskEntry>, SyncError> {
    let rows = sqlx::query(lines!(
        " FROM claims c JOIN tasks t ON t.project_id = c.project_id AND t.number = c.task_number \
         WHERE c.project_id = $1 AND c.github_id = $2 AND c.ended_at_ms IS NULL AND t.status = \
         'open' ORDER BY t.number"
    ))
    .bind(project)
    .bind(bound(github_id))
    .fetch_all(connection)
    .await?;

    rows.iter().map(entry_of).collect()
}

/// Returns how many open tasks the project whose row is `project` has.
pub(crate) async fn open_count(
    connection: &mut PgConnection,
    project: i64,
) -> Result<u64, SyncError> {
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tasks WHERE project_id = $1 AND status = 'open'")
            .bind(project)
            .fetch_one(connection)
            .await?;

    Ok(count.cast_unsigned())
}

/// Returns every open task of the project whose row is `project` with its
/// live claim, by number. A roadmap shows none of a task's brief, summary,
/// and result, so they are not read: the brief is empty and the others are
/// `None`.
pub(crate) async fn open_lines(
    connection: &mut PgConnection,
    project: i64,
) -> Result<Vec<TaskEntry>, SyncError> {
    let rows = sqlx::query(lines!(
        " FROM tasks t LEFT JOIN claims c ON c.project_id = t.project_id AND c.task_number = \
         t.number AND c.ended_at_ms IS NULL WHERE t.project_id = $1 AND t.status = 'open' ORDER \
         BY t.number"
    ))
    .bind(project)
    .fetch_all(connection)
    .await?;

    rows.iter().map(entry_of).collect()
}

/// Returns what the open ones of `entries`, tasks of the project whose row
/// is `project`, wait on: their dependencies on tasks that are not done.
pub(crate) async fn unmet(
    connection: &mut PgConnection,
    project: i64,
    entries: &[TaskEntry],
) -> Result<BTreeMap<u64, Unmet>, SyncError> {
    let numbers: Vec<i64> = entries
        .iter()
        .filter(|entry| entry.task.status == TaskStatus::Open)
        .map(|entry| bound(entry.task.number))
        .collect();
    let rows: Vec<(i64, i64, String)> = sqlx::query_as(
        "SELECT d.task_number, d.depends_on, target.status FROM task_dependencies d JOIN tasks \
         target ON target.project_id = d.project_id AND target.number = d.depends_on WHERE \
         d.project_id = $1 AND d.task_number = ANY($2) AND target.status <> 'done'",
    )
    .bind(project)
    .bind(numbers)
    .fetch_all(connection)
    .await?;
    let mut unmet = Vec::with_capacity(rows.len());
    for (task, depends_on, status) in rows {
        unmet.push((
            task.cast_unsigned(),
            depends_on.cast_unsigned(),
            status_of(&status)?,
        ));
    }

    Ok(dependency::unmet_by_task(unmet))
}

/// Returns the dependencies of the open tasks of the project whose row is
/// `project`, each with what the task it depends on is stored as, by task
/// and then the task depended on. The read starts from the open tasks, so
/// it grows with them and never with the project's history.
pub(crate) async fn open_dependencies(
    connection: &mut PgConnection,
    project: i64,
) -> Result<Vec<ReadDependency>, SyncError> {
    let rows: Vec<(i64, i64, String)> = sqlx::query_as(
        "SELECT d.task_number, d.depends_on, target.status FROM tasks t JOIN task_dependencies d \
         ON d.project_id = t.project_id AND d.task_number = t.number JOIN tasks target ON \
         target.project_id = d.project_id AND target.number = d.depends_on WHERE t.project_id = \
         $1 AND t.status = 'open' ORDER BY d.task_number, d.depends_on",
    )
    .bind(project)
    .fetch_all(connection)
    .await?;
    let mut dependencies = Vec::with_capacity(rows.len());
    for (task, depends_on, status) in rows {
        dependencies.push(ReadDependency {
            depends_on: depends_on.cast_unsigned(),
            status: dependency::rule_status(status_of(&status)?),
            task: task.cast_unsigned(),
        });
    }

    Ok(dependencies)
}

/// Returns how many of the tasks of the project whose row is `project` that
/// [`held_entries`] leaves out, the closed ones and those no session holds,
/// there are under each milestone, by number, in each state, so that the
/// two read every task once.
pub(crate) async fn unheld_counts(
    connection: &mut PgConnection,
    project: i64,
) -> Result<Vec<(u64, TaskState, u64)>, SyncError> {
    let rows: Vec<(i64, String, i64)> = sqlx::query_as(
        "SELECT m.number, t.status, count(*) FROM tasks t JOIN milestones m ON m.id = \
         t.milestone_id AND m.project_id = t.project_id WHERE t.project_id = $1 AND (t.status <> \
         'open' OR NOT EXISTS (SELECT 1 FROM claims c WHERE c.project_id = t.project_id AND \
         c.task_number = t.number AND c.ended_at_ms IS NULL)) GROUP BY m.number, t.status",
    )
    .bind(project)
    .fetch_all(connection)
    .await?;
    let mut counts = Vec::with_capacity(rows.len());
    for (milestone, status, count) in rows {
        let state = match status_of(&status)? {
            TaskStatus::Open => TaskState::Unclaimed,
            TaskStatus::Done => TaskState::Done,
            TaskStatus::Canceled => TaskState::Canceled,
        };
        counts.push((milestone.cast_unsigned(), state, count.cast_unsigned()));
    }

    Ok(counts)
}

/// Which tasks a read of closed tasks takes, by the milestone they are filed
/// under.
#[derive(Clone, Copy)]
pub(crate) enum Filing {
    /// Tasks under any milestone.
    Any,
    /// Tasks under the milestone whose row is this `id`.
    Milestone(i64),
}

/// Returns the `limit` most recently closed done tasks of the project whose
/// row is `project`, the most recently closed first, the higher number first
/// among those closed at once. A status shows none of their brief, summary,
/// and claim, so they are not read: the brief is empty and the others are
/// `None`.
pub(crate) async fn finished_entries(
    connection: &mut PgConnection,
    project: i64,
    limit: usize,
) -> Result<Vec<TaskEntry>, SyncError> {
    finished_in(connection, project, Filing::Any, limit).await
}

/// Returns the `limit` most recently closed done tasks of the project whose
/// row is `project` that `filing` takes, as [`finished_entries`] reads them.
/// The index of closed tasks gives their order, and a filing other than
/// [`Filing::Any`] makes it walk past the tasks it leaves out.
pub(crate) async fn finished_in(
    connection: &mut PgConnection,
    project: i64,
    filing: Filing,
    limit: usize,
) -> Result<Vec<TaskEntry>, SyncError> {
    let milestone = match filing {
        Filing::Any => None,
        Filing::Milestone(id) => Some(id),
    };
    let rows = sqlx::query(concat!(
        "SELECT t.number, (SELECT m.number FROM milestones m WHERE m.id = t.milestone_id) AS \
         milestone_number, t.title, '' AS brief, '{}'::text[] AS acceptance_criteria, \
         t.criteria_confirmed, t.status, NULL::text AS summary, t.result_url, t.created_by, \
         t.created_by_github_id, t.created_at_ms, t.updated_at_ms, t.closed_at_ms, t.follows_up, \
         t.kind, t.found_in_target, t.found_in_label, t.repository, ",
        blocked!(),
        ", ",
        spike!(),
        ", ",
        human_input!(),
        ", ",
        first_claimed!(),
        ", NULL::bigint AS holder_github_id FROM tasks t WHERE t.project_id = $1 AND t.status = \
         'done' AND ($3::bigint IS NULL OR t.milestone_id = $3) ORDER BY t.closed_at_ms DESC, \
         t.number DESC LIMIT $2",
    ))
    .bind(project)
    .bind(self::limit(limit))
    .bind(milestone)
    .fetch_all(connection)
    .await?;

    rows.iter().map(entry_of).collect()
}

/// Returns the numbers each of `tasks`, of the project whose row is
/// `project`, depends on, by task, each ascending; a task without a
/// dependency has no entry.
pub(crate) async fn declared_dependencies(
    connection: &mut PgConnection,
    project: i64,
    tasks: &[u64],
) -> Result<BTreeMap<u64, Vec<u64>>, SyncError> {
    let numbers: Vec<i64> = tasks.iter().copied().map(bound).collect();
    let rows: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT task_number, depends_on FROM task_dependencies WHERE project_id = $1 AND \
         task_number = ANY($2) ORDER BY task_number, depends_on",
    )
    .bind(project)
    .bind(numbers)
    .fetch_all(connection)
    .await?;
    let mut declared: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    for (task, depends_on) in rows {
        declared
            .entry(task.cast_unsigned())
            .or_default()
            .push(depends_on.cast_unsigned());
    }

    Ok(declared)
}

/// Returns the `limit` longest blocked open tasks of the project whose row
/// is `project`, with their live claims, the lower number first among those
/// blocked at once: those with a stored block, and the unclaimed ones that
/// a `required` forecast gates before start, since the time of their
/// forecast, as [`crate::domain::task::TaskEntry::blocked`] reads them.
pub(crate) async fn blocked_entries(
    connection: &mut PgConnection,
    project: i64,
    limit: usize,
) -> Result<Vec<TaskEntry>, SyncError> {
    let rows = sqlx::query(entries!(
        "WHERE t.project_id = $1 AND t.status = 'open' AND (t.blocked_at_ms IS NOT NULL OR \
         (c.task_number IS NULL AND t.human_input_level = 'required' AND t.human_input_when = \
         'before_start' AND t.human_input_text IS NULL)) ORDER BY COALESCE(t.blocked_at_ms, \
         t.human_input_set_at_ms), t.number LIMIT $2"
    ))
    .bind(project)
    .bind(self::limit(limit))
    .fetch_all(connection)
    .await?;

    rows.iter().map(entry_of).collect()
}

/// Returns when every task of the project whose row is `project` was
/// created and closed, and how: three columns of each task, which a
/// project's history follows from.
pub(crate) async fn task_times(
    connection: &mut PgConnection,
    project: i64,
) -> Result<Vec<TaskTimes>, SyncError> {
    let rows: Vec<(i64, Option<i64>, String)> = sqlx::query_as(
        "SELECT created_at_ms, closed_at_ms, status FROM tasks WHERE project_id = $1",
    )
    .bind(project)
    .fetch_all(connection)
    .await?;

    rows.into_iter()
        .map(|(created_at_ms, closed_at_ms, status)| {
            Ok(TaskTimes {
                closed_at_ms: closed_at_ms.map(i64::cast_unsigned),
                created_at_ms: created_at_ms.cast_unsigned(),
                status: status_of(&status)?,
            })
        })
        .collect()
}

/// Returns every task of the project whose row is `project` done within the
/// history's window at `now_ms`, with the events of [`TIMING_EVENT_KINDS`]
/// that name it, oldest first: two statements, the second only for those
/// tasks.
pub(crate) async fn done_lives(
    connection: &mut PgConnection,
    project: i64,
    now_ms: u64,
) -> Result<Vec<DoneLife>, SyncError> {
    let since_ms = bound(window_start_ms(now_ms));
    let tasks: Vec<(i64, i64, i64, i64)> = sqlx::query_as(
        "SELECT t.number, COALESCE((SELECT m.number FROM milestones m WHERE m.id = \
         t.milestone_id), 0), t.created_at_ms, t.closed_at_ms FROM tasks t WHERE t.project_id = \
         $1 AND t.status = 'done' AND t.closed_at_ms >= $2",
    )
    .bind(project)
    .bind(since_ms)
    .fetch_all(&mut *connection)
    .await?;
    let numbers: Vec<i64> = tasks.iter().map(|task| task.0).collect();
    let mut marks = event_marks(connection, project, numbers, &TIMING_EVENT_KINDS).await?;

    Ok(tasks
        .into_iter()
        .map(
            |(number, milestone, created_at_ms, closed_at_ms)| DoneLife {
                closed_at_ms: closed_at_ms.cast_unsigned(),
                created_at_ms: created_at_ms.cast_unsigned(),
                marks: marks.remove(&number).unwrap_or_default(),
                milestone: milestone.cast_unsigned(),
            },
        )
        .collect())
}

/// A closed task as its statement reads it: number, title, milestone,
/// creation and closing time, forecast level, and whether a person answered.
type ClosedRow = (i64, String, Option<i64>, i64, i64, Option<String>, bool);

/// Returns every task of the project whose row is `project` closed, done or
/// canceled, within the history's window at `now_ms`, with the events of
/// [`FORECAST_EVENT_KINDS`] that name it, oldest first: two statements, the
/// second only for those tasks.
pub(crate) async fn closed_lives(
    connection: &mut PgConnection,
    project: i64,
    now_ms: u64,
) -> Result<Vec<Closed>, SyncError> {
    let since_ms = bound(window_start_ms(now_ms));
    let tasks: Vec<ClosedRow> = sqlx::query_as(
        "SELECT t.number, t.title, (SELECT m.number FROM milestones m WHERE m.id = \
         t.milestone_id), t.created_at_ms, t.closed_at_ms, t.human_input_level, \
         t.human_input_text IS NOT NULL FROM tasks t WHERE t.project_id = $1 AND t.status <> \
         'open' AND t.closed_at_ms >= $2",
    )
    .bind(project)
    .bind(since_ms)
    .fetch_all(&mut *connection)
    .await?;
    let numbers: Vec<i64> = tasks.iter().map(|task| task.0).collect();
    let mut marks = event_marks(connection, project, numbers, &FORECAST_EVENT_KINDS).await?;

    tasks
        .into_iter()
        .map(
            |(number, title, milestone, created_at_ms, closed_at_ms, level, answered)| {
                Ok(Closed {
                    answered,
                    closed_at_ms: closed_at_ms.cast_unsigned(),
                    created_at_ms: created_at_ms.cast_unsigned(),
                    level: level_from(level)?,
                    marks: marks.remove(&number).unwrap_or_default(),
                    milestone: milestone.map(i64::cast_unsigned),
                    number: number.cast_unsigned(),
                    title,
                })
            },
        )
        .collect()
}

/// Returns the kind and time of every event of [`TIMING_EVENT_KINDS`] that
/// names task `number` of the project whose row is `project`, oldest first.
pub(crate) async fn timing_marks(
    connection: &mut PgConnection,
    project: i64,
    number: u64,
) -> Result<Vec<(EventKind, u64)>, SyncError> {
    let number = bound(number);
    let mut marks = event_marks(connection, project, vec![number], &TIMING_EVENT_KINDS).await?;

    Ok(marks.remove(&number).unwrap_or_default())
}

/// Returns the kind and time of the events of `kinds` that name each task
/// of `numbers` of the project whose row is `project`, oldest first, by
/// task; a task without one is left out.
async fn event_marks(
    connection: &mut PgConnection,
    project: i64,
    numbers: Vec<i64>,
    kinds: &[EventKind],
) -> Result<HashMap<i64, Vec<(EventKind, u64)>>, SyncError> {
    let kinds: Vec<&str> = kinds.iter().map(|kind| kind.as_str()).collect();
    let rows: Vec<(i64, String, i64)> = sqlx::query_as(
        "SELECT task_number, kind, at_ms FROM events WHERE project_id = $1 AND task_number = \
         ANY($2) AND kind = ANY($3) ORDER BY seq",
    )
    .bind(project)
    .bind(numbers)
    .bind(kinds)
    .fetch_all(connection)
    .await?;
    let mut marks: HashMap<i64, Vec<(EventKind, u64)>> = HashMap::new();
    for (task, kind, at_ms) in rows {
        marks
            .entry(task)
            .or_default()
            .push((kind_of(&kind)?, at_ms.cast_unsigned()));
    }

    Ok(marks)
}

/// Returns the tasks `numbers` of the project whose row is `project` with
/// their live claims, in the order of `numbers`.
pub(crate) async fn entries_in_order(
    connection: &mut PgConnection,
    project: i64,
    numbers: &[u64],
) -> Result<Vec<TaskEntry>, SyncError> {
    let bounds: Vec<i64> = numbers.iter().copied().map(bound).collect();
    let rows = sqlx::query(entries!("WHERE t.project_id = $1 AND t.number = ANY($2)"))
        .bind(project)
        .bind(bounds)
        .fetch_all(connection)
        .await?;
    let mut by_number = HashMap::new();
    for row in &rows {
        let entry = entry_of(row)?;
        by_number.insert(entry.task.number, entry);
    }

    Ok(numbers
        .iter()
        .filter_map(|number| by_number.remove(number))
        .collect())
}

/// Returns the numbers task `number` of the project whose row is `project`
/// depends on, ascending.
pub(crate) async fn dependencies(
    connection: &mut PgConnection,
    project: i64,
    number: u64,
) -> Result<Vec<u64>, SyncError> {
    let rows: Vec<i64> = sqlx::query_scalar(
        "SELECT depends_on FROM task_dependencies WHERE project_id = $1 AND task_number = $2 \
         ORDER BY depends_on",
    )
    .bind(project)
    .bind(bound(number))
    .fetch_all(connection)
    .await?;

    Ok(rows.into_iter().map(i64::cast_unsigned).collect())
}

/// Returns the links of task `number` of the project whose row is
/// `project`, in the order they were added.
pub(crate) async fn links(
    connection: &mut PgConnection,
    project: i64,
    number: u64,
) -> Result<Vec<TaskLink>, SyncError> {
    let rows: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT target, label FROM task_links WHERE project_id = $1 AND task_number = $2 ORDER BY \
         seq, place",
    )
    .bind(project)
    .bind(bound(number))
    .fetch_all(connection)
    .await?;

    Ok(rows
        .into_iter()
        .map(|(target, label)| TaskLink { label, target })
        .collect())
}

/// Gives each held task among `entries` of the project whose row is
/// `project` its latest link, the last in the order they were added.
pub(crate) async fn attach_latest_links(
    connection: &mut PgConnection,
    project: i64,
    entries: &mut [TaskEntry],
) -> Result<(), SyncError> {
    let held: Vec<u64> = entries
        .iter()
        .filter(|entry| entry.hold.is_some())
        .map(|entry| entry.task.number)
        .collect();
    let mut latest = latest_links(connection, project, &held).await?;
    for entry in entries.iter_mut().filter(|entry| entry.hold.is_some()) {
        entry.link = latest.remove(&entry.task.number);
    }

    Ok(())
}

/// Returns the latest link of each of the tasks `numbers` of the project
/// whose row is `project` that has one, by task number.
pub(crate) async fn latest_links(
    connection: &mut PgConnection,
    project: i64,
    numbers: &[u64],
) -> Result<HashMap<u64, TaskLink>, SyncError> {
    let numbers: Vec<i64> = numbers.iter().copied().map(bound).collect();
    let rows: Vec<(i64, String, Option<String>)> = sqlx::query_as(
        "SELECT DISTINCT ON (task_number) task_number, target, label FROM task_links WHERE \
         project_id = $1 AND task_number = ANY($2) ORDER BY task_number, seq DESC, place DESC",
    )
    .bind(project)
    .bind(numbers)
    .fetch_all(connection)
    .await?;

    Ok(rows
        .into_iter()
        .map(|(number, target, label)| (number.cast_unsigned(), TaskLink { label, target }))
        .collect())
}

/// Returns every milestone of the project whose row is `project`, by
/// number.
pub(crate) async fn milestones(
    connection: &mut PgConnection,
    project: i64,
) -> Result<Vec<Milestone>, SyncError> {
    let rows = sqlx::query(milestones!("WHERE project_id = $1 ORDER BY number"))
        .bind(project)
        .fetch_all(connection)
        .await?;

    rows.iter().map(milestone_of).collect()
}

/// Returns milestone `number` of the project whose row is `project`, with
/// the `id` of its row, if there is such a milestone.
pub(crate) async fn milestone(
    connection: &mut PgConnection,
    project: i64,
    number: u64,
) -> Result<Option<(i64, Milestone)>, SyncError> {
    let row = sqlx::query(milestones!("WHERE project_id = $1 AND number = $2"))
        .bind(project)
        .bind(bound(number))
        .fetch_optional(connection)
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };

    Ok(Some((column(&row, "id")?, milestone_of(&row)?)))
}

/// Returns every milestone of the project whose row is `project`, by
/// number, with its task counts by the state derived at `staleness`, from
/// `open`, every open task of the project, and the counts of its closed
/// tasks.
pub(crate) async fn milestone_entries(
    connection: &mut PgConnection,
    project: i64,
    open: &[TaskEntry],
    staleness: Staleness,
) -> Result<Vec<MilestoneEntry>, SyncError> {
    let milestones = milestones(&mut *connection, project).await?;
    let mut counts: HashMap<u64, Counts> = HashMap::new();
    for entry in open {
        counts
            .entry(entry.task.milestone)
            .or_default()
            .count(entry.state(staleness));
    }
    let closed: Vec<(i64, String, i64)> = sqlx::query_as(
        "SELECT m.number, t.status, count(*) FROM tasks t JOIN milestones m ON m.id = \
         t.milestone_id WHERE t.project_id = $1 AND t.status <> 'open' GROUP BY m.number, t.status",
    )
    .bind(project)
    .fetch_all(connection)
    .await?;
    for (number, status, count) in closed {
        counts
            .entry(number.cast_unsigned())
            .or_default()
            .add(closed_state(&status)?, count.cast_unsigned());
    }

    Ok(milestones
        .into_iter()
        .map(|milestone| MilestoneEntry {
            counts: counts.remove(&milestone.number).unwrap_or_default(),
            milestone,
        })
        .collect())
}

/// Returns the state a closed task stored as `status` reads as.
pub(crate) fn closed_state(status: &str) -> Result<TaskState, SyncError> {
    Ok(match status_of(status)? {
        TaskStatus::Canceled => TaskState::Canceled,
        TaskStatus::Open | TaskStatus::Done => TaskState::Done,
    })
}

/// Returns the latest `count` events that `statement`, an [`events`]
/// statement newest first, selects, oldest first. It binds the project's
/// row `project` as `$1`, then `subject` when there is one, and `count`
/// last.
pub(crate) async fn latest_events(
    connection: &mut PgConnection,
    statement: &'static str,
    project: i64,
    subject: Option<u64>,
    count: i64,
) -> Result<Vec<Event>, SyncError> {
    let mut query = sqlx::query(statement).bind(project);
    if let Some(subject) = subject {
        query = query.bind(bound(subject));
    }
    let rows = query.bind(count).fetch_all(connection).await?;
    let mut events = rows.iter().map(event).collect::<Result<Vec<_>, _>>()?;
    events.reverse();

    Ok(events)
}

/// Returns the open milestones without an open task of the project whose row
/// is `project`, or of every project, without the homes of enabled review
/// schedules, each with its project, by project key, position, and number:
/// what [`EmptyMilestone::of`] derives from a project's log.
pub(crate) async fn empty_milestones(
    connection: &mut PgConnection,
    project: Option<i64>,
) -> Result<Vec<(ProjectId, EmptyMilestone)>, SyncError> {
    // The event of a task's move names the milestone it went to, so a move out
    // of one is the first move after an event that put the task in it.
    let rows = sqlx::query(
        "SELECT p.key, p.owner_github_id, m.number, m.position, m.title, m.created_by, \
         cardinality(m.acceptance_criteria) > 0 AS has_criteria, EXISTS (SELECT 1 FROM tasks t \
         WHERE t.milestone_id = m.id AND t.status = 'done') AS any_done, latest.number AS \
         latest_number, latest.closed_at_ms AS latest_at_ms, EXISTS (SELECT 1 FROM events e WHERE \
         e.project_id = m.project_id AND e.task_number = latest.number AND e.milestone_id = m.id \
         AND e.kind = 'task_created' AND e.session = $2) AS latest_is_check, (SELECT e.at_ms FROM \
         events e WHERE e.milestone_id = m.id AND e.kind = 'milestone_reopened' ORDER BY e.seq \
         DESC LIMIT 1) AS reopened_at_ms, GREATEST(m.updated_at_ms, (SELECT max(t.updated_at_ms) \
         FROM tasks t WHERE t.milestone_id = m.id), (SELECT max(moved.at_ms) FROM events e CROSS \
         JOIN LATERAL (SELECT n.at_ms FROM events n WHERE n.project_id = e.project_id AND \
         n.task_number = e.task_number AND n.seq > e.seq AND n.kind = 'task_milestone_set' ORDER \
         BY n.seq LIMIT 1) moved WHERE e.milestone_id = m.id AND e.kind IN ('task_created', \
         'task_milestone_set'))) AS quiet_since_ms FROM milestones m JOIN projects p ON p.id = \
         m.project_id LEFT JOIN LATERAL (SELECT t.number, t.closed_at_ms FROM tasks t WHERE \
         t.milestone_id = m.id ORDER BY t.closed_at_ms DESC, t.number DESC LIMIT 1) latest ON \
         true WHERE m.status = 'open' AND ($1::bigint IS NULL OR m.project_id = $1) AND NOT \
         EXISTS (SELECT 1 FROM tasks t WHERE t.milestone_id = m.id AND t.status = 'open') AND NOT \
         EXISTS (SELECT 1 FROM review_schedules rs WHERE rs.project_id = m.project_id AND \
         rs.milestone_id = m.id AND rs.enabled) ORDER BY p.key, m.position, m.number",
    )
    .bind(project)
    .bind(closing_check::SESSION)
    .fetch_all(connection)
    .await?;

    rows.iter()
        .map(|row| Ok((project_id_of(row)?, empty_milestone_of(row)?)))
        .collect()
}

/// Returns the milestone a row of [`empty_milestones`] holds.
fn empty_milestone_of(row: &PgRow) -> Result<EmptyMilestone, SyncError> {
    let number: i64 = column(row, "number")?;
    let position: i64 = column(row, "position")?;
    let quiet_since_ms: i64 = column(row, "quiet_since_ms")?;
    let reopened_at_ms: Option<i64> = column(row, "reopened_at_ms")?;
    let latest: (Option<i64>, Option<i64>) =
        (column(row, "latest_number")?, column(row, "latest_at_ms")?);
    let is_check: bool = column(row, "latest_is_check")?;

    Ok(EmptyMilestone {
        any_done: column(row, "any_done")?,
        created_by: column(row, "created_by")?,
        has_criteria: column(row, "has_criteria")?,
        latest_closed: latest.0.zip(latest.1).map(|(number, at_ms)| LatestClosed {
            at_ms: at_ms.cast_unsigned(),
            is_check,
            number: number.cast_unsigned(),
        }),
        number: number.cast_unsigned(),
        position: position.cast_unsigned(),
        quiet_since_ms: quiet_since_ms.cast_unsigned(),
        reopened_at_ms: reopened_at_ms.map(i64::cast_unsigned),
        title: column(row, "title")?,
    })
}

/// Returns the tasks filed under milestone `milestone` of the project whose
/// row is `project`, by number.
pub(crate) async fn milestone_tasks(
    connection: &mut PgConnection,
    project: i64,
    milestone: u64,
) -> Result<Vec<Task>, SyncError> {
    let rows = sqlx::query(entries!(
        "WHERE t.project_id = $1 AND t.milestone_id = (SELECT m.id FROM milestones m WHERE \
         m.project_id = $1 AND m.number = $2) ORDER BY t.number"
    ))
    .bind(project)
    .bind(bound(milestone))
    .fetch_all(connection)
    .await?;

    rows.iter()
        .map(|row| entry_of(row).map(|entry| entry.task))
        .collect()
}

/// The columns of `closure_notices n` that [`closure_of`] reads.
macro_rules! closure_columns {
    () => {
        "n.milestone_number, n.closed_at_ms, n.status, n.outcome, n.attempts, n.due_at_ms, \
         n.created_at_ms, n.updated_at_ms"
    };
}

pub(crate) use closure_columns;

/// Returns the milestone-closed notice a row of [`closure_columns`] holds. A
/// status or an outcome no rule spells is undecodable.
pub(crate) fn closure_of(row: &PgRow) -> Result<Notice<ClosureKey>, SyncError> {
    let milestone: i64 = column(row, "milestone_number")?;
    let closed_at_ms: i64 = column(row, "closed_at_ms")?;
    let key = ClosureKey {
        closed_at_ms: closed_at_ms.cast_unsigned(),
        milestone: milestone.cast_unsigned(),
    };

    notice_state(row, key)
}

/// The columns of `stale_claim_notices n` that [`stale_of`] reads.
macro_rules! stale_columns {
    () => {
        "n.task_number, n.quiet_since_ms, n.reminder, n.status, n.outcome, n.attempts, \
         n.due_at_ms, n.created_at_ms, n.updated_at_ms"
    };
}

pub(crate) use stale_columns;

/// Returns the stale-claim notice a row of [`stale_columns`] holds. A status
/// or an outcome no rule spells is undecodable.
pub(crate) fn stale_of(row: &PgRow) -> Result<Notice<StaleKey>, SyncError> {
    let task: i64 = column(row, "task_number")?;
    let quiet_since_ms: i64 = column(row, "quiet_since_ms")?;
    let key = StaleKey {
        task: task.cast_unsigned(),
        quiet_since_ms: quiet_since_ms.cast_unsigned(),
        reminder: column(row, "reminder")?,
    };

    notice_state(row, key)
}

/// The columns of `wait_notices n` that [`wait_notice_of`] reads.
macro_rules! wait_notice_columns {
    () => {
        "n.task_number, n.check_at_ms, n.recipient_github_id, n.status, n.outcome, n.attempts, \
         n.due_at_ms, n.created_at_ms, n.updated_at_ms"
    };
}

pub(crate) use wait_notice_columns;

/// Returns the wait notice a row of [`wait_notice_columns`] holds. A status
/// or an outcome no rule spells is undecodable.
pub(crate) fn wait_notice_of(row: &PgRow) -> Result<Notice<WaitKey>, SyncError> {
    let task: i64 = column(row, "task_number")?;
    let check_at_ms: i64 = column(row, "check_at_ms")?;
    let recipient_github_id: i64 = column(row, "recipient_github_id")?;
    let key = WaitKey {
        task: task.cast_unsigned(),
        check_at_ms: check_at_ms.cast_unsigned(),
        recipient_github_id: recipient_github_id.cast_unsigned(),
    };

    notice_state(row, key)
}

/// The columns of `question_notices n` that [`notice_of`] reads.
macro_rules! notice_columns {
    () => {
        "n.task_number, n.set_at_ms, n.status, n.outcome, n.attempts, n.due_at_ms, \
         n.created_at_ms, n.updated_at_ms"
    };
}

pub(crate) use notice_columns;

/// Returns the outcome stored as `name`, or none for a notice with no call
/// behind it. A name no rule spells is undecodable.
pub(crate) fn outcome_from(name: Option<String>) -> Result<Option<NoticeOutcome>, SyncError> {
    name.map(|name| notice::parse_outcome(&name).ok_or_else(undecodable))
        .transpose()
}

/// Returns the notice a row of [`notice_columns`] holds. A status or an
/// outcome no rule spells is undecodable.
pub(crate) fn notice_of(row: &PgRow) -> Result<Notice, SyncError> {
    let task: i64 = column(row, "task_number")?;
    let set_at_ms: i64 = column(row, "set_at_ms")?;
    let key = NoticeKey {
        set_at_ms: set_at_ms.cast_unsigned(),
        task: task.cast_unsigned(),
    };

    notice_state(row, key)
}

/// Returns the notice `key` names with the status, outcome, attempts, and times
/// a row of either notice's columns holds.
pub(crate) fn notice_state<Key>(row: &PgRow, key: Key) -> Result<Notice<Key>, SyncError> {
    let status: String = column(row, "status")?;
    let outcome: Option<String> = column(row, "outcome")?;
    let attempts: i64 = column(row, "attempts")?;
    let due_at_ms: i64 = column(row, "due_at_ms")?;
    let created_at_ms: i64 = column(row, "created_at_ms")?;
    let updated_at_ms: i64 = column(row, "updated_at_ms")?;

    Ok(Notice {
        attempts: attempts.cast_unsigned(),
        created_at_ms: created_at_ms.cast_unsigned(),
        due_at_ms: due_at_ms.cast_unsigned(),
        key,
        outcome: outcome_from(outcome)?,
        status: NoticeStatus::parse(&status).ok_or_else(undecodable)?,
        updated_at_ms: updated_at_ms.cast_unsigned(),
    })
}

/// Returns the column `name` of `row`.
pub(crate) fn column<'row, Value>(row: &'row PgRow, name: &str) -> Result<Value, SyncError>
where
    Value: Decode<'row, Postgres> + Type<Postgres>,
{
    Ok(row.try_get(name)?)
}

/// Returns the project a row of a [`projects`] statement holds.
pub(crate) fn project_of(row: &PgRow) -> Result<Project, SyncError> {
    let created_at_ms: i64 = column(row, "created_at_ms")?;
    let created_by: i64 = column(row, "created_by_github_id")?;

    Ok(Project {
        agents_decide: column(row, "agents_decide")?,
        created_by: created_by.cast_unsigned(),
        created_at_ms: created_at_ms.cast_unsigned(),
        id: project_id_of(row)?,
        name: column(row, "name")?,
        repositories: column(row, "repositories")?,
    })
}

/// Returns what names the project whose `key` and `owner_github_id` a row
/// holds.
pub(crate) fn project_id_of(row: &PgRow) -> Result<ProjectId, SyncError> {
    let key: String = column(row, "key")?;
    let owner: i64 = column(row, "owner_github_id")?;

    Ok(ProjectId {
        key: ProjectKey::parse(&key).ok().ok_or_else(undecodable)?,
        owner: owner.cast_unsigned(),
    })
}

/// Returns the project, and what only the store keeps of it, that a row of
/// a [`projects`] statement holds.
fn stored_of(row: &PgRow) -> Result<Stored, SyncError> {
    let next_seq: i64 = column(row, "next_event_seq")?;

    Ok(Stored {
        id: column(row, "id")?,
        latest_seq: next_seq.cast_unsigned().saturating_sub(1),
        project: project_of(row)?,
    })
}

/// Returns the task entry a row of an [`entries`] statement holds.
pub(crate) fn entry_of(row: &PgRow) -> Result<TaskEntry, SyncError> {
    Ok(TaskEntry {
        hold: hold_of(row)?,
        link: None,
        task: task_of(row)?,
    })
}

/// Returns the live claim a row holds in its `holder_*` columns, or none
/// when `holder_github_id` is null.
pub(crate) fn hold_of(row: &PgRow) -> Result<Option<Hold>, SyncError> {
    let holder_github_id: Option<i64> = column(row, "holder_github_id")?;
    let Some(github_id) = holder_github_id else {
        return Ok(None);
    };
    let claimed_at_ms: i64 = column(row, "holder_claimed_at_ms")?;
    let held_until_ms: Option<i64> = column(row, "holder_held_until_ms")?;
    let last_activity_at_ms: i64 = column(row, "holder_last_activity_at_ms")?;

    Ok(Some(Hold {
        account: Account {
            github_id: github_id.cast_unsigned(),
            github_login: column(row, "holder_github_login")?,
        },
        claimed_at_ms: claimed_at_ms.cast_unsigned(),
        last_activity_at_ms: last_activity_at_ms.cast_unsigned(),
        session: column(row, "holder_session")?,
        worker: column(row, "holder_worker")?,
        held_until_ms: held_until_ms.map(i64::cast_unsigned),
    }))
}

/// Returns the task a row of an [`entries`] statement holds.
fn task_of(row: &PgRow) -> Result<Task, SyncError> {
    let number: i64 = column(row, "number")?;
    let milestone: i64 = column(row, "milestone_number")?;
    let status: String = column(row, "status")?;
    let created_at_ms: i64 = column(row, "created_at_ms")?;
    let updated_at_ms: i64 = column(row, "updated_at_ms")?;
    let closed_at_ms: Option<i64> = column(row, "closed_at_ms")?;
    let follows_up: Option<i64> = column(row, "follows_up")?;
    let kind: String = column(row, "kind")?;
    let found_in_target: Option<String> = column(row, "found_in_target")?;
    let found_in_label: Option<String> = column(row, "found_in_label")?;
    let first_claimed_at_ms: Option<i64> = column(row, "first_claimed_at_ms")?;
    let created_by_github_id: Option<i64> = column(row, "created_by_github_id")?;
    let decided_seq: Option<i64> = column(row, "decided_seq")?;
    let human_input = human_input_of(row)?;
    let spike = spike_of(row)?;
    let review = review_of(row)?;

    Ok(Task {
        acceptance_criteria: column(row, "acceptance_criteria")?,
        criteria_confirmed: column(row, "criteria_confirmed")?,
        blocked: blocked_of(row)?,
        brief: column(row, "brief")?,
        closed_at_ms: closed_at_ms.map(i64::cast_unsigned),
        created_at_ms: created_at_ms.cast_unsigned(),
        created_by: column(row, "created_by")?,
        created_by_github_id: created_by_github_id.map(i64::cast_unsigned),
        decided_seq: decided_seq.map(i64::cast_unsigned),
        first_claimed_at_ms: first_claimed_at_ms.map(i64::cast_unsigned),
        follows_up: follows_up.map(i64::cast_unsigned),
        found_in: found_in_target.map(|target| TaskLink {
            label: found_in_label,
            target,
        }),
        human_input: human_input.0,
        human_input_recorded: human_input.1,
        kind: kind_from(&kind)?,
        milestone: milestone.cast_unsigned(),
        number: number.cast_unsigned(),
        repository: column(row, "repository")?,
        result_url: column(row, "result_url")?,
        review,
        spike: spike.0,
        spike_outcome: spike.1,
        status: status_of(&status)?,
        summary: column(row, "summary")?,
        title: column(row, "title")?,
        updated_at_ms: updated_at_ms.cast_unsigned(),
    })
}

/// Returns the block a row of an [`entries`] statement holds:
/// `tasks_blocked_both` stores its reason and time together or not at all.
pub(crate) fn blocked_of(row: &PgRow) -> Result<Option<Blocked>, SyncError> {
    let reason: Option<String> = column(row, "blocked_reason")?;
    let since_ms: Option<i64> = column(row, "blocked_at_ms")?;
    let waits_on: Option<String> = column(row, "blocked_waits_on")?;
    let github_id: Option<i64> = column(row, "blocked_waits_on_github_id")?;
    let github_login: Option<String> = column(row, "blocked_waits_on_github_login")?;
    let check_at_ms: Option<i64> = column(row, "blocked_check_at_ms")?;
    let waits_on = wait_from(waits_on.as_deref(), github_id.zip(github_login))?;

    Ok(reason.zip(since_ms).map(|(reason, since_ms)| Blocked {
        check_at_ms: check_at_ms.map(i64::cast_unsigned),
        reason,
        since_ms: since_ms.cast_unsigned(),
        waits_on,
    }))
}

/// Returns the wait stored as `name` with the account and login of the
/// `member` it names. A block stored before waits existed has no name and
/// waits outside; `tasks_blocked_wait_person` stores a member with every
/// `person` wait and with no other.
pub(crate) fn wait_from(
    name: Option<&str>,
    member: Option<(i64, String)>,
) -> Result<Wait, SyncError> {
    match (name, member) {
        (None | Some("outside"), None) => Ok(Wait::Outside),
        (Some("date"), None) => Ok(Wait::Date),
        (Some("person"), Some((github_id, github_login))) => Ok(Wait::Person {
            github_id: github_id.cast_unsigned(),
            github_login,
        }),
        _ => Err(undecodable()),
    }
}

/// Returns the review a row of an [`entries`] statement holds:
/// `tasks_review_fields` stores the review's columns together or not at all.
fn review_of(row: &PgRow) -> Result<Option<ReviewTask>, SyncError> {
    let lens: Option<String> = column(row, "review_lens")?;
    let since_seq: Option<i64> = column(row, "review_since_seq")?;
    let since_ms: Option<i64> = column(row, "review_since_ms")?;
    let hours: Option<i64> = column(row, "review_time_box_hours")?;

    lens.zip(since_seq)
        .zip(since_ms)
        .zip(hours)
        .map(|(((lens, since_seq), since_ms), hours)| {
            Ok(ReviewTask {
                lens: Lens::parse(&lens).ok_or_else(undecodable)?,
                since_ms: since_ms.cast_unsigned(),
                since_seq: since_seq.cast_unsigned(),
                time_box_hours: hours.cast_unsigned(),
            })
        })
        .transpose()
}

/// Returns the spike and the outcome a row of an [`entries`] statement holds:
/// `tasks_spike_fields` stores the spike's columns together or not at all, and
/// an outcome a task kept only when it is a done spike.
fn spike_of(row: &PgRow) -> Result<(Option<Spike>, Option<SpikeOutcome>), SyncError> {
    let hypothesis: Option<String> = column(row, "spike_hypothesis")?;
    let signal: Option<String> = column(row, "spike_signal")?;
    let hours: Option<i64> = column(row, "spike_time_box_hours")?;
    let out_of_scope: Option<Vec<String>> = column(row, "spike_out_of_scope")?;
    let outcome: Option<String> = column(row, "spike_outcome")?;
    let spike = hypothesis.zip(signal).zip(hours).zip(out_of_scope).map(
        |(((hypothesis, signal), hours), out_of_scope)| Spike {
            hypothesis,
            out_of_scope,
            signal,
            time_box_hours: hours.cast_unsigned(),
        },
    );
    let outcome = outcome
        .map(|name| SpikeOutcome::parse(&name).ok_or_else(undecodable))
        .transpose()?;

    Ok((spike, outcome))
}

/// Returns the idea a row of [`idea_columns`] holds. A state no rule spells
/// is undecodable.
pub(crate) fn idea_of(row: &PgRow) -> Result<Idea, SyncError> {
    let state: String = column(row, "state")?;
    let proposal: Option<Json<Proposal>> = column(row, "proposal")?;
    let submitted_at_ms: i64 = column(row, "submitted_at_ms")?;

    Ok(Idea {
        failure: column(row, "failure")?,
        id: column(row, "id")?,
        project: column(row, "key")?,
        proposal: proposal.map(|Json(proposal)| proposal),
        state: IdeaState::parse(&state).ok_or_else(undecodable)?,
        submitted_at_ms: submitted_at_ms.cast_unsigned(),
        submitter: column(row, "submitter")?,
        text: column(row, "text")?,
    })
}

/// Returns the standing decision a row of `standing_decisions` holds, which
/// [`decision_columns`] selects.
pub(crate) fn decision_of(row: &PgRow) -> Result<StandingDecision, SyncError> {
    let topic: String = column(row, "topic")?;
    let set_at_ms: i64 = column(row, "set_at_ms")?;

    Ok(StandingDecision {
        set_at_ms: set_at_ms.cast_unsigned(),
        set_by: column(row, "set_by")?,
        text: column(row, "text")?,
        topic: topic_of(&topic)?,
    })
}

/// Returns the review schedule a row of `review_schedules` holds, which
/// [`review_schedules!`] selects.
fn review_schedule_of(row: &PgRow) -> Result<ReviewSchedule, SyncError> {
    let lens: String = column(row, "lens")?;
    let every_days: i64 = column(row, "every_days")?;
    let time_box_hours: i64 = column(row, "time_box_hours")?;
    let milestone: i64 = column(row, "milestone")?;
    let next_due_at_ms: Option<i64> = column(row, "next_due_at_ms")?;
    let updated_at_ms: i64 = column(row, "updated_at_ms")?;

    Ok(ReviewSchedule {
        schedule: Schedule {
            enabled: column(row, "enabled")?,
            every_days: every_days.cast_unsigned(),
            lens: Lens::parse(&lens).ok_or_else(undecodable)?,
            milestone: milestone.cast_unsigned(),
            next_due_at_ms: next_due_at_ms.map(i64::cast_unsigned),
            on_dependency_change: column(row, "on_dependency_change")?,
            scope: column(row, "scope")?,
            time_box_hours: time_box_hours.cast_unsigned(),
        },
        updated_by: column(row, "updated_by")?,
        updated_at_ms: updated_at_ms.cast_unsigned(),
    })
}

/// Returns the topic stored as `name`, its [`Topic::as_str`].
pub(crate) fn topic_of(name: &str) -> Result<Topic, SyncError> {
    Topic::parse(name).ok_or_else(undecodable)
}

/// Returns the forecast and the recorded input a row of an [`entries`]
/// statement holds. `tasks_human_input_shape` and `tasks_human_input_recorded`
/// store each of them whole or not at all.
fn human_input_of(
    row: &PgRow,
) -> Result<(Option<HumanInput>, Option<HumanInputRecorded>), SyncError> {
    let at_ms: Option<i64> = column(row, "human_input_at_ms")?;
    let text: Option<String> = column(row, "human_input_text")?;
    let by: Option<String> = column(row, "human_input_by")?;
    let decision: Option<String> = column(row, "human_input_decision")?;
    let forecast = forecast_from(
        (
            column(row, "human_input_level")?,
            column(row, "human_input_kind")?,
            column(row, "human_input_when")?,
        ),
        column(row, "human_input_what")?,
        column(row, "human_input_topic")?,
        column(row, "human_input_set_at_ms")?,
    );
    let topic = decision.as_deref().map(topic_of).transpose()?;
    let recorded = match (text, by, at_ms) {
        (Some(text), Some(by), Some(at_ms)) => Some(HumanInputRecorded {
            at_ms: at_ms.cast_unsigned(),
            by,
            text,
            topic,
        }),
        _ => None,
    };

    Ok((forecast?, recorded))
}

/// Returns the level stored as `name`, or none for a task with no forecast. A
/// name no rule spells is undecodable.
pub(crate) fn level_from(name: Option<String>) -> Result<Option<Level>, SyncError> {
    name.map(|name| Level::parse(&name).ok_or_else(undecodable))
        .transpose()
}

/// Returns the forecast stored as its `level`, `kind`, and `when`, with its
/// `what`, `topic`, and the time it was set, or none for a task with no
/// level. A name no rule spells is undecodable.
pub(crate) fn forecast_from(
    (level, kind, when): (Option<String>, Option<String>, Option<String>),
    what: Option<String>,
    topic: Option<String>,
    set_at_ms: Option<i64>,
) -> Result<Option<HumanInput>, SyncError> {
    let (Some(level), Some(set_at_ms)) = (level, set_at_ms) else {
        return Ok(None);
    };

    Ok(Some(HumanInput {
        kind: kind
            .map(|kind| Kind::parse(&kind).ok_or_else(undecodable))
            .transpose()?,
        level: Level::parse(&level).ok_or_else(undecodable)?,
        set_at_ms: set_at_ms.cast_unsigned(),
        what,
        topic: topic
            .map(|topic| Topic::parse(&topic).ok_or_else(undecodable))
            .transpose()?,
        when: when
            .map(|when| When::parse(&when).ok_or_else(undecodable))
            .transpose()?,
    }))
}

/// Returns the task kind `kind` names, as `tasks.kind` stores it.
pub(crate) fn kind_from(kind: &str) -> Result<TaskKind, SyncError> {
    match kind {
        "task" => Ok(TaskKind::Task),
        "bug" => Ok(TaskKind::Bug),
        "checkpoint" => Ok(TaskKind::Checkpoint),
        "spike" => Ok(TaskKind::Spike),
        "review" => Ok(TaskKind::Review),
        _ => Err(undecodable()),
    }
}

/// Returns the event a row of an [`events`] statement holds.
pub(crate) fn event(row: &PgRow) -> Result<Event, SyncError> {
    let seq: i64 = column(row, "seq")?;
    let task: Option<i64> = column(row, "task_number")?;
    let milestone: Option<i64> = column(row, "milestone_number")?;
    let kind: String = column(row, "kind")?;
    let at_ms: i64 = column(row, "at_ms")?;

    Ok(Event {
        actor: column(row, "actor")?,
        at_ms: at_ms.cast_unsigned(),
        body: column(row, "body")?,
        kind: kind_of(&kind)?,
        milestone: milestone.map(i64::cast_unsigned),
        seq: seq.cast_unsigned(),
        session: column(row, "session")?,
        task: task.map(i64::cast_unsigned),
    })
}

/// Returns the milestone a row of a [`milestones`] statement holds.
fn milestone_of(row: &PgRow) -> Result<Milestone, SyncError> {
    let number: i64 = column(row, "number")?;
    let position: i64 = column(row, "position")?;
    let status: String = column(row, "status")?;
    let created_at_ms: i64 = column(row, "created_at_ms")?;
    let updated_at_ms: i64 = column(row, "updated_at_ms")?;
    let closed_at_ms: Option<i64> = column(row, "closed_at_ms")?;
    let depends_on: Vec<i64> = column(row, "depends_on")?;
    let first_claimed_at_ms: Option<i64> = column(row, "first_claimed_at_ms")?;

    Ok(Milestone {
        acceptance_criteria: column(row, "acceptance_criteria")?,
        criteria_confirmed: column(row, "criteria_confirmed")?,
        closed_at_ms: closed_at_ms.map(i64::cast_unsigned),
        created_at_ms: created_at_ms.cast_unsigned(),
        created_by: column(row, "created_by")?,
        depends_on: depends_on.into_iter().map(i64::cast_unsigned).collect(),
        first_claimed_at_ms: first_claimed_at_ms.map(i64::cast_unsigned),
        goal: column(row, "goal")?,
        number: number.cast_unsigned(),
        position: position.cast_unsigned(),
        status: milestone_status_of(&status)?,
        title: column(row, "title")?,
        updated_at_ms: updated_at_ms.cast_unsigned(),
    })
}

/// Returns the milestone status stored as `text`, its
/// [`MilestoneStatus::as_str`].
pub(crate) fn milestone_status_of(text: &str) -> Result<MilestoneStatus, SyncError> {
    match text {
        "open" => Ok(MilestoneStatus::Open),
        "done" => Ok(MilestoneStatus::Done),
        "canceled" => Ok(MilestoneStatus::Canceled),
        _ => Err(undecodable()),
    }
}

/// Returns how `status` is stored.
pub(crate) fn status_text(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Open => "open",
        TaskStatus::Done => "done",
        TaskStatus::Canceled => "canceled",
    }
}

/// Returns the severity of a finding stored as `text`.
pub(crate) fn severity_of(text: &str) -> Result<Severity, SyncError> {
    Severity::parse(text).ok_or_else(undecodable)
}

/// Returns the status stored as `text`.
pub(crate) fn status_of(text: &str) -> Result<TaskStatus, SyncError> {
    match text {
        "open" => Ok(TaskStatus::Open),
        "done" => Ok(TaskStatus::Done),
        "canceled" => Ok(TaskStatus::Canceled),
        _ => Err(undecodable()),
    }
}

/// Returns the event kind stored as `text`, its [`EventKind::as_str`].
pub(crate) fn kind_of(text: &str) -> Result<EventKind, SyncError> {
    match text {
        "task_created" => Ok(EventKind::TaskCreated),
        "task_claimed" => Ok(EventKind::TaskClaimed),
        "claim_taken_over" => Ok(EventKind::ClaimTakenOver),
        "note_added" => Ok(EventKind::NoteAdded),
        "claim_released" => Ok(EventKind::ClaimReleased),
        "task_finished" => Ok(EventKind::TaskFinished),
        "task_canceled" => Ok(EventKind::TaskCanceled),
        "milestone_created" => Ok(EventKind::MilestoneCreated),
        "milestone_edited" => Ok(EventKind::MilestoneEdited),
        "milestone_moved" => Ok(EventKind::MilestoneMoved),
        "milestone_urgency_changed" => Ok(EventKind::MilestoneUrgencyChanged),
        "milestone_dependency_added" => Ok(EventKind::MilestoneDependencyAdded),
        "milestone_dependency_removed" => Ok(EventKind::MilestoneDependencyRemoved),
        "milestone_done" => Ok(EventKind::MilestoneDone),
        "milestone_canceled" => Ok(EventKind::MilestoneCanceled),
        "milestone_reopened" => Ok(EventKind::MilestoneReopened),
        "task_milestone_set" => Ok(EventKind::TaskMilestoneSet),
        "task_milestone_cleared" => Ok(EventKind::TaskMilestoneCleared),
        "task_dependency_added" => Ok(EventKind::TaskDependencyAdded),
        "task_dependency_removed" => Ok(EventKind::TaskDependencyRemoved),
        "task_link_added" => Ok(EventKind::TaskLinkAdded),
        "task_link_removed" => Ok(EventKind::TaskLinkRemoved),
        "task_kind_changed" => Ok(EventKind::TaskKindChanged),
        "time_box_passed" => Ok(EventKind::TimeBoxPassed),
        "task_edited" => Ok(EventKind::TaskEdited),
        "task_blocked" => Ok(EventKind::TaskBlocked),
        "task_unblocked" => Ok(EventKind::TaskUnblocked),
        "task_repository_set" => Ok(EventKind::TaskRepositorySet),
        "task_human_input_set" => Ok(EventKind::TaskHumanInputSet),
        "human_input_recorded" => Ok(EventKind::HumanInputRecorded),
        "human_input_withdrawn" => Ok(EventKind::HumanInputWithdrawn),
        "project_repository_added" => Ok(EventKind::ProjectRepositoryAdded),
        "project_repository_removed" => Ok(EventKind::ProjectRepositoryRemoved),
        "decision_set" => Ok(EventKind::DecisionSet),
        "decision_revoked" => Ok(EventKind::DecisionRevoked),
        "decision_recorded" => Ok(EventKind::DecisionRecorded),
        "agents_decide_set" => Ok(EventKind::AgentsDecideSet),
        "rule_set" => Ok(EventKind::RuleSet),
        "rule_revoked" => Ok(EventKind::RuleRevoked),
        "idea_submitted" => Ok(EventKind::IdeaSubmitted),
        "idea_proposed" => Ok(EventKind::IdeaProposed),
        "idea_failed" => Ok(EventKind::IdeaFailed),
        "idea_accepted" => Ok(EventKind::IdeaAccepted),
        "idea_rejected" => Ok(EventKind::IdeaRejected),
        "review_schedule_set" => Ok(EventKind::ReviewScheduleSet),
        "review_schedule_removed" => Ok(EventKind::ReviewScheduleRemoved),
        "review_recorded" => Ok(EventKind::ReviewRecorded),
        _ => Err(undecodable()),
    }
}
