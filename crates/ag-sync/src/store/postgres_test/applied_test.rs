//! The migrations a database already holds are never edited: a database that
//! another process migrated starts this store with nothing new to apply and
//! every row it had. The pins are the checksums that such databases hold in
//! `_sqlx_migrations`, written here independently of the files.

use ag_sync_types::model::{Blocked, TaskKind, Wait};
use sqlx::{AssertSqlSafe, Connection, PgConnection, Row};

use super::database_test::database_test;
use crate::service::test_support::{OWNER, STRANGER};
use crate::store::Store;
use crate::store::contract::support_test::{TestResult, key, new_task, seed};
use crate::store::postgres::PostgresStore;
use crate::store::postgres::store::MIGRATOR;

/// Each migration's version and the SHA-384 checksum of its file, as sqlx
/// records it in `_sqlx_migrations`. A database that applied a migration
/// refuses to start against a file whose checksum differs, so a change of a
/// byte in a migration, or a migration that replaces one, fails here before it
/// can reach such a database. Add the line of a new migration; never change
/// one.
const PINNED: [(i64, &str); 15] = [
    (1, "38b9afc7e2cc0330d6949088888de9f22343e40ee8fc37de4ba9c42842238ba26a5dec4e30c4a3406a8f20a6a9eb9907"),
    (2, "53eef0cb518c7c764cbec2ffb50af17bbe9fe553631e43e364cb0557fea15426945f70bc5b8765ba8e9dcc15abb0c4e6"),
    (3, "90ae0cac0fb4bc916416257e1e7d5a9299929c3458515da0f6084ebe65f5d332994ecbea557dd729387b97e0dadb233b"),
    (4, "60165dfdcdcb138ef6f14cfce2b0ea88687756b5ed91dc9771f7582e60b2d2f578fc9e8a4ea6c9d2a4f758e971d31bf5"),
    (5, "ebdc1eed1b27cf17bc1c74acf5adff9fa8ef89da7a635c3ef6b5ad3575ec9f5c1d71cee35f8e31dda95d39bb02745c71"),
    (6, "3617a4aa9019a9a06cb1cd2fd054fc34a4a785e5d0b531e60ac9fe9a528699e8f189bc6c2ad7e38536c9ecc5f6b79431"),
    (7, "63a9fd4245b632e928e4993df903d8baf6dbe984dbea9eb9ea813289adbf3f35094560b591b1edbd3cb50e5da56724df"),
    (8, "0d89cebf85a09e55577eab1ae5e25e347842ea614f58730884b77a13cf7e2c139d9a1279c68ad9b0034c1297f0c5b6bd"),
    (9, "c31f62a65bf708c15a32b3caac2cb01f479f137a77e1465c7a1e16a7027e9d7515cd5469e9a14a9396ba9e687a1f805d"),
    (10, "a192675609d2ceba7a84f8baf9c6943eec7f7f710220dde1f1830cfcc20b31da1b41dd0f77f28c9485f7b65178754a80"),
    (11, "3e72ce95212691f3fbb9b7de37719ab950e8adda1017776c713eda7cb31e1549995c55668185ba4679feacdba01fb3f1"),
    (12, "48f863cef182bf2bee6675ac5aa99ea9262095d56f7cffad9f6be4d5e210fc633dfd09f509e27854e0ae1fc7c7b6141c"),
    (13, "8decf628fbbcb1b7623c7c18c417df935f00340310c82fa44fc4b29aa410ee5f7e764b287a44c0e5c823424bf61f67ea"),
    (14, "c7f8e3356249ab3f71e156f2c0edcbb6ede59efe9f487865dc9e88c4cafedc32c4c85b9c940ded0c79db8a02e37bb5a3"),
    (15, "3504aa829f3874205593c2b0b0ef47bfd7d8fccb9549cb0428c483a2d66712837750b41d8464ec3f41d418c28024843a"),
];

