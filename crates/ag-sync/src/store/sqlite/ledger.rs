//! The tables of the database and how a project's ledger, and a token, are
//! laid out in them and read back.
//!
//! Every table of a project's rows begins with the project's key. Rows keep
//! one entity each; the structured values the domain defines are JSON text.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use Kind::{Blob, Int, Text};
use ag_sync_types::decision_record::DecisionRecord;
use ag_sync_types::dependency::Edge;
use ag_sync_types::idea::Idea;
use ag_sync_types::model::{Actor, StandingDecision, TaskLink};
use ag_sync_types::review::{ReviewRecord, ReviewSchedule};
use ag_sync_types::usage::{Basis, Figures, SourceUsage, UsageReport};
use ag_sync_types::worker::{MemoryPressure, WorkerReport};
use sqlx::SqliteConnection;

use super::SqliteError;
use super::row::{Cell, Cells, Kind, Row, Snapshot, Table};
use crate::domain::account::Account;
use crate::domain::event::Event;
use crate::domain::member::{Invitation, InvitationId, Member};
use crate::domain::milestone::Milestone;
use crate::domain::notice::{
    self, ClosureKey, DigestKey, Notice, NoticeKey, NoticeStatus, StaleKey, WaitKey,
};
use crate::domain::project::{Project, ProjectId, ProjectKey};
use crate::domain::roster::RosterMember;
use crate::domain::secret::SecretHash;
use crate::domain::task::{Hold, Task, TaskStatus};
use crate::domain::token::Token;
use crate::domain::worker::Reported;
use crate::store::decided::KeptDecision;
use crate::store::memory::{IdeaRun, Ledger, LiveClaim};

/// The one row of a project.
static PROJECT: Table = Table {
    columns: &[
        ("key", Text),
        ("owner", Int),
        ("name", Text),
        ("created_at_ms", Int),
        ("repositories", Text),
        ("created_by", Int),
        ("agents_decide", Int),
    ],
    key: 1,
    name: "project",
    order: "key",
};

/// A project's members.
static MEMBER: Table = Table {
    columns: &[
        ("project", Text),
        ("github_id", Int),
        ("added_at_ms", Int),
        ("added_by", Int),
        ("role", Text),
    ],
    key: 2,
    name: "member",
    order: "github_id",
};

/// A project's invitations, oldest first.
static INVITATION: Table = Table {
    columns: &[
        ("project", Text),
        ("id", Text),
        ("position", Int),
        ("expires_at_ms", Int),
        ("invitee", Int),
        ("invited_at_ms", Int),
        ("invited_by", Int),
    ],
    key: 2,
    name: "invitation",
    order: "position",
};

/// A project's milestones.
static MILESTONE: Table = Table {
    columns: &[
        ("project", Text),
        ("number", Int),
        ("acceptance_criteria", Text),
        ("closed_at_ms", Int),
        ("created_at_ms", Int),
        ("created_by", Text),
        ("criteria_confirmed", Int),
        ("depends_on", Text),
        ("first_claimed_at_ms", Int),
        ("goal", Text),
        ("position", Int),
        ("status", Text),
        ("title", Text),
        ("updated_at_ms", Int),
    ],
    key: 2,
    name: "milestone",
    order: "number",
};

/// A project's tasks.
static TASK: Table = Table {
    columns: &[
        ("project", Text),
        ("number", Int),
        ("acceptance_criteria", Text),
        ("blocked", Text),
        ("brief", Text),
        ("closed_at_ms", Int),
        ("created_at_ms", Int),
        ("created_by", Text),
        ("created_by_github_id", Int),
        ("criteria_confirmed", Int),
        ("decided_seq", Int),
        ("first_claimed_at_ms", Int),
        ("follows_up", Int),
        ("found_in", Text),
        ("human_input", Text),
        ("human_input_recorded", Text),
        ("kind", Text),
        ("milestone", Int),
        ("repository", Text),
        ("result_url", Text),
        ("review", Text),
        ("spike", Text),
        ("spike_outcome", Text),
        ("status", Text),
        ("summary", Text),
        ("title", Text),
        ("updated_at_ms", Int),
    ],
    key: 2,
    name: "task",
    order: "number",
};

/// The live claims of a project's tasks.
static CLAIM: Table = Table {
    columns: &[
        ("project", Text),
        ("task", Int),
        ("github_id", Int),
        ("github_login", Text),
        ("claimed_at_ms", Int),
        ("last_activity_at_ms", Int),
        ("session", Text),
        ("id_hash", Blob),
        ("worker", Text),
        ("held_until_ms", Int),
    ],
    key: 2,
    name: "claim",
    order: "task",
};

/// What each task of a project depends on.
static DEPENDENCY: Table = Table {
    columns: &[("project", Text), ("task", Int), ("depends_on", Int)],
    key: 3,
    name: "dependency",
    order: "task, depends_on",
};

/// The links of a project's tasks, in the order they were added.
static LINK: Table = Table {
    columns: &[
        ("project", Text),
        ("task", Int),
        ("position", Int),
        ("link", Text),
    ],
    key: 3,
    name: "link",
    order: "task, position",
};

/// The vectors of a project's tasks.
static EMBEDDING: Table = Table {
    columns: &[
        ("project", Text),
        ("task", Int),
        ("model", Text),
        ("vector", Blob),
    ],
    key: 2,
    name: "embedding",
    order: "task",
};

/// A project's log.
static EVENT: Table = Table {
    columns: &[
        ("project", Text),
        ("seq", Int),
        ("actor", Text),
        ("at_ms", Int),
        ("body", Text),
        ("kind", Text),
        ("milestone", Int),
        ("session", Text),
        ("task", Int),
    ],
    key: 2,
    name: "event",
    order: "seq",
};

/// A project's standing decisions, in their order.
static DECISION: Table = Table {
    columns: &[
        ("project", Text),
        ("topic", Text),
        ("position", Int),
        ("decision", Text),
    ],
    key: 2,
    name: "decision",
    order: "position",
};

/// A project's review schedules, in the order of the lenses.
static REVIEW_SCHEDULE: Table = Table {
    columns: &[
        ("project", Text),
        ("lens", Text),
        ("position", Int),
        ("schedule", Text),
    ],
    key: 2,
    name: "review_schedule",
    order: "position",
};

/// A project's review records, in the order they were made.
static REVIEW_RECORD: Table = Table {
    columns: &[
        ("project", Text),
        ("position", Int),
        ("lens", Text),
        ("record", Text),
    ],
    key: 2,
    name: "review_record",
    order: "position",
};

