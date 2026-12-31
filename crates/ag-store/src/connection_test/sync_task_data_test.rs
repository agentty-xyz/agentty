//! Tests that sessions which took a Sync task under v0.25.0 still open.

use sqlx::SqlitePool;

use super::legacy_support::v0_25_0_file;
use crate::connection::Database;
use crate::session_preparation::SessionPreparationState;

/// Sessions of v0.25.0 in each state its Sync task left them in: a finished
/// first turn, an unstarted one whose prompt waited for a conflict, a
/// canceled one whose prompt waited, one whose workspace setup holds the
/// prompt, and one whose finished setup holds none while the prompt waited.
const SESSIONS: &str = r"
INSERT INTO project (id, path) VALUES (1, 'project');
INSERT INTO project_setting (project_id, name, value) VALUES (1, 'SyncProject', 'tools');
INSERT INTO session (id, model, base_branch, status, project_id) VALUES
    ('canceled-setup', 'gpt-6.1-sol', 'main', 'Draft', 1),
    ('conflict', 'gpt-6.1-sol', 'main', 'Draft', 1),
    ('held', 'gpt-6.1-sol', 'main', 'Review', 1),
    ('prepared', 'gpt-6.1-sol', 'main', 'Draft', 1),
    ('set-up', 'gpt-6.1-sol', 'main', 'Draft', 1);
INSERT INTO session_preparation (session_id, state, start_ref, prompt) VALUES
    ('canceled-setup', 'canceled', 'main', NULL),
    ('prepared', 'ready', 'main', 'prepared prompt'),
    ('set-up', 'ready', 'release', NULL);
INSERT INTO session_platform_task (session_id, state, platform_url, title, brief, task_project,
                                   task_number, task_title, claim_id, holder_session,
                                   pending_prompt) VALUES
    ('canceled-setup', 'interrupted', 'https://platform.example', 'Title', 'Brief', NULL, NULL,
     NULL, NULL, NULL, 'canceled prompt'),
    ('conflict', 'conflict', 'https://platform.example', 'Title', 'Brief', 'tools', 7, 'Task',
     NULL, 'laptop abc123', 'waiting prompt'),
    ('held', 'resolved', 'https://platform.example', 'Title', 'Brief', 'tools', 8, 'Task',
     'claim', NULL, 'started prompt'),
    ('prepared', 'checking', 'https://platform.example', 'Title', 'Brief', NULL, NULL, NULL,
     NULL, NULL, NULL),
    ('set-up', 'conflict', 'https://platform.example', 'Title', 'Brief', 'tools', 9, 'Task', NULL,
     'laptop abc123', 'set-up prompt');
";

/// Returns each session's kept prompt and claim in session order.
async fn kept_tasks(pool: &SqlitePool) -> Vec<(String, Option<String>, Option<String>)> {
    sqlx::query_as(
        "SELECT session_id, pending_prompt, claim_id FROM session_platform_task ORDER BY \
         session_id",
    )
    .fetch_all(pool)
    .await
    .expect("stored tasks")
}

#[tokio::test]
async fn sessions_with_a_sync_task_from_v0_25_0_open_and_keep_their_first_prompt() {
    // Arrange
    let file = v0_25_0_file(SESSIONS).await;

    // Act: a second recovery, as the next launch runs it, changes nothing.
    let database = Database::open(&file.path).await.expect("updated database");
    let sessions = database.sessions();
    for _ in 0..2 {
        sessions
            .recover_session_preparations()
            .await
            .expect("recovery");
    }

    // Assert
    let mut statuses = Vec::new();
    for id in ["canceled-setup", "conflict", "held", "prepared", "set-up"] {
        let session = sessions.load_session(id).await.expect("load").expect("row");
        statuses.push(session.status);
    }
    assert_eq!(statuses, ["Draft", "Draft", "Review", "Draft", "Draft"]);
    let mut setups = sessions
        .load_session_preparations(1)
        .await
        .expect("setups")
        .into_iter()
        .map(|setup| (setup.session_id, setup.state, setup.start_ref, setup.prompt))
        .collect::<Vec<_>>();
    setups.sort_by(|left, right| left.0.cmp(&right.0));
    let setup = |id: &str, state, start_ref: &str, prompt: Option<&str>| {
        (
            id.to_string(),
            state,
            start_ref.to_string(),
            prompt.map(str::to_string),
        )
    };
    assert_eq!(
        setups,
        [
            setup(
                "canceled-setup",
                SessionPreparationState::Canceled,
                "main",
                None
            ),
            setup(
                "conflict",
                SessionPreparationState::Failed,
                "main",
                Some("waiting prompt")
            ),
            setup(
                "prepared",
                SessionPreparationState::Failed,
                "main",
                Some("prepared prompt")
            ),
            setup(
                "set-up",
                SessionPreparationState::Failed,
                "release",
                Some("set-up prompt")
            ),
        ]
    );
    let conflict = sessions
        .load_session_preparation("conflict")
        .await
        .expect("load")
        .expect("setup");
    assert!(
        conflict
            .error
            .is_some_and(|error| error.contains("Your saved prompt is retained"))
    );
    let text = |value: &str| Some(value.to_string());
    assert_eq!(
        kept_tasks(database.pool()).await,
        [
            ("canceled-setup".to_string(), text("canceled prompt"), None),
            ("conflict".to_string(), None, None),
            ("held".to_string(), text("started prompt"), text("claim")),
            ("prepared".to_string(), None, None),
            ("set-up".to_string(), None, None),
        ]
    );
}
