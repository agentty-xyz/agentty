//! What the database itself keeps of recorded decisions: the constraints that
//! say which rows it may hold, and what the migration that added them does to
//! a database that holds answers already.

use ag_sync_types::decision_record::{DecisionBasis, DecisionRecord};
use ag_sync_types::human_input::Topic;
use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, Connection, PgConnection};

use super::super::decided::basis_of;
use super::applied_test::{migrated_through, recorded};
use super::database_test::{CHECK_VIOLATION, database_test, sqlstate};
use crate::domain::refusal::SyncError;
use crate::service::test_support::OWNER;
use crate::store::Store;
use crate::store::contract::change_decision_test::{
    a_change_that_cannot_file_its_follow_up_is_not_kept, done_with_a_decision,
};
use crate::store::contract::recorded_decision_test::{
    EVERY, a_copied_answer_ends_when_a_person_answers_again,
    a_copied_answer_ends_when_its_question_changes, settled_task,
};
use crate::store::contract::support_test::{TestResult, key};
use crate::store::postgres::PostgresStore;

/// The SQLSTATE of a foreign key violation.
const FOREIGN_KEY_VIOLATION: &str = "23503";

/// Rows written by the service that migrated through the thirteenth
/// migration: project `acme` of the account `$1`, whose tasks 1 and 6 have an
/// answer no older than their forecast, task 2 an older one, task 3 a standing
/// decision's, task 4 one to a forecast that asks nothing any more, and task 5
/// none.
const BEFORE_DECISIONS: &str =
    "\
INSERT INTO projects (key, name, created_at_ms, owner_github_id, created_by_github_id, \
     next_task_number, next_event_seq, next_milestone_number) VALUES ('acme', 'Acme', 0, $1, $1, \
     7, 13, 2);
INSERT INTO project_members (project_id, github_id, role, added_by, added_at_ms) SELECT id, $1, \
     'owner', $1, 0 FROM projects;
INSERT INTO milestones (project_id, number, title, goal, status, created_by, created_at_ms, \
     updated_at_ms, position) SELECT id, 1, 'Ship', 'Goal', 'open', 'octocat', 0, 0, 1 FROM \
     projects;
INSERT INTO standing_decisions (project_id, topic, text, set_by, set_at_ms) SELECT id, 'merge', \
     'Land it', 'octocat', 6 FROM projects;
INSERT INTO tasks (project_id, number, milestone_id, title, brief, status, closed_at_ms, \
     created_by, created_at_ms, updated_at_ms, human_input_level, human_input_kind, \
     human_input_when, human_input_what, human_input_topic, human_input_set_at_ms, \
     human_input_text, human_input_by, human_input_at_ms, human_input_decision) SELECT p.id, \
     t.number, m.id, 'Task', 'Brief', t.status, t.closed, 'octocat', 0, 9, t.level, t.kind, \
     t.moment, t.what, t.topic, t.set_at, t.answer, t.by_login, t.at, t.decision FROM projects p \
     JOIN milestones m ON m.project_id = p.id, (VALUES
    (1, 'open', NULL::bigint, 'likely', 'approval', 'mid_work', 'Land it?', 'merge', 5::bigint, \
     'Yes', 'octocat', 5::bigint, NULL),
    (2, 'open', NULL, 'certain', 'decision', 'mid_work', 'Which?', NULL, 9, 'That', 'octocat', 5, \
     NULL),
    (3, 'open', NULL, 'likely', 'approval', 'mid_work', 'Land it?', 'merge', 5, 'Land it', \
     'octocat', 6, 'merge'),
    (4, 'open', NULL, 'none', NULL, NULL, NULL, NULL, 5, 'Nothing', 'octocat', 5, NULL),
    (5, 'open', NULL, 'required', 'access', 'at_landing', 'The key', NULL, 5, NULL, NULL, NULL, \
     NULL),
    (6, 'done', 8, 'required', 'access', 'at_landing', 'The key', NULL, 5, 'Granted', 'hubot', 7, \
     NULL)
) AS t (number, status, closed, level, kind, moment, what, topic, set_at, answer, by_login, at, \
     decision);
INSERT INTO events (project_id, seq, task_number, kind, actor, body, at_ms) SELECT p.id, e.seq, \
     e.task, e.kind, 'octocat', e.body, e.at FROM projects p, (VALUES
    (1, 1, 'task_created', NULL, 0), (2, 2, 'task_created', NULL, 0), (3, 3, 'task_created', NULL, \
     0),
    (4, 4, 'task_created', NULL, 0), (5, 5, 'task_created', NULL, 0), (6, 6, 'task_created', NULL, \
     0),
    (7, 1, 'human_input_recorded', 'No', 4), (8, 1, 'human_input_recorded', 'Yes', 5),
    (9, 2, 'human_input_recorded', 'That', 5), (10, 3, 'human_input_recorded', 'Land it', 6),
    (11, 4, 'human_input_recorded', 'Nothing', 5), (12, 6, 'human_input_recorded', 'Granted', 7)
) AS e (seq, task, kind, body, at);";