/// A project's ideas, in the order they were submitted.
static IDEA: Table = Table {
    columns: &[
        ("project", Text),
        ("id", Text),
        ("position", Int),
        ("idea", Text),
    ],
    key: 2,
    name: "idea",
    order: "position",
};

/// The runs that took a project's ideas.
static IDEA_RUN: Table = Table {
    columns: &[
        ("project", Text),
        ("idea", Text),
        ("since_ms", Int),
        ("taken", Int),
    ],
    key: 2,
    name: "idea_run",
    order: "idea",
};

/// A project's question notices.
static NOTICE: Table = Table {
    columns: &[
        ("project", Text),
        ("task", Int),
        ("set_at_ms", Int),
        ("attempts", Int),
        ("created_at_ms", Int),
        ("due_at_ms", Int),
        ("outcome", Text),
        ("status", Text),
        ("updated_at_ms", Int),
    ],
    key: 3,
    name: "notice",
    order: "task, set_at_ms",
};

/// A project's milestone-closed notices.
static CLOSURE_NOTICE: Table = Table {
    columns: &[
        ("project", Text),
        ("milestone", Int),
        ("closed_at_ms", Int),
        ("attempts", Int),
        ("created_at_ms", Int),
        ("due_at_ms", Int),
        ("outcome", Text),
        ("status", Text),
        ("updated_at_ms", Int),
    ],
    key: 3,
    name: "closure_notice",
    order: "milestone, closed_at_ms",
};

/// A project's stale-claim notices.
static STALE_CLAIM_NOTICE: Table = Table {
    columns: &[
        ("project", Text),
        ("task", Int),
        ("quiet_since_ms", Int),
        ("reminder", Int),
        ("attempts", Int),
        ("created_at_ms", Int),
        ("due_at_ms", Int),
        ("outcome", Text),
        ("status", Text),
        ("updated_at_ms", Int),
    ],
    key: 4,
    name: "stale_claim_notice",
    order: "task, quiet_since_ms, reminder",
};

/// A project's wait notices, one per task and date.
static WAIT_NOTICE: Table = Table {
    columns: &[
        ("project", Text),
        ("task", Int),
        ("check_at_ms", Int),
        ("recipient", Int),
        ("attempts", Int),
        ("created_at_ms", Int),
        ("due_at_ms", Int),
        ("outcome", Text),
        ("status", Text),
        ("updated_at_ms", Int),
    ],
    key: 3,
    name: "wait_notice",
    order: "task, check_at_ms",
};

/// The reports of the usage of a project's tasks, one per task, account, and
/// source.
static TASK_USAGE: Table = Table {
    columns: &[
        ("project", Text),
        ("task", Int),
        ("github_id", Int),
        ("source", Text),
        ("github_login", Text),
        ("label", Text),
        ("input_tokens", Int),
        ("cached_input_tokens", Int),
        ("output_tokens", Int),
        ("active_seconds", Int),
        ("cpu_seconds", Int),
        ("memory_gb_seconds", Int),
        ("model", Text),
        ("measured_by", Text),
        ("basis", Text),
        ("as_of_ms", Int),
        ("reported_at_ms", Int),
    ],
    key: 4,
    name: "task_usage",
    order: "task, github_id, source",
};

/// A project's recorded decisions by `seq`: each as it was recorded, and,
/// beside it, what may change of it.
static DECISION_RECORD: Table = Table {
    columns: &[
        ("project", Text),
        ("seq", Int),
        ("record", Text),
        ("ended_seq", Int),
        ("model", Text),
        ("vector", Blob),
    ],
    key: 2,
    name: "decision_record",
    order: "seq",
};

/// A project's decision digests.
static DECISION_DIGEST: Table = Table {
    columns: &[
        ("project", Text),
        ("through_seq", Int),
        ("attempts", Int),
        ("created_at_ms", Int),
        ("due_at_ms", Int),
        ("outcome", Text),
        ("status", Text),
        ("updated_at_ms", Int),
    ],
    key: 2,
    name: "decision_digest",
    order: "through_seq",
};

/// The live tokens, found by the hash of their secret.
static TOKEN: Table = Table {
    columns: &[
        ("hash", Blob),
        ("github_id", Int),
        ("github_login", Text),
        ("created_at_ms", Int),
        ("expires_at_ms", Int),
        ("id", Text),
        ("last_used_at_ms", Int),
        ("name", Text),
        ("project_key", Text),
    ],
    key: 1,
    name: "token",
    order: "hash",
};

/// The members of the roster.
static ROSTER: Table = Table {
    columns: &[("id", Int), ("added_at_ms", Int), ("login", Text)],
    key: 1,
    name: "roster",
    order: "id",
};

/// The one row that keeps how many identifiers the roster issued.
static ROSTER_COUNTER: Table = Table {
    columns: &[("singleton", Int), ("issued", Int)],
    key: 1,
    name: "roster_counter",
    order: "singleton",
};

/// The workers of the accounts, by account and the lowercase of their name.
static WORKER: Table = Table {
    columns: &[
        ("github_id", Int),
        ("name_key", Text),
        ("cores", Int),
        ("disk_floor_gb", Int),
        ("disk_free_gb", Int),
        ("disk_total_gb", Int),
        ("load_1m", Text),
        ("load_5m", Text),
        ("load_15m", Text),
        ("max_slots", Int),
        ("memory_pressure", Text),
        ("name", Text),
        ("pool", Text),
        ("repositories", Text),
        ("reported_at_ms", Int),
    ],
    key: 2,
    name: "worker",
    order: "name_key",
};

/// Returns the key of every project, in key order.
///
/// # Errors
///
/// Returns an error when the database fails or a row is malformed.
pub(super) async fn all_keys(
    connection: &mut SqliteConnection,
) -> Result<Vec<String>, SqliteError> {
    named(&PROJECT.select(connection, None).await?)
}

/// Returns the key of every project the account `github_id` owns or created
/// in `day`, which starts at its first time and ends before its second.
///
/// # Errors
///
/// Returns an error when the database fails or a row is malformed.
pub(super) async fn creator_keys(
    connection: &mut SqliteConnection,
    github_id: u64,
    (from_ms, to_ms): (u64, u64),
) -> Result<Vec<String>, SqliteError> {
    Ok(sqlx::query_scalar(
        "SELECT key FROM project WHERE owner = ?1 UNION SELECT key FROM project WHERE created_by \
         = ?1 AND created_at_ms >= ?2 AND created_at_ms < ?3",
    )
    .bind(github_id.cast_signed())
    .bind(from_ms.cast_signed())
    .bind(to_ms.cast_signed())
    .fetch_all(connection)
    .await?)
}

