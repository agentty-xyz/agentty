//! What the database itself keeps of a research task: the constraints that say
//! which rows may hold the research task's columns and its outcome, and the
//! rows the store reads back.

use ag_sync_types::model::{EventKind, ResearchOutcome, TaskKind};
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection};

use super::database_test::{CHECK_VIOLATION, database_test, sqlstate};
use crate::domain::refusal::SyncError;
use crate::store::Store;
use crate::store::contract::research_test::new_research;
use crate::store::contract::support_test::{TestResult, key, new_task, seed};
use crate::store::postgres::PostgresStore;

/// Creates task 1, a research task, and task 2, a task, in a store of the
/// database `options` names, and returns the store.
async fn filed(options: &PgConnectOptions) -> TestResult<PostgresStore> {
    let store = PostgresStore::connect_with(options.clone()).await?;
    seed(&store).await?;
    store.create_task(&key()?, new_research("Try it")?).await?;
    store.create_task(&key()?, new_task("Plain")?).await?;

    Ok(store)
}

database_test! {
async fn the_research_columns_belong_to_research_alone_and_stay_in_their_limits(options) -> TestResult {
    // Arrange
    let store = filed(&options).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let statements = [
        "UPDATE tasks SET spike_hypothesis = NULL WHERE number = 1",
        "UPDATE tasks SET spike_signal = NULL WHERE number = 1",
        "UPDATE tasks SET spike_time_box_hours = NULL WHERE number = 1",
        "UPDATE tasks SET spike_out_of_scope = NULL WHERE number = 1",
        "UPDATE tasks SET spike_hypothesis = '' WHERE number = 1",
        "UPDATE tasks SET spike_signal = repeat('x', 201) WHERE number = 1",
        "UPDATE tasks SET spike_time_box_hours = 0 WHERE number = 1",
        "UPDATE tasks SET spike_time_box_hours = 41 WHERE number = 1",
        "UPDATE tasks SET spike_out_of_scope = ARRAY['a', 'b', 'c', 'd', 'e', 'f'] WHERE number = 1",
        "UPDATE tasks SET kind = 'task' WHERE number = 1",
        "UPDATE tasks SET kind = 'spike' WHERE number = 2",
        "UPDATE tasks SET spike_hypothesis = 'x', spike_signal = 'y', spike_time_box_hours = 1, \
         spike_out_of_scope = '{}' WHERE number = 2",
        "UPDATE tasks SET kind = 'epic' WHERE number = 2",
    ];

    // Act
    let mut states = Vec::new();
    for statement in statements {
        states.push(sqlstate(&mut connection, statement).await);
    }
    let fits = sqlstate(
        &mut connection,
        "UPDATE tasks SET spike_time_box_hours = 40, spike_out_of_scope = '{}' WHERE number = 1",
    )
    .await;
    store.close().await;
    connection.close().await?;

    // Assert
    assert_eq!(states, vec![Some(CHECK_VIOLATION.to_owned()); statements.len()]);
    assert_eq!(fits, None);

    Ok(())
}
}

database_test! {
async fn an_outcome_belongs_to_a_done_research_task_and_is_read_back(options) -> TestResult {
    // Arrange
    let store = filed(&options).await?;
    let mut connection = PgConnection::connect_with(&options).await?;

    // Act
    let open = sqlstate(
        &mut connection,
        "UPDATE tasks SET spike_outcome = 'confirmed' WHERE number = 1",
    )
    .await;
    let not_a_research_task = sqlstate(
        &mut connection,
        "UPDATE tasks SET status = 'done', closed_at_ms = 1, spike_outcome = 'confirmed' WHERE number = 2",
    )
    .await;
    let unknown = sqlstate(
        &mut connection,
        "UPDATE tasks SET status = 'done', closed_at_ms = 1, spike_outcome = 'maybe' WHERE number = 1",
    )
    .await;
    let done = sqlstate(
        &mut connection,
        "UPDATE tasks SET status = 'done', closed_at_ms = 1, spike_outcome = 'refuted' WHERE number = 1",
    )
    .await;
    let read = store.task(&key()?, 1, None).await?;
    let stored: String = sqlx::query_scalar("SELECT kind FROM tasks WHERE number = 1")
        .fetch_one(&mut connection)
        .await?;
    sqlx::raw_sql("ALTER TABLE tasks DROP CONSTRAINT tasks_spike_outcome")
        .execute(&mut connection)
        .await?;
    sqlx::raw_sql("UPDATE tasks SET spike_outcome = 'maybe' WHERE number = 1")
        .execute(&mut connection)
        .await?;
    let undecodable = store.task(&key()?, 1, None).await;
    store.close().await;
    connection.close().await?;

    // Assert
    for refused in [open, not_a_research_task, unknown] {
        assert_eq!(refused, Some(CHECK_VIOLATION.to_owned()));
    }
    assert_eq!(done, None);
    assert_eq!(read.entry.task.kind, TaskKind::Research);
    assert_eq!(stored, "spike", "the database keeps the name it always had");
    assert_eq!(read.entry.task.research_outcome, Some(ResearchOutcome::Refuted));
    assert!(matches!(undecodable, Err(SyncError::Internal(_))));

    Ok(())
}
}

database_test! {
async fn a_passed_time_box_is_an_event_of_its_task(options) -> TestResult {
    // Arrange
    let store = filed(&options).await?;
    let mut connection = PgConnection::connect_with(&options).await?;

    // Act
    let appended = sqlstate(
        &mut connection,
        "INSERT INTO events (project_id, seq, task_number, kind, actor, body, at_ms) SELECT \
         id, next_event_seq, 1, 'time_box_passed', 'sync', '8 hours', 1 FROM projects",
    )
    .await;
    let read = store.task(&key()?, 1, None).await?;
    store.close().await;
    connection.close().await?;

    // Assert
    assert_eq!(appended, None);
    let last = read.events.last();
    assert_eq!(last.map(|event| event.kind), Some(EventKind::TimeBoxPassed));
    assert_eq!(last.and_then(|event| event.body.as_deref()), Some("8 hours"));

    Ok(())
}
}
