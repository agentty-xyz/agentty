//! Migrating data the earlier schemas hold: every project gets an owner,
//! every task tree becomes a milestone with its tasks, every task follows up
//! nothing, every project but `agentty` is deleted with its rows, every task
//! ends up under a milestone, every milestone depends on nothing, every project
//! gets its owner as its member, every project's repository becomes the first
//! it lists, every task and milestone starts with no acceptance criteria and
//! none confirmed, every task starts with no forecast and no recorded input,
//! and no other row is lost or loses its project.

use ag_sync_types::model::EventKind;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, Executor, PgConnection};

use super::database_test::database_test;
use crate::BoxError;
use crate::domain::account::Account;
use crate::domain::milestone::MilestoneDraft;
use crate::domain::project::{Project, ProjectAccess, ProjectId, ProjectKey};
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::domain::task::Staleness;
use crate::service::test_support::STALE_AFTER_MS;
use crate::store::contract::support_test::{TestResult, cancellation, new_milestone, new_task};
use crate::store::postgres::PostgresStore;
use crate::store::postgres::failure::DatabaseFailure;
use crate::store::postgres::store::MIGRATOR;
use crate::store::{MilestoneLimits, NewMilestone, NewTask, Seed, Store};

/// Rows the first schema allows, covering every way a project is
/// attributed:
///
/// - `agentty`: its first event (seq 1, stored after seq 2) is by `renamed`,
///   whose identifier was 200 on a token and later 201 on a claim, so 201.
/// - `beta`: its first actor `MONA` matches `Mona` (300, a token) and `mona`
///   (301, a later claim) without regard to case, so 301.
/// - `gamma`: its first actor `Hubot` matches only `hubot` (400), so 400.
/// - `delta`: no event at all, so the oldest token's account, 500.
/// - `epsilon`: its first actor `ghost` is in neither table, so 500.
/// - `zeta`: `tied` has a claim (600) and a token (601) at one time, so the
///   larger, 601.
const WITH_TOKENS: &str = "
    INSERT INTO projects (key, name, repository, created_at_ms, next_task_number, next_event_seq)
    VALUES
        ('agentty', 'Alpha', 'github.com/o/alpha', 1, 3, 4),
        ('beta', 'Beta', NULL, 2, 2, 2),
        ('gamma', 'Gamma', NULL, 3, 2, 2),
        ('delta', 'Delta', NULL, 4, 1, 1),
        ('epsilon', 'Epsilon', NULL, 5, 2, 2),
        ('zeta', 'Zeta', NULL, 6, 2, 2);
    INSERT INTO tasks (project_key, number, parent, title, brief, status, created_by,
        created_at_ms, updated_at_ms)
    VALUES
        ('agentty', 1, NULL, 'Parent', '', 'open', 'renamed', 10, 25),
        ('agentty', 2, 1, 'Child', '', 'open', 'octocat', 11, 15),
        ('beta', 1, NULL, 'Beta task', '', 'open', 'MONA', 12, 40),
        ('gamma', 1, NULL, 'Gamma task', '', 'open', 'Hubot', 13, 13),
        ('epsilon', 1, NULL, 'Epsilon task', '', 'open', 'ghost', 14, 14),
        ('zeta', 1, NULL, 'Zeta task', '', 'open', 'tied', 15, 55);
    INSERT INTO events (project_key, seq, task_number, kind, actor, session, body, at_ms)
    VALUES
        ('agentty', 2, 2, 'task_created', 'octocat', NULL, NULL, 11),
        ('agentty', 1, 1, 'task_created', 'renamed', NULL, NULL, 10),
        ('agentty', 3, 2, 'task_claimed', 'octocat', 'studio', NULL, 15),
        ('beta', 1, 1, 'task_created', 'MONA', NULL, NULL, 12),
        ('gamma', 1, 1, 'task_created', 'Hubot', NULL, NULL, 13),
        ('epsilon', 1, 1, 'task_created', 'ghost', NULL, NULL, 14),
        ('zeta', 1, 1, 'task_created', 'tied', NULL, NULL, 15);
    INSERT INTO claims (project_key, task_number, id_hash, github_id, github_login, session,
        claimed_at_ms, last_activity_at_ms, ended_at_ms)
    VALUES
        ('agentty', 2, sha256('clm_alpha'), 100, 'octocat', 'studio', 15, 15, NULL),
        ('agentty', 1, sha256('clm_renamed'), 201, 'renamed', NULL, 20, 20, 25),
        ('beta', 1, sha256('clm_mona'), 301, 'mona', NULL, 40, 40, NULL),
        ('zeta', 1, sha256('clm_tied'), 600, 'tied', NULL, 50, 50, 55);
    INSERT INTO tokens (hash, id, github_id, github_login, name, created_at_ms)
    VALUES
        (sha256('ags_first'), 'tok_first', 500, 'first-admin', 'first', 1),
        (sha256('ags_renamed'), 'tok_renamed', 200, 'renamed', 'old', 5),
        (sha256('ags_octocat'), 'tok_octocat', 100, 'octocat', 'laptop', 10),
        (sha256('ags_mona'), 'tok_mona', 300, 'Mona', 'mona', 30),
        (sha256('ags_hubot'), 'tok_hubot', 400, 'hubot', 'hubot', 35),
        (sha256('ags_tied'), 'tok_tied', 601, 'tied', 'tied', 50);
";

/// Rows without a single token:
///
/// - `orphan`: no event, and no token to fall back on, so owner 0.
/// - `agentty`: its first actor `nobody` is in neither table, so owner 0.
/// - `solo`: its first actor `Solo` matches the claim of `solo` (700), so 700
///   without any token.
const WITHOUT_TOKENS: &str = "
    INSERT INTO projects (key, name, created_at_ms, next_task_number, next_event_seq)
    VALUES ('orphan', 'Orphan', 1, 1, 1), ('agentty', 'Lost', 2, 2, 2), ('solo', 'Solo', 3, 2, 3);
    INSERT INTO tasks (project_key, number, title, brief, status, created_by, created_at_ms,
        updated_at_ms, closed_at_ms, summary)
    VALUES
        ('agentty', 1, 'Lost task', '', 'canceled', 'nobody', 1, 2, 2, NULL),
        ('solo', 1, 'Solo task', '', 'done', 'Solo', 1, 3, 3, 'Done');
    INSERT INTO events (project_key, seq, task_number, kind, actor, body, at_ms)
    VALUES
        ('agentty', 1, 1, 'task_created', 'nobody', NULL, 1),
        ('solo', 1, 1, 'task_created', 'Solo', NULL, 1),
        ('solo', 2, 1, 'task_finished', 'solo', 'Done', 3);
    INSERT INTO claims (project_key, task_number, id_hash, github_id, github_login,
        claimed_at_ms, last_activity_at_ms, ended_at_ms)
    VALUES ('solo', 1, sha256('clm_solo'), 700, 'solo', 2, 2, 3);
";

/// Applies the first migration only, stores `rows`, and closes the pool.
async fn first_schema_with(options: &PgConnectOptions, rows: &'static str) -> TestResult {
    schema_with(options, 1, rows).await
}

/// Applies the migrations up to `version` only, stores `rows`, and closes
/// the pool.
async fn schema_with(options: &PgConnectOptions, version: i64, rows: &'static str) -> TestResult {
    let pool = PgPoolOptions::new().connect_with(options.clone()).await?;
    MIGRATOR
        .run_to(version, &pool)
        .await
        .map_err(|error| -> BoxError { Box::new(error) })?;
    pool.execute(rows).await?;
    pool.close().await;

    Ok(())
}

/// Applies the migrations up to 13, the last before projects had members,
/// then gives every project whose key an older project has the key
/// `<key>-<owner>`, as an operator does before keys become unique across
/// accounts, so rows from before then that share keys migrate on.
async fn rekey_shared_keys(options: &PgConnectOptions) -> TestResult {
    let pool = PgPoolOptions::new().connect_with(options.clone()).await?;
    MIGRATOR
        .run_to(13, &pool)
        .await
        .map_err(|error| -> BoxError { Box::new(error) })?;
    pool.execute(
        "UPDATE projects SET key = key || '-' || owner_github_id WHERE id NOT IN (SELECT min(id) \
         FROM projects GROUP BY key)",
    )
    .await?;
    pool.close().await;

    Ok(())
}

/// Applies the migrations up to 10, the last before every task needs a
/// milestone, then files each open task under no milestone under a new
/// open milestone `Filed` of its project, as an operator does before
/// starting Sync again. Appends no event.
async fn file_open_tasks(options: &PgConnectOptions) -> TestResult {
    let pool = PgPoolOptions::new().connect_with(options.clone()).await?;
    MIGRATOR
        .run_to(10, &pool)
        .await
        .map_err(|error| -> BoxError { Box::new(error) })?;
    pool.execute(
        "INSERT INTO milestones (project_id, number, title, goal, status, created_by, \
         created_at_ms, updated_at_ms) SELECT p.id, p.next_milestone_number, 'Filed', 'Filed by \
         hand.', 'open', 'ops', 0, 0 FROM projects p WHERE EXISTS (SELECT 1 FROM tasks t WHERE \
         t.project_id = p.id AND t.status = 'open' AND t.milestone_id IS NULL);
         UPDATE tasks t SET milestone_id = m.id FROM projects p JOIN milestones m ON m.project_id \
         = p.id AND m.number = p.next_milestone_number WHERE t.project_id = p.id AND t.status = \
         'open' AND t.milestone_id IS NULL;
         UPDATE projects p SET next_milestone_number = p.next_milestone_number + 1 WHERE EXISTS \
         (SELECT 1 FROM milestones m WHERE m.project_id = p.id AND m.number = \
         p.next_milestone_number);",
    )
    .await?;
    pool.close().await;

    Ok(())
}

/// Returns how many rows each table holds, in the order of the first
/// schema's tables.
async fn row_counts(connection: &mut PgConnection) -> Result<[i64; 5], sqlx::Error> {
    let (projects, tasks, claims, events, tokens) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM projects), (SELECT count(*) FROM tasks), (SELECT count(*) \
         FROM claims), (SELECT count(*) FROM events), (SELECT count(*) FROM tokens)",
    )
    .fetch_one(connection)
    .await?;

    Ok([projects, tasks, claims, events, tokens])
}

/// Returns every project's key and owner, by key.
async fn owners(connection: &mut PgConnection) -> Result<Vec<(String, i64)>, sqlx::Error> {
    sqlx::query_as("SELECT key, owner_github_id FROM projects ORDER BY key")
        .fetch_all(connection)
        .await
}

fn owned(key: &str, owner: u64) -> TestResult<ProjectAccess> {
    Ok(ProjectAccess {
        member: owner,
        project: ProjectId {
            key: ProjectKey::parse(key)?,
            owner,
        },
    })
}

database_test! {
async fn every_project_goes_to_its_creator_or_the_oldest_token_and_keeps_its_rows(options) -> TestResult {
    // Arrange
    first_schema_with(&options, WITH_TOKENS).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let before = row_counts(&mut connection).await?;

    // Act: migrate to version 10 and read every project's rows there, before
    // the deletion of every project but `agentty`, then start the store.
    file_open_tasks(&options).await?;
    let after = row_counts(&mut connection).await?;
    let owners = owners(&mut connection).await?;
    let tasks: Vec<(String, i64, Option<i64>)> = sqlx::query_as(
        "SELECT p.key, t.number, m.number FROM tasks t JOIN projects p ON p.id = t.project_id \
         LEFT JOIN milestones m ON m.id = t.milestone_id ORDER BY p.key, t.number",
    )
    .fetch_all(&mut connection)
    .await?;
    let claims: Vec<(String, i64, i64, Option<i64>)> = sqlx::query_as(
        "SELECT p.key, c.task_number, c.github_id, c.ended_at_ms FROM claims c JOIN projects p ON \
         p.id = c.project_id ORDER BY p.key, c.claimed_at_ms",
    )
    .fetch_all(&mut connection)
    .await?;
    let events: Vec<(String, i64, i64, String)> = sqlx::query_as(
        "SELECT p.key, e.seq, e.task_number, e.actor FROM events e JOIN projects p ON p.id = \
         e.project_id ORDER BY p.key, e.seq",
    )
    .fetch_all(&mut connection)
    .await?;
    let store = PostgresStore::connect_with(options.clone()).await?;
    let agentty = owned("agentty", 201)?;
    let staleness = Staleness {
        now_ms: 16,
        stale_after_ms: STALE_AFTER_MS,
    };
    let listed = store.list_projects(201, staleness).await?;
    let child = store.task(&agentty, 2, None).await?;
    let unattributed = store
        .find_project(500, &ProjectKey::parse("agentty")?)
        .await?;
    let next = store
        .create_task(
            &agentty,
            NewTask {
                repository: Some("o/alpha".to_owned()),
                ..new_task("Next")?
            },
        )
        .await?;
    let noted = store
        .add_note(
            &agentty,
            2,
            SecretHash::of("clm_alpha"),
            &child
                .entry
                .hold
                .clone()
                .map(|hold| hold.account)
                .ok_or_else(|| SyncError::Internal("no holder".into()))?,
            "Kept".to_owned(),
            17,
        )
        .await?;
    store.close().await;
    let remaining = row_counts(&mut connection).await?;
    let remaining_owners = self::owners(&mut connection).await?;

    // Assert
    assert_eq!(before, [6, 6, 4, 7, 6]);
    assert_eq!(after, before);
    assert_eq!(
        remaining,
        [1, 3, 2, 5, 6],
        "only `agentty` stays, with every token"
    );
    assert_eq!(remaining_owners, [("agentty".to_owned(), 201)]);
    let expected: Vec<(String, i64)> = [
        ("agentty", 201),
        ("beta", 301),
        ("delta", 500),
        ("epsilon", 500),
        ("gamma", 400),
        ("zeta", 601),
    ]
    .into_iter()
    .map(|(key, owner)| (key.to_owned(), owner))
    .collect();
    assert_eq!(owners, expected);
    let expected: Vec<(String, i64, Option<i64>)> = [
        ("agentty", 1, Some(1)),
        ("agentty", 2, Some(1)),
        ("beta", 1, Some(1)),
        ("epsilon", 1, Some(1)),
        ("gamma", 1, Some(1)),
        ("zeta", 1, Some(1)),
    ]
    .into_iter()
    .map(|(key, number, milestone)| (key.to_owned(), number, milestone))
    .collect();
    assert_eq!(tasks, expected);
    let expected: Vec<(String, i64, i64, Option<i64>)> = [
        ("agentty", 2, 100, None),
        ("agentty", 1, 201, Some(25)),
        ("beta", 1, 301, None),
        ("zeta", 1, 600, Some(55)),
    ]
    .into_iter()
    .map(|(key, number, github_id, ended)| (key.to_owned(), number, github_id, ended))
    .collect();
    assert_eq!(claims, expected);
    let expected: Vec<(String, i64, i64, String)> = [
        ("agentty", 1, 1, "renamed"),
        ("agentty", 2, 2, "octocat"),
        ("agentty", 3, 2, "octocat"),
        ("beta", 1, 1, "MONA"),
        ("epsilon", 1, 1, "ghost"),
        ("gamma", 1, 1, "Hubot"),
        ("zeta", 1, 1, "tied"),
    ]
    .into_iter()
    .map(|(key, seq, task, actor)| (key.to_owned(), seq, task, actor.to_owned()))
    .collect();
    assert_eq!(events, expected);
    let keys: Vec<&str> = listed
        .iter()
        .map(|listed| listed.project.id.key.as_str())
        .collect();
    assert_eq!(keys, ["agentty"]);
    assert_eq!(
        listed[0].project.repositories,
        ["o/alpha"],
        "its repository became the first it lists"
    );
    assert_eq!(listed[0].counts.in_progress, 1);
    assert_eq!(listed[0].counts.unclaimed, 1);
    assert_eq!(child.milestone.title, "Parent");
    assert_eq!(child.events.len(), 2);
    assert_eq!(
        child.entry.hold.map(|hold| hold.account.github_id),
        Some(100)
    );
    assert_eq!(unattributed, None);
    assert_eq!(next.task.number, 3);
    assert_eq!(noted, 5);

    Ok(())
}
}

database_test! {
async fn without_any_token_an_unattributed_project_is_kept_with_owner_zero(options) -> TestResult {
    // Arrange
    first_schema_with(&options, WITHOUT_TOKENS).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let before = row_counts(&mut connection).await?;

    // Act: migrate to version 10 and read every project there, before the
    // deletion of every project but `agentty`, then start the store.
    file_open_tasks(&options).await?;
    let after = row_counts(&mut connection).await?;
    let owners = owners(&mut connection).await?;
    let solo: (Option<String>, i64) = sqlx::query_as(
        "SELECT t.summary, (SELECT count(*) FROM events e WHERE e.project_id = t.project_id AND \
         e.task_number = t.number) FROM tasks t JOIN projects p ON p.id = t.project_id WHERE \
         p.key = 'solo' AND p.owner_github_id = 700 AND t.number = 1",
    )
    .fetch_one(&mut connection)
    .await?;
    let store = PostgresStore::connect_with(options.clone()).await?;
    let lost = store.task(&owned("agentty", 0)?, 1, None).await?;
    store.close().await;

    // Assert
    assert_eq!(before, [3, 2, 1, 3, 0]);
    assert_eq!(after, before);
    let expected: Vec<(String, i64)> = [("agentty", 0), ("orphan", 0), ("solo", 700)]
        .into_iter()
        .map(|(key, owner)| (key.to_owned(), owner))
        .collect();
    assert_eq!(owners, expected);
    assert_eq!(lost.entry.task.title, "Lost task");
    assert_eq!(lost.events.len(), 1);
    assert_eq!(solo, (Some("Done".to_owned()), 2));

    Ok(())
}
}

/// Rows the schema with task parents allows, for the milestones migration:
///
/// - `web`: task 1, open and held, is the top of a tree three levels deep (1 >
///   2 > 4 > 5, and 1 > 3), with a done and a canceled task in it; task 6,
///   done, has the held, open child 7, so its milestone stays open; task 8,
///   canceled, has the canceled child 9, so its milestone is canceled; and task
///   10 has no parent and no children.
/// - `api`: task 1 has the children 2 and 3, and task 4 stands alone, so its
///   milestones count from 1 again.
/// - `flat`: no task has a parent, so it gets no milestone.
/// - `left` and `right`: the same task numbers in the same trees, `1 > 2` and
///   `3 > 4 > 5`, so a join that loses the project files one project's tasks
///   under the other's milestones. In `left`, tree 1 is all done and tree 3 has
///   an open task under a canceled top; in `right`, tree 1 has an open top and
///   tree 3 is all closed under a done top.
const WITH_PARENTS: &str = include_str!("migration_test_with_parents.sql");

/// A milestone row: its project's key, number, title, goal, status,
/// creator, and times.
type MilestoneRow = (
    String,
    i64,
    String,
    String,
    String,
    String,
    i64,
    i64,
    Option<i64>,
);

/// An event row: its project, `seq`, task, milestone, kind, actor, session,
/// body, and time.
type EventRow = (
    i64,
    i64,
    Option<i64>,
    Option<i64>,
    String,
    String,
    Option<String>,
    Option<String>,
    i64,
);

/// A claim row: its project, task, hash, account, session, and times.
type ClaimRow = (
    i64,
    i64,
    Vec<u8>,
    i64,
    Option<String>,
    i64,
    i64,
    Option<i64>,
);

/// Returns every event, by project and `seq`, with the number of the
/// milestone it names, if any, when that milestone is the event's project's.
async fn event_rows(connection: &mut PgConnection, milestones: bool) -> TestResult<Vec<EventRow>> {
    let statement = if milestones {
        "SELECT e.project_id, e.seq, e.task_number, m.number, e.kind, e.actor, e.session, e.body, \
         e.at_ms FROM events e LEFT JOIN milestones m ON m.id = e.milestone_id AND m.project_id = \
         e.project_id ORDER BY e.project_id, e.seq"
    } else {
        "SELECT project_id, seq, task_number, NULL::BIGINT, kind, actor, session, body, at_ms FROM \
         events ORDER BY project_id, seq"
    };

    Ok(sqlx::query_as(statement).fetch_all(connection).await?)
}