/// Returns the key of every project the account `member` is a member of.
///
/// # Errors
///
/// Returns an error when the database fails or a row is malformed.
pub(super) async fn member_keys(
    connection: &mut SqliteConnection,
    member: u64,
) -> Result<Vec<String>, SqliteError> {
    named(
        &MEMBER
            .select(connection, Some(("github_id", &Cell::int(member))))
            .await?,
    )
}

/// Returns the key of every project that has an invitation of the account
/// `invitee`.
///
/// # Errors
///
/// Returns an error when the database fails or a row is malformed.
pub(super) async fn invitation_keys(
    connection: &mut SqliteConnection,
    invitee: u64,
) -> Result<Vec<String>, SqliteError> {
    named(
        &INVITATION
            .select(connection, Some(("invitee", &Cell::int(invitee))))
            .await?,
    )
}

/// Returns the project keys the first cell of each of `rows` holds.
fn named(rows: &[Row]) -> Result<Vec<String>, SqliteError> {
    rows.iter().map(|row| row.cells().text()).collect()
}

/// Returns the ledger of the project with `key`, if there is one.
///
/// # Errors
///
/// Returns an error when the database fails or a row is malformed.
pub(super) async fn load(
    connection: &mut SqliteConnection,
    key: &str,
) -> Result<Option<Ledger>, SqliteError> {
    let key = Cell::Text(key.to_owned());
    let own = Some(("project", &key));
    let rows = PROJECT.select(connection, Some(("key", &key))).await?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let project = project(row)?;

    Ok(Some(Ledger {
        claims: claims(&CLAIM.select(connection, own).await?)?,
        closures: closures(&CLOSURE_NOTICE.select(connection, own).await?)?,
        decisions: decisions(&DECISION.select(connection, own).await?)?,
        digests: digests(&DECISION_DIGEST.select(connection, own).await?)?,
        dependencies: dependencies(&DEPENDENCY.select(connection, own).await?)?,
        embeddings: embeddings(&EMBEDDING.select(connection, own).await?)?,
        events: events(&EVENT.select(connection, own).await?)?,
        ideas: ideas(&IDEA.select(connection, own).await?)?,
        invitations: invitations(&INVITATION.select(connection, own).await?)?,
        links: links(&LINK.select(connection, own).await?)?,
        members: members(&MEMBER.select(connection, own).await?)?,
        milestones: milestones(&MILESTONE.select(connection, own).await?)?,
        notices: notices(&NOTICE.select(connection, own).await?)?,
        project,
        records: decision_records(&DECISION_RECORD.select(connection, own).await?)?,
        review_records: review_records(&REVIEW_RECORD.select(connection, own).await?)?,
        review_schedules: review_schedules(&REVIEW_SCHEDULE.select(connection, own).await?)?,
        runs: runs(&IDEA_RUN.select(connection, own).await?)?,
        stale_notices: stale_notices(&STALE_CLAIM_NOTICE.select(connection, own).await?)?,
        tasks: tasks(&TASK.select(connection, own).await?)?,
        usage: usage(&TASK_USAGE.select(connection, own).await?)?,
        wait_notices: wait_notices(&WAIT_NOTICE.select(connection, own).await?)?,
    }))
}

/// Adds the review records and schedules of `ledger` to `snapshot`.
///
/// # Errors
///
/// Returns an error when a value has no JSON form.
fn dump_reviews(ledger: &Ledger, snapshot: &mut Snapshot) -> Result<(), SqliteError> {
    let project = ledger.project.id.key.as_str();
    for (position, record) in (0..).zip(&ledger.review_records) {
        snapshot.insert(
            &REVIEW_RECORD,
            Row::new()
                .text(project)
                .int(position)
                .json(&record.lens)?
                .json(record)?,
        );
    }
    for (position, kept) in (0..).zip(&ledger.review_schedules) {
        snapshot.insert(
            &REVIEW_SCHEDULE,
            Row::new()
                .text(project)
                .json(&kept.schedule.lens)?
                .int(position)
                .json(kept)?,
        );
    }

    Ok(())
}

/// Adds the recorded decisions and their digests of `ledger` to `snapshot`.
///
/// # Errors
///
/// Returns an error when a value has no JSON form.
fn dump_decided(ledger: &Ledger, snapshot: &mut Snapshot) -> Result<(), SqliteError> {
    let project = ledger.project.id.key.as_str();
    for kept in &ledger.records {
        snapshot.insert(&DECISION_RECORD, decision_record_row(project, kept)?);
    }
    for digest in ledger.digests.values() {
        snapshot.insert(
            &DECISION_DIGEST,
            Row::new()
                .text(project)
                .int(digest.key.through_seq)
                .int(digest.attempts)
                .int(digest.created_at_ms)
                .int(digest.due_at_ms)
                .opt_text(digest.outcome.map(notice::outcome_name))
                .text(digest.status.as_str())
                .int(digest.updated_at_ms),
        );
    }

    Ok(())
}

/// Adds every row of `ledger` to `snapshot`.
///
/// # Errors
///
/// Returns an error when a value has no JSON form.
pub(super) fn dump(ledger: &Ledger, snapshot: &mut Snapshot) -> Result<(), SqliteError> {
    let project = ledger.project.id.key.as_str();
    snapshot.insert(&PROJECT, project_row(&ledger.project)?);
    for member in ledger.members.values() {
        snapshot.insert(&MEMBER, member_row(project, member)?);
    }
    for (position, invitation) in (0..).zip(&ledger.invitations) {
        snapshot.insert(&INVITATION, invitation_row(project, position, invitation));
    }
    for milestone in &ledger.milestones {
        snapshot.insert(&MILESTONE, milestone_row(project, milestone)?);
    }
    for task in &ledger.tasks {
        snapshot.insert(&TASK, task_row(project, task)?);
    }
    for (number, claim) in &ledger.claims {
        snapshot.insert(&CLAIM, claim_row(project, *number, claim));
    }
    for edge in &ledger.dependencies {
        snapshot.insert(
            &DEPENDENCY,
            Row::new().text(project).int(edge.task).int(edge.depends_on),
        );
    }
    for (number, links) in &ledger.links {
        for (position, link) in (0..).zip(links) {
            snapshot.insert(
                &LINK,
                Row::new()
                    .text(project)
                    .int(*number)
                    .int(position)
                    .json(link)?,
            );
        }
    }
    for (number, (model, vector)) in &ledger.embeddings {
        snapshot.insert(
            &EMBEDDING,
            Row::new()
                .text(project)
                .int(*number)
                .text(model)
                .vector(vector),
        );
    }
    for event in &ledger.events {
        snapshot.insert(&EVENT, event_row(project, event)?);
    }
    for (position, decision) in (0..).zip(&ledger.decisions) {
        snapshot.insert(
            &DECISION,
            Row::new()
                .text(project)
                .json(&decision.topic)?
                .int(position)
                .json(decision)?,
        );
    }
    dump_decided(ledger, snapshot)?;
    dump_reviews(ledger, snapshot)?;
    for (position, idea) in (0..).zip(&ledger.ideas) {
        snapshot.insert(
            &IDEA,
            Row::new()
                .text(project)
                .text(&idea.id)
                .int(position)
                .json(idea)?,
        );
    }
    for (idea, run) in &ledger.runs {
        snapshot.insert(
            &IDEA_RUN,
            Row::new()
                .text(project)
                .text(idea)
                .int(run.since_ms)
                .int(u64::from(run.taken)),
        );
    }
    for notice in ledger.notices.values() {
        snapshot.insert(&NOTICE, notice_row(project, notice));
    }
    for notice in ledger.closures.values() {
        snapshot.insert(&CLOSURE_NOTICE, closure_row(project, notice));
    }
    for notice in ledger.stale_notices.values() {
        snapshot.insert(&STALE_CLAIM_NOTICE, stale_notice_row(project, notice));
    }
    for notice in ledger.wait_notices.values() {
        snapshot.insert(&WAIT_NOTICE, wait_notice_row(project, notice));
    }
    for (number, sources) in &ledger.usage {
        for source in sources {
            snapshot.insert(&TASK_USAGE, usage_row(project, *number, source));
        }
    }

    Ok(())
}

