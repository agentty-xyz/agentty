//! Embedded schema migration tests that verify legacy data is preserved,
//! converted, or retired.

use ag_session::{
    AgentKind, AgentModel, AgentSelection, DurableMessageVisibility, SessionMessageKind,
    SettingName, SubmitAgentTaskRequest, SubmitTaskRequest, TaskAgentAssignment, TaskAgentInput,
    TaskAgentRole,
};
use sqlx::SqlitePool;
use sqlx::migrate::Migrator;
use sqlx::sqlite::SqlitePoolOptions;

use super::support::insert_session_fixture;
use crate::LEGACY_SESSION_AGENT_CLEAR_MARKER;
use crate::connection::{Database, MIGRATOR};
use crate::session::SessionMessageRow;
use crate::timestamp::system_timestamp_source;

#[tokio::test]
async fn graph_upgrade_discards_legacy_workflows_and_preserves_session_work() {
    // Arrange
    let database = legacy_plan_database().await;
    let tasks = database
        .tasks()
        .list_tasks("session")
        .await
        .expect("legacy tasks");

    // Act
    MIGRATOR.run(database.pool()).await.expect("graph upgrade");
    MIGRATOR
        .run(database.pool())
        .await
        .expect("idempotent reopening");
    let graphs = database
        .graphs()
        .list_graphs("session")
        .await
        .expect("saved graphs");
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name IN ('task_chain', \
         'task_chain_reply', 'task_chain_continuation', 'execution_graph_reply')",
    )
    .fetch_all(database.pool())
    .await
    .expect("legacy tables");
    let messages = database
        .sessions()
        .load_session_messages("session")
        .await
        .expect("transcript");
    let session = database
        .sessions()
        .load_session("session")
        .await
        .expect("session")
        .expect("retained");
    let other_messages = database
        .sessions()
        .load_session_messages("other")
        .await
        .expect("other transcript");

    // Assert
    assert_eq!(graphs, []);
    assert_eq!(tables, [] as [String; 0]);
    assert_eq!(
        database
            .tasks()
            .list_tasks("session")
            .await
            .expect("retained tasks"),
        tasks
    );
    assert_eq!(session.status, "Review");
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].content, "Keep this conversation");
    assert_eq!(messages[1].kind, SessionMessageKind::UserPrompt.as_str());
    assert_eq!(messages[1].content, "workflow");
    assert_eq!(other_messages, Vec::<SessionMessageRow>::new());
}

/// Verifies `/plan` retirement keeps role answers readable as ordinary
/// answers, discards graph markers and malformed role answers, and drops
/// the reply ledger.
#[tokio::test]
async fn plan_retirement_keeps_role_answers_and_discards_workflow_records() {
    // Arrange: reconstruct the reply ledger from the previous schema.
    let database = Database::open_in_memory().await.expect("database");
    sqlx::query("CREATE TABLE execution_graph_reply (id TEXT PRIMARY KEY NOT NULL)")
        .execute(database.pool())
        .await
        .expect("previous schema");
    let project = database
        .projects()
        .upsert_project("project", None)
        .await
        .expect("project");
    insert_session_fixture(&database, "session", "main", "Review", project).await;
    for (position, kind, content) in [
        (0, "user_prompt", "Add search"),
        (1, "agent_graph", "chain"),
        (
            2,
            "agent_answer",
            r#"{"agent":"planner","text":"  Plan: index titles\n"}"#,
        ),
        (3, "agent_answer", r#"{"agent":"implementer","text":"   "}"#),
        (4, "agent_answer", "not json"),
        (5, "assistant_answer", "Keep this answer"),
    ] {
        insert_session_message_row(&database, "session", position, kind, content).await;
    }

    // Act
    rerun_embedded_migration(database.pool(), 110).await;
    let messages = database
        .sessions()
        .load_session_messages("session")
        .await
        .expect("transcript");
    let reply_tables: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'execution_graph_reply'",
    )
    .fetch_all(database.pool())
    .await
    .expect("reply table");

    // Assert
    assert_eq!(
        messages
            .iter()
            .map(|message| (message.kind.as_str(), message.content.as_str()))
            .collect::<Vec<_>>(),
        [
            (SessionMessageKind::UserPrompt.as_str(), "Add search"),
            (
                SessionMessageKind::AssistantAnswer.as_str(),
                "Plan: index titles"
            ),
            (
                SessionMessageKind::AssistantAnswer.as_str(),
                "Keep this answer"
            ),
        ]
    );
    assert_eq!(reply_tables, [] as [String; 0]);
}

/// A populated database at the last schema before graph-backed workflows.
async fn legacy_plan_database() -> Database {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("legacy pool");
    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&pool)
        .await
        .expect("foreign keys");
    let migrations = MIGRATOR
        .iter()
        .filter(|migration| migration.version < 106)
        .cloned()
        .collect::<Vec<_>>();
    Migrator::with_migrations(migrations)
        .run(&pool)
        .await
        .expect("legacy schema");
    sqlx::raw_sql(
        "INSERT INTO project (id, path) VALUES (1, 'project');
        INSERT INTO session (id, model, base_branch, status, project_id)
        VALUES ('session', 'gpt-6.1-sol', 'main', 'Review', 1),
        ('other', 'gpt-6.1-sol', 'main', 'Review', 1);
        INSERT INTO task (id, session_id, objective, created_at) VALUES
        ('planner', 'session', 'Add search', 1), ('implementer', 'session', 'Add search', 1),
        ('ordinary', 'session', 'Keep this task', 1);
        INSERT INTO session_operation (id, session_id, kind, status, queued_at)
        VALUES ('operation', 'session', 'agent_task', 'done', 1),
        ('revision-operation', 'session', 'agent_task', 'canceled', 2),
        ('ordinary-operation', 'session', 'reply', 'done', 1);
        INSERT INTO task_attempt (id, task_id, session_operation_id, message, is_visible)
        VALUES ('attempt', 'planner', 'operation', 'Add search', 0),
        ('revision', 'planner', 'revision-operation', 'Revise the plan', 0),
        ('ordinary-attempt', 'ordinary', 'ordinary-operation', 'Keep this input', 1);",
    )
    .execute(&pool)
    .await
    .expect("legacy tasks");
    sqlx::query(
        "INSERT INTO task_chain (id, session_id, agent, model, user_request, planner_task_id, \
         implementer_task_id, planner_task_attempt_id, created_at) VALUES ('workflow', 'session', \
         'codex', 'gpt-6.1-sol', 'Add search', 'planner', 'implementer', 'attempt', 1)",
    )
    .execute(&pool)
    .await
    .expect("legacy workflow");
    sqlx::raw_sql(
        "INSERT INTO task_chain_continuation (task_attempt_id, expected_task_attempt_id)
        VALUES ('revision', 'attempt');
        INSERT INTO task_chain_reply (id, task_chain_id, message, created_at)
        VALUES ('legacy-reply', 'workflow', 'Go ahead', 1);",
    )
    .execute(&pool)
    .await
    .expect("legacy continuation and reply");
    let database = Database::from_pool(pool, system_timestamp_source());
    for (session_id, position, kind, content) in [
        ("session", 0, "user_prompt", "Keep this conversation"),
        ("session", 1, "agent_graph", "workflow"),
        ("session", 2, "user_prompt", "workflow"),
        ("other", 0, "agent_graph", "workflow"),
        ("other", 1, "agent_graph", "retained-graph"),
    ] {
        insert_session_message_row(&database, session_id, position, kind, content).await;
    }

    database
}

#[tokio::test]
async fn removal_of_session_selection_preserves_conversation_and_task_snapshots() {
    // Arrange: reconstruct the optional columns from the previous schema.
    let database = Database::open_in_memory().await.expect("database");
    sqlx::raw_sql(
        "ALTER TABLE session ADD COLUMN agent_profile_id TEXT; ALTER TABLE session ADD COLUMN \
         applied_agent_profile_id TEXT; ALTER TABLE session ADD COLUMN \
         applied_agent_profile_prompt_hash TEXT;",
    )
    .execute(database.pool())
    .await
    .expect("previous schema");
    let project = database
        .projects()
        .upsert_project("project", None)
        .await
        .expect("project");
    let sessions = [
        ("session", Some("chat")),
        ("without-selection", Some("untracked-chat")),
        ("without-conversation", None),
    ];
    for (id, conversation) in sessions {
        insert_session_fixture(&database, id, "main", "Review", project).await;
        database
            .sessions()
            .update_session_provider_conversation_id(id, conversation.map(str::to_owned))
            .await
            .expect("provider conversation");
    }
    sqlx::query(
        "UPDATE session SET agent_profile_id = 'reviewer', applied_agent_profile_id = 'reviewer', \
         applied_agent_profile_prompt_hash = 'legacy-hash' WHERE id = 'session'",
    )
    .execute(database.pool())
    .await
    .expect("legacy selection");
    let request = SubmitAgentTaskRequest {
        assignment: TaskAgentAssignment {
            agent: AgentSelection::new(AgentKind::Codex, AgentModel::Gpt61Sol),
            role: TaskAgentRole::Planner,
            definition: ag_session::AgentDefinition::bundled("planner").expect("definition"),
        },
        attempt_id: "attempt".into(),
        input: TaskAgentInput {
            attachments: Vec::new(),
            accepted_plan: None,
            clarification: None,
            user_request: "Plan a change".into(),
        },
        objective: "A plan".into(),
        task_id: "task".into(),
        visibility: DurableMessageVisibility::Visible,
    };
    database
        .tasks()
        .claim_agent_attempt("session", &request, "reply")
        .await
        .expect("task");
    let before = database
        .tasks()
        .load_agent_context("task")
        .await
        .expect("context");

    // Act
    rerun_embedded_migration(database.pool(), 100).await;
    rerun_embedded_migration(database.pool(), 101).await;

    // Assert
    for (id, conversation) in sessions {
        let actual: (Option<String>, Option<String>) = sqlx::query_as(
            "SELECT provider_conversation_id, app_server_instruction_provider_conversation_id \
             FROM session WHERE id = ?",
        )
        .bind(id)
        .fetch_one(database.pool())
        .await
        .expect("migrated session");
        assert_eq!(
            actual,
            (
                conversation.map(str::to_owned),
                Some(LEGACY_SESSION_AGENT_CLEAR_MARKER.to_owned())
            ),
            "legacy instructions must be cleared for {id}"
        );
    }
    assert_eq!(
        database
            .tasks()
            .load_agent_context("task")
            .await
            .expect("context"),
        before
    );
    let obsolete_columns: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pragma_table_info('session') WHERE name IN ('agent_profile_id', \
         'applied_agent_profile_id', 'applied_agent_profile_prompt_hash')",
    )
    .fetch_one(database.pool())
    .await
    .expect("columns");
    assert_eq!(obsolete_columns, 0);
}

