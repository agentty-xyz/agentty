//! What only the Postgres store does: connecting, migrating, keeping data
//! across connections, the schema's own guard, and failing without content.

use std::sync::Arc;
use std::time::Duration;

use ag_sync_types::idea::IdeaState;
use ag_sync_types::limit::ACCOUNT_INVITATIONS_MAX;
use ag_sync_types::model::TaskKind;
use ag_sync_types::proposal::{Proposal, ProposedMilestone, ProposedTask};
use sqlx::{Connection, Executor, PgConnection};

use super::database_test::{TestDatabase, database_test};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::dependency::DependencyChange;
use crate::domain::idea::IdeaId;
use crate::domain::project::ProjectAccess;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::service::test_support::{OWNER, PROJECT_KEY, STRANGER, hubot, octocat};
use crate::store::contract::invitation_test::{account_full, invitation_by, other_projects};
use crate::store::contract::support_test::{
    Joinable, TestResult, admin, at, claim, create_tasks, key, new_task, project, seed,
};
use crate::store::postgres::PostgresStore;
use crate::store::postgres::failure::DatabaseFailure;
use crate::store::{Seed, Store};

/// Returns the message of `outcome`'s internal failure.
fn internal_message<Value: std::fmt::Debug>(outcome: Result<Value, SyncError>) -> String {
    match outcome {
        Err(SyncError::Internal(error)) => error.to_string(),
        other => format!("not an internal failure: {other:?}"),
    }
}

database_test! {
async fn what_is_stored_outlives_the_connection_and_migrations_apply_once(options) -> TestResult {
    // Arrange
    let first = PostgresStore::connect_with(options.clone()).await?;
    seed(&first).await?;
    first.create_task(&key()?, new_task("Kept")?).await?;
    first.close().await;

    // Act
    let second = PostgresStore::connect_with(options.clone()).await?;
    let view = second.task(&key()?, 1, None).await?;
    second.close().await;
    let mut connection = PgConnection::connect_with(&options).await?;
    let applied: i64 = sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations")
        .fetch_one(&mut connection)
        .await?;

    // Assert
    assert_eq!(view.entry.task.title, "Kept");
    assert_eq!(view.events.len(), 1);
    assert_eq!(applied, 12);

    Ok(())
}
}

#[tokio::test]
async fn a_url_connects_and_migrates_the_database_it_names() -> TestResult {
    // Arrange
    let database = TestDatabase::create().await;

    // Act
    let store = PostgresStore::connect(&database.url()).await?;
    let seeded = seed(&store).await;
    store.close().await;
    database.remove().await;

    // Assert
    assert!(seeded.is_ok());

    Ok(())
}

database_test! {
async fn a_changed_applied_migration_refuses_to_connect(options) -> TestResult {
    // Arrange
    PostgresStore::connect_with(options.clone())
        .await?
        .close()
        .await;
    let mut connection = PgConnection::connect_with(&options).await?;
    connection
        .execute("UPDATE _sqlx_migrations SET checksum = '\\x00'")
        .await?;

    // Act
    let connected = PostgresStore::connect_with(options).await;

    // Assert
    assert_eq!(connected.err(), Some(DatabaseFailure::Migration));

    Ok(())
}
}

database_test! {
async fn a_database_a_newer_image_migrated_refuses_this_one(options) -> TestResult {
    // Arrange: the database ran a migration this binary does not embed, as
    // after a rollback to an image older than the latest deployment.
    let current = PostgresStore::connect_with(options.clone()).await?;
    current
        .create_project(project(PROJECT_KEY)?, Seed::default())
        .await?;
    current.close().await;
    let mut connection = PgConnection::connect_with(&options).await?;
    connection
        .execute(
            "INSERT INTO _sqlx_migrations (version, description, success, checksum, \
             execution_time) VALUES (9999, 'from a newer image', true, '\\x00', 0)",
        )
        .await?;

    // Act
    let connected = PostgresStore::connect_with(options).await;
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM projects")
        .fetch_one(&mut connection)
        .await?;

    // Assert
    assert_eq!(connected.err(), Some(DatabaseFailure::Migration));
    assert_eq!(kept, 1, "refusing to start changes nothing stored");

    Ok(())
}
}

