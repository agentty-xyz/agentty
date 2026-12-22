//! What the database itself keeps of a block's wait, a claim's mark, and the
//! notices of waits: the constraints that say which rows may hold them.

use ag_sync_types::model::Wait;
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection};

use super::database_test::{CHECK_VIOLATION, database_test, sqlstate};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::refusal::SyncError;
use crate::domain::secret::SecretHash;
use crate::domain::task::Finish;
use crate::service::test_support::octocat;
use crate::store::contract::support_test::{TestResult, at, claim, hold_first_task, key};
use crate::store::postgres::PostgresStore;
use crate::store::{Releaser, Store};

/// The SQLSTATE of a unique violation.
const UNIQUE_VIOLATION: &str = "23505";

/// The SQLSTATE of a foreign key violation.
const FOREIGN_KEY_VIOLATION: &str = "23503";

/// Creates a held task 1 in a store of the database `options` names, and
/// returns the store.
async fn held(options: &PgConnectOptions) -> TestResult<PostgresStore> {
    let store = PostgresStore::connect_with(options.clone()).await?;
    hold_first_task(&store).await?;

    Ok(store)
}

/// Returns the statement that sets the block of task 1: its reason, wait,
/// member's account and login, and check date, each as SQL.
fn block([reason, waits_on, github_id, login, check_at]: [&str; 5]) -> String {
    format!(
        "UPDATE tasks SET blocked_reason = {reason}, blocked_at_ms = CASE WHEN {reason} IS NULL \
         THEN NULL ELSE 1 END, blocked_waits_on = {waits_on}, blocked_waits_on_github_id = \
         {github_id}, blocked_waits_on_github_login = {login}, blocked_check_at_ms = {check_at} \
         WHERE number = 1"
    )
}

database_test! {
async fn a_blocks_wait_columns_agree_with_one_another_and_belong_to_a_block(options) -> TestResult {
    // Arrange
    let store = held(&options).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let refused = [
        ["NULL::text", "'outside'", "NULL", "NULL", "NULL"],
        ["NULL::text", "'person'", "7", "'mona'", "5"],
        ["NULL::text", "NULL", "NULL", "NULL", "5"],
        ["'why'", "'task'", "NULL", "NULL", "5"],
        ["'why'", "'person'", "NULL", "NULL", "5"],
        ["'why'", "'person'", "7", "NULL", "5"],
        ["'why'", "'person'", "NULL", "'mona'", "5"],
        ["'why'", "'person'", "-7", "'mona'", "5"],
        ["'why'", "'person'", "7", "'mona'", "NULL"],
        ["'why'", "'date'", "7", "'mona'", "5"],
        ["'why'", "'outside'", "NULL", "'mona'", "5"],
        ["'why'", "NULL", "7", "'mona'", "5"],
        ["'why'", "'date'", "NULL", "NULL", "NULL"],
        ["'why'", "'date'", "NULL", "NULL", "-5"],
    ];
    let allowed = [
        ["'why'", "NULL", "NULL", "NULL", "NULL"],
        ["'why'", "'outside'", "NULL", "NULL", "NULL"],
        ["'why'", "'outside'", "NULL", "NULL", "5"],
        ["'why'", "'date'", "NULL", "NULL", "5"],
        ["'why'", "'person'", "7", "'mona'", "5"],
    ];

    // Act
    let mut refusals = Vec::new();
    for columns in refused {
        refusals.push((columns, sqlstate(&mut connection, &block(columns)).await));
    }
    let mut waits = Vec::new();
    for columns in allowed {
        let failure = sqlstate(&mut connection, &block(columns)).await;
        let blocked = store.task(&key()?, 1, None).await?.entry.task.blocked;
        waits.push((failure, blocked.map(|blocked| (blocked.waits_on, blocked.check_at_ms))));
    }
    sqlx::raw_sql("ALTER TABLE tasks DROP CONSTRAINT tasks_blocked_waits_on")
        .execute(&mut connection)
        .await?;
    let unknown = block(["'why'", "'task'", "NULL", "NULL", "5"]);
    let stored = sqlstate(&mut connection, &unknown).await;
    let undecodable = store.task(&key()?, 1, None).await;
    store.close().await;
    connection.close().await?;

    // Assert
    assert_eq!(
        refusals,
        refused.map(|columns| (columns, Some(CHECK_VIOLATION.to_owned())))
    );
    let mona = Wait::Person {
        github_id: 7,
        github_login: "mona".to_owned(),
    };
    assert_eq!(
        waits,
        [
            (None, Some((Wait::Outside, None))),
            (None, Some((Wait::Outside, None))),
            (None, Some((Wait::Outside, Some(5)))),
            (None, Some((Wait::Date, Some(5)))),
            (None, Some((mona, Some(5)))),
        ]
    );
    assert_eq!(stored, None);
    assert!(matches!(undecodable, Err(SyncError::Internal(_))));

    Ok(())
}
}