#[tokio::test]
async fn task_history_migration_preserves_existing_assignments() {
    // Arrange
    let database = Database::open_in_memory().await.expect("database");
    sqlx::raw_sql(
        "DROP TABLE task_agent_turn; ALTER TABLE task_agent_context DROP COLUMN \
         provider_conversation_id; ALTER TABLE task_agent_context DROP COLUMN \
         instruction_conversation_id;",
    )
    .execute(database.pool())
    .await
    .expect("previous schema");
    let project = database
        .projects()
        .upsert_project("project", None)
        .await
        .expect("project");
    insert_session_fixture(&database, "history-session", "main", "Review", project).await;
    let request = SubmitAgentTaskRequest {
        assignment: TaskAgentAssignment {
            agent: AgentSelection::new(AgentKind::Codex, AgentModel::Gpt61Sol),
            role: TaskAgentRole::Planner,
            definition: ag_session::AgentDefinition::bundled("planner").expect("bundled agent"),
        },
        attempt_id: "existing-attempt".to_string(),
        input: TaskAgentInput {
            attachments: Vec::new(),
            accepted_plan: None,
            clarification: None,
            user_request: "Plan a change".to_string(),
        },
        objective: "A plan".to_string(),
        task_id: "history-task".to_string(),
        visibility: DurableMessageVisibility::Visible,
    };
    database
        .tasks()
        .claim_agent_attempt("history-session", &request, "reply")
        .await
        .expect("existing assignment");
    let original = database
        .tasks()
        .load_agent_context("history-task")
        .await
        .expect("context")
        .expect("present");

    // Act
    rerun_embedded_migration(database.pool(), 94).await;
    let history = database
        .tasks()
        .load_agent_history("history-task")
        .await
        .expect("history")
        .expect("context");

    // Assert
    assert_eq!(history.context, original);
    assert_eq!(history.turns.len(), 0);
    assert_eq!(history.provider_conversation_id, None);
    assert_eq!(history.instruction_conversation_id, None);
}

#[tokio::test]
async fn task_context_migration_preserves_unassigned_task_history() {
    // Arrange
    let database = Database::open_in_memory().await.expect("database");
    sqlx::query("DROP TABLE task_agent_context")
        .execute(database.pool())
        .await
        .expect("previous schema");
    let project = database
        .projects()
        .upsert_project("project", None)
        .await
        .expect("project");
    insert_session_fixture(&database, "legacy-context", "main", "Review", project).await;
    let request = SubmitTaskRequest {
        attempt_id: "legacy-attempt".to_string(),
        message: "ordinary task input".to_string(),
        objective: "existing outcome".to_string(),
        task_id: "legacy-task".to_string(),
        visibility: DurableMessageVisibility::Visible,
    };
    // Insert the pre-context records directly: current admission also reads
    // the context table, which does not exist in the previous schema.
    sqlx::query("INSERT INTO task (id, session_id, objective, created_at) VALUES (?, ?, ?, 1)")
        .bind(&request.task_id)
        .bind("legacy-context")
        .bind(&request.objective)
        .execute(database.pool())
        .await
        .expect("legacy task");
    database
        .operations()
        .insert_session_operation(&request.operation_id(), "legacy-context", "reply")
        .await
        .expect("operation");
    sqlx::query(
        "INSERT INTO task_attempt (id, task_id, session_operation_id, message, is_visible) VALUES \
         (?, ?, ?, ?, 1)",
    )
    .bind(&request.attempt_id)
    .bind(&request.task_id)
    .bind(request.operation_id())
    .bind(&request.message)
    .execute(database.pool())
    .await
    .expect("legacy attempt");
    let before = database
        .tasks()
        .load_task(&request.task_id)
        .await
        .expect("history");

    // Act
    rerun_embedded_migration(database.pool(), 93).await;
    sqlx::query("ALTER TABLE task_agent_context ADD COLUMN definition TEXT")
        .execute(database.pool())
        .await
        .expect("current definition column");
    let after = database
        .tasks()
        .load_task(&request.task_id)
        .await
        .expect("history");
    let duplicate = database
        .tasks()
        .contains_attempt("legacy-context", &request)
        .await
        .expect("legacy delivery");

    // Assert
    assert_eq!(after, before);
    assert!(duplicate);
    assert_eq!(
        database
            .tasks()
            .load_agent_context(&request.task_id)
            .await
            .expect("no assignment"),
        None
    );
}

#[tokio::test]
async fn task_migration_preserves_existing_sessions_and_operation_retry_semantics() {
    // Arrange
    let database = Database::open_in_memory().await.expect("database");
    sqlx::raw_sql("DROP TRIGGER task_attempt_no_reopen; DROP TABLE task_attempt; DROP TABLE task;")
        .execute(database.pool())
        .await
        .expect("prior schema");
    let project = database
        .projects()
        .upsert_project("project", None)
        .await
        .expect("project");
    insert_session_fixture(&database, "legacy", "main", "Review", project).await;
    database
        .operations()
        .insert_session_operation("legacy-operation", "legacy", "reply")
        .await
        .expect("operation");
    database
        .operations()
        .mark_session_operation_failed("legacy-operation", "retryable")
        .await
        .expect("failure");
    let before = database
        .sessions()
        .load_session("legacy")
        .await
        .expect("session")
        .expect("present");

    // Act
    rerun_embedded_migration(database.pool(), 92).await;
    let after = database
        .sessions()
        .load_session("legacy")
        .await
        .expect("session")
        .expect("present");
    let claimed = database
        .operations()
        .claim_session_operation("legacy-operation", "legacy", "reply")
        .await
        .expect("legacy retry");

    // Assert
    assert_eq!(after.id, before.id);
    assert_eq!(after.status, before.status);
    assert_eq!(after.project_id, before.project_id);
    assert_eq!(after.model, before.model);
    assert!(claimed);
    assert_eq!(
        database
            .tasks()
            .load_task("legacy")
            .await
            .expect("no backfill"),
        None
    );
}

/// Verifies the current schema no longer persists agent session summaries.
#[tokio::test]
async fn test_session_schema_omits_summary_column() {
    // Arrange
    let database = Database::open_in_memory()
        .await
        .expect("database should open");

    // Act
    let column_names =
        sqlx::query_scalar::<_, String>("SELECT name FROM pragma_table_info('session')")
            .fetch_all(database.pool())
            .await
            .expect("session columns should load");

    // Assert
    assert!(!column_names.iter().any(|name| name == "summary"));
}