/// Returns the tokens whose column `by.0` holds `by.1`, by the hash of
/// their secrets.
///
/// # Errors
///
/// Returns an error when the database fails or a row is malformed.
pub(super) async fn load_tokens(
    connection: &mut SqliteConnection,
    by: (&str, &Cell),
) -> Result<HashMap<SecretHash, Token>, SqliteError> {
    TOKEN
        .select(connection, Some(by))
        .await?
        .iter()
        .map(token)
        .collect()
}

/// Adds the row of `token`, which the secret with the hash `hash` finds, to
/// `snapshot`.
pub(super) fn dump_token(hash: &SecretHash, token: &Token, snapshot: &mut Snapshot) {
    snapshot.insert(
        &TOKEN,
        Row::new()
            .blob(hash.as_bytes())
            .int(token.account.github_id)
            .text(&token.account.github_login)
            .int(token.created_at_ms)
            .opt_int(token.expires_at_ms)
            .text(&token.id)
            .opt_int(token.last_used_at_ms)
            .text(&token.name)
            .opt_text(token.project_key.as_ref().map(ProjectKey::as_str)),
    );
}

/// Returns the roster's members and how many identifiers it issued.
///
/// # Errors
///
/// Returns an error when the database fails or a row is malformed.
pub(super) async fn load_roster(
    connection: &mut SqliteConnection,
) -> Result<(BTreeMap<u64, RosterMember>, u64), SqliteError> {
    let mut roster = BTreeMap::new();
    for row in ROSTER.select(connection, None).await? {
        let mut cells = row.cells();
        let id = cells.int()?;
        let added_at_ms = cells.int()?;
        let login = cells.text()?;
        roster.insert(
            id,
            RosterMember {
                added_at_ms,
                id,
                login,
            },
        );
    }
    let mut issued = 0;
    for row in ROSTER_COUNTER.select(connection, None).await? {
        let mut cells = row.cells();
        cells.int()?;
        issued = cells.int()?;
    }

    Ok((roster, issued))
}

/// Adds the rows of the roster to `snapshot`: its members, and the counter
/// once an identifier was issued.
pub(super) fn dump_roster(
    roster: &BTreeMap<u64, RosterMember>,
    issued: u64,
    snapshot: &mut Snapshot,
) {
    for member in roster.values() {
        snapshot.insert(
            &ROSTER,
            Row::new()
                .int(member.id)
                .int(member.added_at_ms)
                .text(&member.login),
        );
    }
    if issued > 0 {
        snapshot.insert(&ROSTER_COUNTER, Row::new().int(1).int(issued));
    }
}

/// Returns the workers of the account `github_id`, by the account and the
/// lowercase of their names.
///
/// # Errors
///
/// Returns an error when the database fails or a row is malformed.
pub(super) async fn load_workers(
    connection: &mut SqliteConnection,
    github_id: u64,
) -> Result<BTreeMap<(u64, String), Reported>, SqliteError> {
    WORKER
        .select(connection, Some(("github_id", &Cell::int(github_id))))
        .await?
        .iter()
        .map(worker)
        .collect()
}

/// Adds the rows of `workers` to `snapshot`.
///
/// # Errors
///
/// Returns an error when a worker's load averages or repositories have no
/// JSON form.
pub(super) fn dump_workers(
    workers: &BTreeMap<(u64, String), Reported>,
    snapshot: &mut Snapshot,
) -> Result<(), SqliteError> {
    for ((github_id, name_key), reported) in workers {
        let report = &reported.report;
        snapshot.insert(
            &WORKER,
            Row::new()
                .int(*github_id)
                .text(name_key)
                .int(u64::from(report.cores))
                .opt_int(report.disk_floor_gb)
                .int(report.disk_free_gb)
                .int(report.disk_total_gb)
                .json(&report.load_1m)?
                .json(&report.load_5m)?
                .json(&report.load_15m)?
                .int(u64::from(report.max_slots))
                .text(report.memory_pressure.as_str())
                .text(&report.name)
                .text(&report.pool)
                .json(&report.repositories)?
                .int(reported.reported_at_ms),
        );
    }

    Ok(())
}

/// Returns the row of `project`.
fn project_row(project: &Project) -> Result<Row, SqliteError> {
    Ok(Row::new()
        .text(project.id.key.as_str())
        .int(project.id.owner)
        .text(&project.name)
        .int(project.created_at_ms)
        .json(&project.repositories)?
        .int(project.created_by)
        .flag(project.agents_decide))
}

/// Reads a project from its row.
fn project(row: &Row) -> Result<Project, SqliteError> {
    let mut cells = row.cells();
    let key = ProjectKey::parse(&cells.text()?)
        .ok()
        .ok_or(SqliteError::Malformed)?;
    let owner = cells.int()?;
    let name = cells.text()?;
    let created_at_ms = cells.int()?;

    let repositories = cells.json()?;
    let created_by = cells.int()?;

    Ok(Project {
        agents_decide: cells.flag()?,
        created_by,
        created_at_ms,
        id: ProjectId { key, owner },
        name,
        repositories,
    })
}

/// Returns the row of `member` of the project `project`.
fn member_row(project: &str, member: &Member) -> Result<Row, SqliteError> {
    Row::new()
        .text(project)
        .int(member.github_id)
        .int(member.added_at_ms)
        .int(member.added_by)
        .json(&member.role)
}