/// Returns every claim, by project, task, and when it was taken.
async fn claim_rows(connection: &mut PgConnection) -> TestResult<Vec<ClaimRow>> {
    Ok(sqlx::query_as(
        "SELECT project_id, task_number, id_hash, github_id, session, claimed_at_ms, \
         last_activity_at_ms, ended_at_ms FROM claims ORDER BY project_id, task_number, \
         claimed_at_ms",
    )
    .fetch_all(connection)
    .await?)
}

database_test! {
async fn every_task_tree_becomes_a_milestone_with_all_its_tasks_and_history(options) -> TestResult {
    // Arrange
    schema_with(&options, 2, WITH_PARENTS).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let before = row_counts(&mut connection).await?;
    let events_before = event_rows(&mut connection, false).await?;
    let claims_before = claim_rows(&mut connection).await?;
    let tasks_before: Vec<(i64, i64, String, String, String, i64, i64)> = sqlx::query_as(
        "SELECT project_id, number, title, brief, status, created_at_ms, updated_at_ms FROM tasks \
         ORDER BY project_id, number",
    )
    .fetch_all(&mut connection)
    .await?;

    // Act: migrate to the milestones schema and read what it made, then
    // file the open tasks it left under none and start the store.
    let pool = PgPoolOptions::new().connect_with(options.clone()).await?;
    MIGRATOR
        .run_to(3, &pool)
        .await
        .map_err(|error| -> BoxError { Box::new(error) })?;
    pool.close().await;
    let after = row_counts(&mut connection).await?;
    let events_after = event_rows(&mut connection, true).await?;
    let claims_after = claim_rows(&mut connection).await?;
    let tasks_after: Vec<(i64, i64, String, String, String, i64, i64)> = sqlx::query_as(
        "SELECT project_id, number, title, brief, status, created_at_ms, updated_at_ms FROM tasks \
         ORDER BY project_id, number",
    )
    .fetch_all(&mut connection)
    .await?;
    let filed: Vec<(String, i64, Option<String>, Option<i64>)> = sqlx::query_as(
        "SELECT p.name, t.number, mp.name, m.number FROM tasks t JOIN projects p ON p.id = \
         t.project_id LEFT JOIN milestones m ON m.id = t.milestone_id LEFT JOIN projects mp ON \
         mp.id = m.project_id ORDER BY p.id, t.number",
    )
    .fetch_all(&mut connection)
    .await?;
    let milestones: Vec<MilestoneRow> = sqlx::query_as(
        "SELECT p.name, m.number, m.title, m.goal, m.status, m.created_by, m.created_at_ms, \
         m.updated_at_ms, m.closed_at_ms FROM milestones m JOIN projects p ON p.id = m.project_id \
         ORDER BY p.id, m.number",
    )
    .fetch_all(&mut connection)
    .await?;
    let parent_columns: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.columns WHERE table_name = 'tasks' AND \
         column_name = 'parent'",
    )
    .fetch_one(&mut connection)
    .await?;
    let foreign = sqlx::query(
        "UPDATE tasks SET milestone_id = (SELECT m.id FROM milestones m JOIN projects p ON p.id = \
         m.project_id WHERE p.id = 1 AND m.number = 1) WHERE project_id = 2 AND number = 4",
    )
    .execute(&mut connection)
    .await
    .err()
    .and_then(sqlx::Error::into_database_error)
    .and_then(|error| error.code().map(std::borrow::Cow::into_owned));
    file_open_tasks(&options).await?;
    rekey_shared_keys(&options).await?;
    let store = PostgresStore::connect_with(options.clone()).await?;
    let agentty = owned("agentty", 7)?;
    let staleness = Staleness {
        now_ms: 41,
        stale_after_ms: STALE_AFTER_MS,
    };
    let listed = store.overview(&agentty, 0, 0, staleness).await?.milestones;
    let deepest = store.task(&agentty, 5, None).await?;
    let search = store
        .milestone(&agentty, 2, MilestoneLimits::ANSWER, staleness)
        .await?;
    let next = store
        .create_milestone(&agentty, new_milestone("Next")?)
        .await?;
    let flat_next = store
        .create_milestone(&owned("agentty-8", 8)?, new_milestone("First")?)
        .await?;
    let latest = store.changes(&agentty, 12, 10).await?;
    store.close().await;

    // Assert
    assert_eq!(before, [5, 25, 3, 27, 0]);
    assert_eq!(after, before);
    assert_eq!(tasks_after, tasks_before);
    assert_eq!(claims_after, claims_before);
    assert_eq!(events_after, events_before, "every event is kept as it was");
    let in_own = |key: &str, number: i64, milestone: Option<i64>| {
        (
            key.to_owned(),
            number,
            milestone.map(|_| key.to_owned()),
            milestone,
        )
    };
    let expected: Vec<(String, i64, Option<String>, Option<i64>)> = [
        ("Web", 1, Some(1)),
        ("Web", 2, Some(1)),
        ("Web", 3, Some(1)),
        ("Web", 4, Some(1)),
        ("Web", 5, Some(1)),
        ("Web", 6, Some(2)),
        ("Web", 7, Some(2)),
        ("Web", 8, Some(3)),
        ("Web", 9, Some(3)),
        ("Web", 10, None),
        ("API", 1, Some(1)),
        ("API", 2, Some(1)),
        ("API", 3, Some(1)),
        ("API", 4, None),
        ("Flat", 1, None),
        ("Left", 1, Some(1)),
        ("Left", 2, Some(1)),
        ("Left", 3, Some(2)),
        ("Left", 4, Some(2)),
        ("Left", 5, Some(2)),
        ("Right", 1, Some(1)),
        ("Right", 2, Some(1)),
        ("Right", 3, Some(2)),
        ("Right", 4, Some(2)),
        ("Right", 5, Some(2)),
    ]
    .into_iter()
    .map(|(key, number, milestone)| in_own(key, number, milestone))
    .collect();
    assert_eq!(filed, expected);
    let row = |key: &str,
               number: i64,
               title: &str,
               goal: &str,
               status: &str,
               creator: &str,
               times: (i64, i64, Option<i64>)| {
        (
            key.to_owned(),
            number,
            title.to_owned(),
            goal.to_owned(),
            status.to_owned(),
            creator.to_owned(),
            times.0,
            times.1,
            times.2,
        )
    };
    assert_eq!(
        milestones,
        [
            row(
                "Web",
                1,
                "Board",
                "Draw the board.\nDone when it shows.",
                "open",
                "ada",
                (10, 40, None)
            ),
            row(
                "Web",
                2,
                "Search",
                "Rank tasks.",
                "open",
                "cass",
                (15, 32, None)
            ),
            row(
                "Web",
                3,
                "Login",
                "Sign in.",
                "canceled",
                "ada",
                (17, 34, Some(34))
            ),
            row(
                "API",
                1,
                "Tokens",
                "Issue tokens.",
                "open",
                "ada",
                (20, 20, None)
            ),
            row("Left", 1, "Left one", "", "done", "ada", (30, 41, Some(41))),
            row("Left", 2, "Left three", "", "open", "ada", (32, 42, None)),
            row("Right", 1, "Right one", "", "open", "cass", (50, 50, None)),
            row(
                "Right",
                2,
                "Right three",
                "",
                "done",
                "cass",
                (52, 62, Some(62))
            ),
        ]
    );
    assert_eq!(parent_columns, 0);
    assert_eq!(foreign, Some("23503".to_owned()), "{foreign:?}");
    let counts: Vec<(u64, u64, u64, u64, u64)> = listed
        .iter()
        .map(|entry| {
            let counts = entry.counts;
            (
                counts.in_progress,
                counts.unclaimed,
                counts.done,
                counts.canceled,
                counts.closed,
            )
        })
        .collect();
    assert_eq!(
        counts,
        [
            (1, 2, 1, 1, 2),
            (1, 0, 1, 0, 1),
            (0, 0, 0, 2, 2),
            (0, 1, 0, 0, 0)
        ]
    );
    assert_eq!(deepest.milestone.number, 1);
    let search_tasks: Vec<u64> = search.tasks.iter().map(|entry| entry.task.number).collect();
    assert_eq!(search_tasks, [7, 6], "open tasks first");
    assert!(search.events.is_empty(), "the migration appends no event");
    assert_eq!(next.number, 5);
    assert_eq!(flat_next.number, 2);
    let appended: Vec<u64> = latest.events.iter().map(|event| event.seq).collect();
    assert_eq!(appended, [13], "the next event follows the kept ones");

    Ok(())
}
}

/// Rows the milestones schema allows: the `agentty` projects of the
/// accounts 7 and 8, each with its milestone M1 and tasks under it, and their
/// events.
const BEFORE_DEPENDENCIES: &str = "
    INSERT INTO projects (owner_github_id, key, name, created_at_ms, next_task_number,
        next_event_seq, next_milestone_number)
    VALUES (7, 'agentty', 'Web', 1, 3, 3, 2), (8, 'agentty', 'Api', 1, 2, 2, 2);
    INSERT INTO milestones (project_id, number, title, goal, status, created_by, created_at_ms,
        updated_at_ms)
    SELECT id, 1, 'Ship', '', 'open', 'ada', 1, 1 FROM projects;
    INSERT INTO tasks (project_id, number, title, brief, status, created_by, created_at_ms,
        updated_at_ms, milestone_id)
    SELECT p.id, t.number, t.title, '', 'open', 'ada', 1, 1, m.id
    FROM (VALUES (7, 1, 'One'), (7, 2, 'Two'), (8, 1, 'Other'))
        AS t (owner, number, title)
    JOIN projects p ON p.owner_github_id = t.owner
    JOIN milestones m ON m.project_id = p.id;
    INSERT INTO events (project_id, seq, task_number, kind, actor, at_ms)
    SELECT p.id, t.number, t.number, 'task_created', 'ada', 1
    FROM (VALUES (7, 1), (7, 2), (8, 1)) AS t (owner, number)
    JOIN projects p ON p.owner_github_id = t.owner;
";

/// Returns the `SQLSTATE` a failed statement answered, or `None` when it
/// succeeded.
fn sqlstate<Value>(outcome: Result<Value, sqlx::Error>) -> Option<String> {
    outcome
        .err()
        .and_then(sqlx::Error::into_database_error)
        .and_then(|error| error.code().map(std::borrow::Cow::into_owned))
}

database_test! {
async fn dependencies_keep_both_tasks_in_one_project_and_every_event_kind_is_admitted(options) -> TestResult {
    // Arrange
    schema_with(&options, 3, BEFORE_DEPENDENCIES).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let before = row_counts(&mut connection).await?;
    let kinds: Vec<&str> = [
        EventKind::TaskCreated,
        EventKind::TaskClaimed,
        EventKind::ClaimTakenOver,
        EventKind::NoteAdded,
        EventKind::ClaimReleased,
        EventKind::TaskFinished,
        EventKind::TaskCanceled,
        EventKind::MilestoneCreated,
        EventKind::MilestoneEdited,
        EventKind::MilestoneDone,
        EventKind::MilestoneCanceled,
        EventKind::MilestoneReopened,
        EventKind::TaskMilestoneSet,
        EventKind::TaskMilestoneCleared,
        EventKind::TaskDependencyAdded,
        EventKind::TaskDependencyRemoved,
        EventKind::TaskLinkAdded,
        EventKind::TaskLinkRemoved,
        EventKind::TaskKindChanged,
        EventKind::TaskBlocked,
        EventKind::TaskUnblocked,
        EventKind::TaskEdited,
        EventKind::TaskRepositorySet,
    ]
    .map(EventKind::as_str)
    .into_iter()
    .collect();
    let insert_event = "INSERT INTO events (project_id, seq, task_number, kind, actor, at_ms) \
                        SELECT id, $1, 1, $2, 'ada', 2 FROM projects WHERE owner_github_id = 7";
    let insert_dependency = "INSERT INTO task_dependencies (project_id, task_number, depends_on, \
                             created_at_ms) SELECT id, $1, $2, 2 FROM projects WHERE \
                             owner_github_id = 7";

    // Act
    rekey_shared_keys(&options).await?;
    let store = PostgresStore::connect_with(options.clone()).await?;
    let after = row_counts(&mut connection).await?;
    let mut admitted = Vec::new();
    for (seq, kind) in (100_i64..).zip(&kinds) {
        let outcome = sqlx::query(insert_event)
            .bind(seq)
            .bind(*kind)
            .execute(&mut connection)
            .await;
        admitted.push(sqlstate(outcome));
    }
    let unknown_kind = sqlstate(
        sqlx::query(insert_event)
            .bind(200_i64)
            .bind("task_reopened")
            .execute(&mut connection)
            .await,
    );
    let stored = sqlstate(
        sqlx::query(insert_dependency)
            .bind(2_i64)
            .bind(1_i64)
            .execute(&mut connection)
            .await,
    );
    let itself = sqlstate(
        sqlx::query(insert_dependency)
            .bind(1_i64)
            .bind(1_i64)
            .execute(&mut connection)
            .await,
    );
    let missing = sqlstate(
        sqlx::query(insert_dependency)
            .bind(1_i64)
            .bind(3_i64)
            .execute(&mut connection)
            .await,
    );
    let indexes: Vec<String> = sqlx::query_scalar(
        "SELECT indexname::text FROM pg_indexes WHERE indexname IN ('task_dependents', \
         'tasks_open', 'tasks_closed_by_milestone') ORDER BY indexname",
    )
    .fetch_all(&mut connection)
    .await?;
    let read = store.task(&owned("agentty", 7)?, 2, None).await?;
    store.close().await;

    // Assert
    assert_eq!(after, before, "the migration only adds");
    assert_eq!(admitted, vec![None; kinds.len()], "{kinds:?}");
    assert_eq!(unknown_kind.as_deref(), Some("23514"));
    assert_eq!(stored, None);
    assert_eq!(
        itself.as_deref(),
        Some("23514"),
        "no task depends on itself"
    );
    assert_eq!(
        missing.as_deref(),
        Some("23503"),
        "both tasks are the project's"
    );
    assert_eq!(
        indexes,
        ["task_dependents", "tasks_closed_by_milestone", "tasks_open"]
    );
    assert_eq!(read.depends_on, [1]);

    Ok(())
}
}

/// Rows the schema with dependencies allows, for the follow-ups migration:
/// project 1, the `agentty` of account 7, with a done task and an open one,
/// and project 2, the `agentty` of account 8, with an open task, each
/// project's tasks under its milestone M1.
const BEFORE_FOLLOW_UPS: &str = "
    INSERT INTO projects (id, key, name, created_at_ms, next_task_number, next_event_seq,
        owner_github_id, next_milestone_number)
    OVERRIDING SYSTEM VALUE
    VALUES (1, 'agentty', 'Web', 1, 3, 1, 7, 2), (2, 'agentty', 'API', 2, 2, 1, 8, 2);
    INSERT INTO milestones (project_id, number, title, goal, status, created_by, created_at_ms,
        updated_at_ms)
    VALUES (1, 1, 'Ship', '', 'open', 'ada', 1, 1), (2, 1, 'Ship', '', 'open', 'ada', 2, 2);
    INSERT INTO tasks (project_id, number, title, brief, status, summary, created_by,
        created_at_ms, updated_at_ms, closed_at_ms, milestone_id)
    SELECT t.project_id, t.number, t.title, '', t.status, t.summary, 'ada', t.created_at_ms,
        t.updated_at_ms, t.closed_at_ms, m.id
    FROM (
        VALUES
            (1, 1, 'Board', 'done', 'Drawn', 1, 2, 2),
            (1, 2, 'Columns', 'open', NULL, 3, 3, NULL),
            (2, 1, 'Tokens', 'open', NULL, 4, 4, NULL)
    ) AS t (project_id, number, title, status, summary, created_at_ms, updated_at_ms,
        closed_at_ms)
    JOIN milestones m ON m.project_id = t.project_id;
";

/// Returns the code and constraint of the failure of `statement`, if it
/// fails.
async fn violation(
    connection: &mut PgConnection,
    statement: &'static str,
) -> Option<(String, String)> {
    let error = connection
        .execute(statement)
        .await
        .err()?
        .into_database_error()?;

    Some((error.code()?.into_owned(), error.constraint()?.to_owned()))
}

database_test! {
async fn every_task_follows_up_nothing_and_a_follow_up_stays_in_its_project(options) -> TestResult {
    // Arrange
    schema_with(&options, 4, BEFORE_FOLLOW_UPS).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let before = row_counts(&mut connection).await?;

    // Act
    rekey_shared_keys(&options).await?;
    let store = PostgresStore::connect_with(options.clone()).await?;
    let after = row_counts(&mut connection).await?;
    let follows: Vec<Option<i64>> =
        sqlx::query_scalar("SELECT follows_up FROM tasks ORDER BY project_id, number")
            .fetch_all(&mut connection)
            .await?;
    let created = store
        .create_task(
            &owned("agentty", 7)?,
            NewTask {
                follows_up: Some(1),
                ..new_task("Board again")?
            },
        )
        .await?;
    let other_project = violation(
        &mut connection,
        "INSERT INTO tasks (project_id, number, title, brief, status, created_by, created_at_ms, \
         updated_at_ms, follows_up, milestone_id) SELECT 2, 3, 'Board', '', 'open', 'ada', 5, 5, \
         2, id FROM milestones WHERE project_id = 2",
    )
    .await;
    let later = violation(
        &mut connection,
        "INSERT INTO tasks (project_id, number, title, brief, status, created_by, created_at_ms, \
         updated_at_ms, follows_up, milestone_id) SELECT 2, 2, 'Self', '', 'open', 'ada', 5, 5, \
         2, id FROM milestones WHERE project_id = 2",
    )
    .await;
    store.close().await;

    // Assert
    assert_eq!(after, before);
    assert_eq!(follows, [None, None, None]);
    assert_eq!(created.task.number, 3);
    assert_eq!(created.task.follows_up, Some(1));
    assert_eq!(
        other_project,
        Some(("23503".to_owned(), "tasks_follows_up_task".to_owned()))
    );
    assert_eq!(
        later,
        Some(("23514".to_owned(), "tasks_follows_up_earlier".to_owned()))
    );

    Ok(())
}
}

database_test! {
async fn a_link_stays_with_its_task_once_per_target(options) -> TestResult {
    // Arrange
    schema_with(&options, 5, BEFORE_FOLLOW_UPS).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let before = row_counts(&mut connection).await?;

    // Act
    rekey_shared_keys(&options).await?;
    let store = PostgresStore::connect_with(options.clone()).await?;
    let after = row_counts(&mut connection).await?;
    let kept = connection
        .execute(
            "INSERT INTO task_links (project_id, task_number, target, label, seq, place) VALUES \
             (1, 1, 'sync-links', NULL, 1, 0)",
        )
        .await
        .map(|done| done.rows_affected());
    let twice = violation(
        &mut connection,
        "INSERT INTO task_links (project_id, task_number, target, label, seq, place) VALUES (1, \
         1, 'sync-links', 'again', 2, 0)",
    )
    .await;
    let other_project = violation(
        &mut connection,
        "INSERT INTO task_links (project_id, task_number, target, label, seq, place) VALUES (2, \
         2, 'sync-links', NULL, 1, 0)",
    )
    .await;
    let no_seq = violation(
        &mut connection,
        "INSERT INTO task_links (project_id, task_number, target, label, seq, place) VALUES (1, \
         2, 'a', NULL, 0, 0)",
    )
    .await;
    let negative_place = violation(
        &mut connection,
        "INSERT INTO task_links (project_id, task_number, target, label, seq, place) VALUES (1, \
         2, 'a', NULL, 1, -1)",
    )
    .await;
    store.close().await;

    // Assert
    assert_eq!(after, before);
    assert_eq!(kept.ok(), Some(1));
    assert_eq!(
        twice,
        Some(("23505".to_owned(), "task_links_pkey".to_owned()))
    );
    assert_eq!(
        other_project,
        Some(("23503".to_owned(), "task_links_task".to_owned()))
    );
    assert_eq!(
        no_seq,
        Some(("23514".to_owned(), "task_links_seq".to_owned()))
    );
    assert_eq!(
        negative_place,
        Some(("23514".to_owned(), "task_links_place".to_owned()))
    );

    Ok(())
}
}

