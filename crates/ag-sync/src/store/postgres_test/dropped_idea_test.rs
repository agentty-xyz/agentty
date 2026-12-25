//! What the migration that drops ideas does to a database that holds some.

use std::sync::Arc;

use sqlx::{AssertSqlSafe, Connection, PgConnection};

use super::applied_test::migrated_through;
use super::database_test::{CHECK_VIOLATION, database_test, sqlstate};
use crate::service::test_support::OWNER;
use crate::store::contract::dropped_idea_test::{
    IDEA_EVENTS, a_project_whose_ideas_are_gone_is_read_and_changed_across_the_gaps,
};
use crate::store::contract::support_test::TestResult;
use crate::store::postgres::PostgresStore;

/// Rows written by the service that migrated through the fourteenth
/// migration: project `acme` of the account `$1` with milestone 1, tasks 1 and
/// 2, their events, and an idea in each state. The events of the ideas are
/// [`IDEA_EVENTS`].
const BEFORE_THE_DROP: &str =
    "\
INSERT INTO projects (key, name, created_at_ms, owner_github_id, created_by_github_id, \
     next_task_number, next_event_seq, next_milestone_number) VALUES ('acme', 'Acme', 0, $1, $1, \
     3, 10, 2);
INSERT INTO project_members (project_id, github_id, role, added_by, added_at_ms) SELECT id, $1, \
     'owner', $1, 0 FROM projects;
INSERT INTO milestones (project_id, number, title, goal, status, created_by, created_at_ms, \
     updated_at_ms, position) SELECT id, 1, 'Ship', 'Goal', 'open', 'octocat', 0, 0, 1 FROM \
     projects;
INSERT INTO tasks (project_id, number, milestone_id, title, brief, status, created_by, \
     created_at_ms, updated_at_ms, kind) SELECT p.id, t.number, m.id, t.title, 'Brief', 'open', \
     'octocat', 0, 0, 'task' FROM projects p JOIN milestones m ON m.project_id = p.id, (VALUES \
     (1, 'One'), (2, 'Two')) AS t (number, title);
INSERT INTO events (project_id, seq, milestone_id, kind, actor, at_ms) SELECT project_id, 1, id, \
     'milestone_created', 'octocat', 0 FROM milestones;
INSERT INTO events (project_id, seq, task_number, kind, actor, at_ms) SELECT p.id, t.seq, \
     t.number, 'task_created', 'octocat', 0 FROM projects p, (VALUES (2, 1), (8, 2)) AS t (seq, \
     number);
INSERT INTO ideas (project_id, id, submitter, text, state, failure, proposal, submitted_at_ms, \
     updated_at_ms, attempts) SELECT p.id, v.id, 'octocat', 'Add search', v.state, v.failure, \
     v.proposal::jsonb, 5, 6, 1 FROM projects p, (VALUES ('idea_1', 'accepted', NULL, '{}'), \
     ('idea_2', 'failed', 'Gave up', NULL), ('idea_3', 'rejected', NULL, '{}'), ('idea_4', \
     'submitted', NULL, NULL), ('idea_5', 'planning', NULL, NULL), ('idea_6', 'proposed', NULL, \
     '{}')) AS v (id, state, failure, proposal);";

/// Appends the event `kind` of an idea at `seq` to the log of the one project.
async fn append(
    connection: &mut PgConnection,
    (seq, kind, body): (i64, &str, &str),
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO events (project_id, seq, kind, actor, session, body, at_ms) SELECT id, $1, \
         $2, 'octocat', 'planner', $3, 6 FROM projects",
    )
    .bind(seq)
    .bind(kind)
    .bind(body)
    .execute(connection)
    .await?;

    Ok(())
}

/// Returns whether the database has a table of ideas, and how many events of
/// an idea its log holds.
async fn left_of_ideas(connection: &mut PgConnection) -> Result<(bool, i64), sqlx::Error> {
    sqlx::query_as(
        "SELECT to_regclass('ideas') IS NOT NULL, (SELECT count(*) FROM events WHERE kind LIKE \
         'idea%')",
    )
    .fetch_one(connection)
    .await
}

/// Returns every project, milestone, task, and event that names no idea, as
/// text.
async fn kept(connection: &mut PgConnection) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT to_jsonb(p)::text FROM projects p UNION ALL SELECT to_jsonb(m)::text FROM \
         milestones m UNION ALL SELECT to_jsonb(t)::text FROM tasks t UNION ALL SELECT \
         to_jsonb(e)::text FROM events e WHERE kind NOT LIKE 'idea%' ORDER BY 1",
    )
    .fetch_all(connection)
    .await
}

database_test! {
async fn the_migration_deletes_ideas_alone_and_no_seq_is_used_twice(options) -> TestResult {
    // Arrange
    let mut connection = PgConnection::connect_with(&options).await?;
    migrated_through(&mut connection, 14).await?;
    sqlx::raw_sql(AssertSqlSafe(
        BEFORE_THE_DROP.replace("$1", &OWNER.to_string()),
    ))
    .execute(&mut connection)
    .await?;
    for event in IDEA_EVENTS {
        append(&mut connection, event).await?;
    }
    let held = left_of_ideas(&mut connection).await?;
    let before = kept(&mut connection).await?;

    // Act
    let store = Arc::new(PostgresStore::connect_with(options).await?);
    let left = left_of_ideas(&mut connection).await?;
    let after = kept(&mut connection).await?;
    let mut refused = Vec::new();
    for (_, kind, _) in IDEA_EVENTS {
        refused.push(
            sqlstate(
                &mut connection,
                &format!(
                    "INSERT INTO events (project_id, seq, kind, actor, at_ms) SELECT id, 99, \
                     '{kind}', 'octocat', 6 FROM projects"
                ),
            )
            .await,
        );
    }

    // Assert
    assert_eq!(held, (true, 6));
    assert_eq!(left, (false, 0));
    assert_eq!(before.len(), 7);
    assert_eq!(after, before);
    assert!(
        refused.iter().all(|code| code.as_deref() == Some(CHECK_VIOLATION)),
        "{refused:?}"
    );

    a_project_whose_ideas_are_gone_is_read_and_changed_across_the_gaps(Arc::<PostgresStore>::clone(&store), 10).await?;
    store.close().await;
    connection.close().await?;

    Ok(())
}
}