/// Reads the members of a project by their identifiers.
fn members(rows: &[Row]) -> Result<BTreeMap<u64, Member>, SqliteError> {
    let mut members = BTreeMap::new();
    for row in rows {
        let mut cells = after_project(row)?;
        let github_id = cells.int()?;
        let added_at_ms = cells.int()?;
        let added_by = cells.int()?;
        members.insert(
            github_id,
            Member {
                added_at_ms,
                added_by,
                github_id,
                role: cells.json()?,
            },
        );
    }

    Ok(members)
}

/// Returns the row of the invitation `invitation`, the `position`th of the
/// project `project`.
fn invitation_row(project: &str, position: u64, invitation: &Invitation) -> Row {
    Row::new()
        .text(project)
        .text(invitation.id.as_str())
        .int(position)
        .int(invitation.expires_at_ms)
        .int(invitation.invitee)
        .int(invitation.invited_at_ms)
        .int(invitation.invited_by)
}

/// Reads the invitations of a project, oldest first.
fn invitations(rows: &[Row]) -> Result<Vec<Invitation>, SqliteError> {
    let mut invitations = Vec::with_capacity(rows.len());
    for row in rows {
        let mut cells = after_project(row)?;
        let id = InvitationId::parse(&cells.text()?).ok_or(SqliteError::Malformed)?;
        cells.int()?;
        invitations.push(Invitation {
            expires_at_ms: cells.int()?,
            id,
            invitee: cells.int()?,
            invited_at_ms: cells.int()?,
            invited_by: cells.int()?,
        });
    }

    Ok(invitations)
}

/// Returns the row of `milestone` of the project `project`.
fn milestone_row(project: &str, milestone: &Milestone) -> Result<Row, SqliteError> {
    Ok(Row::new()
        .text(project)
        .int(milestone.number)
        .json(&milestone.acceptance_criteria)?
        .opt_int(milestone.closed_at_ms)
        .int(milestone.created_at_ms)
        .text(&milestone.created_by)
        .flag(milestone.criteria_confirmed)
        .json(&milestone.depends_on)?
        .opt_int(milestone.first_claimed_at_ms)
        .text(&milestone.goal)
        .int(milestone.position)
        .json(&milestone.status)?
        .text(&milestone.title)
        .int(milestone.updated_at_ms))
}

/// Reads the milestones of a project in the order of their numbers.
fn milestones(rows: &[Row]) -> Result<Vec<Milestone>, SqliteError> {
    let mut milestones = Vec::with_capacity(rows.len());
    for row in rows {
        let mut cells = after_project(row)?;
        let number = cells.int()?;
        let acceptance_criteria = cells.json()?;
        let closed_at_ms = cells.opt_int()?;
        let created_at_ms = cells.int()?;
        let created_by = cells.text()?;
        let criteria_confirmed = cells.flag()?;
        let depends_on = cells.json()?;
        let first_claimed_at_ms = cells.opt_int()?;
        let goal = cells.text()?;
        let position = cells.int()?;
        let status = cells.json()?;
        milestones.push(Milestone {
            acceptance_criteria,
            closed_at_ms,
            created_at_ms,
            created_by,
            criteria_confirmed,
            depends_on,
            first_claimed_at_ms,
            goal,
            number,
            position,
            status,
            title: cells.text()?,
            updated_at_ms: cells.int()?,
        });
    }

    Ok(milestones)
}

/// Returns the row of `task` of the project `project`.
fn task_row(project: &str, task: &Task) -> Result<Row, SqliteError> {
    Ok(Row::new()
        .text(project)
        .int(task.number)
        .json(&task.acceptance_criteria)?
        .opt_json(task.blocked.as_ref())?
        .text(&task.brief)
        .opt_int(task.closed_at_ms)
        .int(task.created_at_ms)
        .text(&task.created_by)
        .opt_int(task.created_by_github_id)
        .flag(task.criteria_confirmed)
        .opt_int(task.decided_seq)
        .opt_int(task.first_claimed_at_ms)
        .opt_int(task.follows_up)
        .opt_json(task.found_in.as_ref())?
        .opt_json(task.human_input.as_ref())?
        .opt_json(task.human_input_recorded.as_ref())?
        .json(&task.kind)?
        .int(task.milestone)
        .opt_text(task.repository.as_deref())
        .opt_text(task.result_url.as_deref())
        .opt_json(task.review.as_ref())?
        .opt_json(task.spike.as_ref())?
        .opt_json(task.spike_outcome.as_ref())?
        .text(status_name(task.status))
        .opt_text(task.summary.as_deref())
        .text(&task.title)
        .int(task.updated_at_ms))
}

/// Reads the tasks of a project in the order of their numbers.
fn tasks(rows: &[Row]) -> Result<Vec<Task>, SqliteError> {
    let mut tasks = Vec::with_capacity(rows.len());
    for row in rows {
        let mut cells = after_project(row)?;
        let number = cells.int()?;
        let acceptance_criteria = cells.json()?;
        let blocked = cells.opt_json()?;
        let brief = cells.text()?;
        let closed_at_ms = cells.opt_int()?;
        let created_at_ms = cells.int()?;
        let created_by = cells.text()?;
        let created_by_github_id = cells.opt_int()?;
        let criteria_confirmed = cells.flag()?;
        let decided_seq = cells.opt_int()?;
        let first_claimed_at_ms = cells.opt_int()?;
        let follows_up = cells.opt_int()?;
        let found_in = cells.opt_json()?;
        let human_input = cells.opt_json()?;
        let human_input_recorded = cells.opt_json()?;
        let kind = cells.json()?;
        let milestone = cells.int()?;
        let repository = cells.opt_text()?;
        let result_url = cells.opt_text()?;
        let review = cells.opt_json()?;
        let spike = cells.opt_json()?;
        let spike_outcome = cells.opt_json()?;
        let status = parse_status(&cells.text()?)?;
        tasks.push(Task {
            acceptance_criteria,
            blocked,
            brief,
            closed_at_ms,
            created_at_ms,
            created_by,
            created_by_github_id,
            criteria_confirmed,
            decided_seq,
            first_claimed_at_ms,
            follows_up,
            found_in,
            human_input,
            human_input_recorded,
            kind,
            milestone,
            number,
            repository,
            result_url,
            review,
            spike,
            spike_outcome,
            status,
            summary: cells.opt_text()?,
            title: cells.text()?,
            updated_at_ms: cells.int()?,
        });
    }

    Ok(tasks)
}

/// Returns the name a task's status is stored as.
fn status_name(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Open => "open",
        TaskStatus::Done => "done",
        TaskStatus::Canceled => "canceled",
    }
}