database_test! {
async fn every_task_is_ordinary_work_and_only_a_bug_names_where_it_was_found(options) -> TestResult {
    // Arrange
    schema_with(&options, 6, BEFORE_FOLLOW_UPS).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let before = row_counts(&mut connection).await?;

    // Act
    rekey_shared_keys(&options).await?;
    let store = PostgresStore::connect_with(options.clone()).await?;
    let after = row_counts(&mut connection).await?;
    let kinds: Vec<String> =
        sqlx::query_scalar("SELECT kind FROM tasks ORDER BY project_id, number")
            .fetch_all(&mut connection)
            .await?;
    let bug = connection
        .execute(
            "UPDATE tasks SET kind = 'bug', found_in_target = 'run 7', found_in_label = 'ci' \
             WHERE project_id = 1 AND number = 2",
        )
        .await
        .map(|done| done.rows_affected());
    let found_in_a_task = violation(
        &mut connection,
        "UPDATE tasks SET found_in_target = 'run 7' WHERE project_id = 2 AND number = 1",
    )
    .await;
    let unknown_kind = violation(
        &mut connection,
        "UPDATE tasks SET kind = 'epic' WHERE project_id = 2 AND number = 1",
    )
    .await;
    let label_alone = violation(
        &mut connection,
        "UPDATE tasks SET kind = 'bug', found_in_label = 'ci' WHERE project_id = 2 AND number = 1",
    )
    .await;
    store.close().await;

    // Assert
    assert_eq!(after, before);
    assert_eq!(kinds, ["task", "task", "task"]);
    assert_eq!(bug.ok(), Some(1));
    assert_eq!(
        found_in_a_task,
        Some(("23514".to_owned(), "tasks_found_in_bug".to_owned()))
    );
    assert_eq!(
        unknown_kind,
        Some(("23514".to_owned(), "tasks_kind".to_owned()))
    );
    assert_eq!(
        label_alone,
        Some(("23514".to_owned(), "tasks_found_in_label".to_owned()))
    );

    Ok(())
}
}

database_test! {
async fn only_an_open_task_is_blocked_with_its_reason_and_time_together(options) -> TestResult {
    // Arrange
    schema_with(&options, 7, BEFORE_FOLLOW_UPS).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let before = row_counts(&mut connection).await?;
    let ada = Account {
        github_id: 7,
        github_login: "ada".to_owned(),
    };

    // Act
    rekey_shared_keys(&options).await?;
    let store = PostgresStore::connect_with(options.clone()).await?;
    let after = row_counts(&mut connection).await?;
    let unblocked: Vec<(Option<String>, Option<i64>)> = sqlx::query_as(
        "SELECT blocked_reason, blocked_at_ms FROM tasks ORDER BY project_id, number",
    )
    .fetch_all(&mut connection)
    .await?;
    let blocked = connection
        .execute(
            "UPDATE tasks SET blocked_reason = 'a decision', blocked_at_ms = 5 WHERE project_id = \
             1 AND number = 2",
        )
        .await
        .map(|done| done.rows_affected());
    let closed = violation(
        &mut connection,
        "UPDATE tasks SET blocked_reason = 'a decision', blocked_at_ms = 5 WHERE project_id = 1 \
         AND number = 1",
    )
    .await;
    let reason_alone = violation(
        &mut connection,
        "UPDATE tasks SET blocked_reason = 'a decision' WHERE project_id = 2 AND number = 1",
    )
    .await;
    let before_time = violation(
        &mut connection,
        "UPDATE tasks SET blocked_reason = 'a decision', blocked_at_ms = -1 WHERE project_id = 2 \
         AND number = 1",
    )
    .await;
    store
        .cancel_task(&owned("agentty", 7)?, 2, &cancellation(), &ada, 9)
        .await?;
    let cleared: (Option<String>, Option<i64>) = sqlx::query_as(
        "SELECT blocked_reason, blocked_at_ms FROM tasks WHERE project_id = 1 AND number = 2",
    )
    .fetch_one(&mut connection)
    .await?;
    let index: Option<String> = sqlx::query_scalar(
        "SELECT indexname::text FROM pg_indexes WHERE indexname = 'tasks_blocked'",
    )
    .fetch_optional(&mut connection)
    .await?;
    store.close().await;

    // Assert
    assert_eq!(after, before, "the migration only adds");
    assert_eq!(unblocked, vec![(None, None); 3]);
    assert_eq!(blocked.ok(), Some(1));
    assert_eq!(
        closed,
        Some(("23514".to_owned(), "tasks_blocked_open".to_owned()))
    );
    assert_eq!(
        reason_alone,
        Some(("23514".to_owned(), "tasks_blocked_both".to_owned()))
    );
    assert_eq!(
        before_time,
        Some(("23514".to_owned(), "tasks_blocked_at".to_owned()))
    );
    assert_eq!(cleared, (None, None), "closing a task clears its block");
    assert_eq!(index.as_deref(), Some("tasks_blocked"));

    Ok(())
}
}

database_test! {
async fn a_task_may_be_a_checkpoint_that_names_where_no_bug_was_found(options) -> TestResult {
    // Arrange
    schema_with(&options, 8, BEFORE_FOLLOW_UPS).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let before = row_counts(&mut connection).await?;

    // Act
    rekey_shared_keys(&options).await?;
    let store = PostgresStore::connect_with(options.clone()).await?;
    let after = row_counts(&mut connection).await?;
    let kinds: Vec<String> =
        sqlx::query_scalar("SELECT kind FROM tasks ORDER BY project_id, number")
            .fetch_all(&mut connection)
            .await?;
    let checkpoint = connection
        .execute("UPDATE tasks SET kind = 'checkpoint' WHERE project_id = 1 AND number = 2")
        .await
        .map(|done| done.rows_affected());
    let found_in = violation(
        &mut connection,
        "UPDATE tasks SET found_in_target = 'run 7' WHERE project_id = 1 AND number = 2",
    )
    .await;
    let unknown_kind = violation(
        &mut connection,
        "UPDATE tasks SET kind = 'epic' WHERE project_id = 2 AND number = 1",
    )
    .await;
    store.close().await;

    // Assert
    assert_eq!(after, before, "the migration changes no row");
    assert_eq!(kinds, ["task", "task", "task"]);
    assert_eq!(checkpoint.ok(), Some(1));
    assert_eq!(
        found_in,
        Some(("23514".to_owned(), "tasks_found_in_bug".to_owned()))
    );
    assert_eq!(
        unknown_kind,
        Some(("23514".to_owned(), "tasks_kind".to_owned()))
    );

    Ok(())
}
}

/// Rows the schema before required milestones allows, every open task of
/// an `agentty` project filed:
///
/// - `Web`, the `agentty` of account 7: the closed tasks 1, by `cass`, and 3,
///   created earlier by `ada`, are under no milestone; the open task 2, held,
///   depending on task 1, and linked to its pull request, and the task 4,
///   closed last, are under M1.
/// - `API`, the `agentty` of account 9: no milestone, and the closed tasks 1
///   and 2, the first closed last.
/// - `Flat`, the `agentty` of account 8: its one task, open, is under M1.
/// - `Other web`, the `web` of account 7, and `Scratch`, the `scratch` of
///   account 10, hold open tasks under no milestone, a milestone, a follow-up,
///   a block, a dependency, a link, claims, and events, which the migration
///   deletes with them; the token of account 10 stays.
const BEFORE_REQUIRED_MILESTONES: &str =
    include_str!("migration_test_before_required_milestones.sql");

/// Returns every task's project name, number, and milestone number, by
/// project and number.
async fn filing(connection: &mut PgConnection) -> TestResult<Vec<(String, i64, Option<i64>)>> {
    Ok(sqlx::query_as(
        "SELECT p.name, t.number, m.number FROM tasks t JOIN projects p ON p.id = t.project_id \
         LEFT JOIN milestones m ON m.id = t.milestone_id ORDER BY p.id, t.number",
    )
    .fetch_all(connection)
    .await?)
}

/// Returns every milestone as a [`MilestoneRow`], by project and number.
async fn milestone_rows(connection: &mut PgConnection) -> TestResult<Vec<MilestoneRow>> {
    Ok(sqlx::query_as(
        "SELECT p.name, m.number, m.title, m.goal, m.status, m.created_by, m.created_at_ms, \
         m.updated_at_ms, m.closed_at_ms FROM milestones m JOIN projects p ON p.id = m.project_id \
         ORDER BY p.id, m.number",
    )
    .fetch_all(connection)
    .await?)
}

/// Returns every project's name and next milestone number, by project.
async fn next_milestones(connection: &mut PgConnection) -> TestResult<Vec<(String, i64)>> {
    Ok(
        sqlx::query_as("SELECT name, next_milestone_number FROM projects ORDER BY id")
            .fetch_all(connection)
            .await?,
    )
}

/// Returns every task's columns but its milestone, by project and number.
type TaskColumns = (i64, i64, String, String, String, i64, i64, Option<i64>);

/// Returns every task's [`TaskColumns`], by project and number.
async fn task_columns(connection: &mut PgConnection) -> TestResult<Vec<TaskColumns>> {
    Ok(sqlx::query_as(
        "SELECT project_id, number, title, status, created_by, created_at_ms, updated_at_ms, \
         closed_at_ms FROM tasks ORDER BY project_id, number",
    )
    .fetch_all(connection)
    .await?)
}

/// Returns how many rows each project holds in each table that names a
/// project, as (table, project, rows), by table and project.
async fn project_rows(connection: &mut PgConnection) -> TestResult<Vec<(String, i64, i64)>> {
    Ok(sqlx::query_as(
        "SELECT 'claims', project_id, count(*) FROM claims GROUP BY project_id UNION ALL SELECT \
         'events', project_id, count(*) FROM events GROUP BY project_id UNION ALL SELECT \
         'milestones', project_id, count(*) FROM milestones GROUP BY project_id UNION ALL SELECT \
         'task_dependencies', project_id, count(*) FROM task_dependencies GROUP BY project_id \
         UNION ALL SELECT 'task_links', project_id, count(*) FROM task_links GROUP BY project_id \
         UNION ALL SELECT 'tasks', project_id, count(*) FROM tasks GROUP BY project_id ORDER BY \
         1, 2",
    )
    .fetch_all(connection)
    .await?)
}

/// Spells (table, project, rows) triples as [`project_rows`] returns them.
fn rows_of(rows: &[(&str, i64, i64)]) -> Vec<(String, i64, i64)> {
    rows.iter()
        .map(|&(table, project, count)| (table.to_owned(), project, count))
        .collect()
}

database_test! {
async fn each_project_files_its_closed_unfiled_tasks_under_one_done_milestone(options) -> TestResult {
    // Arrange
    schema_with(&options, 10, BEFORE_REQUIRED_MILESTONES).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let before = row_counts(&mut connection).await?;
    let rows_before = project_rows(&mut connection).await?;
    let events_before = event_rows(&mut connection, true).await?;
    let tasks_before = task_columns(&mut connection).await?;
    let claims_before = claim_rows(&mut connection).await?;

    // Act
    rekey_shared_keys(&options).await?;
    let store = PostgresStore::connect_with(options.clone()).await?;
    let after = row_counts(&mut connection).await?;
    let rows_after = project_rows(&mut connection).await?;
    let events_after = event_rows(&mut connection, true).await?;
    let tasks_after = task_columns(&mut connection).await?;
    let claims_after = claim_rows(&mut connection).await?;
    let filed = filing(&mut connection).await?;
    let milestones = milestone_rows(&mut connection).await?;
    let next = next_milestones(&mut connection).await?;
    let unfiled = sqlstate(
        sqlx::query("UPDATE tasks SET milestone_id = NULL WHERE project_id = 3 AND number = 1")
            .execute(&mut connection)
            .await,
    );
    let created = store
        .create_milestone(&owned("agentty-9", 9)?, new_milestone("Next")?)
        .await?;
    let removed = store.find_project(7, &ProjectKey::parse("web")?).await?;
    store.close().await;

    // Assert
    let kept = |project: i64| project <= 3;
    assert_eq!(before, [5, 11, 3, 12, 1]);
    assert_eq!(after, [3, 7, 1, 7, 1], "only the other projects' rows go");
    assert_eq!(
        rows_before,
        rows_of(&[
            ("claims", 1, 1),
            ("claims", 4, 1),
            ("claims", 5, 1),
            ("events", 1, 4),
            ("events", 2, 2),
            ("events", 3, 1),
            ("events", 4, 4),
            ("events", 5, 1),
            ("milestones", 1, 1),
            ("milestones", 3, 1),
            ("milestones", 4, 1),
            ("task_dependencies", 1, 1),
            ("task_dependencies", 4, 1),
            ("task_links", 1, 1),
            ("task_links", 4, 1),
            ("tasks", 1, 4),
            ("tasks", 2, 2),
            ("tasks", 3, 1),
            ("tasks", 4, 3),
            ("tasks", 5, 1),
        ])
    );
    assert_eq!(
        rows_after,
        rows_of(&[
            ("claims", 1, 1),
            ("events", 1, 4),
            ("events", 2, 2),
            ("events", 3, 1),
            ("milestones", 1, 2),
            ("milestones", 2, 1),
            ("milestones", 3, 1),
            ("task_dependencies", 1, 1),
            ("task_links", 1, 1),
            ("tasks", 1, 4),
            ("tasks", 2, 2),
            ("tasks", 3, 1),
        ])
    );
    let events_kept: Vec<EventRow> = events_before
        .into_iter()
        .filter(|event| kept(event.0))
        .collect();
    assert_eq!(events_after, events_kept, "no event is appended");
    let tasks_kept: Vec<TaskColumns> = tasks_before
        .into_iter()
        .filter(|task| kept(task.0))
        .collect();
    assert_eq!(tasks_after, tasks_kept);
    let claims_kept: Vec<ClaimRow> = claims_before
        .into_iter()
        .filter(|claim| kept(claim.0))
        .collect();
    assert_eq!(claims_after, claims_kept);
    assert_eq!(removed, None);
    let expected: Vec<(String, i64, Option<i64>)> = [
        ("Web", 1, 2),
        ("Web", 2, 1),
        ("Web", 3, 2),
        ("Web", 4, 1),
        ("API", 1, 1),
        ("API", 2, 1),
        ("Flat", 1, 1),
    ]
    .into_iter()
    .map(|(key, number, milestone)| (key.to_owned(), number, Some(milestone)))
    .collect();
    assert_eq!(filed, expected);
    let row = |key: &str, number: i64, title: &str, status: &str, creator: &str, times| {
        let (created, updated, closed): (i64, i64, Option<i64>) = times;
        let goal = if title == "Ship" {
            ""
        } else {
            "The tasks that closed while a task could be filed under no milestone."
        };
        (
            key.to_owned(),
            number,
            title.to_owned(),
            goal.to_owned(),
            status.to_owned(),
            creator.to_owned(),
            created,
            updated,
            closed,
        )
    };
    let before_required = "Before milestones were required";
    assert_eq!(
        milestones,
        [
            row("Web", 1, "Ship", "open", "ada", (1, 1, None)),
            row(
                "Web",
                2,
                before_required,
                "done",
                "cass",
                (11, 35, Some(35))
            ),
            row("API", 1, before_required, "done", "dan", (20, 25, Some(25))),
            row("Flat", 1, "Ship", "open", "ada", (3, 3, None)),
        ]
    );
    let expected: Vec<(String, i64)> = [("Web", 3), ("API", 2), ("Flat", 2)]
        .into_iter()
        .map(|(key, number)| (key.to_owned(), number))
        .collect();
    assert_eq!(next, expected);
    assert_eq!(
        unfiled.as_deref(),
        Some("23502"),
        "a task needs a milestone"
    );
    assert_eq!(created.number, 2);

    Ok(())
}
}

database_test! {
async fn an_open_unfiled_task_refuses_the_migration_and_changes_nothing(options) -> TestResult {
    // Arrange: open tasks under no milestone in the `agentty` projects `Web`,
    // `API`, and `Flat`, besides those of the projects the migration deletes.
    schema_with(&options, 10, BEFORE_REQUIRED_MILESTONES).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    connection
        .execute(
            "UPDATE tasks SET milestone_id = NULL WHERE (project_id, number) IN ((1, 2), (3, 1));
             INSERT INTO tasks (project_id, number, title, brief, status, created_by, \
             created_at_ms, updated_at_ms) VALUES (2, 3, 'Rotate', '', 'open', 'eve', 26, 26);",
        )
        .await?;
    let before = row_counts(&mut connection).await?;
    let filed_before = filing(&mut connection).await?;
    let milestones_before = milestone_rows(&mut connection).await?;
    let next_before = next_milestones(&mut connection).await?;

    // Act
    let started = PostgresStore::connect_with(options.clone()).await;
    let pool = PgPoolOptions::new().connect_with(options.clone()).await?;
    let migrated = MIGRATOR.run(&pool).await;
    pool.close().await;
    let versions: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&mut connection)
            .await?;
    let nullable: String = sqlx::query_scalar(
        "SELECT is_nullable::text FROM information_schema.columns WHERE table_name = 'tasks' AND \
         column_name = 'milestone_id'",
    )
    .fetch_one(&mut connection)
    .await?;

    // Assert
    assert!(
        matches!(started, Err(DatabaseFailure::Migration)),
        "{:?}",
        started.err()
    );
    let message = migrated.err().map(|error| error.to_string());
    assert!(
        message.as_deref().is_some_and(
            |message| message.contains("3 open tasks have no milestone, in projects agentty;")
        ),
        "{message:?}"
    );
    assert_eq!(versions, (1..=10).collect::<Vec<i64>>());
    assert_eq!(
        row_counts(&mut connection).await?,
        before,
        "no project is deleted"
    );
    assert_eq!(filing(&mut connection).await?, filed_before);
    assert_eq!(milestone_rows(&mut connection).await?, milestones_before);
    assert_eq!(next_milestones(&mut connection).await?, next_before);
    assert_eq!(nullable, "YES");

    Ok(())
}
}

database_test! {
async fn on_an_empty_database_every_migration_applies_and_deletes_nothing(options) -> TestResult {
    // Act
    let store = PostgresStore::connect_with(options.clone()).await?;
    store.close().await;
    let mut connection = PgConnection::connect_with(&options).await?;
    let versions: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&mut connection)
            .await?;
    let counts = row_counts(&mut connection).await?;
    let rows = project_rows(&mut connection).await?;

    // Assert
    let all: Vec<i64> = MIGRATOR.iter().map(|migration| migration.version).collect();
    assert_eq!(versions, all);
    assert_eq!(counts, [0; 5]);
    assert_eq!(rows, rows_of(&[]));

    Ok(())
}
}

/// Rows of the schema at 11, the last before milestones had an urgency:
/// project `web` with an open, a done, and a canceled milestone, and
/// project `api` with an open one.
const BEFORE_URGENCY: &str = "
    INSERT INTO projects (id, key, name, created_at_ms, next_task_number, next_event_seq,
        owner_github_id, next_milestone_number)
    OVERRIDING SYSTEM VALUE
    VALUES (1, 'web', 'Web', 1, 1, 1, 7, 4), (2, 'api', 'API', 2, 1, 1, 7, 2);
    INSERT INTO milestones (project_id, number, title, goal, status, created_by, created_at_ms,
        updated_at_ms, closed_at_ms)
    VALUES
        (1, 1, 'Ship', '', 'open', 'ada', 1, 1, NULL),
        (1, 2, 'Shipped', '', 'done', 'ada', 2, 5, 5),
        (1, 3, 'Dropped', '', 'canceled', 'ada', 3, 6, 6),
        (2, 1, 'Serve', '', 'open', 'ada', 4, 4, NULL);