#[test]
fn every_migration_keeps_its_version_and_checksum() {
    // Arrange
    let embedded: Vec<(i64, String)> = MIGRATOR
        .iter()
        .map(|migration| (migration.version, hex::encode(migration.checksum.as_ref())))
        .collect();

    // Act
    let pinned = pinned();

    // Assert
    assert_eq!(embedded, pinned);
}

/// Returns [`PINNED`] as owned values.
fn pinned() -> Vec<(i64, String)> {
    PINNED
        .iter()
        .map(|(version, checksum)| (*version, (*checksum).to_owned()))
        .collect()
}

/// Returns what `_sqlx_migrations` holds, in order.
pub(super) async fn recorded(
    connection: &mut PgConnection,
) -> Result<Vec<(i64, String, bool, i64, String)>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT version, encode(checksum, 'hex') AS checksum, success, execution_time, \
         installed_on::text AS installed_on FROM _sqlx_migrations ORDER BY version",
    )
    .fetch_all(connection)
    .await?;

    rows.iter()
        .map(|row| {
            Ok((
                row.try_get("version")?,
                row.try_get("checksum")?,
                row.try_get("success")?,
                row.try_get("execution_time")?,
                row.try_get("installed_on")?,
            ))
        })
        .collect()
}

/// Creates `_sqlx_migrations` as sqlx does and records every migration with
/// its pinned checksum after running its file, which is what the service
/// that migrated a database earlier left there.
async fn migrated_as_before(connection: &mut PgConnection) -> Result<(), sqlx::Error> {
    migrated_through(connection, PINNED.len()).await
}

/// Does what [`migrated_as_before`] does for the first `count` migrations
/// alone, which is what a service that predates the others left.
pub(super) async fn migrated_through(
    connection: &mut PgConnection,
    count: usize,
) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(
        "CREATE TABLE _sqlx_migrations (version BIGINT PRIMARY KEY, description TEXT NOT NULL, \
         installed_on TIMESTAMPTZ NOT NULL DEFAULT now(), success BOOLEAN NOT NULL, checksum \
         BYTEA NOT NULL, execution_time BIGINT NOT NULL)",
    )
    .execute(&mut *connection)
    .await?;
    for (migration, (version, checksum)) in MIGRATOR.iter().zip(PINNED).take(count) {
        sqlx::raw_sql(AssertSqlSafe(format!(
            "BEGIN;\n{}\nCOMMIT;",
            migration.sql.as_str()
        )))
        .execute(&mut *connection)
        .await?;
        sqlx::query(
            "INSERT INTO _sqlx_migrations (version, description, success, checksum, \
             execution_time) VALUES ($1, $2, TRUE, decode($3, 'hex'), 1)",
        )
        .bind(version)
        .bind(migration.description.as_ref())
        .bind(checksum)
        .execute(&mut *connection)
        .await?;
    }

    Ok(())
}

database_test! {
async fn a_database_recorded_with_the_pinned_checksums_applies_nothing_and_keeps_its_data(options) -> TestResult {
    // Arrange: a database migrated and recorded by the pinned checksums
    // alone, never by this store, and a task in it.
    let mut connection = PgConnection::connect_with(&options).await?;
    migrated_as_before(&mut connection).await?;
    let before = recorded(&mut connection).await?;
    let first = PostgresStore::connect_with(options.clone()).await?;
    seed(&first).await?;
    first.create_task(&key()?, new_task("Kept")?).await?;
    first.close().await;

    // Act
    let store = PostgresStore::connect_with(options).await?;
    let view = store.task(&key()?, 1, None).await?;
    store.close().await;
    let after = recorded(&mut connection).await?;
    connection.close().await?;

    // Assert: the same rows, none of them rewritten or added, and the task as
    // it was.
    assert_eq!(before.len(), PINNED.len());
    assert_eq!(before, after);
    assert_eq!(view.entry.task.title, "Kept");

    Ok(())
}
}

/// Rows written by the service that migrated through the fifth migration:
/// project `acme` of the account `OWNER` with milestone 1 and a task, a bug,
/// and a checkpoint, each with its `task_created`.
const BEFORE_RESEARCH: &str =
    "\
INSERT INTO projects (key, name, created_at_ms, owner_github_id, next_task_number, next_event_seq, \
     next_milestone_number) VALUES ('acme', 'Acme', 0, $1, 4, 4, 2);