/// Returns the status a stored `name` spells.
fn parse_status(name: &str) -> Result<TaskStatus, SqliteError> {
    [TaskStatus::Open, TaskStatus::Done, TaskStatus::Canceled]
        .into_iter()
        .find(|status| status_name(*status) == name)
        .ok_or(SqliteError::Malformed)
}

/// Returns the row of the live claim `claim` of the task `number` of the
/// project `project`.
fn claim_row(project: &str, number: u64, claim: &LiveClaim) -> Row {
    Row::new()
        .text(project)
        .int(number)
        .int(claim.hold.account.github_id)
        .text(&claim.hold.account.github_login)
        .int(claim.hold.claimed_at_ms)
        .int(claim.hold.last_activity_at_ms)
        .opt_text(claim.hold.session.as_deref())
        .blob(claim.id_hash.as_bytes())
        .opt_text(claim.hold.worker.as_deref())
        .opt_int(claim.hold.held_until_ms)
}

/// Reads the live claims of a project by their tasks.
fn claims(rows: &[Row]) -> Result<HashMap<u64, LiveClaim>, SqliteError> {
    let mut claims = HashMap::with_capacity(rows.len());
    for row in rows {
        let mut cells = after_project(row)?;
        let number = cells.int()?;
        let github_id = cells.int()?;
        let github_login = cells.text()?;
        let claimed_at_ms = cells.int()?;
        let last_activity_at_ms = cells.int()?;
        let session = cells.opt_text()?;
        let id_hash = secret_hash(cells.blob()?)?;
        claims.insert(
            number,
            LiveClaim {
                hold: Hold {
                    account: Account {
                        github_id,
                        github_login,
                    },
                    claimed_at_ms,
                    last_activity_at_ms,
                    session,
                    worker: cells.opt_text()?,
                    held_until_ms: cells.opt_int()?,
                },
                id_hash,
            },
        );
    }

    Ok(claims)
}

/// Reads the dependencies of a project.
fn dependencies(rows: &[Row]) -> Result<BTreeSet<Edge>, SqliteError> {
    let mut edges = BTreeSet::new();
    for row in rows {
        let mut cells = after_project(row)?;
        let task = cells.int()?;
        edges.insert(Edge {
            depends_on: cells.int()?,
            task,
        });
    }

    Ok(edges)
}

/// Reads the links of a project's tasks, each task's in the order they were
/// added.
fn links(rows: &[Row]) -> Result<HashMap<u64, Vec<TaskLink>>, SqliteError> {
    let mut links: HashMap<u64, Vec<TaskLink>> = HashMap::new();
    for row in rows {
        let mut cells = after_project(row)?;
        let task = cells.int()?;
        cells.int()?;
        links.entry(task).or_default().push(cells.json()?);
    }

    Ok(links)
}

/// Reads the vectors of a project's tasks with the model that made each.
fn embeddings(rows: &[Row]) -> Result<HashMap<u64, (String, Vec<f32>)>, SqliteError> {
    let mut embeddings = HashMap::with_capacity(rows.len());
    for row in rows {
        let mut cells = after_project(row)?;
        let task = cells.int()?;
        let model = cells.text()?;
        embeddings.insert(task, (model, cells.vector()?));
    }

    Ok(embeddings)
}

/// Returns the row of `event` of the project `project`.
fn event_row(project: &str, event: &Event) -> Result<Row, SqliteError> {
    Ok(Row::new()
        .text(project)
        .int(event.seq)
        .text(&event.actor)
        .int(event.at_ms)
        .opt_text(event.body.as_deref())
        .json(&event.kind)?
        .opt_int(event.milestone)
        .opt_text(event.session.as_deref())
        .opt_int(event.task))
}

/// Reads the log of a project, oldest first.
fn events(rows: &[Row]) -> Result<Vec<Event>, SqliteError> {
    let mut events = Vec::with_capacity(rows.len());
    for row in rows {
        let mut cells = after_project(row)?;
        let seq = cells.int()?;
        let actor = cells.text()?;
        let at_ms = cells.int()?;
        let body = cells.opt_text()?;
        let kind = cells.json()?;
        events.push(Event {
            actor,
            at_ms,
            body,
            kind,
            milestone: cells.opt_int()?,
            seq,
            session: cells.opt_text()?,
            task: cells.opt_int()?,
        });
    }

    Ok(events)
}

/// Reads the standing decisions of a project in their order.
fn decisions(rows: &[Row]) -> Result<Vec<StandingDecision>, SqliteError> {
    rows.iter()
        .map(|row| {
            let mut cells = after_project(row)?;
            cells.text()?;
            cells.int()?;

            cells.json()
        })
        .collect()
}

/// Returns the row of the recorded decision `kept` of the project `project`.
/// The JSON is the decision as it was recorded; the event that ended it is
/// beside it.
fn decision_record_row(project: &str, kept: &KeptDecision) -> Result<Row, SqliteError> {
    let recorded = DecisionRecord {
        ended_seq: None,
        ..kept.record.clone()
    };
    let row = Row::new()
        .text(project)
        .int(recorded.seq)
        .json(&recorded)?
        .opt_int(kept.record.ended_seq);

    Ok(match &kept.embedding {
        Some((model, vector)) => row.text(model).vector(vector),
        None => row.opt_text(None).opt_text(None),
    })
}

/// Reads the recorded decisions of a project by `seq`.
fn decision_records(rows: &[Row]) -> Result<Vec<KeptDecision>, SqliteError> {
    let mut records = Vec::with_capacity(rows.len());
    for row in rows {
        let mut cells = after_project(row)?;
        cells.int()?;
        let recorded: DecisionRecord = cells.json()?;
        let ended_seq = cells.opt_int()?;
        let embedding = match cells.opt_text()? {
            Some(model) => Some((model, cells.vector()?)),
            None => None,
        };
        records.push(KeptDecision {
            embedding,
            record: DecisionRecord {
                ended_seq,
                ..recorded
            },
        });
    }

    Ok(records)
}

/// Reads the decision digests of a project.
fn digests(rows: &[Row]) -> Result<BTreeMap<DigestKey, Notice<DigestKey>>, SqliteError> {
    rows.iter()
        .map(|row| {
            let mut cells = after_project(row)?;
            let key = DigestKey {
                through_seq: cells.int()?,
            };

            Ok((
                key,
                Notice {
                    attempts: cells.int()?,
                    created_at_ms: cells.int()?,
                    due_at_ms: cells.int()?,
                    key,
                    outcome: cells
                        .opt_text()?
                        .map(|name| notice::parse_outcome(&name).ok_or(SqliteError::Malformed))
                        .transpose()?,
                    status: NoticeStatus::parse(&cells.text()?).ok_or(SqliteError::Malformed)?,
                    updated_at_ms: cells.int()?,
                },
            ))
        })
        .collect()
}