database_test! {
async fn a_refused_login_fails_with_only_its_sqlstate(options) -> TestResult {
    // Arrange
    let wrong = options.password("not-the-test-password");

    // Act
    let connected = PostgresStore::connect_with(wrong).await;

    // Assert
    let failure = connected.err();
    let message = failure.as_ref().map(ToString::to_string);
    assert_eq!(
        failure,
        Some(DatabaseFailure::Database {
            sqlstate: Some("28P01".to_owned())
        })
    );
    assert_eq!(
        message.as_deref(),
        Some("the database failed with SQLSTATE 28P01")
    );

    Ok(())
}
}

#[tokio::test]
async fn a_url_that_does_not_parse_fails_without_naming_it() {
    // Arrange
    let url = "postgres://sync:hunter2@db.example.invalid:port/sync";

    // Act
    let connected = PostgresStore::connect(url).await;

    // Assert
    let failure = connected.err();
    assert_eq!(failure, Some(DatabaseFailure::InvalidUrl));
    assert_eq!(
        failure.map(|failure| failure.to_string()),
        Some("the database URL is not a Postgres URL".to_owned())
    );
}

database_test! {
async fn a_failed_statement_answers_only_its_sqlstate(options) -> TestResult {
    // Arrange
    let store = PostgresStore::connect_with(options.clone()).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    connection.execute("DROP TABLE tokens").await?;

    // Act
    let listed = store.list_tokens(octocat().github_id).await;
    store.close().await;

    // Assert
    assert_eq!(
        internal_message(listed),
        "the database failed with SQLSTATE 42P01"
    );

    Ok(())
}
}

database_test! {
async fn a_closed_store_fails_without_a_sqlstate(options) -> TestResult {
    // Arrange
    let store = PostgresStore::connect_with(options).await?;
    store.close().await;

    // Act
    let found = store.find_project(OWNER, &key()?.project.key).await;

    // Assert
    assert_eq!(internal_message(found), "the database failed");

    Ok(())
}
}

database_test! {
async fn the_schema_allows_one_live_claim_per_task(options) -> TestResult {
    // Arrange
    let store = PostgresStore::connect_with(options.clone()).await?;
    seed(&store).await?;
    store.create_task(&key()?, new_task("Held")?).await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;
    store.close().await;
    let mut connection = PgConnection::connect_with(&options).await?;

    // Act
    let second_live = sqlx::query(
        "INSERT INTO claims (project_id, task_number, id_hash, github_id, github_login, \
         claimed_at_ms, last_activity_at_ms) VALUES ((SELECT id FROM projects WHERE key = $1), 1, \
         $2, 1, 'admin', $3, $3)",
    )
    .bind(PROJECT_KEY)
    .bind(SecretHash::of("clm_2").as_bytes())
    .bind(TEST_NOW_MS.cast_signed())
    .execute(&mut connection)
    .await;
    let stored: Vec<u8> = sqlx::query_scalar("SELECT id_hash FROM claims")
        .fetch_one(&mut connection)
        .await?;

    // Assert
    let sqlstate = second_live.err().and_then(|error| {
        error
            .as_database_error()
            .and_then(|error| error.code().map(String::from))
    });
    assert_eq!(sqlstate.as_deref(), Some("23505"));
    assert_eq!(stored, SecretHash::of("clm_1").as_bytes());

    Ok(())
}
}

database_test! {
async fn the_schema_keeps_each_key_unique_across_accounts(options) -> TestResult {
    // Arrange
    PostgresStore::connect_with(options.clone())
        .await?
        .close()
        .await;
    let mut connection = PgConnection::connect_with(&options).await?;
    let insert = "INSERT INTO projects (owner_github_id, created_by_github_id, key, name, \
                  created_at_ms) VALUES ($1, $1, 'acme', 'Acme', 0)";

    // Act
    let first = sqlx::query(insert)
        .bind(OWNER.cast_signed())
        .execute(&mut connection)
        .await;
    let mut refusals = Vec::new();
    for owner in [STRANGER, OWNER] {
        let again = sqlx::query(insert)
            .bind(owner.cast_signed())
            .execute(&mut connection)
            .await;
        refusals.push(again.err().and_then(|error| {
            error
                .as_database_error()
                .and_then(|error| error.constraint().map(String::from))
        }));
    }

    // Assert
    assert!(first.is_ok(), "{first:?}");
    let key = Some("projects_key".to_owned());
    assert_eq!(refusals, [key.clone(), key]);

    Ok(())
}
}

