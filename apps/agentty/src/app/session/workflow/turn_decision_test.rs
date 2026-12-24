//! Tests of when a turn's Sync server says that the agent can record a
//! decision on the session's task.

use std::sync::{Arc, Mutex};

use serde_json::json;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::turn_test_context;
use crate::app::platform_sync::{SyncAccess, SyncTicket};
use crate::app::session::workflow::worker::SessionSyncMcp;
use crate::domain::permission::PermissionMode;
use crate::domain::setting::SettingName;
use crate::infra::db::{AppRepositories, NewPlatformTask, PlatformTaskName};
use crate::infra::platform::{AccessToken, MockPlatformClient, SyncMcpGrant, SyncMcpToken};

const PLATFORM_URL: &str = "https://platform.example";

/// Returns repositories in which the session `worker` holds a task of the
/// Sync project its Agentty project names, with that project's identifier.
async fn session_with_task() -> (AppRepositories, i64) {
    let db = AppRepositories::in_memory().await.expect("db");
    let project_id = db
        .projects()
        .upsert_project("/tmp/project-sync-decision", Some("main".to_string()))
        .await
        .expect("project");
    db.sessions()
        .insert_session("worker", "kimi-k3", "main", "InProgress", project_id)
        .await
        .expect("session");
    db.settings()
        .upsert_project_setting(project_id, SettingName::SyncProject, "agentty")
        .await
        .expect("sync project");
    let tasks = db.platform_tasks();
    tasks
        .begin_platform_task(NewPlatformTask {
            brief: "Fix thing",
            platform_url: PLATFORM_URL,
            session_id: "worker",
            title: "Fix thing",
        })
        .await
        .expect("begin");
    let name = PlatformTaskName {
        milestone: None,
        number: 42,
        project: "agentty",
        task_context: None,
        title: "Fix thing",
        url: None,
    };
    tasks
        .hold_platform_task("worker", name, "clm_held")
        .await
        .expect("hold");

    (db, project_id)
}

#[tokio::test]
async fn only_a_turn_that_may_edit_learns_that_its_agent_records_decisions() {
    // Arrange
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 1,
            "jsonrpc": "2.0",
            "result": { "tools": [{ "name": "record_decision" }] },
        })))
        .expect(1)
        .mount(&upstream)
        .await;
    let mcp_url = upstream.uri();
    let mut platform = MockPlatformClient::new();
    platform
        .expect_mint_sync_mcp_token()
        .returning(move |_, _| {
            Ok(SyncMcpGrant {
                expires_at_ms: u64::MAX,
                mcp_url: mcp_url.clone(),
                token: SyncMcpToken::new("ags_one".to_string()),
            })
        });
    let (db, project_id) = session_with_task().await;
    let mut context = turn_test_context(db);
    context.sync_mcp = SessionSyncMcp::new(Arc::new(Mutex::new(Some(SyncAccess {
        client: Arc::new(platform),
        platform_url: PLATFORM_URL.to_string(),
        ticket: SyncTicket::default(),
        token: AccessToken::new("agp_one".to_string()),
    }))));

    // Act
    let read_only = context
        .session_sync_mcp(Some(project_id), PermissionMode::ReadOnly)
        .await
        .expect("read-only server");
    let editing = context
        .session_sync_mcp(Some(project_id), PermissionMode::AutoEdit)
        .await
        .expect("editing server");

    // Assert
    assert!(!read_only.records_decisions);
    assert!(editing.records_decisions);
}