";

database_test! {
async fn milestones_stored_before_urgency_keep_their_columns_and_a_new_one_needs_a_position(options) -> TestResult {
    // Arrange
    schema_with(&options, 11, BEFORE_URGENCY).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let milestones_before = milestone_rows(&mut connection).await?;

    // Act
    let store = PostgresStore::connect_with(options.clone()).await?;
    let milestones_after = milestone_rows(&mut connection).await?;
    let without_position = sqlstate(
        sqlx::query(
            "INSERT INTO milestones (project_id, number, title, goal, status, created_by, \
             created_at_ms, updated_at_ms) VALUES (2, 2, 'Later', '', 'open', 'ada', 9, 9)",
        )
        .execute(&mut connection)
        .await,
    );
    sqlx::query(
        "INSERT INTO events (project_id, seq, task_number, milestone_id, kind, actor, body, \
         at_ms) VALUES (1, 1, NULL, 1, 'milestone_urgency_changed', 'ada', 'P0, was P1', 10)",
    )
    .execute(&mut connection)
    .await?;
    let staleness = Staleness {
        now_ms: 10,
        stale_after_ms: STALE_AFTER_MS,
    };
    let read = store
        .milestone(&owned("web", 7)?, 1, MilestoneLimits::ANSWER, staleness)
        .await?;
    store
        .create_milestone(
            &owned("api", 7)?,
            NewMilestone {
                at_ms: 11,
                creator: Account {
                    github_id: 7,
                    github_login: "ada".to_owned(),
                },
                depends_on: Vec::new(),
                draft: MilestoneDraft::new("Later", "")?,
                placement: None,
            },
        )
        .await?;
    store.close().await;

    // Assert
    assert_eq!(
        milestones_after, milestones_before,
        "no other column changes"
    );
    assert_eq!(without_position.as_deref(), Some("23502"), "no default");
    assert_eq!(
        read.events
            .iter()
            .map(|event| (event.kind, event.body.as_deref()))
            .collect::<Vec<_>>(),
        [(EventKind::MilestoneUrgencyChanged, Some("P0, was P1"))]
    );

    Ok(())
}
}

/// Rows of the schema at 12, the last before milestones had dependencies:
/// project `web` with an open milestone holding an open task, a done and a
/// canceled one, and an event on each milestone, and project `api` with an
/// open milestone of its own.
const BEFORE_MILESTONE_DEPENDENCIES: &str = "
    INSERT INTO projects (id, key, name, created_at_ms, next_task_number, next_event_seq,
        owner_github_id, next_milestone_number)
    OVERRIDING SYSTEM VALUE
    VALUES (1, 'web', 'Web', 1, 2, 4, 7, 4), (2, 'api', 'API', 2, 1, 1, 7, 2);
    INSERT INTO milestones (id, project_id, number, title, goal, status, created_by,
        created_at_ms, updated_at_ms, closed_at_ms, urgency)
    OVERRIDING SYSTEM VALUE
    VALUES
        (11, 1, 1, 'Ship', '', 'open', 'ada', 1, 1, NULL, 'P0'),
        (12, 1, 2, 'Shipped', '', 'done', 'ada', 2, 5, 5, 'P1'),
        (13, 1, 3, 'Dropped', '', 'canceled', 'ada', 3, 6, 6, 'P2'),
        (21, 2, 1, 'Serve', '', 'open', 'ada', 4, 4, NULL, 'P1');
    INSERT INTO tasks (project_id, number, title, brief, status, created_by, created_at_ms,
        updated_at_ms, milestone_id)
    VALUES (1, 1, 'Fix', '', 'open', 'ada', 7, 7, 11);
    INSERT INTO events (project_id, seq, milestone_id, kind, actor, at_ms)
    VALUES
        (1, 1, 11, 'milestone_created', 'ada', 1),
        (1, 2, 12, 'milestone_done', 'ada', 5),
        (1, 3, 13, 'milestone_canceled', 'ada', 6);
";

database_test! {
async fn every_milestone_stored_before_dependencies_depends_on_nothing_and_a_dependency_stays_in_its_project(options) -> TestResult {
    // Arrange
    schema_with(&options, 12, BEFORE_MILESTONE_DEPENDENCIES).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let before = row_counts(&mut connection).await?;
    let milestones_before = milestone_rows(&mut connection).await?;
    let insert_dependency = "INSERT INTO milestone_dependencies (project_id, milestone_id, \
                             depends_on_id, created_at_ms) VALUES ($1, $2, $3, 9)";
    let insert_event = "INSERT INTO events (project_id, seq, milestone_id, kind, body, actor, \
                        at_ms) VALUES (1, $1, 11, $2, 'M2', 'ada', 9)";

    // Act
    let store = PostgresStore::connect_with(options.clone()).await?;
    let after = row_counts(&mut connection).await?;
    let milestones_after = milestone_rows(&mut connection).await?;
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM milestone_dependencies")
        .fetch_one(&mut connection)
        .await?;
    let staleness = Staleness {
        now_ms: 10,
        stale_after_ms: STALE_AFTER_MS,
    };
    let web = owned("web", 7)?;
    let read = store
        .milestone(&web, 1, MilestoneLimits::ANSWER, staleness)
        .await?;
    let mut statements = Vec::new();
    for (project, milestone, depends_on) in [
        (1_i64, 11_i64, 21_i64),
        (1, 11, 11),
        (1, 11, 12),
        (1, 11, 12),
    ] {
        statements.push(sqlstate(
            sqlx::query(insert_dependency)
                .bind(project)
                .bind(milestone)
                .bind(depends_on)
                .execute(&mut connection)
                .await,
        ));
    }
    let mut kinds = Vec::new();
    for (seq, kind) in [
        (4_i64, EventKind::MilestoneDependencyAdded.as_str()),
        (5, EventKind::MilestoneDependencyRemoved.as_str()),
        (6, "milestone_dependency_changed"),
    ] {
        kinds.push(sqlstate(
            sqlx::query(insert_event)
                .bind(seq)
                .bind(kind)
                .execute(&mut connection)
                .await,
        ));
    }
    let index: Vec<String> = sqlx::query_scalar(
        "SELECT indexname::text FROM pg_indexes WHERE indexname = 'milestone_dependents'",
    )
    .fetch_all(&mut connection)
    .await?;
    let read_after = store
        .milestone(&web, 2, MilestoneLimits::ANSWER, staleness)
        .await?;
    store.close().await;

    // Assert
    assert_eq!(after, before, "the migration only adds");
    assert_eq!(milestones_after, milestones_before);
    assert_eq!(stored, 0, "no milestone depends on another");
    assert_eq!(read.entry.milestone.depends_on.len(), 0);
    assert!(read.dependencies.is_empty() && read.dependents.is_empty());
    assert_eq!(
        statements,
        [
            Some("23503".to_owned()),
            Some("23514".to_owned()),
            None,
            Some("23505".to_owned()),
        ],
        "another project's milestone, itself, a dependency, and the same one again"
    );
    assert_eq!(kinds, [None, None, Some("23514".to_owned())]);
    assert_eq!(index, ["milestone_dependents"]);
    let dependents: Vec<u64> = read_after
        .dependents
        .iter()
        .map(|milestone| milestone.number)
        .collect();
    assert_eq!(dependents, [1]);

    Ok(())
}
}

/// Rows of the schema at 13, the last before projects had members: `web`
/// and `api` of account 7, `cli` of account 8 with a task, a claim, and an
/// event, `lost` with owner 0, which no GitHub account has, and a token.
const BEFORE_MEMBERS: &str = "
    INSERT INTO projects (id, key, name, created_at_ms, next_task_number, next_event_seq,
        owner_github_id, next_milestone_number)
    OVERRIDING SYSTEM VALUE
    VALUES
        (1, 'web', 'Web', 1, 1, 1, 7, 1),
        (2, 'api', 'API', 2, 1, 1, 7, 1),
        (3, 'cli', 'Theirs', 3, 2, 3, 8, 2),
        (4, 'lost', 'Lost', 4, 1, 1, 0, 1);
    INSERT INTO milestones (id, project_id, number, title, goal, status, created_by,
        created_at_ms, updated_at_ms, closed_at_ms, urgency)
    OVERRIDING SYSTEM VALUE
    VALUES (31, 3, 1, 'Ship', '', 'open', 'mona', 3, 3, NULL, 'P1');
    INSERT INTO tasks (project_id, number, title, brief, status, created_by, created_at_ms,
        updated_at_ms, milestone_id)
    VALUES (3, 1, 'Fix', '', 'open', 'mona', 5, 5, 31);
    INSERT INTO claims (project_id, task_number, id_hash, github_id, github_login,
        claimed_at_ms, last_activity_at_ms)
    VALUES (3, 1, sha256('clm_mona'), 8, 'mona', 6, 6);
    INSERT INTO events (project_id, seq, task_number, milestone_id, kind, actor, at_ms)
    VALUES (3, 1, 1, 31, 'task_created', 'mona', 5), (3, 2, 1, NULL, 'task_claimed', 'mona', 6);
    INSERT INTO tokens (hash, id, github_id, github_login, name, created_at_ms)
    VALUES (sha256('ags_ada'), 'tok_ada', 7, 'ada', 'laptop', 1);
";

database_test! {
async fn every_project_stored_before_members_gets_its_owner_as_its_owner_member(options) -> TestResult {
    // Arrange
    schema_with(&options, 13, BEFORE_MEMBERS).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let before = row_counts(&mut connection).await?;
    let insert_member = "INSERT INTO project_members (project_id, github_id, role, added_by, \
                         added_at_ms) VALUES ($1, $2, $3, 7, 9)";
    let staleness = Staleness {
        now_ms: 10,
        stale_after_ms: STALE_AFTER_MS,
    };

    // Act
    let store = PostgresStore::connect_with(options.clone()).await?;
    let after = row_counts(&mut connection).await?;
    let members: Vec<(i64, i64, String, i64, i64)> = sqlx::query_as(
        "SELECT project_id, github_id, role, added_by, added_at_ms FROM project_members ORDER BY \
         project_id, github_id",
    )
    .fetch_all(&mut connection)
    .await?;
    let theirs = store
        .task(&owned("cli", 8)?, 1, None)
        .await?
        .entry
        .task
        .title;
    let before_joining = store.find_project(9, &ProjectKey::parse("web")?).await?;
    let mut statements = Vec::new();
    for (project, account, role) in [
        (1_i64, 8_i64, "owner"),
        (1, 9, "admin"),
        (99, 9, "member"),
        (1, 7, "member"),
        (1, 9, "member"),
    ] {
        statements.push(sqlstate(
            sqlx::query(insert_member)
                .bind(project)
                .bind(account)
                .bind(role)
                .execute(&mut connection)
                .await,
        ));
    }
    let after_joining = store.find_project(9, &ProjectKey::parse("web")?).await?;
    sqlx::query("DELETE FROM project_members WHERE project_id = 2")
        .execute(&mut connection)
        .await?;
    let without_member = store
        .milestones(&owned("api", 7)?)
        .await
        .map(|milestones| milestones.len());
    let listed: Vec<String> = store
        .list_projects(7, staleness)
        .await?
        .into_iter()
        .map(|listed| listed.project.id.key.as_str().to_owned())
        .collect();
    store.close().await;

    // Assert
    assert_eq!(after, before, "no other row changes");
    assert_eq!(
        members,
        [
            (1, 7, "owner".to_owned(), 7, 1),
            (2, 7, "owner".to_owned(), 7, 2),
            (3, 8, "owner".to_owned(), 8, 3),
            (4, 0, "owner".to_owned(), 0, 4),
        ],
        "each owner, added by itself when its project was created"
    );
    assert_eq!(theirs, "Fix");
    assert_eq!(before_joining, None);
    assert_eq!(
        statements,
        [
            Some("23505".to_owned()),
            Some("23514".to_owned()),
            Some("23503".to_owned()),
            Some("23505".to_owned()),
            None,
        ],
        "a second owner, an unknown role, no project, a member twice, and a member"
    );
    assert_eq!(
        after_joining.map(|project| project.name),
        Some("Web".to_owned()),
        "a member who is not the owner reaches the project"
    );
    assert!(
        matches!(
            without_member,
            Err(SyncError::Refused(Refusal::ProjectNotFound))
        ),
        "the owner without its row does not: {without_member:?}"
    );
    assert_eq!(listed, ["web"]);

    Ok(())
}
}

/// The member rows: project, account, and role, by project and account.
async fn member_rows(
    connection: &mut PgConnection,
) -> Result<Vec<(i64, i64, String)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT project_id, github_id, role FROM project_members ORDER BY project_id, github_id",
    )
    .fetch_all(connection)
    .await
}

database_test! {
async fn an_account_in_two_projects_with_one_key_refuses_the_migration_and_changes_nothing(options) -> TestResult {
    // Arrange: account 9 a member of `web` of account 7 and `web` of 8.
    schema_with(&options, 13, BEFORE_MEMBERS).await?;
    schema_with(
        &options,
        14,
        "INSERT INTO projects (id, key, name, created_at_ms, owner_github_id) OVERRIDING SYSTEM \
         VALUE VALUES (5, 'web', 'Also web', 5, 8);
         INSERT INTO project_members (project_id, github_id, role, added_by, added_at_ms) VALUES \
         (5, 8, 'owner', 8, 5), (1, 9, 'member', 7, 9), (5, 9, 'member', 8, 9);",
    )
    .await?;

    // Act
    let refused = PostgresStore::connect_with(options.clone()).await;
    let mut connection = PgConnection::connect_with(&options).await?;
    let version: i64 = sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations")
        .fetch_one(&mut connection)
        .await?;
    let keyed: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM information_schema.columns WHERE table_name = \
         'project_members' AND column_name = 'project_key')",
    )
    .fetch_one(&mut connection)
    .await?;

    // Assert
    assert!(matches!(refused, Err(DatabaseFailure::Migration)));
    assert_eq!(version, 14);
    assert!(!keyed, "the migration changed nothing");

    Ok(())
}
}

database_test! {
async fn the_invitations_table_starts_empty_and_keeps_its_rows_well_formed(options) -> TestResult {
    // Arrange: the live shape, projects whose only rows of members are
    // their owners'.
    schema_with(&options, 13, BEFORE_MEMBERS).await?;
    schema_with(&options, 15, "").await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let before = (
        row_counts(&mut connection).await?,
        member_rows(&mut connection).await?,
    );

    // Act
    let store = PostgresStore::connect_with(options.clone()).await?;
    store.close().await;
    let after = (
        row_counts(&mut connection).await?,
        member_rows(&mut connection).await?,
    );
    let invitations: i64 = sqlx::query_scalar("SELECT count(*) FROM project_invitations")
        .fetch_one(&mut connection)
        .await?;
    let valid = connection
        .execute(
            "INSERT INTO project_invitations (id, project_id, github_id, invited_by, \
             invited_at_ms, expires_at_ms) VALUES ('inv_0123456789abcdef01234567', 1, 9, 7, 1, 2)",
        )
        .await
        .map(|done| done.rows_affected());
    let mut violations = Vec::new();
    for statement in [
        "INSERT INTO project_invitations (id, project_id, github_id, invited_by, invited_at_ms, \
         expires_at_ms) VALUES ('inv_1123456789abcdef01234567', 1, 9, 7, 1, 2)",
        "INSERT INTO project_invitations (id, project_id, github_id, invited_by, invited_at_ms, \
         expires_at_ms) VALUES ('tok_0123456789abcdef01234567', 1, 10, 7, 1, 2)",
        "INSERT INTO project_invitations (id, project_id, github_id, invited_by, invited_at_ms, \
         expires_at_ms) VALUES ('inv_2123456789abcdef01234567', 99, 10, 7, 1, 2)",
        "INSERT INTO project_invitations (id, project_id, github_id, invited_by, invited_at_ms, \
         expires_at_ms) VALUES ('inv_3123456789abcdef01234567', 1, 10, 7, 2, 2)",
        "INSERT INTO project_invitations (id, project_id, github_id, invited_by, invited_at_ms, \
         expires_at_ms) VALUES ('inv_4123456789abcdef01234567', 1, -1, 7, 1, 2)",
    ] {
        violations.push(violation(&mut connection, statement).await);
    }

    // Assert
    assert_eq!(after, before, "no other row changes");
    assert_eq!(invitations, 0);
    assert!(matches!(valid, Ok(1)), "{valid:?}");
    let expected = [
        ("23505", "project_invitations_one_per_account"),
        ("23514", "project_invitations_id"),
        ("23503", "project_invitations_project"),
        ("23514", "project_invitations_expiry"),
        ("23514", "project_invitations_github_id"),
    ]
    .map(|(code, constraint)| Some((code.to_owned(), constraint.to_owned())));
    assert_eq!(violations, expected);

    Ok(())
}
}

/// Rows of the schema at 16, the last before keys were unique across
/// accounts, on top of [`BEFORE_MEMBERS`]: account 9 a member of `web` of
/// account 7, and its pending invitation to `cli` of account 8.
const BEFORE_GLOBAL_KEYS: &str = "
    INSERT INTO project_members (project_id, project_key, github_id, role, added_by, added_at_ms)
    VALUES (1, 'web', 9, 'member', 7, 9);
    INSERT INTO project_invitations (id, project_id, github_id, invited_by, invited_at_ms,
        expires_at_ms)
    VALUES ('inv_0123456789abcdef01234567', 3, 9, 8, 9, 10);
    SELECT setval(pg_get_serial_sequence('projects', 'id'), max(id)) FROM projects;
";

/// Returns the names of the constraints and indexes on `projects` and
/// `project_members` that are about keys or their uniqueness, by name.
async fn key_constraints(connection: &mut PgConnection) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT conname::text FROM pg_constraint WHERE conrelid IN ('projects'::regclass, \
         'project_members'::regclass) AND contype IN ('u', 'f') AND conname::text LIKE '%!_key' \
         ESCAPE '!' UNION SELECT indexname::text FROM pg_indexes WHERE tablename IN ('projects', \
         'project_members') AND indexname LIKE '%!_key' ESCAPE '!' ORDER BY 1",
    )
    .fetch_all(connection)
    .await
}

/// Returns whether `project_members` has the column `project_key`.
async fn members_carry_keys(connection: &mut PgConnection) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM information_schema.columns WHERE table_name = \
         'project_members' AND column_name = 'project_key')",
    )
    .fetch_one(connection)
    .await
}