/// Verifies index tuning indexes unfinished operations and cascaded foreign
/// keys while dropping indexes that duplicate another index's prefix.
#[tokio::test]
async fn index_tuning_replaces_redundant_indexes_with_lookup_indexes() {
    // Arrange
    let database = Database::open_in_memory()
        .await
        .expect("database should open");

    // Act
    let indexes = sqlx::query_as::<_, (String, String)>(
        r"
SELECT tbl_name, name
FROM sqlite_master
WHERE type = 'index'
  AND sql IS NOT NULL
  AND tbl_name IN (
      'agent_run', 'execution_graph_continuation', 'execution_graph_input',
      'execution_graph_task_turn', 'session_activity', 'session_message',
      'session_operation', 'session_usage'
  )
ORDER BY tbl_name, name
",
    )
    .fetch_all(database.pool())
    .await
    .expect("indexes should load");
    let unfinished_plan = sqlx::query_as::<_, (i64, i64, i64, String)>(
        r"
EXPLAIN QUERY PLAN
SELECT id
FROM session_operation
WHERE status IN ('queued', 'running')
ORDER BY queued_at ASC, id ASC
",
    )
    .fetch_all(database.pool())
    .await
    .expect("unfinished operation plan should load")
    .into_iter()
    .map(|(_, _, _, detail)| detail)
    .collect::<Vec<_>>();

    // Assert
    assert_eq!(
        indexes,
        [
            ("agent_run", "agent_run_project_id_idx"),
            ("agent_run", "agent_run_session_id_idx"),
            ("agent_run", "idx_agent_run_unfinished"),
            (
                "execution_graph_continuation",
                "execution_graph_continuation_execution_graph_id_idx"
            ),
            (
                "execution_graph_input",
                "execution_graph_input_execution_graph_result_id_idx"
            ),
            (
                "execution_graph_task_turn",
                "execution_graph_task_turn_session_message_id_idx"
            ),
            ("session_activity", "session_activity_created_at_idx"),
            ("session_message", "session_message_session_id_position_idx"),
            (
                "session_operation",
                "session_operation_session_id_status_idx"
            ),
            ("session_operation", "session_operation_unfinished_idx"),
        ]
        .map(|(table, index)| (table.to_string(), index.to_string()))
    );
    assert_eq!(
        unfinished_plan,
        ["SCAN session_operation USING INDEX session_operation_unfinished_idx"]
    );
}

/// Verifies the diff-presence migration preserves ambiguous legacy rows.
#[tokio::test]
async fn test_add_session_diff_presence_backfills_legacy_rows() {
    // Arrange
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("failed to open pre-migration database");
    sqlx::query!(
        r"
CREATE TABLE IF NOT EXISTS session (
    id TEXT PRIMARY KEY NOT NULL,
    added_lines INTEGER NOT NULL DEFAULT 0,
    deleted_lines INTEGER NOT NULL DEFAULT 0
)
"
    )
    .execute(&pool)
    .await
    .expect("failed to create pre-migration session table");
    sqlx::query!(
        r"
INSERT INTO session (id, added_lines, deleted_lines)
VALUES ('legacy-clean', 0, 0),
       ('legacy-added', 3, 0),
       ('legacy-deleted', 0, 2)
"
    )
    .execute(&pool)
    .await
    .expect("failed to seed pre-migration sessions");

    // Act
    rerun_embedded_migration(&pool, 61).await;
    let rows = sqlx::query!(
        r#"
SELECT id, has_diff AS "has_diff: bool"
FROM session
ORDER BY id
"#
    )
    .fetch_all(&pool)
    .await
    .expect("failed to load migrated diff presence")
    .into_iter()
    .map(|row| (row.id, row.has_diff))
    .collect::<Vec<_>>();

    // Assert
    assert_eq!(
        rows,
        vec![
            ("legacy-added".to_string(), Some(true)),
            ("legacy-clean".to_string(), None),
            ("legacy-deleted".to_string(), Some(true)),
        ]
    );
}

/// Verifies legacy transcript checkpoints keep their old collapse semantics
/// before becoming workflow notices.
#[tokio::test]
async fn test_convert_legacy_transcript_messages_keeps_latest_checkpoint() {
    // Arrange
    let database = Database::open_in_memory()
        .await
        .expect("failed to open in-memory db");
    let project_id = database
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("failed to insert project");
    insert_session_fixture(&database, "session-a", "main", "Review", project_id).await;
    insert_session_fixture(&database, "session-b", "main", "Review", project_id).await;
    insert_session_message_row(&database, "session-a", 0, "user_prompt", "old prompt").await;
    insert_session_message_row(&database, "session-a", 1, "assistant_answer", "old answer").await;
    insert_session_message_row(
        &database,
        "session-a",
        2,
        "legacy_transcript",
        "old prompt\nold answer\n",
    )
    .await;
    insert_session_message_row(&database, "session-a", 3, "assistant_answer", "new answer").await;
    insert_session_message_row(&database, "session-b", 0, "transcript_chunk", "chunk text").await;

    // Act
    rerun_embedded_migration(database.pool(), 55).await;

    // Assert
    let checkpoint_messages = database
        .sessions()
        .load_session_messages("session-a")
        .await
        .expect("failed to load session-a messages");
    assert_eq!(checkpoint_messages.len(), 2);
    assert_eq!(checkpoint_messages[0].position, 2);
    assert_eq!(
        checkpoint_messages[0].kind,
        SessionMessageKind::WorkflowNotice.as_str()
    );
    assert_eq!(checkpoint_messages[0].content, "old prompt\nold answer\n");
    assert_eq!(checkpoint_messages[1].position, 3);
    assert_eq!(
        checkpoint_messages[1].kind,
        SessionMessageKind::AssistantAnswer.as_str()
    );
    assert_eq!(checkpoint_messages[1].content, "new answer");

    let chunk_messages = database
        .sessions()
        .load_session_messages("session-b")
        .await
        .expect("failed to load session-b messages");
    assert_eq!(chunk_messages.len(), 1);
    assert_eq!(
        chunk_messages[0].kind,
        SessionMessageKind::WorkflowNotice.as_str()
    );
    assert_eq!(chunk_messages[0].content, "chunk text");
}

#[tokio::test]
async fn test_migrate_hacker_theme_to_green_preserves_theme_selection() {
    // Arrange
    let database = Database::open_in_memory()
        .await
        .expect("failed to open in-memory db");
    database
        .settings()
        .upsert_setting(SettingName::Theme, "hacker")
        .await
        .expect("failed to persist legacy theme setting");

    // Act
    rerun_embedded_migration(database.pool(), 60).await;
    let theme = database
        .settings()
        .get_setting(SettingName::Theme)
        .await
        .expect("failed to load migrated theme setting");

    // Assert
    assert_eq!(theme, Some("green".to_string()));
}

#[tokio::test]
async fn test_split_default_reasoning_level_migrates_each_project_role() {
    // Arrange
    let database = Database::open_in_memory()
        .await
        .expect("failed to open in-memory db");
    let project_id = database
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("failed to insert project");
    sqlx::query(
        r"
INSERT INTO project_setting (project_id, name, value)
VALUES (?, 'ReasoningLevel', 'xhigh')
",
    )
    .bind(project_id)
    .execute(database.pool())
    .await
    .expect("failed to seed legacy project reasoning level");
    sqlx::query(
        r"
INSERT INTO setting (name, value)
VALUES ('ReasoningLevel', 'medium')
",
    )
    .execute(database.pool())
    .await
    .expect("failed to seed legacy global reasoning level");

    // Act
    rerun_embedded_migration(database.pool(), 70).await;
    let migrated_rows = load_project_setting_rows(&database, project_id).await;
    let legacy_global_reasoning_level = load_legacy_global_reasoning_level(&database).await;

    // Assert
    assert_eq!(
        migrated_rows,
        vec![
            (
                SettingName::DefaultFastReasoningLevel.as_str().to_string(),
                "xhigh".to_string()
            ),
            (
                SettingName::DefaultReviewReasoningLevel
                    .as_str()
                    .to_string(),
                "xhigh".to_string()
            ),
            (
                SettingName::DefaultSmartReasoningLevel.as_str().to_string(),
                "xhigh".to_string()
            ),
        ]
    );
    assert_eq!(legacy_global_reasoning_level, None);
}

#[tokio::test]
async fn test_split_default_reasoning_level_migrates_global_only_value() {
    // Arrange
    let database = Database::open_in_memory()
        .await
        .expect("failed to open in-memory db");
    let project_id = database
        .projects()
        .upsert_project("/tmp/global-only-project", Some("main".to_string()))
        .await
        .expect("failed to insert project");
    sqlx::query(
        r"
INSERT INTO setting (name, value)
VALUES ('ReasoningLevel', 'medium')
",
    )
    .execute(database.pool())
    .await
    .expect("failed to seed legacy global reasoning level");

    // Act
    rerun_embedded_migration(database.pool(), 70).await;
    let migrated_rows = load_project_setting_rows(&database, project_id).await;
    let legacy_global_reasoning_level = load_legacy_global_reasoning_level(&database).await;

    // Assert
    assert_eq!(
        migrated_rows,
        vec![
            (
                SettingName::DefaultFastReasoningLevel.as_str().to_string(),
                "medium".to_string()
            ),
            (
                SettingName::DefaultReviewReasoningLevel
                    .as_str()
                    .to_string(),
                "medium".to_string()
            ),
            (
                SettingName::DefaultSmartReasoningLevel.as_str().to_string(),
                "medium".to_string()
            ),
        ]
    );
    assert_eq!(legacy_global_reasoning_level, None);
}