/// Returns how many sessions of the database wait for a lock.
async fn sessions_waiting_for_a_lock(connection: &mut PgConnection) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND \
         wait_event_type = 'Lock'",
    )
    .fetch_one(connection)
    .await
}

database_test! {
async fn dependency_changes_wait_for_the_project_row_lock_so_one_half_of_a_cycle_passes(options) -> TestResult {
    // Arrange: #2 waits on #3, and two changes add the halves of the cycle,
    // #1 on #2 and #3 on #1, while another connection holds the project's
    // row lock.
    let store = Arc::new(PostgresStore::connect_with(options.clone()).await?);
    seed(store.as_ref()).await?;
    create_tasks(store.as_ref(), &["One", "Two", "Three"]).await?;
    let change = |number: u64, depends_on: u64| {
        let store = Arc::clone(&store);

        tokio::spawn(async move {
            store
                .change_task_dependencies(
                    &key()?,
                    number,
                    DependencyChange {
                        add: vec![depends_on],
                        remove: Vec::new(),
                    },
                    &admin(),
                    None,
                    TEST_NOW_MS,
                )
                .await
                .map(|_| ())
        })
    };
    store
        .change_task_dependencies(
            &key()?,
            2,
            DependencyChange {
                add: vec![3],
                remove: Vec::new(),
            },
            &admin(),
            None,
            TEST_NOW_MS,
        )
        .await?;
    let mut holder = PgConnection::connect_with(&options).await?;
    let mut watcher = PgConnection::connect_with(&options).await?;
    holder.execute("BEGIN").await?;
    sqlx::query("SELECT id FROM projects WHERE key = $1 FOR UPDATE")
        .bind(PROJECT_KEY)
        .fetch_one(&mut holder)
        .await?;

    // Act
    let first = change(1, 2);
    let second = change(3, 1);
    let waiting = tokio::time::timeout(Duration::from_secs(10), async {
        while sessions_waiting_for_a_lock(&mut watcher).await? < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        Ok::<(), sqlx::Error>(())
    })
    .await;
    let pending = (first.is_finished(), second.is_finished());
    holder.execute("COMMIT").await?;
    let joined = |error: tokio::task::JoinError| SyncError::Internal(Box::new(error));
    let outcomes = [first.await.map_err(joined)?, second.await.map_err(joined)?];

    // Assert
    assert!(
        matches!(waiting, Ok(Ok(()))),
        "both changes wait for the lock: {waiting:?}"
    );
    assert_eq!(pending, (false, false), "neither passes the held lock");
    let passed = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
    let cycles = outcomes
        .iter()
        .filter(|outcome| {
            matches!(
                outcome,
                Err(SyncError::Refused(Refusal::DependencyCycle(_)))
            )
        })
        .count();
    assert_eq!((passed, cycles), (1, 1), "{outcomes:?}");
    store.close().await;

    Ok(())
}
}

database_test! {
async fn a_change_waiting_for_a_members_removal_then_finds_no_project(options) -> TestResult {
    // Arrange: another connection removes the owner's membership and holds
    // that change open.
    let store = Arc::new(PostgresStore::connect_with(options.clone()).await?);
    seed(store.as_ref()).await?;
    let mut remover = PgConnection::connect_with(&options).await?;
    let mut watcher = PgConnection::connect_with(&options).await?;
    remover.execute("BEGIN").await?;
    sqlx::query("DELETE FROM project_members WHERE github_id = $1")
        .bind(OWNER.cast_signed())
        .execute(&mut remover)
        .await?;
    let creating = {
        let store = Arc::clone(&store);

        tokio::spawn(async move { store.create_task(&key()?, new_task("Late")?).await })
    };

    // Act
    let waiting = tokio::time::timeout(Duration::from_secs(10), async {
        while sessions_waiting_for_a_lock(&mut watcher).await? < 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        Ok::<(), sqlx::Error>(())
    })
    .await;
    let pending = creating.is_finished();
    remover.execute("COMMIT").await?;
    let created = creating
        .await
        .map_err(|error| SyncError::Internal(Box::new(error)))?;
    let found = store.find_project(OWNER, &key()?.project.key).await?;
    let listed = store.list_projects(OWNER, at(0)).await?;
    let tasks: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks")
        .fetch_one(&mut watcher)
        .await?;
    store.close().await;

    // Assert
    assert!(
        matches!(waiting, Ok(Ok(()))),
        "the change waits for the membership: {waiting:?}"
    );
    assert!(!pending, "it does not pass the removal");
    assert!(
        matches!(created, Err(SyncError::Refused(Refusal::ProjectNotFound))),
        "{created:?}"
    );
    assert_eq!(found, None);
    assert_eq!(listed, []);
    assert_eq!(tasks, 0);

    Ok(())
}
}