database_test! {
async fn keys_become_unique_across_accounts_and_member_rows_lose_only_their_copy_of_the_key(options) -> TestResult {
    // Arrange: the live shape, projects of distinct keys, each with its
    // owner's row, and a member and an invitation besides.
    schema_with(&options, 13, BEFORE_MEMBERS).await?;
    schema_with(&options, 16, BEFORE_GLOBAL_KEYS).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let before = (
        row_counts(&mut connection).await?,
        member_rows(&mut connection).await?,
        owners(&mut connection).await?,
    );
    let insert = "INSERT INTO projects (owner_github_id, key, name, created_at_ms) VALUES ($1, \
                  $2, 'Taken', 0)";

    // Act
    let store = PostgresStore::connect_with(options.clone()).await?;
    let after = (
        row_counts(&mut connection).await?,
        member_rows(&mut connection).await?,
        owners(&mut connection).await?,
    );
    let carried = members_carry_keys(&mut connection).await?;
    let constraints = key_constraints(&mut connection).await?;
    let joined = store.find_project(9, &ProjectKey::parse("web")?).await?;
    let not_joined = store.find_project(8, &ProjectKey::parse("web")?).await?;
    let taken = store
        .create_project(
            Project {
                created_at_ms: 10,
                id: ProjectId {
                    key: ProjectKey::parse("web")?,
                    owner: 8,
                },
                name: "Mine".to_owned(),
                repositories: Vec::new(),
            },
            Seed::default(),
        )
        .await;
    let free = store
        .create_project(
            Project {
                created_at_ms: 10,
                id: ProjectId {
                    key: ProjectKey::parse("docs")?,
                    owner: 9,
                },
                name: "Docs".to_owned(),
                repositories: Vec::new(),
            },
            Seed::default(),
        )
        .await;
    let mut statements = Vec::new();
    for (owner, key) in [(8_i64, "api"), (7, "api"), (8, "fresh")] {
        statements.push(sqlstate(
            sqlx::query(insert)
                .bind(owner)
                .bind(key)
                .execute(&mut connection)
                .await,
        ));
    }
    store.close().await;

    // Assert
    assert_eq!(after, before, "no row changes");
    assert!(!carried, "member rows no longer copy the key");
    assert_eq!(constraints, ["projects_key"]);
    assert_eq!(
        joined.map(|project| (project.id.owner, project.name)),
        Some((7, "Web".to_owned())),
        "a member finds the one project with the key"
    );
    assert_eq!(not_joined, None, "a non-member finds none");
    assert!(
        matches!(taken, Err(SyncError::Refused(Refusal::ProjectExists))),
        "{taken:?}"
    );
    assert!(free.is_ok(), "{free:?}");
    assert_eq!(
        statements,
        [Some("23505".to_owned()), Some("23505".to_owned()), None],
        "another account's key, the account's own key again, and a free key"
    );

    Ok(())
}
}

database_test! {
async fn two_projects_with_one_key_refuse_the_migration_until_the_runbook_rekeys_them(options) -> TestResult {
    // Arrange: `web` of account 7 and `web` of account 8, which the
    // schema at 16 allows.
    schema_with(&options, 13, BEFORE_MEMBERS).await?;
    schema_with(
        &options,
        16,
        "INSERT INTO projects (id, key, name, created_at_ms, owner_github_id) OVERRIDING SYSTEM \
         VALUE VALUES (5, 'web', 'Also web', 5, 8), (6, 'cli', 'Also cli', 6, 0);
         INSERT INTO project_members (project_id, project_key, github_id, role, added_by, \
         added_at_ms) VALUES (5, 'web', 8, 'owner', 8, 5), (6, 'cli', 0, 'owner', 0, 6);",
    )
    .await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let before = (
        row_counts(&mut connection).await?,
        member_rows(&mut connection).await?,
        owners(&mut connection).await?,
        key_constraints(&mut connection).await?,
    );

    // Act
    let started = PostgresStore::connect_with(options.clone()).await;
    let pool = PgPoolOptions::new().connect_with(options.clone()).await?;
    let migrated = MIGRATOR.run(&pool).await;
    pool.close().await;
    let version: i64 = sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations")
        .fetch_one(&mut connection)
        .await?;
    let after = (
        row_counts(&mut connection).await?,
        member_rows(&mut connection).await?,
        owners(&mut connection).await?,
        key_constraints(&mut connection).await?,
    );
    let carried = members_carry_keys(&mut connection).await?;

    // Assert
    assert!(
        matches!(started, Err(DatabaseFailure::Migration)),
        "{:?}",
        started.err()
    );
    let message = migrated.err().map(|error| error.to_string());
    assert!(
        message
            .as_deref()
            .is_some_and(|message| message.contains("projects share the keys cli, web;")),
        "{message:?}"
    );
    assert_eq!(version, 16);
    assert_eq!(after, before, "the migration changed nothing");
    assert!(carried, "member rows keep their keys");

    // Act: the repair of a migration that renames two projects.
    for (id, key) in [(5_i64, "web-8"), (6, "cli-0")] {
        sqlx::query(
            "WITH renamed AS (UPDATE projects SET key = $1 WHERE id = $2 RETURNING id, key) \
             UPDATE project_members m SET project_key = renamed.key FROM renamed WHERE \
             m.project_id = renamed.id",
        )
        .bind(key)
        .bind(id)
        .execute(&mut connection)
        .await?;
    }
    let store = PostgresStore::connect_with(options.clone()).await?;
    let rekeyed = store.find_project(8, &ProjectKey::parse("web-8")?).await?;
    let kept = store.find_project(7, &ProjectKey::parse("web")?).await?;
    store.close().await;

    // Assert
    assert_eq!(
        rekeyed.map(|project| project.name),
        Some("Also web".to_owned())
    );
    assert_eq!(kept.map(|project| project.name), Some("Web".to_owned()));

    Ok(())
}
}

/// Projects of the schema at 17, each `repository` in a form a person or an
/// earlier client stored, with a task and its event in `agentty`.
const BEFORE_REPOSITORIES: &str = "
    INSERT INTO projects (id, key, name, repository, created_at_ms, \
                                   owner_github_id)
    OVERRIDING SYSTEM VALUE
    VALUES
        (1, \
                                   'agentty', 'Agentty', NULL, 1, 7),
        (2, 'web', 'Web', 'https://GitHub.com/Acme/Web.git/', \
                                   2, 7),
        (3, 'cli', 'CLI', 'git@github.com:acme/cli.git', 3, 7),
        (4, 'api', 'API', ' github.com/acme/api ', 4, 7),
        (5, 'docs', 'Docs', 'acme/docs.github.io', 5, 7),
        (6, 'blank', 'Blank', '', 6, 7);
    INSERT INTO milestones (id, project_id, number, title, goal, status, created_by,
        created_at_ms, updated_at_ms, urgency)
    OVERRIDING SYSTEM VALUE
    VALUES (11, 1, 1, 'Ship', '', 'open', 'ada', 1, 1, 'P1');
    INSERT INTO tasks (project_id, number, title, brief, status, created_by, created_at_ms,
        updated_at_ms, milestone_id)
    VALUES (1, 1, 'Fix', '', 'open', 'ada', 5, 5, 11);
    INSERT INTO events (project_id, seq, task_number, milestone_id, kind, actor, at_ms)
    VALUES (1, 1, 1, 11, 'task_created', 'ada', 5);
    SELECT setval(pg_get_serial_sequence('projects', 'id'), max(id)) FROM projects;
";

/// Returns each project's key and repositories, by key.
async fn listed_repositories(
    connection: &mut PgConnection,
) -> Result<Vec<(String, Vec<String>)>, sqlx::Error> {
    sqlx::query_as("SELECT key, repositories FROM projects ORDER BY key")
        .fetch_all(connection)
        .await
}

/// Returns whether `table` has the column `column`.
async fn has_column(
    connection: &mut PgConnection,
    table: &str,
    column: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM information_schema.columns WHERE table_name = $1 AND \
         column_name = $2)",
    )
    .bind(table)
    .bind(column)
    .fetch_one(connection)
    .await
}

database_test! {
async fn each_project_repository_becomes_the_first_it_lists_and_only_a_list_change_names_no_subject(options) -> TestResult {
    // Arrange
    schema_with(&options, 17, BEFORE_REPOSITORIES).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let before = row_counts(&mut connection).await?;
    let insert_event = "INSERT INTO events (project_id, seq, task_number, kind, actor, body, \
                        at_ms) VALUES (1, $1, $2, $3, 'ada', 'o/n', 9)";

    // Act
    PostgresStore::connect_with(options.clone())
        .await?
        .close()
        .await;
    let after = row_counts(&mut connection).await?;
    let listed = listed_repositories(&mut connection).await?;
    let columns = (
        has_column(&mut connection, "projects", "repository").await?,
        has_column(&mut connection, "tasks", "repository").await?,
    );
    let named: Vec<Option<String>> = sqlx::query_scalar("SELECT repository FROM tasks")
        .fetch_all(&mut connection)
        .await?;
    let mut events = Vec::new();
    for (seq, task, kind) in [
        (2_i64, None, "project_repository_added"),
        (3, None, "project_repository_removed"),
        (4, Some(1_i64), "task_repository_set"),
        (5, None, "task_created"),
        (6, Some(1), "project_repository_added"),
    ] {
        let outcome = sqlx::query(insert_event)
            .bind(seq)
            .bind(task)
            .bind(kind)
            .execute(&mut connection)
            .await;
        events.push(sqlstate(outcome));
    }
    let too_many = sqlstate(
        sqlx::query(
            "UPDATE projects SET repositories = ARRAY(SELECT 'o/r' || n FROM generate_series(1, \
             21) n) WHERE key = 'agentty'",
        )
        .execute(&mut connection)
        .await,
    );
    let twenty = sqlstate(
        sqlx::query(
            "UPDATE projects SET repositories = ARRAY(SELECT 'o/r' || n FROM generate_series(1, \
             20) n) WHERE key = 'agentty'",
        )
        .execute(&mut connection)
        .await,
    );

    // Assert
    assert_eq!(after, before, "no row is lost");
    let expected: Vec<(String, Vec<String>)> = [
        ("agentty", None),
        ("api", Some("acme/api")),
        ("blank", None),
        ("cli", Some("acme/cli")),
        ("docs", Some("acme/docs.github.io")),
        ("web", Some("Acme/Web")),
    ]
    .into_iter()
    .map(|(key, name)| {
        (
            key.to_owned(),
            name.map(str::to_owned).into_iter().collect(),
        )
    })
    .collect();
    assert_eq!(listed, expected);
    assert_eq!(
        columns,
        (false, true),
        "`repositories` replaced `repository`"
    );
    assert_eq!(named, [None], "every task names no repository");
    let check = Some("23514".to_owned());
    assert_eq!(
        events,
        [None, None, None, check.clone(), check.clone()],
        "a list change names neither a task nor a milestone, and only a list change does"
    );
    assert_eq!(too_many, check, "a project lists at most 20 repositories");
    assert_eq!(twenty, None);

    Ok(())
}
}

database_test! {
async fn a_repository_that_names_no_github_repository_refuses_the_migration_and_changes_nothing(options) -> TestResult {
    // Arrange
    schema_with(
        &options,
        17,
        "INSERT INTO projects (key, name, repository, created_at_ms, owner_github_id) VALUES \
         ('agentty', 'Agentty', 'github.com/acme/app', 1, 7), ('lab', 'Lab', \
         'gitlab.com/o/n', 2, 7), ('bare', 'Bare', 'agentty', 3, 7), ('dots', 'Dots', \
         'github.com/o/..', 4, 7), ('host', 'Host', 'https://example.com/o/n', 5, 7);",
    )
    .await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let stored = "SELECT key, repository FROM projects ORDER BY key";
    let before: Vec<(String, Option<String>)> =
        sqlx::query_as(stored).fetch_all(&mut connection).await?;

    // Act
    let started = PostgresStore::connect_with(options.clone()).await;
    let pool = PgPoolOptions::new().connect_with(options.clone()).await?;
    let migrated = MIGRATOR.run(&pool).await;
    pool.close().await;
    let version: i64 = sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations")
        .fetch_one(&mut connection)
        .await?;
    let after: Vec<(String, Option<String>)> =
        sqlx::query_as(stored).fetch_all(&mut connection).await?;
    let listing = has_column(&mut connection, "projects", "repositories").await?;

    // Assert
    assert!(
        matches!(started, Err(DatabaseFailure::Migration)),
        "{:?}",
        started.err()
    );
    let message = migrated.err().map(|error| error.to_string());
    assert!(
        message.as_deref().is_some_and(|message| message.contains(
            "the projects bare, dots, host, lab name a repository that is not a GitHub owner/name"
        )),
        "{message:?}"
    );
    assert_eq!(version, 17);
    assert_eq!(after, before, "the migration changed nothing");
    assert!(!listing);

    Ok(())
}
}

/// Rows of the schema at 19, the last before acceptance criteria: project
/// `agentty` with an open and a done milestone, an open and a done task, and
/// an event of each.
const BEFORE_ACCEPTANCE_CRITERIA: &str = "
    INSERT INTO projects (id, key, name, created_at_ms, owner_github_id, next_task_number,
        next_event_seq, next_milestone_number)
    OVERRIDING SYSTEM VALUE
    VALUES (1, 'agentty', 'Agentty', 1, 7, 3, 3, 3);
    INSERT INTO project_members (project_id, github_id, role, added_by, added_at_ms)
    VALUES (1, 7, 'owner', 7, 1);
    INSERT INTO milestones (id, project_id, number, title, goal, status, created_by,
        created_at_ms, updated_at_ms, closed_at_ms, urgency)
    OVERRIDING SYSTEM VALUE
    VALUES
        (11, 1, 1, 'Ship', 'Ship it.', 'open', 'ada', 1, 1, NULL, 'P1'),
        (12, 1, 2, 'Shipped', '', 'done', 'ada', 2, 5, 5, 'P0');
    INSERT INTO tasks (project_id, number, title, brief, status, summary, created_by,
        created_at_ms, updated_at_ms, closed_at_ms, milestone_id)
    VALUES
        (1, 1, 'Fix', 'Fix it. Done: it is fixed.', 'open', NULL, 'ada', 5, 5, NULL, 11),
        (1, 2, 'Fixed', '', 'done', 'Fixed it', 'ada', 6, 8, 8, 12);
    INSERT INTO events (project_id, seq, task_number, milestone_id, kind, actor, at_ms)
    VALUES
        (1, 1, 1, 11, 'task_created', 'ada', 5),
        (1, 2, 2, 12, 'task_created', 'ada', 6);
    SELECT setval(pg_get_serial_sequence('projects', 'id'), max(id)) FROM projects;
";

/// Returns each row of `$table` as JSON without the columns acceptance
/// criteria add, and those a later migration adds or drops, so a row before and
/// after the migration compare.
macro_rules! without_criteria {
    ($connection:expr, $table:literal) => {
        sqlx::query_scalar::<_, serde_json::Value>(concat!(
            "SELECT to_jsonb(r) - 'acceptance_criteria' - 'criteria_confirmed' - 'position' - \
             'urgency' - 'human_input_level' - 'human_input_kind' - 'human_input_when' - \
             'human_input_what' - 'human_input_topic' - 'created_by_github_id' - \
             'human_input_set_at_ms' - 'human_input_text' - 'human_input_by' - \
             'human_input_at_ms' - 'human_input_decision' FROM ",
            $table,
            " r ORDER BY 1"
        ))
        .fetch_all($connection)
        .await
    };
}

/// Returns the sqlstates of the statements that write bad criteria and bad
/// flags of `$table`'s rows 1, open, and 2, done: 11 criteria, 10, no list,
/// a confirmed open row, no flag, and a confirmed done row.
macro_rules! bad_criteria {
    ($connection:expr, $table:literal) => {{
        let mut outcomes = Vec::new();
        for statement in [
            concat!(
                "UPDATE ",
                $table,
                " SET acceptance_criteria = ARRAY(SELECT 'c' || n FROM generate_series(1, 11) n) \
                 WHERE number = 1"
            ),
            concat!(
                "UPDATE ",
                $table,
                " SET acceptance_criteria = ARRAY(SELECT 'c' || n FROM generate_series(1, 10) n) \
                 WHERE number = 1"
            ),
            concat!(
                "UPDATE ",
                $table,
                " SET acceptance_criteria = NULL WHERE number = 1"
            ),
            concat!(
                "UPDATE ",
                $table,
                " SET criteria_confirmed = true WHERE number = 1"
            ),
            concat!(
                "UPDATE ",
                $table,
                " SET criteria_confirmed = NULL WHERE number = 1"
            ),
            concat!(
                "UPDATE ",
                $table,
                " SET criteria_confirmed = true WHERE number = 2"
            ),
        ] {
            outcomes.push(sqlstate(sqlx::query(statement).execute($connection).await));
        }

        outcomes
    }};
}

database_test! {
async fn acceptance_criteria_start_empty_and_unconfirmed_and_change_no_stored_value(options) -> TestResult {
    // Arrange
    schema_with(&options, 19, BEFORE_ACCEPTANCE_CRITERIA).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let before = row_counts(&mut connection).await?;
    let (tasks_before, milestones_before, events_before) = (
        without_criteria!(&mut connection, "tasks")?,
        without_criteria!(&mut connection, "milestones")?,
        without_criteria!(&mut connection, "events")?,
    );

    // Act
    let store = PostgresStore::connect_with(options.clone()).await?;
    let after = row_counts(&mut connection).await?;
    let stored: Vec<(String, i64, Vec<String>, bool)> = sqlx::query_as(
        "SELECT 'task', number, acceptance_criteria, criteria_confirmed FROM tasks UNION ALL \
         SELECT 'milestone', number, acceptance_criteria, criteria_confirmed FROM milestones \
         ORDER BY 1, 2",
    )
    .fetch_all(&mut connection)
    .await?;
    let (tasks_after, milestones_after, events_after) = (
        without_criteria!(&mut connection, "tasks")?,
        without_criteria!(&mut connection, "milestones")?,
        without_criteria!(&mut connection, "events")?,
    );
    let open_before = store.task(&owned("agentty", 7)?, 1, None).await?;
    let task_outcomes = bad_criteria!(&mut connection, "tasks");
    let milestone_outcomes = bad_criteria!(&mut connection, "milestones");
    let access = owned("agentty", 7)?;
    let task = store.task(&access, 2, None).await?;
    let milestone = store
        .milestone(
            &access,
            2,
            MilestoneLimits::ANSWER,
            Staleness {
                now_ms: 10,
                stale_after_ms: STALE_AFTER_MS,
            },
        )
        .await?;
    let open = store.task(&access, 1, None).await?;
    let reopened = store
        .reopen_milestone(
            &access,
            2,
            &Account {
                github_id: 7,
                github_login: "ada".to_owned(),
            },
            11,
        )
        .await?;
    store.close().await;

    // Assert
    assert_eq!(after, before, "no row is lost");
    assert_eq!(tasks_after, tasks_before, "no other task value changes");
    assert_eq!(
        milestones_after, milestones_before,
        "no other milestone value changes"
    );
    assert_eq!(events_after, events_before);
    let empty = |kind: &str, number: i64| (kind.to_owned(), number, Vec::<String>::new(), false);
    assert_eq!(
        stored,
        [
            empty("milestone", 1),
            empty("milestone", 2),
            empty("task", 1),
            empty("task", 2)
        ],
        "every existing row keeps no criteria"
    );
    let check = Some("23514".to_owned());
    let not_null = Some("23502".to_owned());
    // Per table: 11 criteria, 10, no list, confirmed open, no flag, confirmed
    // done.
    let per_table = [check.clone(), None, not_null.clone(), check, not_null, None];
    assert_eq!(task_outcomes, per_table, "tasks");
    assert_eq!(milestone_outcomes, per_table, "milestones");
    assert!(task.entry.task.criteria_confirmed, "a done task reads it");
    assert!(milestone.entry.milestone.criteria_confirmed);
    assert!(
        !reopened.criteria_confirmed,
        "reopening a milestone clears the flag its check allows only on a done one"
    );
    assert_eq!(
        open_before.entry.task.acceptance_criteria,
        Vec::<String>::new()
    );
    let ten: Vec<String> = (1..=10).map(|number| format!("c{number}")).collect();
    assert_eq!(
        open.entry.task.acceptance_criteria, ten,
        "the ten stored criteria read back in order"
    );
    assert_eq!(task.entry.task.acceptance_criteria, Vec::<String>::new());

    Ok(())
}
}

/// Returns each row of `$table` as JSON without the columns the forecast
/// adds, so a row before and after the migration compare.
macro_rules! without_human_input {
    ($connection:expr, $table:literal) => {
        sqlx::query_scalar::<_, serde_json::Value>(concat!(
            "SELECT to_jsonb(r) - 'human_input_level' - 'human_input_kind' - 'human_input_when' - \
             'human_input_what' - 'human_input_topic' - 'created_by_github_id' - \
             'human_input_set_at_ms' - 'human_input_text' - 'human_input_by' - \
             'human_input_at_ms' - 'human_input_decision' FROM ",
            $table,
            " r ORDER BY 1"
        ))
        .fetch_all($connection)
        .await
    };
}