#[tokio::test]
async fn test_remove_session_wall_clock_triggers_drops_legacy_timestamp_policy() {
    // Arrange
    let database = Database::open_in_memory()
        .await
        .expect("failed to open in-memory db");
    seed_legacy_wall_clock_schema(&database).await;

    // Act
    rerun_embedded_migration(database.pool(), 71).await;
    let trigger_count = sqlx::query_scalar::<_, i64>(
        r"
SELECT COUNT(*)
FROM sqlite_master
WHERE type = 'trigger'
  AND name IN ('update_session_insert_timestamps', 'update_session_updated_at')
",
    )
    .fetch_one(database.pool())
    .await
    .expect("failed to count legacy timestamp triggers");
    let usage_created_at = sqlx::query_scalar::<_, i64>(
        "SELECT created_at FROM session_usage WHERE session_id = 'session-a'",
    )
    .fetch_one(database.pool())
    .await
    .expect("failed to load migrated usage row");
    let usage_created_at_default = sqlx::query_scalar::<_, Option<String>>(
        r"
SELECT dflt_value
FROM pragma_table_info('session_usage')
WHERE name = 'created_at'
",
    )
    .fetch_one(database.pool())
    .await
    .expect("failed to load usage timestamp default");

    // Assert
    assert_eq!(trigger_count, 0);
    assert_eq!(usage_created_at, 123);
    assert_eq!(usage_created_at_default, None);
}

#[tokio::test]
async fn review_diff_baseline_migration_preserves_existing_review_hashes() {
    // Arrange
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("database should open");
    sqlx::raw_sql(
        "CREATE TABLE session (id TEXT, focused_review_diff_hash TEXT); INSERT INTO session \
         VALUES ('reviewed', '42'), ('empty', NULL);",
    )
    .execute(&pool)
    .await
    .expect("legacy rows should exist");

    // Act
    rerun_embedded_migration(&pool, 80).await;
    let rows = sqlx::query_as::<_, (String, Option<String>)>(
        "SELECT id, review_diff_hash FROM session ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .expect("migrated baselines should load");

    // Assert
    assert_eq!(
        rows,
        vec![
            ("empty".to_string(), None),
            ("reviewed".to_string(), Some("42".to_string()))
        ]
    );
}

/// Verifies Sonnet retirement updates saved selections without changing other
/// settings.
#[tokio::test]
async fn test_migrate_sonnet_5_to_55_updates_sessions_and_model_settings() {
    // Arrange
    let database = pre_usage_detail_database().await;
    let project_id = database
        .projects()
        .upsert_project("/tmp/sonnet-migration", None)
        .await
        .expect("project should exist");
    for (session_id, model) in [
        ("legacy", "claude-sonnet-5"),
        ("current", "claude-sonnet-5-5"),
        ("other", "claude-opus-5-5"),
    ] {
        database
            .sessions()
            .insert_session(session_id, model, "main", "Review", project_id)
            .await
            .expect("session should exist");
    }
    let setting_names = [
        SettingName::DefaultSmartModel,
        SettingName::DefaultFastModel,
        SettingName::DefaultReviewModel,
        SettingName::Theme,
    ];
    for name in setting_names {
        database
            .settings()
            .upsert_setting(name, "claude-sonnet-5")
            .await
            .expect("global setting should exist");
        database
            .settings()
            .upsert_project_setting(project_id, name, "claude-sonnet-5")
            .await
            .expect("project setting should exist");
    }

    // Act
    rerun_embedded_migration(database.pool(), 88).await;
    let sessions =
        sqlx::query_as::<_, (String, String)>("SELECT id, model FROM session ORDER BY id")
            .fetch_all(database.pool())
            .await
            .expect("sessions should load");
    let global_settings =
        sqlx::query_as::<_, (String, String)>("SELECT name, value FROM setting ORDER BY name")
            .fetch_all(database.pool())
            .await
            .expect("global settings should load");
    let project_settings = load_project_setting_rows(&database, project_id).await;

    // Assert
    assert_eq!(
        sessions,
        vec![
            ("current".to_string(), "claude-sonnet-5-5".to_string()),
            ("legacy".to_string(), "claude-sonnet-5-5".to_string()),
            ("other".to_string(), "claude-opus-5-5".to_string())
        ]
    );
    let expected_settings = vec![
        (
            "DefaultFastModel".to_string(),
            "claude-sonnet-5-5".to_string(),
        ),
        (
            "DefaultReviewModel".to_string(),
            "claude-sonnet-5-5".to_string(),
        ),
        (
            "DefaultSmartModel".to_string(),
            "claude-sonnet-5-5".to_string(),
        ),
        ("Theme".to_string(), "claude-sonnet-5".to_string()),
    ];
    assert_eq!(global_settings, expected_settings);
    assert_eq!(project_settings, expected_settings);
}

/// Verifies merged Sonnet usage keeps all counters and the earliest timestamp.
#[tokio::test]
async fn test_migrate_sonnet_5_to_55_consolidates_usage_without_losing_history() {
    // Arrange
    let database = pre_usage_detail_database().await;
    let project_id = database
        .projects()
        .upsert_project("/tmp/sonnet-usage", None)
        .await
        .expect("project should exist");
    for session_id in ["legacy", "mixed", "current"] {
        insert_session_fixture(&database, session_id, "main", "Review", project_id).await;
    }
    sqlx::raw_sql(
        "INSERT INTO session_usage (session_id, model, created_at, input_tokens, \
         invocation_count, output_tokens) VALUES
        ('legacy', 'claude-sonnet-5', 30, 10, 1, 20),
        ('mixed', 'claude-sonnet-5', 20, 100, 2, 200),
        ('mixed', 'claude-sonnet-5-5', 10, 300, 3, 400),
        ('mixed', 'claude-opus-5-5', 40, 50, 4, 60),
        ('current', 'claude-sonnet-5-5', 50, 70, 5, 80),
        (NULL, 'claude-sonnet-5', 60, 90, 6, 100),
        (NULL, 'claude-sonnet-5-5', 70, 110, 7, 120);",
    )
    .execute(database.pool())
    .await
    .expect("usage rows should exist");

    // Act
    rerun_embedded_migration(database.pool(), 88).await;
    let usage = sqlx::query_as::<_, (Option<String>, String, i64, i64, i64, i64)>(
        "SELECT session_id, model, created_at, input_tokens, invocation_count, output_tokens FROM \
         session_usage ORDER BY session_id, model, created_at",
    )
    .fetch_all(database.pool())
    .await
    .expect("usage should load");

    // Assert
    assert_eq!(
        usage,
        vec![
            (None, "claude-sonnet-5-5".to_string(), 60, 90, 6, 100),
            (None, "claude-sonnet-5-5".to_string(), 70, 110, 7, 120),
            (
                Some("current".to_string()),
                "claude-sonnet-5-5".to_string(),
                50,
                70,
                5,
                80
            ),
            (
                Some("legacy".to_string()),
                "claude-sonnet-5-5".to_string(),
                30,
                10,
                1,
                20
            ),
            (
                Some("mixed".to_string()),
                "claude-opus-5-5".to_string(),
                40,
                50,
                4,
                60
            ),
            (
                Some("mixed".to_string()),
                "claude-sonnet-5-5".to_string(),
                10,
                400,
                5,
                600
            ),
        ]
    );
}

/// Verifies saved Gemini CLI sessions and task contexts move to Antigravity
/// with fresh provider conversations while other agents stay untouched.
#[tokio::test]
async fn test_retire_gemini_agent_restarts_saved_conversations_on_antigravity() {
    // Arrange
    let database = Database::open_in_memory()
        .await
        .expect("database should open");
    let project_id = database
        .projects()
        .upsert_project("/tmp/gemini-retirement", None)
        .await
        .expect("project should exist");
    seed_gemini_retirement_conversations(&database, project_id).await;

    // Act
    rerun_embedded_migration(database.pool(), 109).await;
    let sessions = sqlx::query_as::<_, (String, String, Option<String>, Option<String>)>(
        "SELECT id, agent, provider_conversation_id, \
         app_server_instruction_provider_conversation_id FROM session ORDER BY id",
    )
    .fetch_all(database.pool())
    .await
    .expect("sessions should load");
    let task_contexts = sqlx::query_as::<_, (String, String, Option<String>, Option<String>)>(
        "SELECT task_id, agent, provider_conversation_id, instruction_conversation_id FROM \
         task_agent_context ORDER BY task_id",
    )
    .fetch_all(database.pool())
    .await
    .expect("task agent contexts should load");

    // Assert
    assert_eq!(
        sessions,
        vec![
            (
                "codex".to_string(),
                "codex".to_string(),
                Some("codex-thread".to_string()),
                Some("codex-thread".to_string())
            ),
            (
                "gemini-cleared".to_string(),
                "antigravity".to_string(),
                None,
                Some(LEGACY_SESSION_AGENT_CLEAR_MARKER.to_string())
            ),
            (
                "gemini-resumable".to_string(),
                "antigravity".to_string(),
                None,
                None
            ),
        ]
    );
    assert_eq!(
        task_contexts,
        vec![
            (
                "codex-task".to_string(),
                "codex".to_string(),
                Some("codex-task-thread".to_string()),
                Some("codex-task-instructions".to_string())
            ),
            (
                "gemini-task".to_string(),
                "antigravity".to_string(),
                None,
                None
            ),
        ]
    );
}

/// Verifies saved Gemini CLI role defaults move to Antigravity while other
/// agents and unrelated settings stay untouched.
#[tokio::test]
async fn test_retire_gemini_agent_moves_default_agent_settings_to_antigravity() {
    // Arrange
    let database = Database::open_in_memory()
        .await
        .expect("database should open");
    let project_id = database
        .projects()
        .upsert_project("/tmp/gemini-retirement", None)
        .await
        .expect("project should exist");
    for (name, value) in [
        (SettingName::DefaultSmartAgent, "gemini"),
        (SettingName::DefaultFastAgent, "codex"),
        (SettingName::Theme, "gemini"),
    ] {
        database
            .settings()
            .upsert_project_setting(project_id, name, value)
            .await
            .expect("project setting should exist");
    }
    for (name, value) in [
        (SettingName::DefaultReviewAgent, "gemini"),
        (SettingName::Theme, "gemini"),
    ] {
        database
            .settings()
            .upsert_setting(name, value)
            .await
            .expect("global setting should exist");
    }

    // Act
    rerun_embedded_migration(database.pool(), 109).await;
    let global_settings =
        sqlx::query_as::<_, (String, String)>("SELECT name, value FROM setting ORDER BY name")
            .fetch_all(database.pool())
            .await
            .expect("global settings should load");
    let project_settings = load_project_setting_rows(&database, project_id).await;

    // Assert
    assert_eq!(
        global_settings,
        vec![
            ("DefaultReviewAgent".to_string(), "antigravity".to_string()),
            ("Theme".to_string(), "gemini".to_string()),
        ]
    );
    assert_eq!(
        project_settings,
        vec![
            ("DefaultFastAgent".to_string(), "codex".to_string()),
            ("DefaultSmartAgent".to_string(), "antigravity".to_string()),
            ("Theme".to_string(), "gemini".to_string()),
        ]
    );
}

/// Verifies blank archived diffs become `NULL`, so session loaders can report
/// archive availability without reading the text, while real diffs and their
/// surrounding whitespace stay untouched.
#[tokio::test]
async fn test_clear_blank_archived_diff_keeps_only_real_diffs() {
    // Arrange
    let database = Database::open_in_memory()
        .await
        .expect("database should open");
    let project_id = database
        .projects()
        .upsert_project("/tmp/blank-archive", None)
        .await
        .expect("project should exist");
    let archives = [
        ("missing", None),
        ("empty", Some("")),
        ("blank", Some(" \t\r\n ")),
        ("diff", Some("\ndiff --git a/file b/file\n+change\n")),
    ];
    for (session_id, archived_diff) in archives {
        insert_session_fixture(&database, session_id, "main", "Done", project_id).await;
        sqlx::query("UPDATE session SET archived_diff = ? WHERE id = ?")
            .bind(archived_diff)
            .bind(session_id)
            .execute(database.pool())
            .await
            .expect("legacy archived diff should be stored");
    }

    // Act
    rerun_embedded_migration(database.pool(), 117).await;
    let stored_archives = sqlx::query_as::<_, (String, Option<String>)>(
        "SELECT id, archived_diff FROM session ORDER BY id",
    )
    .fetch_all(database.pool())
    .await
    .expect("archived diffs should load");
    let sessions = database
        .sessions()
        .load_sessions_for_project(project_id)
        .await
        .expect("sessions should load");

    // Assert
    assert_eq!(
        stored_archives,
        vec![
            ("blank".to_string(), None),
            (
                "diff".to_string(),
                Some("\ndiff --git a/file b/file\n+change\n".to_string())
            ),
            ("empty".to_string(), None),
            ("missing".to_string(), None),
        ]
    );
    assert_eq!(sessions.len(), archives.len());
    for session in sessions {
        assert_eq!(
            session.has_archived_diff,
            session.id == "diff",
            "{}",
            session.id
        );
    }
}

/// Verifies the current schema no longer persists a session permission mode,
/// so every chat turn edits with the default Auto Edit policy.
#[tokio::test]
async fn test_session_schema_omits_permission_mode_column() {
    // Arrange
    let database = Database::open_in_memory()
        .await
        .expect("database should open");

    // Act
    let column_names =
        sqlx::query_scalar::<_, String>("SELECT name FROM pragma_table_info('session')")
            .fetch_all(database.pool())
            .await
            .expect("session columns should load");

    // Assert
    assert!(!column_names.iter().any(|name| name == "permission_mode"));
}

/// Verifies stack removal retargets unfinished former children to their root
/// ancestor's base branch, so they survive their parent branch's deletion, and
/// retargets merged former children's review requests so main sync finalizes
/// them.
#[tokio::test]
async fn stack_removal_retargets_unfinished_children_to_root_base_branch() {
    // Arrange
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("legacy pool");
    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&pool)
        .await
        .expect("foreign keys");
    let migrations = MIGRATOR
        .iter()
        .filter(|migration| migration.version < 119)
        .cloned()
        .collect::<Vec<_>>();
    Migrator::with_migrations(migrations)
        .run(&pool)
        .await
        .expect("legacy schema");
    sqlx::raw_sql(
        r"
INSERT INTO project (id, path) VALUES (1, 'project');
INSERT INTO session (id, model, base_branch, status, project_id, parent_session_id)
VALUES ('root', 'gpt-5.6-sol', 'main', 'Review', 1, NULL),
       ('child', 'gpt-5.6-sol', 'agentty/root', 'Review', 1, 'root'),
       ('grandchild', 'gpt-5.6-sol', 'agentty/child', 'InProgress', 1, 'child'),
       ('merged-child', 'gpt-5.6-sol', 'agentty/root', 'Done', 1, 'root'),
       ('merged-grandchild', 'gpt-5.6-sol', 'agentty/child', 'Merged', 1, 'child'),
       ('merged-standalone', 'gpt-5.6-sol', 'develop', 'Merged', 1, NULL),
       ('standalone', 'gpt-5.6-sol', 'develop', 'Review', 1, NULL);
INSERT INTO session_review_request (
    session_id, display_id, forge_kind, last_refreshed_at, source_branch,
    state, target_branch, title, web_url
)
VALUES ('merged-child', '#1', 'GitHub', 0, 'agentty/merged-child',
        'Merged', 'agentty/root', 'Done child', 'https://example.com/1'),
       ('merged-grandchild', '#2', 'GitHub', 0, 'agentty/merged-grandchild',
        'Merged', 'agentty/child', 'Merged grandchild', 'https://example.com/2'),
       ('merged-standalone', '#3', 'GitHub', 0, 'agentty/merged-standalone',
        'Merged', 'develop', 'Merged standalone', 'https://example.com/3');
",
    )
    .execute(&pool)
    .await
    .expect("legacy stack");

    // Act
    MIGRATOR.run(&pool).await.expect("stack removal");
    let base_branches =
        sqlx::query_as::<_, (String, String)>("SELECT id, base_branch FROM session ORDER BY id")
            .fetch_all(&pool)
            .await
            .expect("base branches should load");
    let review_targets = sqlx::query_as::<_, (String, String)>(
        "SELECT session_id, target_branch FROM session_review_request ORDER BY session_id",
    )
    .fetch_all(&pool)
    .await
    .expect("review request targets should load");
    let column_names =
        sqlx::query_scalar::<_, String>("SELECT name FROM pragma_table_info('session')")
            .fetch_all(&pool)
            .await
            .expect("session columns should load");

    // Assert
    assert_eq!(
        base_branches,
        vec![
            ("child".to_string(), "main".to_string()),
            ("grandchild".to_string(), "main".to_string()),
            ("merged-child".to_string(), "agentty/root".to_string()),
            ("merged-grandchild".to_string(), "agentty/child".to_string()),
            ("merged-standalone".to_string(), "develop".to_string()),
            ("root".to_string(), "main".to_string()),
            ("standalone".to_string(), "develop".to_string()),
        ]
    );
    assert_eq!(
        review_targets,
        vec![
            ("merged-child".to_string(), "agentty/root".to_string()),
            ("merged-grandchild".to_string(), "main".to_string()),
            ("merged-standalone".to_string(), "develop".to_string()),
        ]
    );
    assert!(
        !column_names
            .iter()
            .any(|name| name == "parent_session_id" || name == "stack_base_commit_hash")
    );
}