INSERT INTO project_members (project_id, github_id, role, added_by, added_at_ms) SELECT id, $1, \
     'owner', $1, 0 FROM projects;
INSERT INTO milestones (project_id, number, title, goal, status, created_by, created_at_ms, \
     updated_at_ms, position) SELECT id, 1, 'Ship', 'Goal', 'open', 'octocat', 0, 0, 1 FROM \
     projects;
INSERT INTO tasks (project_id, number, milestone_id, title, brief, status, created_by, \
     created_at_ms, updated_at_ms, kind) SELECT p.id, t.number, m.id, t.title, 'Brief', 'open', \
     'octocat', 0, 0, t.kind FROM projects p JOIN milestones m ON m.project_id = p.id, (VALUES \
     (1, 'Plain', 'task'), (2, 'Broken', 'bug'), (3, 'Later', 'checkpoint')) AS t (number, title, \
     kind);
INSERT INTO events (project_id, seq, task_number, kind, actor, at_ms) SELECT p.id, t.number, \
     t.number, 'task_created', 'octocat', 0 FROM projects p, (VALUES (1), (2), (3)) AS t (number);";

database_test! {
async fn a_populated_database_applies_the_later_migrations_and_its_old_rows_read_as_before(options) -> TestResult {
    // Arrange: a database that the service before research tasks migrated and filled.
    let mut connection = PgConnection::connect_with(&options).await?;
    migrated_through(&mut connection, 5).await?;
    sqlx::raw_sql(AssertSqlSafe(
        BEFORE_RESEARCH.replace("$1", &OWNER.to_string()),
    ))
    .execute(&mut connection)
    .await?;
    let before = recorded(&mut connection).await?;

    // Act
    let store = PostgresStore::connect_with(options).await?;
    let plain = store.task(&key()?, 1, None).await?;
    let bug = store.task(&key()?, 2, None).await?;
    let checkpoint = store.task(&key()?, 3, None).await?;
    let after = recorded(&mut connection).await?;
    store.close().await;
    connection.close().await?;

    // Assert: the later migrations are the only ones added, and every row reads
    // as it did, a task of its kind with no research task and no review.
    assert_eq!(after.len(), PINNED.len());
    assert_eq!(before, after[..before.len()]);
    let read: Vec<_> = [&plain, &bug, &checkpoint]
        .into_iter()
        .map(|view| {
            let task = &view.entry.task;

            (task.title.as_str(), task.kind, task.research.clone(), task.review, view.events.len())
        })
        .collect();
    assert_eq!(
        read,
        [
            ("Plain", TaskKind::Task, None, None, 1),
            ("Broken", TaskKind::Bug, None, None, 1),
            ("Later", TaskKind::Checkpoint, None, None, 1),
        ]
    );

    Ok(())
}
}

/// Rows written by the service that migrated through the ninth migration:
/// project `acme`, created as the account `$1` and owned by the account `$2`
/// since, with both as members.
const BEFORE_CREATORS: &str = "\
INSERT INTO projects (key, name, created_at_ms, owner_github_id, next_task_number, next_event_seq, \
                               next_milestone_number) VALUES ('acme', 'Acme', 0, $2, 1, 1, 1), \
                               ('docs', 'Docs', 5, $1, 1, 1, 1);
INSERT INTO project_members (project_id, github_id, role, added_by, added_at_ms) SELECT id, \
                               owner_github_id, 'owner', owner_github_id, 0 FROM projects;
INSERT INTO project_members (project_id, github_id, role, added_by, added_at_ms) SELECT id, $1, \
                               'member', $2, 0 FROM projects WHERE key = 'acme';";

/// Returns the SQLSTATE of the failure of `outcome`, if it failed.
fn code(outcome: Result<sqlx::postgres::PgQueryResult, sqlx::Error>) -> Option<String> {
    outcome.err().and_then(|error| {
        error
            .as_database_error()
            .and_then(|database| database.code().map(|code| code.to_string()))
    })
}