/// Returns the sqlstate of storing, on task 1, the forecast and recorded
/// input `values` give as SQL, in the order level, kind, moment, what, set
/// time, text, login, and time.
async fn store_human_input(connection: &mut PgConnection, values: [&str; 8]) -> Option<String> {
    let [level, kind, when, what, set_at_ms, text, by, at_ms] = values;

    // The values are the literals of the cases above, never input.
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE tasks SET human_input_level = {level}, human_input_kind = {kind}, \
         human_input_when = {when}, human_input_what = {what}, human_input_set_at_ms = \
         {set_at_ms}, human_input_text = {text}, human_input_by = {by}, human_input_at_ms = \
         {at_ms} WHERE number = 1"
    )))
    .execute(connection)
    .await
    .err()
    .and_then(sqlx::Error::into_database_error)
    .and_then(|error| error.code().map(std::borrow::Cow::into_owned))
}

database_test! {
async fn the_forecast_columns_start_unset_and_their_checks_admit_only_the_documented_shapes(options) -> TestResult {
    // Arrange
    schema_with(&options, 20, BEFORE_ACCEPTANCE_CRITERIA).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let before = row_counts(&mut connection).await?;
    let (tasks_before, events_before) = (
        without_human_input!(&mut connection, "tasks")?,
        without_human_input!(&mut connection, "events")?,
    );
    let long = format!("'{}'", "w".repeat(201));
    let kind = "'decision'";
    let what = "'pick the model'";

    // Act
    let store = PostgresStore::connect_with(options.clone()).await?;
    let after = row_counts(&mut connection).await?;
    let (tasks_after, events_after) = (
        without_human_input!(&mut connection, "tasks")?,
        without_human_input!(&mut connection, "events")?,
    );
    let unset: Vec<(Option<String>, Option<String>)> =
        sqlx::query_as("SELECT human_input_level, human_input_text FROM tasks ORDER BY number")
            .fetch_all(&mut connection)
            .await?;
    let read = store.task(&owned("agentty", 7)?, 1, None).await?;
    let null = "NULL";
    let mut outcomes = Vec::new();
    for values in [
        // Unset, none, and each other level in a shape the rules allow.
        [null, null, null, null, null, null, null, null],
        ["'none'", null, null, null, "5", null, null, null],
        ["'likely'", kind, "'mid_work'", what, "5", null, null, null],
        [
            "'certain'",
            "'access'",
            "'at_landing'",
            what,
            "0",
            null,
            null,
            null,
        ],
        [
            "'required'",
            "'manual_action'",
            "'before_start'",
            what,
            "5",
            null,
            null,
            null,
        ],
        [
            "'required'",
            "'approval'",
            "'at_landing'",
            what,
            "5",
            "'Done'",
            "'ada'",
            "6",
        ],
        // A level that is none of the four, and the fields of none.
        ["'maybe'", kind, "'mid_work'", what, "5", null, null, null],
        ["'none'", null, null, null, null, null, null, null],
        ["'none'", kind, null, null, "5", null, null, null],
        ["'none'", null, "'mid_work'", null, "5", null, null, null],
        ["'none'", null, null, what, "5", null, null, null],
        // Another level lacks a field, or holds one outside its values.
        ["'likely'", null, "'mid_work'", what, "5", null, null, null],
        ["'likely'", kind, null, what, "5", null, null, null],
        ["'likely'", kind, "'mid_work'", null, "5", null, null, null],
        ["'likely'", kind, "'mid_work'", what, null, null, null, null],
        [
            "'likely'",
            "'wish'",
            "'mid_work'",
            what,
            "5",
            null,
            null,
            null,
        ],
        ["'likely'", kind, "'later'", what, "5", null, null, null],
        ["'likely'", kind, "'mid_work'", "''", "5", null, null, null],
        [
            "'likely'",
            kind,
            "'mid_work'",
            long.as_str(),
            "5",
            null,
            null,
            null,
        ],
        // A required forecast is due before start or at landing only.
        [
            "'required'",
            kind,
            "'mid_work'",
            what,
            "5",
            null,
            null,
            null,
        ],
        // A forecast with no level has nothing else.
        [null, kind, null, null, null, null, null, null],
        [null, null, null, null, "5", null, null, null],
        // The recorded input is whole, and only on a task with a forecast.
        [
            "'likely'",
            kind,
            "'mid_work'",
            what,
            "5",
            "'Done'",
            null,
            null,
        ],
        [
            "'likely'",
            kind,
            "'mid_work'",
            what,
            "5",
            null,
            "'ada'",
            null,
        ],
        ["'likely'", kind, "'mid_work'", what, "5", null, null, "6"],
        [null, null, null, null, null, "'Done'", "'ada'", "6"],
        [
            "'likely'",
            kind,
            "'mid_work'",
            what,
            "5",
            "''",
            "'ada'",
            "6",
        ],
        [
            "'likely'",
            kind,
            "'mid_work'",
            what,
            "5",
            "'Done'",
            "'ada'",
            "-1",
        ],
        ["'likely'", kind, "'mid_work'", what, "-1", null, null, null],
        // The table keeps the input of any forecast; the domain decides which
        // levels take one.
        ["'none'", null, null, null, "5", "'Done'", "'ada'", "6"],
    ] {
        outcomes.push(store_human_input(&mut connection, values).await);
    }
    store.close().await;

    // Assert
    assert_eq!(after, before, "no row is lost");
    assert_eq!(tasks_after, tasks_before, "no other task value changes");
    assert_eq!(events_after, events_before);
    assert_eq!(
        unset,
        [(None, None), (None, None)],
        "every stored task stays unset"
    );
    assert_eq!(read.entry.task.human_input, None);
    assert_eq!(read.entry.task.human_input_recorded, None);
    let check = Some("23514".to_owned());
    assert_eq!(
        outcomes,
        [
            None,
            None,
            None,
            None,
            None,
            None,
            check.clone(),
            check.clone(),
            check.clone(),
            check.clone(),
            check.clone(),
            check.clone(),
            check.clone(),
            check.clone(),
            check.clone(),
            check.clone(),
            check.clone(),
            check.clone(),
            check.clone(),
            check.clone(),
            check.clone(),
            check.clone(),
            check.clone(),
            check.clone(),
            check.clone(),
            check.clone(),
            check.clone(),
            check.clone(),
            check,
            None,
        ]
    );

    Ok(())
}
}

database_test! {
async fn the_event_kinds_of_the_forecast_are_admitted_and_an_older_image_still_files_tasks(options) -> TestResult {
    // Arrange
    schema_with(&options, 20, BEFORE_ACCEPTANCE_CRITERIA).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let store = PostgresStore::connect_with(options.clone()).await?;
    let event = |kind: &'static str, seq: i64| {
        sqlx::query(
            "INSERT INTO events (project_id, seq, task_number, milestone_id, kind, actor, at_ms) \
             VALUES (1, $1, 1, 11, $2, 'ada', 9)",
        )
        .bind(seq)
        .bind(kind)
    };

    // Act
    let forecast = event("task_human_input_set", 3)
        .execute(&mut connection)
        .await;
    let recorded = event("human_input_recorded", 4)
        .execute(&mut connection)
        .await;
    let edited = event("task_edited", 5).execute(&mut connection).await;
    let unknown = event("task_forecast", 6).execute(&mut connection).await;
    let older_image = sqlx::query(
        "INSERT INTO tasks (project_id, number, title, brief, status, created_by, created_at_ms, \
         updated_at_ms, milestone_id, acceptance_criteria, criteria_confirmed) VALUES (1, 3, \
         'Older', '', 'open', 'ada', 9, 9, 11, '{}', false)",
    )
    .execute(&mut connection)
    .await;
    let index: Option<String> = sqlx::query_scalar(
        "SELECT indexdef FROM pg_indexes WHERE tablename = 'tasks' AND indexname = \
         'tasks_owner_queue'",
    )
    .fetch_optional(&mut connection)
    .await?;
    let filed = store.task(&owned("agentty", 7)?, 3, None).await?;
    store.close().await;

    // Assert
    assert!(forecast.is_ok() && recorded.is_ok() && edited.is_ok());
    assert_eq!(sqlstate(unknown), Some("23514".to_owned()));
    assert!(older_image.is_ok());
    assert_eq!(filed.entry.task.human_input, None);
    let index = index.expect("the owner queue's index exists");
    for part in [
        "(project_id, number)",
        "status = 'open'::text",
        "human_input_level = ANY",
        "human_input_text IS NULL",
    ] {
        assert!(index.contains(part), "{part} in {index}");
    }

    Ok(())
}
}

/// Rows of the schema at 21: two projects with milestones across urgencies
/// (`P0`, `P1`, `P2`, tied urgencies, and a closed milestone).
const BEFORE_POSITION: &str = "
    INSERT INTO projects (id, key, name, created_at_ms, owner_github_id, next_task_number,
        next_event_seq, next_milestone_number)
    OVERRIDING SYSTEM VALUE
    VALUES
        (1, 'alpha', 'Alpha', 1, 7, 1, 1, 5),
        (2, 'beta', 'Beta', 1, 7, 1, 1, 3);
    INSERT INTO project_members (project_id, github_id, role, added_by, added_at_ms)
    VALUES
        (1, 7, 'owner', 7, 1),
        (2, 7, 'owner', 7, 1);
    INSERT INTO milestones (id, project_id, number, title, goal, status, created_by,
        created_at_ms, updated_at_ms, closed_at_ms, urgency)
    OVERRIDING SYSTEM VALUE
    VALUES
        (11, 1, 1, 'Low', '', 'open', 'ada', 1, 1, NULL, 'P2'),
        (12, 1, 2, 'Urgent done', '', 'done', 'ada', 2, 5, 5, 'P0'),
        (13, 1, 3, 'Normal', '', 'open', 'ada', 3, 3, NULL, 'P1'),
        (14, 1, 4, 'Urgent second', '', 'open', 'ada', 4, 4, NULL, 'P0'),
        (21, 2, 1, 'Beta low', '', 'open', 'ada', 1, 1, NULL, 'P2'),
        (22, 2, 2, 'Beta mid', '', 'open', 'ada', 2, 2, NULL, 'P1');
    SELECT setval(pg_get_serial_sequence('projects', 'id'), max(id)) FROM projects;
    SELECT setval(pg_get_serial_sequence('milestones', 'id'), max(id)) FROM milestones;
";

database_test! {
async fn migration_0022_backfills_milestone_positions_and_admits_moved_events(options) -> TestResult {
    // Arrange
    schema_with(&options, 21, BEFORE_POSITION).await?;

    // Act
    let store = PostgresStore::connect_with(options.clone()).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let alpha: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT number, position FROM milestones WHERE project_id = 1 ORDER BY position",
    )
    .fetch_all(&mut connection)
    .await?;
    let beta: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT number, position FROM milestones WHERE project_id = 2 ORDER BY position",
    )
    .fetch_all(&mut connection)
    .await?;
    let rank_only = sqlx::query(
        "INSERT INTO milestones (project_id, number, position, title, goal, status, created_by, \
         created_at_ms, updated_at_ms) VALUES (2, 3, 3, 'Rank only', '', 'open', 'ada', 5, 5)",
    )
    .execute(&mut connection)
    .await;
    let zero_position = sqlx::query(
        "INSERT INTO milestones (project_id, number, position, title, goal, status, created_by, \
         created_at_ms, updated_at_ms) VALUES (2, 4, 0, 'Zero', '', 'open', 'ada', 6, 6)",
    )
    .execute(&mut connection)
    .await;
    let moved_event = sqlx::query(
        "INSERT INTO events (project_id, seq, task_number, milestone_id, kind, actor, body, \
         at_ms) VALUES (1, 1, NULL, 11, 'milestone_moved', 'ada', 'before M3', 7)",
    )
    .execute(&mut connection)
    .await;
    store.close().await;

    // Assert: P0 (M2, M4), then P1 (M3), then P2 (M1)
    assert_eq!(alpha, vec![(2, 1), (4, 2), (3, 3), (1, 4)]);
    assert_eq!(beta, vec![(2, 1), (1, 2)]);
    assert!(rank_only.is_ok(), "{rank_only:?}");
    assert_eq!(sqlstate(zero_position), Some("23514".to_owned()));
    assert!(moved_event.is_ok(), "{moved_event:?}");

    Ok(())
}
}

/// Rows of the schema at 23, the last before milestones lost their
/// urgency: project `alpha` with an open milestone that has an urgency, a
/// done one that has none, and the event of an urgency change, and project
/// `beta` with an open milestone.
const BEFORE_URGENCY_DROP: &str = "
    INSERT INTO projects (id, key, name, created_at_ms, owner_github_id, next_task_number,
        next_event_seq, next_milestone_number)
    OVERRIDING SYSTEM VALUE
    VALUES
        (1, 'alpha', 'Alpha', 1, 7, 1, 2, 3),
        (2, 'beta', 'Beta', 1, 7, 1, 1, 2);
    INSERT INTO project_members (project_id, github_id, role, added_by, added_at_ms)
    VALUES
        (1, 7, 'owner', 7, 1),
        (2, 7, 'owner', 7, 1);
    INSERT INTO milestones (id, project_id, number, position, title, goal, status, created_by,
        created_at_ms, updated_at_ms, closed_at_ms, urgency)
    OVERRIDING SYSTEM VALUE
    VALUES
        (11, 1, 1, 1, 'Ranked', '', 'open', 'ada', 1, 1, NULL, 'P0'),
        (12, 1, 2, 2, 'Shipped', '', 'done', 'ada', 2, 5, 5, NULL),
        (21, 2, 1, 1, 'Beta', '', 'open', 'ada', 1, 1, NULL, 'P2');
    INSERT INTO events (project_id, seq, task_number, milestone_id, kind, actor, body, at_ms)
    VALUES (1, 1, NULL, 11, 'milestone_urgency_changed', 'ada', 'P0, was P1', 4);
    SELECT setval(pg_get_serial_sequence('projects', 'id'), max(id)) FROM projects;
    SELECT setval(pg_get_serial_sequence('milestones', 'id'), max(id)) FROM milestones;
";

database_test! {
async fn migration_0024_drops_the_urgency_column_and_its_check_and_keeps_the_events(options) -> TestResult {
    // Arrange
    schema_with(&options, 23, BEFORE_URGENCY_DROP).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let milestones_before = milestone_rows(&mut connection).await?;
    let positions_before = milestone_positions(&mut connection).await?;
    let checks_before = urgency_checks(&mut connection).await?;

    // Act
    let store = PostgresStore::connect_with(options.clone()).await?;
    let milestones_after = milestone_rows(&mut connection).await?;
    let positions_after = milestone_positions(&mut connection).await?;
    let columns: Vec<(String,)> = sqlx::query_as(
        "SELECT column_name FROM information_schema.columns WHERE table_name = 'milestones' AND \
         column_name = 'urgency'",
    )
    .fetch_all(&mut connection)
    .await?;
    let checks_after = urgency_checks(&mut connection).await?;
    let with_urgency = sqlstate(
        sqlx::query(
            "INSERT INTO milestones (project_id, number, position, title, goal, status, \
             created_by, created_at_ms, updated_at_ms, urgency) VALUES (2, 2, 2, 'Later', '', \
             'open', 'ada', 9, 9, 'P1')",
        )
        .execute(&mut connection)
        .await,
    );
    let staleness = Staleness {
        now_ms: 10,
        stale_after_ms: STALE_AFTER_MS,
    };
    let read = store
        .milestone(&owned("alpha", 7)?, 1, MilestoneLimits::ANSWER, staleness)
        .await?;
    let created = store
        .create_milestone(&owned("beta", 7)?, new_milestone("Next")?)
        .await?;
    store.close().await;

    // Assert
    assert_eq!(checks_before, ["milestones_urgency_check"]);
    assert!(columns.is_empty(), "{columns:?}");
    assert!(checks_after.is_empty(), "{checks_after:?}");
    assert_eq!(with_urgency.as_deref(), Some("42703"), "undefined column");
    assert_eq!(
        milestones_after, milestones_before,
        "no other column changes"
    );
    assert_eq!(positions_after, positions_before);
    assert_eq!(created.number, 2);
    assert_eq!(
        read.events
            .iter()
            .map(|event| (event.kind, event.body.as_deref()))
            .collect::<Vec<_>>(),
        [(EventKind::MilestoneUrgencyChanged, Some("P0, was P1"))],
        "the history keeps the old urgencies"
    );

    Ok(())
}
}

/// Returns every milestone's project, number, and position.
async fn milestone_positions(connection: &mut PgConnection) -> TestResult<Vec<(i64, i64, i64)>> {
    Ok(sqlx::query_as(
        "SELECT project_id, number, position FROM milestones ORDER BY project_id, number",
    )
    .fetch_all(connection)
    .await?)
}

/// Returns the names of the checks of `milestones` that mention urgency.
async fn urgency_checks(connection: &mut PgConnection) -> TestResult<Vec<String>> {
    let names: Vec<(String,)> = sqlx::query_as(
        "SELECT conname FROM pg_constraint WHERE conrelid = 'milestones'::regclass AND contype = \
         'c' AND conname LIKE '%urgency%' ORDER BY conname",
    )
    .fetch_all(connection)
    .await?;

    Ok(names.into_iter().map(|(name,)| name).collect())
}

/// Rows of the schema at 24, the last before a forecast could name a topic:
/// project `alpha` with an unset task, one forecast `likely`, and one
/// forecast `none`.
const BEFORE_TOPIC: &str = "
    INSERT INTO projects (id, key, name, created_at_ms, owner_github_id, next_task_number,
        next_event_seq, next_milestone_number)
    OVERRIDING SYSTEM VALUE
    VALUES (1, 'alpha', 'Alpha', 1, 7, 4, 4, 2);
    INSERT INTO project_members (project_id, github_id, role, added_by, added_at_ms)
    VALUES (1, 7, 'owner', 7, 1);
    INSERT INTO milestones (id, project_id, number, position, title, goal, status, created_by,
        created_at_ms, updated_at_ms, closed_at_ms)
    OVERRIDING SYSTEM VALUE
    VALUES (11, 1, 1, 1, 'Ship', 'Ship it.', 'open', 'ada', 1, 1, NULL);
    INSERT INTO tasks (project_id, number, title, brief, status, summary, created_by,
        created_at_ms, updated_at_ms, closed_at_ms, milestone_id, human_input_level,
        human_input_kind, human_input_when, human_input_what, human_input_set_at_ms)
    VALUES
        (1, 1, 'Unset', '', 'open', NULL, 'ada', 5, 5, NULL, 11, NULL, NULL, NULL, NULL, NULL),
        (1, 2, 'Likely', '', 'open', NULL, 'ada', 5, 5, NULL, 11, 'likely', 'approval',
            'at_landing', 'land it', 5),
        (1, 3, 'None', '', 'open', NULL, 'ada', 5, 5, NULL, 11, 'none', NULL, NULL, NULL, 5);
    INSERT INTO events (project_id, seq, task_number, milestone_id, kind, actor, at_ms)
    VALUES
        (1, 1, 1, 11, 'task_created', 'ada', 5),
        (1, 2, 2, 11, 'task_created', 'ada', 5),
        (1, 3, 3, 11, 'task_created', 'ada', 5);
    SELECT setval(pg_get_serial_sequence('projects', 'id'), max(id)) FROM projects;
    SELECT setval(pg_get_serial_sequence('milestones', 'id'), max(id)) FROM milestones;
";

/// Returns every task as JSON, without its topic, which migration 0025 adds.
async fn tasks_without_topic(connection: &mut PgConnection) -> TestResult<Vec<serde_json::Value>> {
    Ok(sqlx::query_scalar(
        "SELECT to_jsonb(t) - 'human_input_topic' - 'created_by_github_id' - \
         'human_input_decision' FROM tasks t ORDER BY number",
    )
    .fetch_all(connection)
    .await?)
}