/// Returns a connection to the database at `options`, which holds
/// [`BEFORE_DECISIONS`].
async fn before_decisions(options: &PgConnectOptions) -> TestResult<PgConnection> {
    let mut connection = PgConnection::connect_with(options).await?;
    migrated_through(&mut connection, 13).await?;
    sqlx::raw_sql(AssertSqlSafe(
        BEFORE_DECISIONS.replace("$1", &OWNER.to_string()),
    ))
    .execute(&mut connection)
    .await?;

    Ok(connection)
}

/// Returns the decision the answer to task 1 becomes.
fn first_copied() -> DecisionRecord {
    copied(
        (8, 1),
        "Land it?",
        ("Yes", "octocat", 5),
        Some(Topic::Merge),
    )
}

/// Returns every row of the tables that held answers before the migration, as
/// text, without the columns the migration adds.
async fn held(connection: &mut PgConnection) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT (to_jsonb(t) - 'decided_seq')::text FROM tasks t UNION ALL SELECT \
         to_jsonb(e)::text FROM events e UNION ALL SELECT to_jsonb(d)::text FROM \
         standing_decisions d UNION ALL SELECT (to_jsonb(p) - 'agents_decide')::text FROM \
         projects p ORDER BY 1",
    )
    .fetch_all(connection)
    .await
}

/// Returns the decision that the answer `text` of `by_login` to task `task`
/// became, named by the event `seq`.
fn copied(
    (seq, task): (u64, u64),
    question: &str,
    (text, by_login, at_ms): (&str, &str, u64),
    topic: Option<Topic>,
) -> DecisionRecord {
    DecisionRecord {
        at_ms,
        basis: DecisionBasis::Person,
        by_github_id: None,
        by_login: by_login.to_owned(),
        choice: text.to_owned(),
        ended_seq: None,
        options: Vec::new(),
        question: question.to_owned(),
        reason: None,
        seq,
        session: None,
        source_seq: None,
        task: Some(task),
        topic,
        undo: None,
    }
}

database_test! {
async fn the_migration_copies_the_current_answers_of_people_and_changes_nothing_else(options) -> TestResult {
    // Arrange
    let mut connection = before_decisions(&options).await?;
    let before = held(&mut connection).await?;
    let applied = recorded(&mut connection).await?;

    // Act
    let store = PostgresStore::connect_with(options).await?;
    let after = held(&mut connection).await?;
    let migrations = recorded(&mut connection).await?;
    let decisions = store.decision_records(&key()?, EVERY).await?;
    let mut settling = Vec::new();
    for number in 1..=6 {
        settling.push(store.task(&key()?, number, None).await?.entry.task.decided_seq);
    }
    let project = store.find_project(OWNER, &key()?.project.key).await?;
    store.close().await;
    connection.close().await?;

    // Assert
    assert_eq!(migrations[..applied.len()], applied);
    assert_eq!(migrations.get(applied.len()).map(|added| added.0), Some(14));
    assert_eq!(after, before, "no answer, event, or standing decision changes");
    assert_eq!(
        decisions,
        [
            copied((12, 6), "The key", ("Granted", "hubot", 7), None),
            first_copied(),
        ]
    );
    assert_eq!(settling, [Some(8), None, None, None, None, Some(12)]);
    assert_eq!(project.map(|project| project.agents_decide), Some(true));

    Ok(())
}
}

database_test! {
async fn a_question_with_a_copied_answer_changes_and_ends_it(options) -> TestResult {
    // Arrange
    before_decisions(&options).await?.close().await?;
    let store = PostgresStore::connect_with(options).await?;

    // Act and assert
    a_copied_answer_ends_when_its_question_changes(&store, first_copied()).await?;
    store.close().await;

    Ok(())
}
}

database_test! {
async fn a_question_with_a_copied_answer_is_answered_again_and_ends_it(options) -> TestResult {
    // Arrange
    before_decisions(&options).await?.close().await?;
    let store = PostgresStore::connect_with(options).await?;

    // Act and assert
    a_copied_answer_ends_when_a_person_answers_again(&store, first_copied()).await?;
    store.close().await;

    Ok(())
}
}