/// Reads the review records of a project in the order they were made.
fn review_records(rows: &[Row]) -> Result<Vec<ReviewRecord>, SqliteError> {
    rows.iter()
        .map(|row| {
            let mut cells = after_project(row)?;
            cells.int()?;
            cells.text()?;

            cells.json()
        })
        .collect()
}

/// Reads the review schedules of a project in the order of the lenses.
fn review_schedules(rows: &[Row]) -> Result<Vec<ReviewSchedule>, SqliteError> {
    rows.iter()
        .map(|row| {
            let mut cells = after_project(row)?;
            cells.text()?;
            cells.int()?;

            cells.json()
        })
        .collect()
}

/// Reads the ideas of a project in the order they were submitted.
fn ideas(rows: &[Row]) -> Result<Vec<Idea>, SqliteError> {
    rows.iter()
        .map(|row| {
            let mut cells = after_project(row)?;
            cells.text()?;
            cells.int()?;

            cells.json()
        })
        .collect()
}

/// Reads the runs that took a project's ideas by the idea's identifier.
fn runs(rows: &[Row]) -> Result<BTreeMap<String, IdeaRun>, SqliteError> {
    let mut runs = BTreeMap::new();
    for row in rows {
        let mut cells = after_project(row)?;
        let idea = cells.text()?;
        let since_ms = cells.int()?;
        let taken = u32::try_from(cells.int()?)
            .ok()
            .ok_or(SqliteError::Malformed)?;
        runs.insert(idea, IdeaRun { since_ms, taken });
    }

    Ok(runs)
}

/// Returns the row of `notice` of the project `project`.
fn notice_row(project: &str, notice: &Notice) -> Row {
    Row::new()
        .text(project)
        .int(notice.key.task)
        .int(notice.key.set_at_ms)
        .int(notice.attempts)
        .int(notice.created_at_ms)
        .int(notice.due_at_ms)
        .opt_text(notice.outcome.map(notice::outcome_name))
        .text(notice.status.as_str())
        .int(notice.updated_at_ms)
}

/// Reads the notices of a project.
fn notices(rows: &[Row]) -> Result<BTreeMap<NoticeKey, Notice>, SqliteError> {
    let mut notices = BTreeMap::new();
    for row in rows {
        let mut cells = after_project(row)?;
        let key = NoticeKey {
            task: cells.int()?,
            set_at_ms: cells.int()?,
        };
        let attempts = cells.int()?;
        let created_at_ms = cells.int()?;
        let due_at_ms = cells.int()?;
        let outcome = cells
            .opt_text()?
            .map(|name| notice::parse_outcome(&name).ok_or(SqliteError::Malformed))
            .transpose()?;
        let status = NoticeStatus::parse(&cells.text()?).ok_or(SqliteError::Malformed)?;
        notices.insert(
            key,
            Notice {
                attempts,
                created_at_ms,
                due_at_ms,
                key,
                outcome,
                status,
                updated_at_ms: cells.int()?,
            },
        );
    }

    Ok(notices)
}

/// Returns the row of the milestone-closed `notice` of the project `project`.
fn closure_row(project: &str, notice: &Notice<ClosureKey>) -> Row {
    Row::new()
        .text(project)
        .int(notice.key.milestone)
        .int(notice.key.closed_at_ms)
        .int(notice.attempts)
        .int(notice.created_at_ms)
        .int(notice.due_at_ms)
        .opt_text(notice.outcome.map(notice::outcome_name))
        .text(notice.status.as_str())
        .int(notice.updated_at_ms)
}

/// Reads the milestone-closed notices of a project.
fn closures(rows: &[Row]) -> Result<BTreeMap<ClosureKey, Notice<ClosureKey>>, SqliteError> {
    let mut closures = BTreeMap::new();
    for row in rows {
        let mut cells = after_project(row)?;
        let key = ClosureKey {
            milestone: cells.int()?,
            closed_at_ms: cells.int()?,
        };
        let attempts = cells.int()?;
        let created_at_ms = cells.int()?;
        let due_at_ms = cells.int()?;
        let outcome = cells
            .opt_text()?
            .map(|name| notice::parse_outcome(&name).ok_or(SqliteError::Malformed))
            .transpose()?;
        let status = NoticeStatus::parse(&cells.text()?).ok_or(SqliteError::Malformed)?;
        closures.insert(
            key,
            Notice {
                attempts,
                created_at_ms,
                due_at_ms,
                key,
                outcome,
                status,
                updated_at_ms: cells.int()?,
            },
        );
    }

    Ok(closures)
}

/// Returns the row of the stale-claim `notice` of the project `project`.
fn stale_notice_row(project: &str, notice: &Notice<StaleKey>) -> Row {
    Row::new()
        .text(project)
        .int(notice.key.task)
        .int(notice.key.quiet_since_ms)
        .flag(notice.key.reminder)
        .int(notice.attempts)
        .int(notice.created_at_ms)
        .int(notice.due_at_ms)
        .opt_text(notice.outcome.map(notice::outcome_name))
        .text(notice.status.as_str())
        .int(notice.updated_at_ms)
}

/// Returns the row of the wait `notice` of the project `project`.
fn wait_notice_row(project: &str, notice: &Notice<WaitKey>) -> Row {
    Row::new()
        .text(project)
        .int(notice.key.task)
        .int(notice.key.check_at_ms)
        .int(notice.key.recipient_github_id)
        .int(notice.attempts)
        .int(notice.created_at_ms)
        .int(notice.due_at_ms)
        .opt_text(notice.outcome.map(notice::outcome_name))
        .text(notice.status.as_str())
        .int(notice.updated_at_ms)
}

/// Reads the stale-claim notices of a project.
fn stale_notices(rows: &[Row]) -> Result<BTreeMap<StaleKey, Notice<StaleKey>>, SqliteError> {
    let mut stale = BTreeMap::new();
    for row in rows {
        let mut cells = after_project(row)?;
        let key = StaleKey {
            task: cells.int()?,
            quiet_since_ms: cells.int()?,
            reminder: cells.flag()?,
        };
        let attempts = cells.int()?;
        let created_at_ms = cells.int()?;
        let due_at_ms = cells.int()?;
        let outcome = cells
            .opt_text()?
            .map(|name| notice::parse_outcome(&name).ok_or(SqliteError::Malformed))
            .transpose()?;
        let status = NoticeStatus::parse(&cells.text()?).ok_or(SqliteError::Malformed)?;
        stale.insert(
            key,
            Notice {
                attempts,
                created_at_ms,
                due_at_ms,
                key,
                outcome,
                status,
                updated_at_ms: cells.int()?,
            },
        );
    }

    Ok(stale)
}