/// Seeds Codex and Gemini sessions and task contexts with saved provider
/// conversations for the Gemini retirement migration.
async fn seed_gemini_retirement_conversations(database: &Database, project_id: i64) {
    for (session_id, agent, instruction_conversation_id) in [
        ("codex", "codex", "codex-thread"),
        (
            "gemini-cleared",
            "gemini",
            LEGACY_SESSION_AGENT_CLEAR_MARKER,
        ),
        ("gemini-resumable", "gemini", "gemini-thread"),
    ] {
        insert_session_fixture(database, session_id, "main", "Review", project_id).await;
        sqlx::query(
            "UPDATE session SET agent = ?, provider_conversation_id = ?, \
             app_server_instruction_provider_conversation_id = ? WHERE id = ?",
        )
        .bind(agent)
        .bind(format!("{session_id}-thread"))
        .bind(instruction_conversation_id)
        .bind(session_id)
        .execute(database.pool())
        .await
        .expect("legacy session agent should be stored");
    }
    for (task_id, agent) in [("codex-task", "codex"), ("gemini-task", "gemini")] {
        sqlx::query(
            "INSERT INTO task (id, session_id, objective, created_at) VALUES (?, 'codex', 'Plan', \
             1)",
        )
        .bind(task_id)
        .execute(database.pool())
        .await
        .expect("task should exist");
        sqlx::query(
            "INSERT INTO task_agent_context (task_id, role, agent, model, input, \
             provider_conversation_id, instruction_conversation_id) VALUES (?, 'planner', ?, \
             'gemini-4-argon', 'Plan', ?, ?)",
        )
        .bind(task_id)
        .bind(agent)
        .bind(format!("{task_id}-thread"))
        .bind(format!("{task_id}-instructions"))
        .execute(database.pool())
        .await
        .expect("task agent context should exist");
    }
}