database_test! {
async fn a_new_project_stores_its_owner_as_its_owner_member(options) -> TestResult {
    // Arrange
    let store = PostgresStore::connect_with(options.clone()).await?;
    let mut connection = PgConnection::connect_with(&options).await?;

    // Act: a service creates one project, twice.
    store
        .create_project(project(PROJECT_KEY)?, Seed::default())
        .await?;
    let again = store
        .create_project(project(PROJECT_KEY)?, Seed::default())
        .await;
    let members: Vec<(String, i64, String, i64, i64)> = sqlx::query_as(
        "SELECT p.key, m.github_id, m.role, m.added_by, m.added_at_ms FROM project_members m JOIN \
         projects p ON p.id = m.project_id ORDER BY p.key",
    )
    .fetch_all(&mut connection)
    .await?;
    store.close().await;

    // Assert
    assert!(matches!(
        again,
        Err(SyncError::Refused(Refusal::ProjectExists))
    ));
    let owner = OWNER.cast_signed();
    let now = TEST_NOW_MS.cast_signed();
    assert_eq!(
        members,
        [("acme".to_owned(), owner, "owner".to_owned(), owner, now)]
    );

    Ok(())
}
}

database_test! {
async fn a_vector_is_kept_as_its_numbers_with_the_model_that_made_it(options) -> TestResult {
    // Arrange
    let store = PostgresStore::connect_with(options.clone()).await?;
    seed(&store).await?;
    store.create_task(&key()?, new_task("Embedded")?).await?;
    let pending = store.pending_embeddings("test-model@1", None, 1).await?;

    // Act
    let stored = store
        .store_embedding(&pending[0], "test-model@1", &[0.6, 0.8, 0.0])
        .await?;
    store.close().await;
    let mut connection = PgConnection::connect_with(&options).await?;
    let (vector, model): (Vec<f32>, String) =
        sqlx::query_as("SELECT embedding::REAL[], embedding_model FROM tasks")
            .fetch_one(&mut connection)
            .await?;
    let without_model = sqlx::query("UPDATE tasks SET embedding_model = NULL")
        .execute(&mut connection)
        .await
        .err()
        .and_then(sqlx::Error::into_database_error)
        .and_then(|error| error.constraint().map(str::to_owned));

    // Assert
    assert!(stored);
    assert_eq!(vector, [0.6, 0.8, 0.0]);
    assert_eq!(model, "test-model@1");
    assert_eq!(without_model.as_deref(), Some("tasks_embedding_model"));

    Ok(())
}
}

database_test! {
async fn invitations_of_one_account_wait_for_its_lock_so_one_takes_its_last_place(options) -> TestResult {
    // Arrange: the stranger holds one invitation short of its limit, and
    // another connection holds its account lock while two more projects
    // invite it.
    let store = Arc::new(PostgresStore::connect_with(options.clone()).await?);
    let projects = other_projects(store.as_ref(), ACCOUNT_INVITATIONS_MAX + 1).await?;
    let (held, racing) = projects.split_at(ACCOUNT_INVITATIONS_MAX - 1);
    for (number, access) in (1..).zip(held) {
        store
            .invite(access, invitation_by(access, number, STRANGER, 0)?)
            .await?;
    }
    let mut holder = PgConnection::connect_with(&options).await?;
    let mut watcher = PgConnection::connect_with(&options).await?;
    holder.execute("BEGIN").await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('sync.account', $1))")
        .bind(STRANGER.cast_signed())
        .execute(&mut holder)
        .await?;
    let invite = |number: u64, access: ProjectAccess| {
        let store = Arc::clone(&store);

        tokio::spawn(async move {
            store
                .invite(&access, invitation_by(&access, number, STRANGER, 0)?)
                .await
                .map(|_| ())
        })
    };

    // Act
    let first = invite(100, racing[0].clone());
    let second = invite(101, racing[1].clone());
    let waiting = tokio::time::timeout(Duration::from_secs(10), async {
        while sessions_waiting_for_a_lock(&mut watcher).await? < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        Ok::<(), sqlx::Error>(())
    })
    .await;
    let pending = (first.is_finished(), second.is_finished());
    holder.execute("COMMIT").await?;
    let joined = |error: tokio::task::JoinError| SyncError::Internal(Box::new(error));
    let outcomes = [first.await.map_err(joined)?, second.await.map_err(joined)?];

    // Assert
    assert!(
        matches!(waiting, Ok(Ok(()))),
        "both invitations wait for the account lock: {waiting:?}"
    );
    assert_eq!(pending, (false, false), "neither passes the held lock");
    let passed = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
    let full = outcomes
        .iter()
        .filter(|outcome| matches!(outcome, Err(SyncError::Refused(refusal)) if *refusal == account_full()))
        .count();
    assert_eq!((passed, full), (1, 1), "{outcomes:?}");
    store.close().await;

    Ok(())
}
}