/// Returns the sqlstate of storing `topic`, an SQL literal, on task `number`.
async fn store_topic(connection: &mut PgConnection, number: i64, topic: &str) -> Option<String> {
    // The topic is a literal of the cases below, never input.
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE tasks SET human_input_topic = {topic} WHERE number = {number}"
    )))
    .execute(connection)
    .await
    .err()
    .and_then(sqlx::Error::into_database_error)
    .and_then(|error| error.code().map(std::borrow::Cow::into_owned))
}

database_test! {
async fn migration_0025_adds_a_topic_that_only_a_forecast_above_none_takes_from_a_fixed_set(options) -> TestResult {
    // Arrange
    schema_with(&options, 24, BEFORE_TOPIC).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let before = row_counts(&mut connection).await?;
    let tasks_before = tasks_without_topic(&mut connection).await?;

    // Act
    let store = PostgresStore::connect_with(options.clone()).await?;
    let after = row_counts(&mut connection).await?;
    let tasks_after = tasks_without_topic(&mut connection).await?;
    let topics: Vec<Option<String>> =
        sqlx::query_scalar("SELECT human_input_topic FROM tasks ORDER BY number")
            .fetch_all(&mut connection)
            .await?;
    let mut accepted = Vec::new();
    for topic in [
        "'merge'",
        "'takeover'",
        "'dependency_bump'",
        "'data_deletion'",
        "'spending'",
        "'release'",
        "'public_api_break'",
    ] {
        accepted.push(store_topic(&mut connection, 2, topic).await);
    }
    let unknown = store_topic(&mut connection, 2, "'lunch'").await;
    let on_none = store_topic(&mut connection, 3, "'merge'").await;
    let on_unset = store_topic(&mut connection, 1, "'merge'").await;
    let cleared = store_topic(&mut connection, 2, "NULL").await;
    let older_image = sqlx::query(
        "INSERT INTO tasks (project_id, number, title, brief, status, created_by, created_at_ms, \
         updated_at_ms, milestone_id, human_input_level, human_input_kind, human_input_when, \
         human_input_what, human_input_set_at_ms) VALUES (1, 4, 'Older', '', 'open', 'ada', 6, 6, \
         11, 'likely', 'decision', 'mid_work', 'ask', 6)",
    )
    .execute(&mut connection)
    .await;
    store.close().await;

    // Assert
    assert_eq!(after, before, "no row is lost");
    assert_eq!(tasks_after, tasks_before, "no other task value changes");
    assert_eq!(topics, [None, None, None], "every stored forecast has none");
    assert_eq!(accepted, vec![None; 7], "each topic of the set is stored");
    assert_eq!(unknown.as_deref(), Some("23514"), "a topic outside the set");
    assert_eq!(on_none.as_deref(), Some("23514"), "none takes no topic");
    assert_eq!(on_unset.as_deref(), Some("23514"), "unset takes no topic");
    assert_eq!(cleared, None);
    assert!(older_image.is_ok(), "{older_image:?}");

    Ok(())
}
}

/// Rows of the schema at 25, the last before a task kept its creator's
/// identifier, with the members `7` and `8` of `alpha` and `9` of `beta`:
///
/// - `alpha` 1 by `Ada`, whose token (7) is a member: 7.
/// - `alpha` 2 by `bob`, whose claim as `BOB` (8) is a member: 8.
/// - `alpha` 3 by `eve`, whose token (50) is no member of `alpha`: null.
/// - `alpha` 4 by `ghost`, in neither table: null.
/// - `alpha` 5 by `recycled`, a claim by member 8 that a later token by account
///   60, not a member, took over: null.
/// - `beta` 1 by `ada`, whose account 7 is no member of `beta`: null.
/// - `beta` 2 by `zed`, whose token (9) is a member: 9.
const BEFORE_CREATOR: &str = "
    INSERT INTO projects (id, key, name, created_at_ms, owner_github_id, next_task_number,
        next_event_seq, next_milestone_number)
    OVERRIDING SYSTEM VALUE
    VALUES (1, 'alpha', 'Alpha', 1, 7, 6, 1, 2), (2, 'beta', 'Beta', 1, 9, 3, 1, 2);
    INSERT INTO project_members (project_id, github_id, role, added_by, added_at_ms)
    VALUES (1, 7, 'owner', 7, 1), (1, 8, 'member', 7, 1), (2, 9, 'owner', 9, 1);
    INSERT INTO milestones (id, project_id, number, position, title, goal, status, created_by,
        created_at_ms, updated_at_ms, closed_at_ms)
    OVERRIDING SYSTEM VALUE
    VALUES (11, 1, 1, 1, 'Ship', 'Ship it.', 'open', 'ada', 1, 1, NULL),
        (12, 2, 1, 1, 'Ship', 'Ship it.', 'open', 'zed', 1, 1, NULL);
    INSERT INTO tasks (project_id, number, title, brief, status, created_by, created_at_ms,
        updated_at_ms, milestone_id)
    VALUES
        (1, 1, 'Ada', '', 'open', 'Ada', 5, 5, 11),
        (1, 2, 'Bob', '', 'open', 'bob', 5, 5, 11),
        (1, 3, 'Eve', '', 'open', 'eve', 5, 5, 11),
        (1, 4, 'Ghost', '', 'open', 'ghost', 5, 5, 11),
        (1, 5, 'Recycled', '', 'open', 'recycled', 5, 5, 11),
        (2, 1, 'Ada elsewhere', '', 'open', 'ada', 5, 5, 12),
        (2, 2, 'Zed', '', 'open', 'zed', 5, 5, 12);
    INSERT INTO claims (project_id, task_number, id_hash, github_id, github_login,
        claimed_at_ms, last_activity_at_ms, ended_at_ms)
    VALUES
        (1, 2, sha256('clm_bob'), 8, 'BOB', 6, 6, 7),
        (1, 5, sha256('clm_recycled'), 8, 'recycled', 6, 6, 7);
    INSERT INTO tokens (hash, id, github_id, github_login, name, created_at_ms)
    VALUES
        (sha256('ags_ada'), 'tok_ada', 7, 'ada', 'ada', 2),
        (sha256('ags_eve'), 'tok_eve', 50, 'eve', 'eve', 2),
        (sha256('ags_recycled'), 'tok_recycled', 60, 'recycled', 'recycled', 9),
        (sha256('ags_zed'), 'tok_zed', 9, 'zed', 'zed', 2);
    SELECT setval(pg_get_serial_sequence('projects', 'id'), max(id)) FROM projects;
    SELECT setval(pg_get_serial_sequence('milestones', 'id'), max(id)) FROM milestones;
";

/// The statements of migration 0026, which a second run must not change.
const CREATOR_MIGRATION: &str = include_str!("../../../migrations/026_task_creator_github_id.sql");

/// Returns every task with the identifier of its creator, by project and
/// number.
async fn creator_ids(
    connection: &mut PgConnection,
) -> Result<Vec<(i64, i64, Option<i64>)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT project_id, number, created_by_github_id FROM tasks ORDER BY project_id, number",
    )
    .fetch_all(connection)
    .await
}

database_test! {
async fn migration_0026_names_the_creator_of_a_task_only_where_a_member_of_its_project_has_the_login(options) -> TestResult {
    // Arrange
    schema_with(&options, 25, BEFORE_CREATOR).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let before = row_counts(&mut connection).await?;

    // Act
    let store = PostgresStore::connect_with(options.clone()).await?;
    let after = row_counts(&mut connection).await?;
    let filled = creator_ids(&mut connection).await?;
    connection.execute(CREATOR_MIGRATION).await?;
    let refilled = creator_ids(&mut connection).await?;
    let negative = sqlx::query("UPDATE tasks SET created_by_github_id = -1 WHERE number = 1")
        .execute(&mut connection)
        .await
        .err()
        .and_then(sqlx::Error::into_database_error)
        .and_then(|error| error.code().map(std::borrow::Cow::into_owned));
    let older_image = sqlx::query(
        "INSERT INTO tasks (project_id, number, title, brief, status, created_by, created_at_ms, \
         updated_at_ms, milestone_id) VALUES (1, 6, 'Older', '', 'open', 'ada', 6, 6, 11)",
    )
    .execute(&mut connection)
    .await;
    store.close().await;

    // Assert
    assert_eq!(after, before, "no row is lost");
    assert_eq!(
        filled,
        [
            (1, 1, Some(7)),
            (1, 2, Some(8)),
            (1, 3, None),
            (1, 4, None),
            (1, 5, None),
            (2, 1, None),
            (2, 2, Some(9)),
        ]
    );
    assert_eq!(refilled, filled, "a second run changes nothing");
    assert_eq!(negative.as_deref(), Some("23514"), "no negative identifier");
    assert!(older_image.is_ok(), "{older_image:?}");

    Ok(())
}
}

/// Returns the `SQLSTATE` of storing the decision named by `values`, an SQL
/// tuple of the cases below, never input, for project 1.
async fn store_decision(connection: &mut PgConnection, values: &str) -> Option<String> {
    sqlstate(
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO standing_decisions (project_id, topic, text, set_by, set_at_ms) VALUES \
             {values}"
        )))
        .execute(connection)
        .await,
    )
}

/// Returns the `SQLSTATE` of appending an event of `kind` to project 1,
/// naming `names` as its task and milestone, an SQL tuple of the cases
/// below, never input.
async fn store_event(connection: &mut PgConnection, kind: &str, names: &str) -> Option<String> {
    sqlstate(
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO events (project_id, seq, task_number, milestone_id, kind, actor, at_ms) \
             SELECT 1, coalesce(max(seq), 0) + 1, {names}, '{kind}', 'ada', 9 FROM events"
        )))
        .execute(connection)
        .await,
    )
}

database_test! {
async fn migration_0027_adds_the_empty_decisions_table_and_admits_their_events(options) -> TestResult {
    // Arrange
    schema_with(&options, 25, BEFORE_TOPIC).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let before = row_counts(&mut connection).await?;
    let tasks_before = tasks_without_topic(&mut connection).await?;

    // Act
    let store = PostgresStore::connect_with(options.clone()).await?;
    let after = row_counts(&mut connection).await?;
    let tasks_after = tasks_without_topic(&mut connection).await?;
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM standing_decisions")
        .fetch_one(&mut connection)
        .await?;
    let mut accepted = Vec::new();
    for topic in [
        "merge",
        "takeover",
        "dependency_bump",
        "data_deletion",
        "spending",
        "release",
        "public_api_break",
    ] {
        accepted.push(
            store_decision(&mut connection, &format!("(1, '{topic}', 'Yes', 'ada', 5)")).await,
        );
    }
    let twice = store_decision(&mut connection, "(1, 'merge', 'Again', 'ada', 6)").await;
    let unknown = store_decision(&mut connection, "(1, 'lunch', 'Yes', 'ada', 5)").await;
    let empty = store_decision(&mut connection, "(1, 'merge', '', 'ada', 5)").await;
    let long = store_decision(
        &mut connection,
        &format!("(1, 'merge', '{}', 'ada', 5)", "x".repeat(2_001)),
    )
    .await;
    let negative = store_decision(&mut connection, "(1, 'merge', 'Yes', 'ada', -1)").await;
    let elsewhere = store_decision(&mut connection, "(9, 'merge', 'Yes', 'ada', 5)").await;
    let set = store_event(&mut connection, "decision_set", "NULL, NULL").await;
    let revoked = store_event(&mut connection, "decision_revoked", "NULL, NULL").await;
    let named = store_event(&mut connection, "decision_set", "1, 11").await;
    let named_task = store_event(&mut connection, "decision_revoked", "1, NULL").await;
    let nameless = store_event(&mut connection, "task_created", "NULL, NULL").await;
    let repository = store_event(&mut connection, "project_repository_added", "NULL, NULL").await;
    let moved = store_event(&mut connection, "milestone_moved", "NULL, 11").await;
    let older_image = sqlx::query(
        "INSERT INTO tasks (project_id, number, title, brief, status, created_by, created_at_ms, \
         updated_at_ms, milestone_id) VALUES (1, 4, 'Older', '', 'open', 'ada', 6, 6, 11)",
    )
    .execute(&mut connection)
    .await;
    store.close().await;

    // Assert
    assert_eq!(stored, 0, "the table starts empty");
    assert_eq!(after, before, "no row is lost");
    assert_eq!(tasks_after, tasks_before, "no task value changes");
    assert_eq!(accepted, vec![None; 7], "each topic of the set is stored");
    assert_eq!(twice.as_deref(), Some("23505"), "one decision per topic");
    assert_eq!(unknown.as_deref(), Some("23514"), "a topic outside the set");
    assert_eq!(
        empty.as_deref(),
        Some("23514"),
        "a text of 1 character at least"
    );
    assert_eq!(
        long.as_deref(),
        Some("23514"),
        "a text of 2,000 characters at most"
    );
    assert_eq!(
        negative.as_deref(),
        Some("23514"),
        "a time from the epoch on"
    );
    assert_eq!(
        elsewhere.as_deref(),
        Some("23503"),
        "a decision of a project"
    );
    assert_eq!(
        (set, revoked),
        (None, None),
        "the two new kinds name nothing"
    );
    assert_eq!(
        named.as_deref(),
        Some("23514"),
        "a decision names no milestone"
    );
    assert_eq!(
        named_task.as_deref(),
        Some("23514"),
        "a decision names no task"
    );
    assert_eq!(
        nameless.as_deref(),
        Some("23514"),
        "a task event names its task"
    );
    assert_eq!(
        repository, None,
        "the repositories' events still name nothing"
    );
    assert_eq!(moved, None, "the earlier kinds are still admitted");
    assert!(older_image.is_ok(), "{older_image:?}");

    Ok(())
}
}

/// Rows of the schema at 27, the last before notices were kept: project
/// `alpha` with open tasks 1 and 2.
const BEFORE_NOTICES: &str = "
    INSERT INTO projects (id, key, name, created_at_ms, owner_github_id, next_task_number,
        next_event_seq, next_milestone_number)
    OVERRIDING SYSTEM VALUE
    VALUES (1, 'alpha', 'Alpha', 1, 7, 3, 3, 2);
    INSERT INTO project_members (project_id, github_id, role, added_by, added_at_ms)
    VALUES (1, 7, 'owner', 7, 1);
    INSERT INTO milestones (id, project_id, number, position, title, goal, status, created_by,
        created_at_ms, updated_at_ms, closed_at_ms)
    OVERRIDING SYSTEM VALUE
    VALUES (11, 1, 1, 1, 'Ship', 'Ship it.', 'open', 'ada', 1, 1, NULL);
    INSERT INTO tasks (project_id, number, title, brief, status, summary, created_by,
        created_at_ms, updated_at_ms, closed_at_ms, milestone_id)
    VALUES
        (1, 1, 'One', '', 'open', NULL, 'ada', 5, 5, NULL, 11),
        (1, 2, 'Two', '', 'open', NULL, 'ada', 5, 5, NULL, 11);
    INSERT INTO events (project_id, seq, task_number, milestone_id, kind, actor, at_ms)
    VALUES (1, 1, 1, 11, 'task_created', 'ada', 5), (1, 2, 2, 11, 'task_created', 'ada', 5);
    SELECT setval(pg_get_serial_sequence('projects', 'id'), max(id)) FROM projects;
    SELECT setval(pg_get_serial_sequence('milestones', 'id'), max(id)) FROM milestones;
";

database_test! {
async fn migration_0028_adds_an_empty_notices_table_whose_rows_keep_to_their_shapes(options) -> TestResult {
    // Arrange
    schema_with(&options, 27, BEFORE_NOTICES).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let before = row_counts(&mut connection).await?;

    // Act
    let store = PostgresStore::connect_with(options.clone()).await?;
    store.close().await;
    let after = row_counts(&mut connection).await?;
    let notices: i64 = sqlx::query_scalar("SELECT count(*) FROM question_notices")
        .fetch_one(&mut connection)
        .await?;
    let mut accepted = Vec::new();
    for statement in [
        "INSERT INTO question_notices (project_id, task_number, set_at_ms, status, outcome, \
         attempts, due_at_ms, created_at_ms, updated_at_ms) VALUES (1, 1, 5, 'pending', NULL, 0, \
         9, 6, 6)",
        "INSERT INTO question_notices (project_id, task_number, set_at_ms, status, outcome, \
         attempts, due_at_ms, created_at_ms, updated_at_ms) VALUES (1, 1, 6, 'sent', 'sent', 1, \
         9, 6, 7)",
        "INSERT INTO question_notices (project_id, task_number, set_at_ms, status, outcome, \
         attempts, due_at_ms, created_at_ms, updated_at_ms) VALUES (1, 1, 7, 'skipped', \
         'opted_out', 1, 9, 6, 7)",
        "INSERT INTO question_notices (project_id, task_number, set_at_ms, status, outcome, \
         attempts, due_at_ms, created_at_ms, updated_at_ms) VALUES (1, 1, 8, 'obsolete', NULL, 0, \
         9, 6, 7)",
        "INSERT INTO question_notices (project_id, task_number, set_at_ms, status, outcome, \
         attempts, due_at_ms, created_at_ms, updated_at_ms) VALUES (1, 1, 9, 'failed', NULL, 5, \
         9, 6, 7)",
    ] {
        accepted.push(
            connection
                .execute(statement)
                .await
                .map(|done| done.rows_affected())
                .ok(),
        );
    }
    let mut violations = Vec::new();
    for statement in [
        // The key is unique.
        "INSERT INTO question_notices (project_id, task_number, set_at_ms, status, attempts, \
         due_at_ms, created_at_ms, updated_at_ms) VALUES (1, 1, 5, 'pending', 0, 9, 6, 6)",
        // The task is the project's.
        "INSERT INTO question_notices (project_id, task_number, set_at_ms, status, attempts, \
         due_at_ms, created_at_ms, updated_at_ms) VALUES (1, 3, 5, 'pending', 0, 9, 6, 6)",
        "INSERT INTO question_notices (project_id, task_number, set_at_ms, status, attempts, \
         due_at_ms, created_at_ms, updated_at_ms) VALUES (2, 1, 5, 'pending', 0, 9, 6, 6)",
        // The status is one of five.
        "INSERT INTO question_notices (project_id, task_number, set_at_ms, status, attempts, \
         due_at_ms, created_at_ms, updated_at_ms) VALUES (1, 2, 5, 'done', 0, 9, 6, 6)",
        // The outcome follows the status.
        "INSERT INTO question_notices (project_id, task_number, set_at_ms, status, attempts, \
         due_at_ms, created_at_ms, updated_at_ms) VALUES (1, 2, 6, 'sent', 0, 9, 6, 6)",
        "INSERT INTO question_notices (project_id, task_number, set_at_ms, status, outcome, \
         attempts, due_at_ms, created_at_ms, updated_at_ms) VALUES (1, 2, 7, 'skipped', 'sent', \
         1, 9, 6, 6)",
        "INSERT INTO question_notices (project_id, task_number, set_at_ms, status, outcome, \
         attempts, due_at_ms, created_at_ms, updated_at_ms) VALUES (1, 2, 8, 'pending', \
         'opted_out', 0, 9, 6, 6)",
        // Counts and times are never negative or backwards.
        "INSERT INTO question_notices (project_id, task_number, set_at_ms, status, attempts, \
         due_at_ms, created_at_ms, updated_at_ms) VALUES (1, 2, 9, 'pending', -1, 9, 6, 6)",
        "INSERT INTO question_notices (project_id, task_number, set_at_ms, status, attempts, \
         due_at_ms, created_at_ms, updated_at_ms) VALUES (1, 2, 10, 'pending', 0, -9, 6, 6)",
        "INSERT INTO question_notices (project_id, task_number, set_at_ms, status, attempts, \
         due_at_ms, created_at_ms, updated_at_ms) VALUES (1, 2, 11, 'pending', 0, 9, 6, 5)",
    ] {
        violations.push(violation(&mut connection, statement).await);
    }
    let due_index: Option<String> = sqlx::query_scalar(
        "SELECT indexdef FROM pg_indexes WHERE tablename = 'question_notices' AND indexname = \
         'question_notices_due'",
    )
    .fetch_optional(&mut connection)
    .await?;

    // Assert
    assert_eq!(after, before, "no other row changes");
    assert_eq!(notices, 0);
    assert_eq!(accepted, vec![Some(1); 5], "each status has a valid shape");
    let expected = [
        ("23505", "question_notices_pkey"),
        ("23503", "question_notices_task"),
        ("23503", "question_notices_task"),
        ("23514", "question_notices_status"),
        ("23514", "question_notices_outcome"),
        ("23514", "question_notices_outcome"),
        ("23514", "question_notices_outcome"),
        ("23514", "question_notices_attempts"),
        ("23514", "question_notices_times"),
        ("23514", "question_notices_times"),
    ]
    .map(|(code, constraint)| Some((code.to_owned(), constraint.to_owned())));
    assert_eq!(violations, expected);
    let due_index = due_index.unwrap_or_default();
    assert!(
        due_index.contains("(due_at_ms)") && due_index.contains("status = 'pending'"),
        "{due_index}"
    );

    Ok(())
}
}