/// Inserts one raw session-message row for migration compatibility tests.
async fn insert_session_message_row(
    database: &Database,
    session_id: &str,
    position: i64,
    kind: &str,
    content: &str,
) {
    sqlx::query!(
        r"
INSERT INTO session_message (session_id, position, kind, content)
VALUES (?, ?, ?, ?)
",
        session_id,
        position,
        kind,
        content
    )
    .execute(database.pool())
    .await
    .expect("failed to insert raw session message row");
}

/// Opens a database at the last schema whose `session_usage` rows are unique
/// by session and model, so model-rename migrations can be reapplied.
async fn pre_usage_detail_database() -> Database {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("legacy pool");
    let migrations = MIGRATOR
        .iter()
        .filter(|migration| migration.version < 126)
        .cloned()
        .collect::<Vec<_>>();
    Migrator::with_migrations(migrations)
        .run(&pool)
        .await
        .expect("legacy schema");

    Database::from_pool(pool, system_timestamp_source())
}

/// Reapplies one embedded migration under an isolated test tracking table.
async fn rerun_embedded_migration(pool: &SqlitePool, version: i64) {
    let migration = sqlx::migrate!("./migrations")
        .iter()
        .find(|migration| migration.version == version)
        .cloned()
        .expect("embedded migration should exist");
    let mut migrator = Migrator::with_migrations(vec![migration]);
    migrator.dangerous_set_table_name(format!("_sqlx_test_migrations_{version}"));

    migrator
        .run(pool)
        .await
        .expect("embedded migration should run");
}

/// Loads all project settings in deterministic name order for migration
/// assertions.
async fn load_project_setting_rows(database: &Database, project_id: i64) -> Vec<(String, String)> {
    sqlx::query_as::<_, (String, String)>(
        r"
SELECT name, value
FROM project_setting
WHERE project_id = ?
ORDER BY name
",
    )
    .bind(project_id)
    .fetch_all(database.pool())
    .await
    .expect("failed to load project settings")
}

/// Loads the legacy global reasoning value for migration cleanup assertions.
async fn load_legacy_global_reasoning_level(database: &Database) -> Option<String> {
    sqlx::query_scalar::<_, String>(
        r"
SELECT value
FROM setting
WHERE name = 'ReasoningLevel'
",
    )
    .fetch_optional(database.pool())
    .await
    .expect("failed to load legacy global reasoning level")
}

async fn seed_legacy_wall_clock_schema(database: &Database) {
    let project_id = database
        .projects()
        .upsert_project("/tmp/clock-migration", Some("main".to_string()))
        .await
        .expect("failed to insert project");
    database
        .sessions()
        .insert_session("session-a", "gpt-5.6-sol", "main", "Review", project_id)
        .await
        .expect("failed to insert session");
    sqlx::query("DROP TABLE session_usage")
        .execute(database.pool())
        .await
        .expect("failed to drop current usage table");
    sqlx::query(
        r"
CREATE TABLE session_usage (
    session_id TEXT REFERENCES session(id) ON DELETE SET NULL,
    model TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    input_tokens INTEGER NOT NULL DEFAULT 0,
    invocation_count INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    UNIQUE(session_id, model)
)
",
    )
    .execute(database.pool())
    .await
    .expect("failed to recreate legacy usage table");
    sqlx::query(
        r"
CREATE INDEX session_usage_session_id_idx ON session_usage (session_id)
",
    )
    .execute(database.pool())
    .await
    .expect("failed to recreate legacy usage index");
    sqlx::query(
        r"
INSERT INTO session_usage (
    session_id, model, created_at, input_tokens, invocation_count, output_tokens
)
VALUES ('session-a', 'gpt-5.6-sol', 123, 3, 1, 5)
",
    )
    .execute(database.pool())
    .await
    .expect("failed to seed legacy usage row");
    sqlx::query(
        r"
CREATE TRIGGER update_session_insert_timestamps
AFTER INSERT ON session
BEGIN
    UPDATE session SET updated_at = unixepoch() WHERE rowid = NEW.rowid;
END
",
    )
    .execute(database.pool())
    .await
    .expect("failed to recreate legacy insert trigger");
    sqlx::query(
        r"
CREATE TRIGGER update_session_updated_at
AFTER UPDATE ON session
BEGIN
    SELECT unixepoch();
END
",
    )
    .execute(database.pool())
    .await
    .expect("failed to recreate legacy update trigger");
}