database_test! {
async fn a_decision_row_keeps_to_its_limits_and_to_rows_of_its_project(options) -> TestResult {
    // Arrange
    let store = PostgresStore::connect_with(options.clone()).await?;
    let decided = settled_task(&store).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let refused = [
        ("basis = 'fact'", CHECK_VIOLATION),
        ("task_number = NULL", CHECK_VIOLATION),
        ("topic = 'lunch'", CHECK_VIOLATION),
        ("question = ''", CHECK_VIOLATION),
        ("question = repeat('x', 201)", CHECK_VIOLATION),
        ("options = '{SQLite}'", CHECK_VIOLATION),
        ("options = '{SQLite,b,c,d,e,f}'", CHECK_VIOLATION),
        ("options = '{a,b}'", CHECK_VIOLATION),
        ("choice = repeat('x', 501), options = ARRAY[repeat('x', 501), 'b']", CHECK_VIOLATION),
        ("reason = NULL", CHECK_VIOLATION),
        ("reason = repeat('x', 1001)", CHECK_VIOLATION),
        ("undo = NULL", CHECK_VIOLATION),
        ("undo = ''", CHECK_VIOLATION),
        ("by_github_id = -1", CHECK_VIOLATION),
        ("at_ms = -1", CHECK_VIOLATION),
        ("ended_seq = seq", CHECK_VIOLATION),
        ("source_seq = 1", CHECK_VIOLATION),
        ("embedding_model = 'm'", CHECK_VIOLATION),
        ("basis = 'person'", CHECK_VIOLATION),
        ("basis = 'rule', options = '{}', choice = repeat('x', 301)", CHECK_VIOLATION),
        ("basis = 'person', options = '{}', choice = repeat('x', 2001)", CHECK_VIOLATION),
        ("task_number = 99", FOREIGN_KEY_VIOLATION),
        ("ended_seq = 99", FOREIGN_KEY_VIOLATION),
    ];

    // Act
    let mut states = Vec::new();
    for (change, _) in refused {
        states.push(sqlstate(&mut connection, &format!("UPDATE decisions SET {change}")).await);
    }
    let kept = store.decision_records(&key()?, EVERY).await?;
    store.close().await;
    connection.close().await?;

    // Assert
    for ((change, expected), state) in refused.into_iter().zip(states) {
        assert_eq!(state.as_deref(), Some(expected), "{change}");
    }
    assert_eq!(kept, [decided]);

    Ok(())
}
}

database_test! {
async fn the_database_settles_no_question_that_needs_a_person_by_an_agent(options) -> TestResult {
    // Arrange
    let store = PostgresStore::connect_with(options.clone()).await?;
    settled_task(&store).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    let answered = "human_input_text = 'Yes', human_input_by = 'octocat', human_input_at_ms = 9";
    let refused = [
        "human_input_level = 'required', human_input_when = 'at_landing'".to_owned(),
        "human_input_kind = 'access'".to_owned(),
        "human_input_kind = 'manual_action'".to_owned(),
        "human_input_topic = 'spending'".to_owned(),
        "human_input_level = 'none', human_input_kind = NULL, human_input_when = NULL, \
         human_input_what = NULL, human_input_topic = NULL"
            .to_owned(),
        format!("human_input_topic = 'merge', human_input_decision = 'merge', {answered}"),
    ];
    let allowed = format!("human_input_kind = 'access', {answered}");

    // Act
    let mut states = Vec::new();
    for change in &refused {
        states.push(sqlstate(&mut connection, &format!("UPDATE tasks SET {change}")).await);
    }
    let unknown = sqlstate(&mut connection, "UPDATE tasks SET decided_seq = 1").await;
    let persons = sqlstate(&mut connection, &format!("UPDATE tasks SET {allowed}")).await;
    store.close().await;
    connection.close().await?;

    // Assert
    for (change, state) in refused.iter().zip(states) {
        assert_eq!(state.as_deref(), Some(CHECK_VIOLATION), "{change}");
    }
    assert_eq!(unknown.as_deref(), Some(FOREIGN_KEY_VIOLATION));
    assert_eq!(persons, None, "a person's decision settles any question");

    Ok(())
}
}

database_test! {
async fn a_change_whose_follow_up_the_database_refuses_is_not_kept(options) -> TestResult {
    // Arrange
    let store = PostgresStore::connect_with(options.clone()).await?;
    let decided = done_with_a_decision(&store).await?;
    let mut connection = PgConnection::connect_with(&options).await?;
    sqlx::raw_sql("ALTER TABLE tasks ADD CONSTRAINT no_more_tasks CHECK (number < 2)")
        .execute(&mut connection)
        .await?;
    connection.close().await?;

    // Act and assert
    a_change_that_cannot_file_its_follow_up_is_not_kept(&store, decided).await?;
    store.close().await;

    Ok(())
}
}

#[test]
fn a_basis_no_rule_spells_is_undecodable() {
    // Act
    let known = basis_of("person").ok();
    let unknown = basis_of("fact");

    // Assert
    assert_eq!(known, Some(DecisionBasis::Person));
    assert!(matches!(unknown, Err(SyncError::Internal(_))));
}