database_test! {
async fn a_departing_members_write_waits_on_the_project_row_and_lets_the_removal_finish(options) -> TestResult {
    // Arrange: the stranger is a member; another connection holds the
    // project's row, as a removal does first, while the stranger writes.
    let store = Arc::new(PostgresStore::connect_with(options.clone()).await?);
    seed(store.as_ref()).await?;
    store.join(&key()?.project, STRANGER).await?;
    let stranger = ProjectAccess {
        member: STRANGER,
        ..key()?
    };
    let mut remover = PgConnection::connect_with(&options).await?;
    let mut watcher = PgConnection::connect_with(&options).await?;
    remover.execute("BEGIN").await?;
    sqlx::query("SELECT id FROM projects WHERE key = $1 FOR UPDATE")
        .bind(PROJECT_KEY)
        .fetch_one(&mut remover)
        .await?;
    let creating = {
        let store = Arc::clone(&store);

        tokio::spawn(async move { store.create_task(&stranger, new_task("Late")?).await })
    };
    let waiting = tokio::time::timeout(Duration::from_secs(10), async {
        while sessions_waiting_for_a_lock(&mut watcher).await? < 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        Ok::<(), sqlx::Error>(())
    })
    .await;

    // Act: the removal deletes the member row the waiting write names.
    let deleted = tokio::time::timeout(
        Duration::from_secs(5),
        sqlx::query("DELETE FROM project_members WHERE github_id = $1")
            .bind(STRANGER.cast_signed())
            .execute(&mut remover),
    )
    .await;
    remover.execute("COMMIT").await?;
    let created = creating
        .await
        .map_err(|error| SyncError::Internal(Box::new(error)))?;
    store.close().await;

    // Assert
    assert!(
        matches!(waiting, Ok(Ok(()))),
        "the write waits for the project's row: {waiting:?}"
    );
    assert!(
        matches!(deleted, Ok(Ok(ref done)) if done.rows_affected() == 1),
        "the removal is not blocked by the waiting write: {deleted:?}"
    );
    assert!(
        matches!(created, Err(SyncError::Refused(Refusal::ProjectNotFound))),
        "{created:?}"
    );

    Ok(())
}
}