/// Retires campaigns without losing session history or granting researchers
/// write access, and prevents pending coordinator work from being replayed.
#[tokio::test]
async fn retirement_preserves_sessions_and_archives_campaign_results() {
    // Arrange
    let pool = legacy_campaign_database().await;

    // Act
    rerun_embedded_migration(&pool, 90).await;
    let sessions = sqlx::query_as::<_, (String, String, String, Option<String>)>(
        "SELECT id, status, permission_mode, questions FROM session ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .expect("retained sessions");
    let messages = sqlx::query_as::<_, (String, String)>(
        "SELECT kind, content FROM session_message WHERE session_id = 'controller' ORDER BY \
         position",
    )
    .fetch_all(&pool)
    .await
    .expect("retained history");
    let operations = sqlx::query_as::<_, (String, String)>(
        "SELECT id, status FROM session_operation ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .expect("operation states");
    let violations = sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(&pool)
        .await
        .expect("foreign keys");
    let columns = sqlx::query_scalar::<_, String>("SELECT name FROM pragma_table_info('session')")
        .fetch_all(&pool)
        .await
        .expect("session columns");
    let tables = sqlx::query_scalar::<_, String>(
        "SELECT name FROM sqlite_master WHERE name LIKE 'session_orchestration%'",
    )
    .fetch_all(&pool)
    .await
    .expect("retired tables");
    let settings = sqlx::query_scalar::<_, String>("SELECT name FROM setting")
        .fetch_all(&pool)
        .await
        .expect("settings");

    // Assert
    assert_eq!(sessions.len(), 4);
    assert_eq!(
        sessions[0],
        (
            "controller".into(),
            "Review".into(),
            "read_only".into(),
            None
        )
    );
    assert_eq!(
        sessions[1],
        (
            "ordinary".into(),
            "Question".into(),
            "auto_edit".into(),
            Some("[\"Question?\"]".into())
        )
    );
    assert_eq!(sessions[2].1, "Canceled");
    assert_eq!(sessions[2].2, "read_only");
    assert_eq!(sessions[3].1, "Review");
    assert_eq!(sessions[3].2, "auto_edit");
    assert_eq!(messages.len(), 2);
    assert_eq!(
        messages[0],
        ("user_prompt".into(), "Original objective".into())
    );
    assert_eq!(messages[1].0, "workflow_notice");
    assert!(messages[1].1.contains("Retained findings"));
    assert!(messages[1].1.contains("Inspect code"));
    assert_eq!(
        operations,
        [
            ("old-run".into(), "failed".into()),
            ("user-run".into(), "queued".into())
        ]
    );
    assert!(violations.is_empty());
    assert_eq!(tables, [] as [String; 0]);
    assert!(
        !columns
            .iter()
            .any(|column| matches!(column.as_str(), "role" | "orchestration_task_id"))
    );
    assert_eq!(settings, ["Theme"]);
}

/// Builds a pre-retirement database containing a linked campaign and user work.
async fn legacy_campaign_database() -> SqlitePool {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("legacy database");
    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&pool)
        .await
        .expect("foreign keys");
    let migrations = sqlx::migrate!("./migrations");
    for migration in migrations.iter().filter(|migration| migration.version < 90) {
        sqlx::raw_sql(migration.sql.clone())
            .execute(&pool)
            .await
            .expect("legacy migration");
    }
    sqlx::raw_sql(
        "INSERT INTO project (id, path) VALUES (1, 'project');
         INSERT INTO session (id, model, base_branch, status, project_id, role, is_draft, \
         permission_mode)
         VALUES ('controller', 'gpt-5.6-sol', 'main', 'Question', 1, 'Orchestrator', 0, \
         'auto_edit'),
                ('worker', 'gpt-5.6-sol', 'main', 'InProgress', 1, 'OrchestrationWorker', 0, \
         'auto_edit'),
                ('researcher', 'gpt-5.6-sol', 'main', 'Canceled', 1, 'OrchestrationResearcher', 0, \
         'auto_edit'),
                ('ordinary', 'gpt-5.6-sol', 'main', 'Question', 1, NULL, 0, 'auto_edit');
         UPDATE session SET questions = '[\"Question?\"]';
         INSERT INTO session_message (session_id, position, kind, content)
         VALUES ('controller', 0, 'user_prompt', 'Original objective');
         INSERT INTO session_orchestration (id, controller_session_id, status, max_parallelism, \
         goal_statement)
         VALUES (1, 'controller', 'Running', 3, 'Original objective');
         INSERT INTO session_orchestration_task
         (id, session_orchestration_id, task_key, child_session_id, title, prompt, status, \
         research_report)
         VALUES (1, 1, 'research', 'researcher', 'Research', 'Inspect code', 'Reported', 'Retained \
         findings');
         UPDATE session SET orchestration_task_id = 1 WHERE id = 'researcher';
         UPDATE session_orchestration SET relayed_question_task_id = 1;
         INSERT INTO session_operation (id, session_id, kind, status, queued_at)
         VALUES ('old-run', 'worker', 'reply', 'running', 1),
                ('user-run', 'ordinary', 'reply', 'queued', 1);
         INSERT INTO setting (name, value) VALUES ('OrchestrationParallelism', '3'), ('Theme', \
         'green');",
    )
    .execute(&pool)
    .await
    .expect("legacy campaign fixtures");

    pool
}

/// Saved campaign prompts become history while ordinary preparation stays
/// resumable.
#[tokio::test]
async fn retirement_stops_saved_campaign_prompts_without_discarding_them() {
    // Arrange
    let pool = legacy_campaign_database().await;
    sqlx::raw_sql(
        "INSERT INTO session_preparation (session_id, state, start_ref, prompt)
        VALUES ('controller', 'preparing', 'main', 'Legacy planning prompt'),
               ('worker', 'ready', 'main', 'Legacy implementation prompt'),
               ('ordinary', 'ready', 'main', 'User prompt');",
    )
    .execute(&pool)
    .await
    .expect("saved prompts");

    // Act
    rerun_embedded_migration(&pool, 90).await;
    let preparations = sqlx::query_as::<_, (String, String, Option<String>)>(
        "SELECT session_id, state, prompt FROM session_preparation ORDER BY session_id",
    )
    .fetch_all(&pool)
    .await
    .expect("preparations");
    let archived_prompts = sqlx::query_scalar::<_, String>(
        "SELECT content FROM session_message WHERE content LIKE '%Unstarted prompt preserved:%' \
         ORDER BY session_id",
    )
    .fetch_all(&pool)
    .await
    .expect("archived prompts");

    // Assert
    assert_eq!(
        preparations,
        [
            ("controller".into(), "failed".into(), None),
            (
                "ordinary".into(),
                "ready".into(),
                Some("User prompt".into())
            ),
            ("worker".into(), "ready".into(), None),
        ]
    );
    assert_eq!(archived_prompts.len(), 2);
    assert!(archived_prompts[0].ends_with("Legacy planning prompt"));
    assert!(archived_prompts[1].ends_with("Legacy implementation prompt"));
}

/// Undispatched follow-ups remain inert history even when remediation was
/// claimed.
#[tokio::test]
async fn retirement_archives_pending_continuation_and_remediation_prompts() {
    // Arrange
    let pool = legacy_campaign_database().await;
    sqlx::raw_sql(
        "INSERT INTO session_orchestration_task
         (session_orchestration_id, task_key, child_session_id, title, prompt, status, \
         continuation_prompt)
         VALUES (1, 'follow-up', 'worker', 'Follow up', 'Original implementation',
                 'ContinuationPending', 'Undispatched follow-up instruction'),
                (1, 'remediation', NULL, 'Remediation', 'Original review',
                 'ReviewApplying', 'Claimed remediation instruction');",
    )
    .execute(&pool)
    .await
    .expect("pending instructions");

    // Act
    rerun_embedded_migration(&pool, 90).await;
    let history = sqlx::query_scalar::<_, String>(
        "SELECT content FROM session_message WHERE session_id = 'controller' AND kind = \
         'workflow_notice'",
    )
    .fetch_one(&pool)
    .await
    .expect("campaign archive");
    let archive = history
        .split_once("Campaign history: ")
        .expect("archive prefix")
        .1;
    let tasks = sqlx::query_as::<_, (String, String, String, String)>(
        "SELECT json_extract(value, '$.key'), json_extract(value, '$.status'),
                json_extract(value, '$.prompt'), json_extract(value, '$.continuation_prompt')
         FROM json_each(?, '$[0].tasks')
         WHERE json_extract(value, '$.continuation_prompt') IS NOT NULL ORDER BY 1",
    )
    .bind(archive)
    .fetch_all(&pool)
    .await
    .expect("archived instructions");

    // Assert
    assert_eq!(
        tasks,
        [
            (
                "follow-up".into(),
                "ContinuationPending".into(),
                "Original implementation".into(),
                "Undispatched follow-up instruction".into()
            ),
            (
                "remediation".into(),
                "ReviewApplying".into(),
                "Original review".into(),
                "Claimed remediation instruction".into()
            ),
        ]
    );
    let child_messages = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM session_message WHERE session_id = 'worker'",
    )
    .fetch_one(&pool)
    .await
    .expect("child history");
    assert_eq!(child_messages, 0);
}

/// Retirement closes open timers, including stale intervals, without charging
/// negative time or altering ordinary sessions.
#[tokio::test]
async fn retirement_closes_active_work_timers() {
    // Arrange
    let pool = legacy_campaign_database().await;
    let before: i64 = sqlx::query_scalar("SELECT unixepoch()")
        .fetch_one(&pool)
        .await
        .expect("retirement clock");
    sqlx::query(
        "UPDATE session SET in_progress_total_seconds = 17, in_progress_started_at = ? WHERE id \
         IN ('worker', 'ordinary')",
    )
    .bind(before - 30)
    .execute(&pool)
    .await
    .expect("open timers");
    sqlx::query(
        "UPDATE session SET in_progress_total_seconds = 7, in_progress_started_at = ? WHERE id = \
         'researcher'",
    )
    .bind(before + 86400)
    .execute(&pool)
    .await
    .expect("future timer");

    // Act
    rerun_embedded_migration(&pool, 90).await;
    let after: i64 = sqlx::query_scalar("SELECT unixepoch()")
        .fetch_one(&pool)
        .await
        .expect("retirement clock");
    let sessions = sqlx::query_as::<_, (String, String, i64, Option<i64>)>(
        "SELECT id, status, in_progress_total_seconds, in_progress_started_at FROM session ORDER \
         BY id",
    )
    .fetch_all(&pool)
    .await
    .expect("retired timers");
    let operation = sqlx::query_as::<_, (String, i64)>(
        "SELECT status, finished_at FROM session_operation WHERE id = 'old-run'",
    )
    .fetch_one(&pool)
    .await
    .expect("retired operation");

    // Assert
    assert_eq!(sessions[0], ("controller".into(), "Review".into(), 0, None));
    assert_eq!(
        sessions[1],
        ("ordinary".into(), "Question".into(), 17, Some(before - 30))
    );
    assert_eq!(
        sessions[2],
        ("researcher".into(), "Canceled".into(), 7, None)
    );
    assert_eq!(sessions[3].1, "Review");
    assert!((47..=47 + after - before).contains(&sessions[3].2));
    assert_eq!(sessions[3].3, None);
    assert_eq!(operation.0, "failed");
    assert!((before..=after).contains(&operation.1));
}

/// Verifies the usage-detail migration keeps recorded usage as session turns
/// whose details read unknown, and lets a later invocation of another
/// purpose record a separate row.
#[tokio::test]
async fn usage_detail_migration_keeps_rows_as_turns_with_unknown_detail() {
    // Arrange
    let database = pre_usage_detail_database().await;
    let pool = database.pool();
    sqlx::raw_sql(
        r"
INSERT INTO project (id, path) VALUES (1, 'project');
INSERT INTO session (id, model, base_branch, status, project_id, input_tokens, output_tokens)
VALUES ('session-a', 'gpt-5.6-sol', 'main', 'Review', 1, 40, 9);
INSERT INTO session_usage (session_id, model, created_at, input_tokens, invocation_count, output_tokens)
VALUES ('session-a', 'gpt-5.6-sol', 12, 40, 3, 9);
",
    )
    .execute(pool)
    .await
    .expect("legacy usage");

    // Act
    MIGRATOR.run(pool).await.expect("usage detail migration");
    sqlx::query(
        "INSERT INTO session_usage (session_id, model, purpose, created_at) VALUES ('session-a', \
         'gpt-5.6-sol', 'title', 13)",
    )
    .execute(pool)
    .await
    .expect("purposes share a model");
    let rows = sqlx::query_as::<_, MigratedUsageRow>(
        r"
SELECT session_id, model, purpose, created_at, input_tokens, output_tokens, invocation_count,
       detailed_invocation_count, cache_read_tokens, cost_micro_usd
FROM session_usage
ORDER BY purpose DESC
",
    )
    .fetch_all(pool)
    .await
    .expect("migrated usage rows");
    let session = sqlx::query_as::<_, (Option<i64>, Option<i64>, Option<String>)>(
        "SELECT context_tokens, context_window_tokens, usage_checkpoint FROM session WHERE id = \
         'session-a'",
    )
    .fetch_one(pool)
    .await
    .expect("session context");

    // Assert
    assert_eq!(
        rows[0],
        (
            Some("session-a".to_string()),
            "gpt-5.6-sol".to_string(),
            "turn".to_string(),
            12,
            40,
            9,
            3,
            0,
            None,
            None
        )
    );
    assert_eq!(rows[1].2, "title");
    assert_eq!(session, (None, None, None));
}

