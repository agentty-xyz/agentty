//! What the database itself keeps of review schedules: the migration that
//! adds them to a database that holds rows already, and the constraints that
//! say which rows a schedule may be.

use ag_sync_types::review::{Lens, Schedule};
use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, Connection, PgConnection};

use super::database_test::database_test;
use crate::domain::refusal::SyncError;
use crate::service::test_support::octocat;
use crate::store::Store;
use crate::store::contract::support_test::{TestResult, key, new_task, seed};
use crate::store::postgres::PostgresStore;
use crate::store::postgres::store::MIGRATOR;

/// The SQLSTATE of a check violation.
const CHECK_VIOLATION: &str = "23514";

/// The SQLSTATE of a foreign key violation.
const FOREIGN_KEY_VIOLATION: &str = "23503";

/// The SQLSTATE of a unique violation.
const UNIQUE_VIOLATION: &str = "23505";

/// The statement that inserts a schedule of `lens`, enabled, every 14 days,
/// with a time box of 4 hours and no scope, in milestone 1.
fn insert(lens: &str) -> String {
    format!(
        "INSERT INTO review_schedules (project_id, lens, enabled, every_days, \
         on_dependency_change, time_box_hours, scope, milestone_id, updated_by, updated_at_ms) \
         SELECT project_id, '{lens}', true, 14, false, 4, '', id, 'octocat', 5 FROM milestones \
         WHERE number = 1"
    )
}

/// Returns the SQLSTATE of `statement` run on `connection`, if it fails.
async fn sqlstate(connection: &mut PgConnection, statement: &str) -> Option<String> {
    sqlx::raw_sql(AssertSqlSafe(statement.to_owned()))
        .execute(connection)
        .await
        .err()
        .and_then(|error| {
            error
                .as_database_error()
                .and_then(|database| database.code().map(|code| code.to_string()))
        })
}

/// Creates the milestone 1 and task 1 of a project in a store of the database
/// `options` names, and returns the store.
async fn filed(options: &PgConnectOptions) -> TestResult<PostgresStore> {
    let store = PostgresStore::connect_with(options.clone()).await?;
    seed(&store).await?;
    store.create_task(&key()?, new_task("Kept")?).await?;

    Ok(store)
}

/// Counts the rows of `table`.
async fn count(connection: &mut PgConnection, table: &str) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(connection)
        .await
}

database_test! {
async fn the_migration_applies_to_a_database_that_holds_rows_and_changes_none_of_them(options) -> TestResult {
    // Arrange: a populated database in the state before the migration: no
    // schedule table, no record of the migration, and an earlier constraint
    // of the event kinds.
    let store = filed(&options).await?;
    store.close().await;
    let mut connection = PgConnection::connect_with(&options).await?;
    let version = MIGRATOR
        .iter()
        .find(|migration| migration.description == "review schedules")
        .map(|migration| migration.version)
        .ok_or_else(|| sqlx::Error::Protocol("the migration is embedded".to_owned()))?;
    sqlx::raw_sql(AssertSqlSafe(format!(
        "DROP TABLE review_schedules;\n\
         DELETE FROM _sqlx_migrations WHERE version = {version};\n\
         ALTER TABLE events DROP CONSTRAINT events_kind_check;\n\
         ALTER TABLE events ADD CONSTRAINT events_kind_check CHECK (kind <> 'epic');"
    )))
    .execute(&mut connection)
    .await?;
    let tables = ["events", "milestones", "projects", "tasks"];
    let mut before = Vec::new();
    for table in tables {
        before.push(count(&mut connection, table).await?);
    }

    // Act
    let store = PostgresStore::connect_with(options.clone()).await?;
    let view = store.task(&key()?, 1, None).await?;
    let mut after = Vec::new();
    for table in tables {
        after.push(count(&mut connection, table).await?);
    }
    let recorded: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT count(*) FROM _sqlx_migrations WHERE version = {version} AND success"
    )))
    .fetch_one(&mut connection)
    .await?;
    let schedule = store
        .set_review_schedule(
            &key()?,
            &Schedule {
                enabled: true,
                every_days: 14,
                lens: Lens::Security,
                milestone: 1,
                next_due_at_ms: None,
                on_dependency_change: false,
                scope: String::new(),
                time_box_hours: 4,
            },
            &octocat(),
            5,
        )
        .await?;
    store.close().await;
    connection.close().await?;

    // Assert: every row as it was, the migration recorded, and the new table
    // in use.
    assert_eq!(before, after);
    assert_eq!(view.entry.task.title, "Kept");
    assert_eq!(recorded, 1);
    assert_eq!(schedule.schedule.lens, Lens::Security);

    Ok(())
}