/// Reads the wait notices of a project.
fn wait_notices(rows: &[Row]) -> Result<BTreeMap<WaitKey, Notice<WaitKey>>, SqliteError> {
    rows.iter()
        .map(|row| {
            let mut cells = after_project(row)?;
            let key = WaitKey {
                task: cells.int()?,
                check_at_ms: cells.int()?,
                recipient_github_id: cells.int()?,
            };

            Ok((
                key,
                Notice {
                    attempts: cells.int()?,
                    created_at_ms: cells.int()?,
                    due_at_ms: cells.int()?,
                    key,
                    outcome: cells
                        .opt_text()?
                        .map(|name| notice::parse_outcome(&name).ok_or(SqliteError::Malformed))
                        .transpose()?,
                    status: NoticeStatus::parse(&cells.text()?).ok_or(SqliteError::Malformed)?,
                    updated_at_ms: cells.int()?,
                },
            ))
        })
        .collect()
}

/// Returns the row of `usage`, a report of the task `number` of the project
/// `project`.
fn usage_row(project: &str, number: u64, usage: &SourceUsage) -> Row {
    let report = &usage.report;
    let figures = &report.figures;

    Row::new()
        .text(project)
        .int(number)
        .int(usage.reporter.github_id)
        .text(&report.source)
        .text(&usage.reporter.github_login)
        .opt_text(report.label.as_deref())
        .opt_int(figures.input_tokens)
        .opt_int(figures.cached_input_tokens)
        .opt_int(figures.output_tokens)
        .opt_int(figures.active_seconds)
        .opt_int(figures.cpu_seconds)
        .opt_int(figures.memory_gb_seconds)
        .opt_text(report.model.as_deref())
        .opt_text(report.measured_by.as_deref())
        .opt_text(report.basis.map(Basis::as_str))
        .opt_int(report.as_of_ms)
        .int(usage.reported_at_ms)
}

/// Reads the reports of the usage of a project's tasks by their tasks, each
/// task's in the order of the rows.
fn usage(rows: &[Row]) -> Result<BTreeMap<u64, Vec<SourceUsage>>, SqliteError> {
    let mut usage: BTreeMap<u64, Vec<SourceUsage>> = BTreeMap::new();
    for row in rows {
        let mut cells = after_project(row)?;
        let task = cells.int()?;
        let github_id = cells.int()?;
        let source = cells.text()?;
        let github_login = cells.text()?;
        let label = cells.opt_text()?;
        let input_tokens = cells.opt_int()?;
        let cached_input_tokens = cells.opt_int()?;
        let output_tokens = cells.opt_int()?;
        let active_seconds = cells.opt_int()?;
        let cpu_seconds = cells.opt_int()?;
        let memory_gb_seconds = cells.opt_int()?;
        let model = cells.opt_text()?;
        let measured_by = cells.opt_text()?;
        let basis = cells
            .opt_text()?
            .map(|name| Basis::parse(&name).ok_or(SqliteError::Malformed))
            .transpose()?;
        let as_of_ms = cells.opt_int()?;
        usage.entry(task).or_default().push(SourceUsage {
            report: UsageReport {
                as_of_ms,
                basis,
                figures: Figures {
                    active_seconds,
                    cached_input_tokens,
                    cpu_seconds,
                    input_tokens,
                    memory_gb_seconds,
                    output_tokens,
                },
                label,
                measured_by,
                model,
                source,
            },
            reported_at_ms: cells.int()?,
            reporter: Actor {
                github_id,
                github_login,
            },
        });
    }

    Ok(usage)
}

/// Reads a worker and its key, the account and the lowercase of its name,
/// from its row.
fn worker(row: &Row) -> Result<((u64, String), Reported), SqliteError> {
    let mut cells = row.cells();
    let github_id = cells.int()?;
    let name_key = cells.text()?;
    let cores = u32::try_from(cells.int()?)
        .ok()
        .ok_or(SqliteError::Malformed)?;
    let disk_floor_gb = cells.opt_int()?;
    let disk_free_gb = cells.int()?;
    let disk_total_gb = cells.int()?;
    let loads: [f64; 3] = [cells.json()?, cells.json()?, cells.json()?];
    let max_slots = u32::try_from(cells.int()?)
        .ok()
        .ok_or(SqliteError::Malformed)?;
    let memory_pressure = MemoryPressure::parse(&cells.text()?).ok_or(SqliteError::Malformed)?;
    let name = cells.text()?;
    let pool = cells.text()?;
    let repositories = cells.json()?;
    let reported_at_ms = cells.int()?;

    Ok((
        (github_id, name_key),
        Reported {
            report: WorkerReport {
                cores,
                disk_floor_gb,
                disk_free_gb,
                disk_total_gb,
                load_1m: loads[0],
                load_5m: loads[1],
                load_15m: loads[2],
                max_slots,
                memory_pressure,
                name,
                pool,
                repositories,
            },
            reported_at_ms,
        },
    ))
}

/// Reads a token and the hash of its secret from its row.
fn token(row: &Row) -> Result<(SecretHash, Token), SqliteError> {
    let mut cells = row.cells();
    let hash = secret_hash(cells.blob()?)?;
    let github_id = cells.int()?;
    let github_login = cells.text()?;
    let created_at_ms = cells.int()?;
    let expires_at_ms = cells.opt_int()?;
    let id = cells.text()?;
    let last_used_at_ms = cells.opt_int()?;
    let name = cells.text()?;
    let project_key = cells
        .opt_text()?
        .map(|key| ProjectKey::parse(&key).ok().ok_or(SqliteError::Malformed))
        .transpose()?;

    Ok((
        hash,
        Token {
            account: Account {
                github_id,
                github_login,
            },
            created_at_ms,
            expires_at_ms,
            id,
            last_used_at_ms,
            name,
            project_key,
        },
    ))
}

/// Returns the hash that `bytes` hold.
fn secret_hash(bytes: Vec<u8>) -> Result<SecretHash, SqliteError> {
    <[u8; 32]>::try_from(bytes)
        .ok()
        .map(SecretHash::from_bytes)
        .ok_or(SqliteError::Malformed)
}

/// Returns the reader of a project row's cells after the project's key.
fn after_project(row: &Row) -> Result<Cells<'_>, SqliteError> {
    let mut cells = row.cells();
    cells.text()?;

    Ok(cells)
}

#[cfg(test)]
#[path = "ledger_test.rs"]
mod tests;