/// Session, model, purpose, and accumulated columns of one migrated usage
/// row.
type MigratedUsageRow = (
    Option<String>,
    String,
    String,
    i64,
    i64,
    i64,
    i64,
    i64,
    Option<i64>,
    Option<i64>,
);

/// Migration 132 reaches databases that already applied the later 134 and
/// 135. Opening one applies it, keeps the task worktree records written
/// before it without an owner, and requires a commit of a ready worktree.
#[tokio::test]
async fn task_worktree_owner_migration_applies_after_later_numbers_and_keeps_records() {
    // Arrange
    let directory = tempfile::tempdir().expect("database directory");
    let path = directory.path().join("agentty.sqlite");
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(true),
        )
        .await
        .expect("legacy pool");
    // Those databases predate every migration after 135.
    let without_owner_migration = MIGRATOR
        .iter()
        .filter(|migration| migration.version != 132 && migration.version <= 135)
        .cloned()
        .collect::<Vec<_>>();
    Migrator::with_migrations(without_owner_migration)
        .run(&pool)
        .await
        .expect("later migrations first");
    sqlx::raw_sql(
        r"
INSERT INTO project (id, path) VALUES (1, 'project');
INSERT INTO session (id, model, base_branch, status, project_id)
VALUES ('session-a', 'gpt-5.6-sol', 'main', 'Review', 1);
INSERT INTO task_worktree (session_id, id, base_commit, state, created_at, updated_at)
VALUES ('session-a', 'writer', 'commit', 'ready', 5, 6);
",
    )
    .execute(&pool)
    .await
    .expect("legacy task worktree");
    pool.close().await;

    // Act
    let database = Database::open(&path).await.expect("migrated database");
    let versions = sqlx::query_scalar::<_, i64>(
        "SELECT version FROM _sqlx_migrations WHERE version >= 132 ORDER BY installed_on, version",
    )
    .fetch_all(database.pool())
    .await
    .expect("applied migrations");
    let rows = database
        .task_worktrees()
        .list_task_worktrees("session-a")
        .await
        .expect("kept records");
    let ready_without_commit = sqlx::query(
        "INSERT INTO task_worktree (session_id, id, state, created_at, updated_at) VALUES \
         ('session-a', 'other', 'ready', 7, 7)",
    )
    .execute(database.pool())
    .await;

    // Assert
    assert!(versions.contains(&132), "{versions:?}");
    assert!(
        versions.contains(&134) && versions.contains(&135),
        "{versions:?}"
    );
    assert_eq!(
        rows,
        [crate::TaskWorktreeRow {
            base_commit: Some("commit".into()),
            base_ref: None,
            created_at: 5,
            id: ag_session::TaskWorktreeId {
                session_id: "session-a".into(),
                worktree_id: "writer".into(),
            },
            owner: None,
            restack: None,
            size: None,
            state: crate::TaskWorktreeState::Ready,
            updated_at: 6,
        }]
    );
    assert!(ready_without_commit.is_err());
}

/// Migration 137 keeps a database's task worktree records, reads their
/// sizes as exact, and accepts only a boolean bound flag.
#[tokio::test]
async fn task_worktree_size_bound_migration_keeps_records_as_exact_sizes() {
    // Arrange
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("pool");
    let before_bound = MIGRATOR
        .iter()
        .filter(|migration| migration.version < 137)
        .cloned()
        .collect::<Vec<_>>();
    Migrator::with_migrations(before_bound)
        .run(&pool)
        .await
        .expect("earlier migrations");
    sqlx::raw_sql(
        r"
INSERT INTO project (id, path) VALUES (1, 'project');
INSERT INTO session (id, model, base_branch, status, project_id)
VALUES ('session-a', 'gpt-5.6-sol', 'main', 'Review', 1);
INSERT INTO task_worktree (session_id, id, graph_id, node_id, base_ref, base_commit,
                           size_bytes, state, created_at, updated_at)
VALUES ('session-a', 'writer', 'graph', 'api', 'main', 'commit', 12, 'ready', 5, 6);
",
    )
    .execute(&pool)
    .await
    .expect("measured task worktree");

    // Act
    MIGRATOR.run(&pool).await.expect("migrated");
    let kept = sqlx::query_as::<_, (i64, i64)>(
        "SELECT size_bytes, is_size_lower_bound FROM task_worktree WHERE id = 'writer'",
    )
    .fetch_one(&pool)
    .await
    .expect("kept record");
    let invalid = sqlx::query("UPDATE task_worktree SET is_size_lower_bound = 2")
        .execute(&pool)
        .await;

    // Assert
    assert_eq!(kept, (12, 0));
    assert!(invalid.is_err());
}

/// Migration 143 reaches databases that already applied the later 144 to
/// 147. Opening one applies it, keeps every task worktree record with no
/// restack in progress, and accepts only a whole restack on a record with a
/// base to move.
#[tokio::test]
async fn task_worktree_restack_migration_applies_after_later_numbers_and_keeps_records() {
    const WHOLE_RESTACK: &str = "UPDATE task_worktree SET restack_from_commit = 'head', \
                                 restack_from_base_ref = 'main', restack_from_base_commit = \
                                 'commit' WHERE id = ?";

    // Arrange
    let directory = tempfile::tempdir().expect("database directory");
    let path = directory.path().join("agentty.sqlite");
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(true),
        )
        .await
        .expect("legacy pool");
    // Those databases predate every migration after 147.
    let without_restack_migration = MIGRATOR
        .iter()
        .filter(|migration| migration.version != 143 && migration.version <= 147)
        .cloned()
        .collect::<Vec<_>>();
    Migrator::with_migrations(without_restack_migration)
        .run(&pool)
        .await
        .expect("later migrations first");
    sqlx::raw_sql(
        r"
INSERT INTO project (id, path) VALUES (1, 'project');
INSERT INTO session (id, model, base_branch, status, project_id)
VALUES ('session-a', 'gpt-5.6-sol', 'main', 'Review', 1);
INSERT INTO task_worktree (session_id, id, graph_id, node_id, base_ref, base_commit,
                           state, created_at, updated_at)
VALUES ('session-a', 'writer', 'graph', 'api', 'main', 'commit', 'ready', 5, 6);
INSERT INTO task_worktree (session_id, id, base_commit, state, created_at, updated_at)
VALUES ('session-a', 'ownerless', 'commit', 'ready', 7, 8);
",
    )
    .execute(&pool)
    .await
    .expect("task worktrees");
    pool.close().await;

    // Act
    let database = Database::open(&path).await.expect("migrated database");
    let versions = sqlx::query_scalar::<_, i64>(
        "SELECT version FROM _sqlx_migrations WHERE version >= 143 ORDER BY version",
    )
    .fetch_all(database.pool())
    .await
    .expect("applied migrations");
    let restacks = database
        .task_worktrees()
        .list_task_worktrees("session-a")
        .await
        .expect("kept records")
        .into_iter()
        .map(|row| (row.id.worktree_id, row.base_commit, row.restack))
        .collect::<Vec<_>>();
    let partial = sqlx::query("UPDATE task_worktree SET restack_from_commit = 'head'")
        .execute(database.pool())
        .await;
    let without_base_branch = sqlx::query(WHOLE_RESTACK)
        .bind("ownerless")
        .execute(database.pool())
        .await;
    let accepted = sqlx::query(WHOLE_RESTACK)
        .bind("writer")
        .execute(database.pool())
        .await;

    // Assert
    assert!(versions.contains(&143), "{versions:?}");
    assert!(versions.contains(&147), "{versions:?}");
    assert_eq!(
        restacks,
        [
            ("writer".to_string(), Some("commit".to_string()), None),
            ("ownerless".to_string(), Some("commit".to_string()), None),
        ]
    );
    assert!(partial.is_err(), "a restack is stored whole");
    assert!(
        without_base_branch.is_err(),
        "a restack needs a base branch to move"
    );
    assert!(accepted.is_ok());
}

#[tokio::test]
async fn switched_on_at_migration_starts_each_orchestrator_at_its_first_orchestration() {
    // Arrange
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("pool");
    let before_switch = MIGRATOR
        .iter()
        .filter(|migration| migration.version < 145)
        .cloned()
        .collect::<Vec<_>>();
    Migrator::with_migrations(before_switch)
        .run(&pool)
        .await
        .expect("earlier migrations");
    sqlx::raw_sql(
        r"
INSERT INTO project (id, path) VALUES (1, 'project');
INSERT INTO session (id, model, base_branch, status, project_id)
VALUES ('session-a', 'gpt-5.6-sol', 'main', 'Review', 1);
INSERT INTO session_orchestration (session_id, enabled_at) VALUES ('session-a', 42);
",
    )
    .execute(&pool)
    .await
    .expect("orchestrated session");

    // Act
    MIGRATOR.run(&pool).await.expect("migrated");
    let kept = sqlx::query_as::<_, (i64, i64)>(
        "SELECT enabled_at, switched_on_at FROM session_orchestration WHERE session_id = \
         'session-a'",
    )
    .fetch_one(&pool)
    .await
    .expect("kept row");

    // Assert
    assert_eq!(kept, (42, 42));
}