async fn the_database_keeps_only_schedules_inside_their_limits_and_the_events_of_reviews(options) -> TestResult {
    // Arrange
    let store = filed(&options).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    store
        .set_review_schedule(
            &key()?,
            &Schedule {
                enabled: true,
                every_days: 14,
                lens: Lens::Security,
                milestone: 1,
                next_due_at_ms: None,
                on_dependency_change: false,
                scope: String::new(),
                time_box_hours: 4,
            },
            &octocat(),
            5,
        )
        .await?;
    let check_violations = [
        insert("speed"),
        insert("docs").replace("true, 14", "true, 0"),
        insert("docs").replace("true, 14", "true, 181"),
        insert("docs").replace("false, 4", "false, 0"),
        insert("docs").replace("false, 4", "false, 41"),
        insert("docs").replace("''", "repeat('x', 1001)"),
        insert("docs").replace("'octocat', 5", "'octocat', -1"),
    ];

    // Act
    let mut checks = Vec::new();
    for statement in &check_violations {
        checks.push(sqlstate(&mut connection, statement).await);
    }
    let duplicate = sqlstate(&mut connection, &insert("security")).await;
    let elsewhere = sqlstate(
        &mut connection,
        &insert("docs").replace("id, 'octocat'", "id + 99, 'octocat'"),
    )
    .await;
    let fits = sqlstate(&mut connection, &insert("docs")).await;
    let kinds = sqlstate(
        &mut connection,
        "INSERT INTO events (project_id, seq, task_number, milestone_id, kind, actor, at_ms) \
         SELECT project_id, 100, NULL, id, 'review_schedule_removed', 'octocat', 5 FROM milestones \
         WHERE number = 1",
    )
    .await;
    let unknown = sqlstate(
        &mut connection,
        "INSERT INTO events (project_id, seq, task_number, milestone_id, kind, actor, at_ms) \
         SELECT project_id, 101, NULL, id, 'review_epic', 'octocat', 5 FROM milestones \
         WHERE number = 1",
    )
    .await;
    store.close().await;
    connection.close().await?;

    // Assert
    assert_eq!(checks, vec![Some(CHECK_VIOLATION.to_owned()); check_violations.len()]);
    assert_eq!(duplicate, Some(UNIQUE_VIOLATION.to_owned()));
    assert_eq!(elsewhere, Some(FOREIGN_KEY_VIOLATION.to_owned()));
    assert_eq!(fits, None);
    assert_eq!(kinds, None);
    assert_eq!(unknown, Some(CHECK_VIOLATION.to_owned()));

    Ok(())
}

async fn a_stored_schedule_of_an_unknown_lens_is_undecodable(options) -> TestResult {
    // Arrange: a row the constraints would refuse, which only a database that
    // was changed behind the store's back holds.
    let store = filed(&options).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    sqlx::raw_sql("ALTER TABLE review_schedules DROP CONSTRAINT review_schedules_lens")
        .execute(&mut connection)
        .await?;
    sqlx::raw_sql(AssertSqlSafe(insert("speed")))
        .execute(&mut connection)
        .await?;

    // Act
    let listed = store.review_schedules(&key()?).await;
    store.close().await;
    connection.close().await?;

    // Assert
    assert!(matches!(listed, Err(SyncError::Internal(_))), "{listed:?}");

    Ok(())
}
}