/// Returns every task as JSON, without the topic of the decision that
/// answered it, which migration 0029 adds.
async fn tasks_without_decision(
    connection: &mut PgConnection,
) -> TestResult<Vec<serde_json::Value>> {
    Ok(sqlx::query_scalar(
        "SELECT to_jsonb(t) - 'human_input_decision' FROM tasks t ORDER BY number",
    )
    .fetch_all(connection)
    .await?)
}

/// Returns the `SQLSTATE` of storing `answer`, an SQL tuple of the cases
/// below, never input, as the recorded input of task `number`.
async fn store_answer(connection: &mut PgConnection, number: i64, answer: &str) -> Option<String> {
    sqlstate(
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE tasks SET human_input_text = 'Yes', human_input_by = 'ada', human_input_at_ms \
             = 5, human_input_decision = {answer} WHERE number = {number}"
        )))
        .execute(connection)
        .await,
    )
}

database_test! {
async fn migration_0029_keeps_the_decision_of_an_answer_and_admits_its_withdrawal(options) -> TestResult {
    // Arrange
    schema_with(&options, 28, BEFORE_TOPIC).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let before = row_counts(&mut connection).await?;
    let tasks_before = tasks_without_decision(&mut connection).await?;

    // Act
    let store = PostgresStore::connect_with(options.clone()).await?;
    let after = row_counts(&mut connection).await?;
    let tasks_after = tasks_without_decision(&mut connection).await?;
    let decisions: Vec<Option<String>> =
        sqlx::query_scalar("SELECT human_input_decision FROM tasks ORDER BY number")
            .fetch_all(&mut connection)
            .await?;
    let mut accepted = Vec::new();
    for topic in ["'merge'", "'takeover'", "'dependency_bump'", "NULL"] {
        accepted.push(store_answer(&mut connection, 2, topic).await);
    }
    let always_asks = store_answer(&mut connection, 2, "'release'").await;
    let unknown = store_answer(&mut connection, 2, "'lunch'").await;
    let unanswered = sqlstate(
        sqlx::query("UPDATE tasks SET human_input_decision = 'merge' WHERE number = 3")
            .execute(&mut connection)
            .await,
    );
    let withdrawn = store_event(&mut connection, "human_input_withdrawn", "2, 11").await;
    let nameless = store_event(&mut connection, "human_input_withdrawn", "NULL, NULL").await;
    let moved = store_event(&mut connection, "decision_revoked", "NULL, NULL").await;
    let older_image = sqlx::query(
        "INSERT INTO tasks (project_id, number, title, brief, status, created_by, created_at_ms, \
         updated_at_ms, milestone_id, human_input_text, human_input_by, human_input_at_ms, \
         human_input_level, human_input_kind, human_input_when, human_input_what, \
         human_input_set_at_ms) VALUES (1, 4, 'Older', '', 'open', 'ada', 6, 6, 11, 'Yes', 'ada', \
         6, 'likely', 'decision', 'mid_work', 'ask', 6)",
    )
    .execute(&mut connection)
    .await;
    store.close().await;

    // Assert
    assert_eq!(after, before, "no row is lost");
    assert_eq!(tasks_after, tasks_before, "no other task value changes");
    assert_eq!(
        decisions,
        [None, None, None],
        "every stored answer is a person's"
    );
    assert_eq!(accepted, vec![None; 4], "each topic a decision may have");
    assert_eq!(
        always_asks.as_deref(),
        Some("23514"),
        "a topic no decision has"
    );
    assert_eq!(unknown.as_deref(), Some("23514"), "a topic outside the set");
    assert_eq!(
        unanswered.as_deref(),
        Some("23514"),
        "only a recorded input names a decision"
    );
    assert_eq!(withdrawn, None, "the new kind is admitted");
    assert_eq!(nameless.as_deref(), Some("23514"), "and names a task");
    assert_eq!(moved, None, "the earlier kinds are still admitted");
    assert!(older_image.is_ok(), "{older_image:?}");

    Ok(())
}
}

database_test! {
async fn migration_0030_adds_an_empty_ideas_table_whose_rows_keep_to_their_shapes(options) -> TestResult {
    // Arrange
    schema_with(&options, 29, BEFORE_NOTICES).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let before = row_counts(&mut connection).await?;

    // Act
    let store = PostgresStore::connect_with(options.clone()).await?;
    let after = row_counts(&mut connection).await?;
    let ideas: i64 = sqlx::query_scalar("SELECT count(*) FROM ideas")
        .fetch_one(&mut connection)
        .await?;
    let mut accepted = Vec::new();
    for statement in [
        "INSERT INTO ideas (project_id, id, submitter, text, state, submitted_at_ms, \
         updated_at_ms) VALUES (1, 'idea_1', 'ada', 'Add search', 'submitted', 5, 5)",
        "INSERT INTO ideas (project_id, id, submitter, text, state, submitted_at_ms, \
         updated_at_ms) VALUES (1, 'idea_2', 'ada', 'Add search', 'planning', 5, 6)",
        "INSERT INTO ideas (project_id, id, submitter, text, state, proposal, submitted_at_ms, \
         updated_at_ms) VALUES (1, 'idea_3', 'ada', 'Add search', 'proposed', '{}', 5, 7)",
        "INSERT INTO ideas (project_id, id, submitter, text, state, failure, submitted_at_ms, \
         updated_at_ms) VALUES (1, 'idea_4', 'ada', 'Add search', 'failed', 'No budget', 5, 7)",
        "INSERT INTO ideas (project_id, id, submitter, text, state, proposal, submitted_at_ms, \
         updated_at_ms) VALUES (1, 'idea_5', 'ada', 'Add search', 'accepted', '{}', 5, 8)",
        "INSERT INTO ideas (project_id, id, submitter, text, state, proposal, submitted_at_ms, \
         updated_at_ms) VALUES (1, 'idea_6', 'ada', 'Add search', 'rejected', '{}', 5, 8)",
    ] {
        accepted.push(
            connection
                .execute(statement)
                .await
                .map(|done| done.rows_affected())
                .ok(),
        );
    }
    let mut violations = Vec::new();
    for statement in [
        // The key is unique, and the project exists.
        "INSERT INTO ideas (project_id, id, submitter, text, state, submitted_at_ms, \
         updated_at_ms) VALUES (1, 'idea_1', 'ada', 'Add search', 'submitted', 5, 5)",
        "INSERT INTO ideas (project_id, id, submitter, text, state, submitted_at_ms, \
         updated_at_ms) VALUES (2, 'idea_7', 'ada', 'Add search', 'submitted', 5, 5)",
        // The text is 1 to 4,000 characters.
        "INSERT INTO ideas (project_id, id, submitter, text, state, submitted_at_ms, \
         updated_at_ms) VALUES (1, 'idea_7', 'ada', '', 'submitted', 5, 5)",
        "INSERT INTO ideas (project_id, id, submitter, text, state, submitted_at_ms, \
         updated_at_ms) VALUES (1, 'idea_7', 'ada', repeat('x', 4001), 'submitted', 5, 5)",
        // The state is one of six.
        "INSERT INTO ideas (project_id, id, submitter, text, state, submitted_at_ms, \
         updated_at_ms) VALUES (1, 'idea_7', 'ada', 'Add search', 'done', 5, 5)",
        // A failure belongs to a failed idea, and is 1 to 300 characters.
        "INSERT INTO ideas (project_id, id, submitter, text, state, submitted_at_ms, \
         updated_at_ms) VALUES (1, 'idea_7', 'ada', 'Add search', 'failed', 5, 5)",
        "INSERT INTO ideas (project_id, id, submitter, text, state, failure, submitted_at_ms, \
         updated_at_ms) VALUES (1, 'idea_7', 'ada', 'Add search', 'failed', '', 5, 5)",
        "INSERT INTO ideas (project_id, id, submitter, text, state, failure, submitted_at_ms, \
         updated_at_ms) VALUES (1, 'idea_7', 'ada', 'Add search', 'failed', repeat('x', 301), 5, \
         5)",
        "INSERT INTO ideas (project_id, id, submitter, text, state, failure, submitted_at_ms, \
         updated_at_ms) VALUES (1, 'idea_7', 'ada', 'Add search', 'planning', 'No budget', 5, 5)",
        // A proposal belongs to a proposed, accepted, or rejected idea.
        "INSERT INTO ideas (project_id, id, submitter, text, state, submitted_at_ms, \
         updated_at_ms) VALUES (1, 'idea_7', 'ada', 'Add search', 'proposed', 5, 5)",
        "INSERT INTO ideas (project_id, id, submitter, text, state, proposal, submitted_at_ms, \
         updated_at_ms) VALUES (1, 'idea_7', 'ada', 'Add search', 'submitted', '{}', 5, 5)",
        // Times are never negative or backwards.
        "INSERT INTO ideas (project_id, id, submitter, text, state, submitted_at_ms, \
         updated_at_ms) VALUES (1, 'idea_7', 'ada', 'Add search', 'submitted', -1, 5)",
        "INSERT INTO ideas (project_id, id, submitter, text, state, submitted_at_ms, \
         updated_at_ms) VALUES (1, 'idea_7', 'ada', 'Add search', 'submitted', 5, 4)",
    ] {
        violations.push(violation(&mut connection, statement).await);
    }
    let indexes: Vec<(String, String)> = sqlx::query_as(
        "SELECT indexname, indexdef FROM pg_indexes WHERE tablename = 'ideas' AND indexname = \
         'ideas_by_day'",
    )
    .fetch_all(&mut connection)
    .await?;
    let submitted = store_event(&mut connection, "idea_submitted", "NULL, NULL").await;
    let named = store_event(&mut connection, "idea_submitted", "1, 11").await;
    let named_milestone = store_event(&mut connection, "idea_submitted", "NULL, 11").await;
    let nameless = store_event(&mut connection, "task_created", "NULL, NULL").await;
    let revoked = store_event(&mut connection, "decision_revoked", "NULL, NULL").await;
    let moved = store_event(&mut connection, "milestone_moved", "NULL, 11").await;
    let older_image = sqlx::query(
        "INSERT INTO tasks (project_id, number, title, brief, status, created_by, created_at_ms, \
         updated_at_ms, milestone_id) VALUES (1, 3, 'Older', '', 'open', 'ada', 6, 6, 11)",
    )
    .execute(&mut connection)
    .await;
    store.close().await;

    // Assert
    assert_eq!(ideas, 0, "the table starts empty");
    assert_eq!(accepted, vec![Some(1); 6], "each state has a valid shape");
    assert_eq!(after, before, "no other row changes");
    let expected = [
        ("23505", "ideas_pkey"),
        ("23503", "ideas_project"),
        ("23514", "ideas_text"),
        ("23514", "ideas_text"),
        ("23514", "ideas_state"),
        ("23514", "ideas_failure"),
        ("23514", "ideas_failure"),
        ("23514", "ideas_failure"),
        ("23514", "ideas_failure"),
        ("23514", "ideas_proposal"),
        ("23514", "ideas_proposal"),
        ("23514", "ideas_times"),
        ("23514", "ideas_times"),
    ]
    .map(|(code, constraint)| Some((code.to_owned(), constraint.to_owned())));
    assert_eq!(violations, expected);
    let [(by_day, by_day_def)] = indexes.as_slice() else {
        return Err(SyncError::Internal(
            format!("expected one index, found {indexes:?}").into(),
        ));
    };
    assert_eq!(by_day.as_str(), "ideas_by_day");
    assert!(
        by_day_def.contains("(project_id, submitted_at_ms)"),
        "{by_day_def}"
    );
    assert_eq!(submitted, None, "the new kind names nothing");
    assert_eq!(named.as_deref(), Some("23514"), "an idea names no task");
    assert_eq!(
        named_milestone.as_deref(),
        Some("23514"),
        "an idea names no milestone"
    );
    assert_eq!(
        nameless.as_deref(),
        Some("23514"),
        "a task event names its task"
    );
    assert_eq!(revoked, None, "the decisions' events still name nothing");
    assert_eq!(moved, None, "the earlier kinds are still admitted");
    assert!(older_image.is_ok(), "{older_image:?}");

    Ok(())
}
}

database_test! {
async fn migration_0031_admits_the_events_of_the_planner_and_indexes_the_waiting_ideas(options) -> TestResult {
    // Arrange
    schema_with(&options, 30, BEFORE_NOTICES).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let before = row_counts(&mut connection).await?;
    let early = store_event(&mut connection, "idea_proposed", "NULL, NULL").await;

    // Act
    let store = PostgresStore::connect_with(options.clone()).await?;
    let after = row_counts(&mut connection).await?;
    let proposed = store_event(&mut connection, "idea_proposed", "NULL, NULL").await;
    let failed = store_event(&mut connection, "idea_failed", "NULL, NULL").await;
    let named = store_event(&mut connection, "idea_failed", "1, 11").await;
    let named_milestone = store_event(&mut connection, "idea_proposed", "NULL, 11").await;
    let submitted = store_event(&mut connection, "idea_submitted", "NULL, NULL").await;
    let nameless = store_event(&mut connection, "task_created", "NULL, NULL").await;
    let moved = store_event(&mut connection, "milestone_moved", "NULL, 11").await;
    let indexes: Vec<(String, String)> = sqlx::query_as(
        "SELECT indexname, indexdef FROM pg_indexes WHERE tablename = 'ideas' AND indexname = \
         'ideas_waiting'",
    )
    .fetch_all(&mut connection)
    .await?;
    store.close().await;

    // Assert
    assert_eq!(
        early.as_deref(),
        Some("23514"),
        "the kinds of the planner are not admitted before"
    );
    assert_eq!(after, before, "no row changes");
    assert_eq!((proposed, failed), (None, None));
    assert_eq!(named.as_deref(), Some("23514"), "an idea names no task");
    assert_eq!(
        named_milestone.as_deref(),
        Some("23514"),
        "an idea names no milestone"
    );
    assert_eq!(submitted, None, "the earlier kind is still admitted");
    assert_eq!(
        nameless.as_deref(),
        Some("23514"),
        "a task event names its task"
    );
    assert_eq!(moved, None, "the earlier kinds are still admitted");
    let [(waiting, definition)] = indexes.as_slice() else {
        return Err(SyncError::Internal(
            format!("expected one index, found {indexes:?}").into(),
        ));
    };
    assert_eq!(waiting.as_str(), "ideas_waiting");
    assert!(
        definition.contains("(submitted_at_ms)") && definition.contains("state = 'submitted'"),
        "{definition}"
    );

    Ok(())
}
}

database_test! {
async fn migration_0032_counts_runs_from_zero_and_indexes_the_planning_ideas(options) -> TestResult {
    // Arrange
    schema_with(&options, 31, BEFORE_NOTICES).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    connection
        .execute(
            "INSERT INTO ideas (project_id, id, submitter, text, state, submitted_at_ms, \
             updated_at_ms) VALUES (1, 'idea_1', 'ada', 'Add search', 'planning', 5, 6)",
        )
        .await?;
    let before = row_counts(&mut connection).await?;

    // Act
    let store = PostgresStore::connect_with(options.clone()).await?;
    let after = row_counts(&mut connection).await?;
    let attempts: Vec<(String, i32)> = sqlx::query_as("SELECT id, attempts FROM ideas")
        .fetch_all(&mut connection)
        .await?;
    let counted = connection
        .execute("UPDATE ideas SET attempts = attempts + 1 WHERE id = 'idea_1'")
        .await
        .map(|done| done.rows_affected())
        .ok();
    let negative = store_failure(
        &mut connection,
        "UPDATE ideas SET attempts = -1 WHERE id = 'idea_1'",
    )
    .await;
    let indexes: Vec<(String, String)> = sqlx::query_as(
        "SELECT indexname, indexdef FROM pg_indexes WHERE tablename = 'ideas' AND indexname = \
         'ideas_running'",
    )
    .fetch_all(&mut connection)
    .await?;
    store.close().await;

    // Assert
    assert_eq!(after, before, "no row changes");
    assert_eq!(attempts, [("idea_1".to_owned(), 0)]);
    assert_eq!(counted, Some(1));
    assert_eq!(negative.as_deref(), Some("23514"));
    let [(running, definition)] = indexes.as_slice() else {
        return Err(SyncError::Internal(
            format!("expected one index, found {indexes:?}").into(),
        ));
    };
    assert_eq!(running.as_str(), "ideas_running");
    assert!(
        definition.contains("(updated_at_ms)") && definition.contains("state = 'planning'"),
        "{definition}"
    );

    Ok(())
}
}

/// Returns the `SQLSTATE` that `statement` fails with, if it fails.
async fn store_failure(connection: &mut PgConnection, statement: &'static str) -> Option<String> {
    match connection.execute(statement).await {
        Err(sqlx::Error::Database(error)) => error.code().map(std::borrow::Cow::into_owned),
        _ => None,
    }
}

database_test! {
async fn migration_0033_admits_the_events_of_the_owner_decision(options) -> TestResult {
    // Arrange
    schema_with(&options, 32, BEFORE_NOTICES).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let before = row_counts(&mut connection).await?;
    let early = store_event(&mut connection, "idea_accepted", "NULL, NULL").await;

    // Act
    let store = PostgresStore::connect_with(options.clone()).await?;
    let after = row_counts(&mut connection).await?;
    let accepted = store_event(&mut connection, "idea_accepted", "NULL, NULL").await;
    let rejected = store_event(&mut connection, "idea_rejected", "NULL, NULL").await;
    let named = store_event(&mut connection, "idea_accepted", "1, 11").await;
    let named_milestone = store_event(&mut connection, "idea_rejected", "NULL, 11").await;
    let proposed = store_event(&mut connection, "idea_proposed", "NULL, NULL").await;
    let nameless = store_event(&mut connection, "task_created", "NULL, NULL").await;
    let moved = store_event(&mut connection, "milestone_moved", "NULL, 11").await;
    store.close().await;

    // Assert
    assert_eq!(
        early.as_deref(),
        Some("23514"),
        "the kinds of the decision are not admitted before"
    );
    assert_eq!(after, before, "no row changes");
    assert_eq!((accepted, rejected), (None, None));
    assert_eq!(named.as_deref(), Some("23514"), "an idea names no task");
    assert_eq!(
        named_milestone.as_deref(),
        Some("23514"),
        "an idea names no milestone"
    );
    assert_eq!(proposed, None, "the earlier kinds are still admitted");
    assert_eq!(
        nameless.as_deref(),
        Some("23514"),
        "a task event names its task"
    );
    assert_eq!(moved, None, "the earlier kinds are still admitted");

    Ok(())
}
}