database_test! {
async fn a_hand_over_and_the_heirs_departure_wait_for_each_other_and_keep_one_owner(options) -> TestResult {
    // Arrange: the stranger is a member; another connection holds the
    // project's row while the owner hands it to the stranger, the owner
    // removes the stranger, the stranger leaves, and the stranger writes.
    let store = Arc::new(PostgresStore::connect_with(options.clone()).await?);
    seed(store.as_ref()).await?;
    store.join(&key()?.project, STRANGER).await?;
    let stranger = ProjectAccess {
        member: STRANGER,
        ..key()?
    };
    let mut holder = PgConnection::connect_with(&options).await?;
    let mut watcher = PgConnection::connect_with(&options).await?;
    holder.execute("BEGIN").await?;
    sqlx::query("SELECT id FROM projects WHERE key = $1 FOR UPDATE")
        .bind(PROJECT_KEY)
        .fetch_one(&mut holder)
        .await?;
    let transferring = {
        let store = Arc::clone(&store);

        tokio::spawn(async move { store.transfer_ownership(&key()?, STRANGER).await })
    };
    let removing = {
        let store = Arc::clone(&store);

        tokio::spawn(async move {
            store
                .remove_member(&key()?, STRANGER, &octocat(), TEST_NOW_MS)
                .await
                .map(drop)
        })
    };
    let leaving = {
        let (store, stranger) = (Arc::clone(&store), stranger.clone());

        tokio::spawn(async move {
            store
                .remove_member(&stranger, STRANGER, &hubot(), TEST_NOW_MS)
                .await
                .map(drop)
        })
    };
    let filing = {
        let store = Arc::clone(&store);

        tokio::spawn(async move {
            store
                .create_task(&stranger, new_task("Late")?)
                .await
                .map(drop)
        })
    };
    let waiting = tokio::time::timeout(Duration::from_secs(10), async {
        while sessions_waiting_for_a_lock(&mut watcher).await? < 4 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        Ok::<(), sqlx::Error>(())
    })
    .await;

    // Act
    holder.execute("COMMIT").await?;
    let mut outcomes = Vec::new();
    for racer in [transferring, removing, leaving, filing] {
        outcomes.push(
            racer
                .await
                .map_err(|error| SyncError::Internal(Box::new(error)))?,
        );
    }
    let owners: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT m.github_id, p.owner_github_id FROM project_members m JOIN projects p ON p.id = \
         m.project_id WHERE m.role = 'owner'",
    )
    .fetch_all(&mut watcher)
    .await?;
    let stranger_role: Option<String> =
        sqlx::query_scalar("SELECT role FROM project_members WHERE github_id = $1")
            .bind(STRANGER.cast_signed())
            .fetch_optional(&mut watcher)
            .await?;
    store.close().await;

    // Assert: no racer fails but by a refusal, so none deadlocked, and the
    // project keeps exactly one owner, which its row names.
    assert!(
        matches!(waiting, Ok(Ok(()))),
        "the racers wait for the project's row: {waiting:?}"
    );
    assert!(
        outcomes
            .iter()
            .all(|outcome| matches!(outcome, Ok(()) | Err(SyncError::Refused(_)))),
        "{outcomes:?}"
    );
    assert_eq!(owners.len(), 1, "{owners:?}");
    assert!(owners.iter().all(|(member, owner)| member == owner));
    let transferred = outcomes.first().is_some_and(Result::is_ok);
    let expected_role = transferred.then(|| "owner".to_owned());
    assert_eq!(stranger_role, expected_role, "{outcomes:?}");
    if !transferred {
        assert!(
            matches!(
                outcomes.first(),
                Some(Err(SyncError::Refused(Refusal::MemberNotFound)))
            ),
            "{outcomes:?}"
        );
    }

    Ok(())
}
}

database_test! {
async fn a_proposal_the_planner_stored_is_read_back_with_its_idea(options) -> TestResult {
    // Arrange
    let store = PostgresStore::connect_with(options.clone()).await?;
    seed(&store).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let proposal = Proposal {
        milestone: ProposedMilestone::Existing(1),
        questions: vec!["Which repository?".to_owned()],
        tasks: vec![ProposedTask {
            acceptance_criteria: vec!["Search works".to_owned()],
            brief: "Add it".to_owned(),
            depends_on: Vec::new(),
            depends_on_new: Vec::new(),
            human_input: None,
            kind: TaskKind::Task,
            links: Vec::new(),
            repository: None,
            title: "Add search".to_owned(),
        }],
    };
    sqlx::query(
        "INSERT INTO ideas (project_id, id, submitter, text, state, proposal, submitted_at_ms, \
         updated_at_ms) SELECT id, 'idea_0a0b0c0d0e0f0a0b0c0d0e0f', 'octocat', 'Add search', \
         'proposed', $1, 5, 6 FROM projects WHERE key = 'acme'",
    )
    .bind(sqlx::types::Json(&proposal))
    .execute(&mut connection)
    .await?;
    let id = IdeaId::parse("idea_0a0b0c0d0e0f0a0b0c0d0e0f")
        .ok_or_else(|| SyncError::Internal("not an idea identifier".into()))?;

    // Act
    let read = store.idea(&key()?, &id).await?;
    store.close().await;

    // Assert
    assert_eq!(read.state, IdeaState::Proposed);
    assert_eq!(read.proposal, Some(proposal));
    assert_eq!(read.failure, None);
    assert_eq!(read.submitted_at_ms, 5);

    Ok(())
}
}