database_test! {
async fn a_claims_mark_is_never_negative(options) -> TestResult {
    // Arrange
    let store = held(&options).await?;
    let mut connection = PgConnection::connect_with(&options).await?;

    // Act
    let negative = sqlstate(&mut connection, "UPDATE claims SET held_until_ms = -1").await;
    let marked = sqlstate(&mut connection, "UPDATE claims SET held_until_ms = 9").await;
    let hold = store.task(&key()?, 1, None).await?.entry.hold;
    store.close().await;
    connection.close().await?;

    // Assert
    assert_eq!(negative.as_deref(), Some(CHECK_VIOLATION));
    assert_eq!(marked, None);
    assert_eq!(hold.map(|hold| hold.held_until_ms), Some(Some(9)));

    Ok(())
}
}

database_test! {
async fn a_claim_that_ends_keeps_no_mark(options) -> TestResult {
    // Arrange
    let store = held(&options).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let mark = "UPDATE claims SET held_until_ms = 9 WHERE ended_at_ms IS NULL";

    // Act
    let mut marked = Vec::new();
    marked.push(sqlx::query(mark).execute(&mut connection).await?.rows_affected());
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_2", at(1), true)?)
        .await?;
    marked.push(sqlx::query(mark).execute(&mut connection).await?.rows_affected());
    let releaser = Releaser::Holder {
        note: None,
        proof: SecretHash::of("clm_2"),
    };
    store
        .release_task(&key()?, 1, releaser, &octocat(), TEST_NOW_MS + 2)
        .await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_3", at(3), false)?)
        .await?;
    marked.push(sqlx::query(mark).execute(&mut connection).await?.rows_affected());
    store
        .finish_task(
            &key()?,
            1,
            SecretHash::of("clm_3"),
            &octocat(),
            Finish::new("Done", None)?,
            TEST_NOW_MS + 4,
        )
        .await?;
    let claims: Vec<(bool, Option<i64>)> = sqlx::query_as(
        "SELECT ended_at_ms IS NOT NULL, held_until_ms FROM claims ORDER BY claimed_at_ms",
    )
    .fetch_all(&mut connection)
    .await?;
    store.close().await;
    connection.close().await?;

    // Assert
    assert_eq!(marked, [1, 1, 1]);
    assert_eq!(claims, [(true, None); 3]);

    Ok(())
}
}

database_test! {
async fn a_wait_notice_is_one_per_task_and_date_and_its_outcome_fits_its_status(options) -> TestResult {
    // Arrange
    let store = held(&options).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let notice = |task: u64, check_at_ms: i64, recipient: i64, status: &str, outcome: &str| {
        format!(
            "INSERT INTO wait_notices (project_id, task_number, check_at_ms, recipient_github_id, \
             status, outcome, attempts, due_at_ms, created_at_ms, updated_at_ms) SELECT id, \
             {task}, {check_at_ms}, {recipient}, {status}, {outcome}, 0, 5, 5, 5 FROM projects"
        )
    };
    let cases = [
        (notice(1, 5, 7, "'pending'", "NULL"), None),
        (notice(1, 5, 8, "'pending'", "NULL"), Some(UNIQUE_VIOLATION)),
        (notice(1, 6, 7, "'sent'", "'sent'"), None),
        (notice(1, 7, 7, "'skipped'", "'opted_out'"), None),
        (notice(1, 8, 7, "'obsolete'", "NULL"), None),
        (notice(1, 9, 7, "'failed'", "NULL"), None),
        (notice(99, 5, 7, "'pending'", "NULL"), Some(FOREIGN_KEY_VIOLATION)),
        (notice(1, 10, -7, "'pending'", "NULL"), Some(CHECK_VIOLATION)),
        (notice(1, -5, 7, "'pending'", "NULL"), Some(CHECK_VIOLATION)),
        (notice(1, 10, 7, "'lost'", "NULL"), Some(CHECK_VIOLATION)),
        (notice(1, 10, 7, "'sent'", "NULL"), Some(CHECK_VIOLATION)),
        (notice(1, 10, 7, "'skipped'", "'sent'"), Some(CHECK_VIOLATION)),
        (notice(1, 10, 7, "'pending'", "'sent'"), Some(CHECK_VIOLATION)),
    ];

    // Act
    let mut states = Vec::new();
    for (statement, _) in &cases {
        states.push(sqlstate(&mut connection, statement).await);
    }
    store.close().await;
    connection.close().await?;

    // Assert
    let expected = cases.map(|(_, state)| state.map(str::to_owned));
    assert_eq!(states, expected);

    Ok(())
}
}