database_test! {
async fn a_populated_database_applies_the_creator_migration_and_each_project_starts_with_its_owner(options) -> TestResult {
    // Arrange: a database that the service before creators migrated and
    // filled, with a project handed on after its creation.
    let mut connection = PgConnection::connect_with(&options).await?;
    migrated_through(&mut connection, 9).await?;
    sqlx::raw_sql(AssertSqlSafe(
        BEFORE_CREATORS
            .replace("$1", &OWNER.to_string())
            .replace("$2", &STRANGER.to_string()),
    ))
    .execute(&mut connection)
    .await?;
    let before = recorded(&mut connection).await?;

    // Act
    let store = PostgresStore::connect_with(options).await?;
    let projects = store.member_projects(OWNER).await?;
    let after = recorded(&mut connection).await?;
    let unset = sqlx::query(
        "INSERT INTO projects (key, name, created_at_ms, owner_github_id) VALUES ('x', 'X', 0, 1)",
    )
    .execute(&mut connection)
    .await;
    let negative = sqlx::query(
        "UPDATE projects SET created_by_github_id = -1 WHERE key = 'acme'",
    )
    .execute(&mut connection)
    .await;
    store.close().await;
    connection.close().await?;

    // Assert: the later migrations are the only ones added, every project
    // reads with the account that owns it as its creator, and the column is
    // required and never negative.
    assert_eq!(after.len(), PINNED.len());
    assert_eq!(before, after[..before.len()]);
    let read: Vec<_> = projects
        .iter()
        .map(|project| (project.id.key.as_str(), project.id.owner, project.created_by))
        .collect();
    assert_eq!(
        read,
        [("acme", STRANGER, STRANGER), ("docs", OWNER, OWNER)]
    );
    assert_eq!(code(unset), Some("23502".to_owned()), "a project names its creator");
    assert_eq!(code(negative), Some("23514".to_owned()), "a creator is never negative");

    Ok(())
}
}

/// Blocks and holds the first task of [`BEFORE_RESEARCH`], as the service that
/// predates block waits did.
const BEFORE_BLOCK_WAITS: &str = "\
UPDATE tasks SET blocked_reason = 'the vendor', blocked_at_ms = 5 WHERE number = 1;
INSERT INTO claims (project_id, task_number, id_hash, github_id, github_login, claimed_at_ms, \
                                  last_activity_at_ms) SELECT id, 1, sha256('clm_1'), $1, \
                                  'octocat', 6, 7 FROM projects;";

database_test! {
async fn a_block_and_a_claim_from_before_block_waits_read_as_an_outside_wait_and_no_mark(options) -> TestResult {
    // Arrange: a database that a service before block waits, and before
    // creators, which its project does not name, migrated and filled, with a
    // task that is blocked and held.
    let mut connection = PgConnection::connect_with(&options).await?;
    migrated_through(&mut connection, 9).await?;
    for rows in [BEFORE_RESEARCH, BEFORE_BLOCK_WAITS] {
        sqlx::raw_sql(AssertSqlSafe(rows.replace("$1", &OWNER.to_string())))
            .execute(&mut connection)
            .await?;
    }

    // Act
    let store = PostgresStore::connect_with(options).await?;
    let entry = store.task(&key()?, 1, None).await?.entry;
    let unblocked = store.task(&key()?, 2, None).await?.entry;
    let after = recorded(&mut connection).await?;
    store.close().await;
    connection.close().await?;

    // Assert
    assert_eq!(after.len(), PINNED.len());
    assert_eq!(
        entry.task.blocked,
        Some(Blocked {
            check_at_ms: None,
            reason: "the vendor".to_owned(),
            since_ms: 5,
            waits_on: Wait::Outside,
        })
    );
    assert_eq!(
        entry.hold.map(|hold| (hold.last_activity_at_ms, hold.held_until_ms)),
        Some((7, None))
    );
    assert_eq!(unblocked.task.blocked, None);

    Ok(())
}
}
