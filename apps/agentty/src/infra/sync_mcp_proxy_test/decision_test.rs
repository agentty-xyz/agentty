//! Tests of how the Sync MCP proxy lets a session's agent record decisions on
//! the session's own task.

use std::sync::Arc;
use std::time::Duration;

use ag_contracts::PermissionMode;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::time::Instant;
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{
    BASE_NOW_MS, CLAIM_ID, FailingHeldTaskSource, FakeClock, StaticHeldTaskSource, grant_with,
    held_task, start_proxy,
};
use crate::infra::platform::MockPlatformClient;
use crate::infra::sync_mcp_proxy::{HeldTask, HeldTaskSource, SyncMcpProxy, coordinate_tool_call};

/// Returns a call of `record_decision` with `arguments`.
fn decision_call(arguments: &Value) -> Value {
    json!({
        "id": 7,
        "jsonrpc": "2.0",
        "method": "tools/call",
        "params": { "name": "record_decision", "arguments": arguments },
    })
}

/// Starts a proxy of a session that holds what `held_tasks` answers, in front
/// of `upstream`.
async fn proxy_to(upstream: &MockServer, held_tasks: Arc<dyn HeldTaskSource>) -> Arc<SyncMcpProxy> {
    proxy_to_url(upstream.uri(), held_tasks).await
}

/// Starts a proxy of a session that holds what `held_tasks` answers, in front
/// of the server at `mcp_url`.
async fn proxy_to_url(mcp_url: String, held_tasks: Arc<dyn HeldTaskSource>) -> Arc<SyncMcpProxy> {
    let mut platform = MockPlatformClient::new();
    platform
        .expect_mint_sync_mcp_token()
        .returning(move |_, _| Ok(grant_with("ags_one", &mcp_url, BASE_NOW_MS + 600_000)));

    Arc::new(start_proxy(platform, Arc::new(FakeClock::new(BASE_NOW_MS)), held_tasks).await)
}

/// Mounts the answer `response` to every call of the JSON-RPC method `name`.
async fn answer(upstream: &MockServer, name: &str, response: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path("/"))
        .and(body_partial_json(json!({ "method": name })))
        .respond_with(response)
        .mount(upstream)
        .await;
}

/// Returns a `tools/list` answer that offers `tools`.
fn tool_list(tools: &[&str]) -> ResponseTemplate {
    let tools: Vec<_> = tools.iter().map(|name| json!({ "name": name })).collect();

    ResponseTemplate::new(200).set_body_json(json!({
        "id": 1,
        "jsonrpc": "2.0",
        "result": { "tools": tools },
    }))
}

#[test]
fn a_decision_on_the_held_task_always_carries_the_sessions_claim() {
    // Arrange
    let closing_check = HeldTask {
        is_closing_check: true,
        ..held_task()
    };

    // Act & Assert
    for held in [held_task(), closing_check] {
        for given in [
            json!({ "number": 42, "choice": "Keep it" }),
            json!({ "number": 42, "choice": "Keep it", "claim_id": "" }),
            json!({ "number": 42, "choice": "Keep it", "claim_id": "clm_guessed" }),
            json!({ "number": 42, "choice": "Keep it", "project": "agentty", "claim_id": 7 }),
        ] {
            let mut request = decision_call(&given);
            assert!(coordinate_tool_call(&mut request, "agentty", Some(&held)).is_none());
            let mut expected = given;
            expected["claim_id"] = json!(CLAIM_ID);
            assert_eq!(request, decision_call(&expected));
        }
    }
}

#[test]
fn a_decision_on_another_task_goes_out_unchanged() {
    // Arrange
    let held = held_task();

    // Act & Assert
    for given in [
        json!({ "number": 43 }),
        json!({ "number": 43, "claim_id": "clm_own" }),
        json!({ "number": 42, "project": "other", "claim_id": "clm_own" }),
    ] {
        let mut request = decision_call(&given);
        assert!(coordinate_tool_call(&mut request, "agentty", Some(&held)).is_none());
        assert_eq!(request, decision_call(&given));
    }
}

#[tokio::test]
async fn the_agent_records_a_decision_without_ever_seeing_the_claim() {
    // Arrange
    let upstream = MockServer::start().await;
    answer(
        &upstream,
        "tools/call",
        ResponseTemplate::new(200).set_body_json(json!({
            "id": 7,
            "jsonrpc": "2.0",
            "result": { "content": [{ "text": "Recorded the decision on #42.", "type": "text" }] },
        })),
    )
    .await;
    let proxy = proxy_to(&upstream, StaticHeldTaskSource::new(Some(held_task()))).await;

    // Act
    let answered = proxy
        .forward_json(decision_call(
            &json!({ "number": 42, "claim_id": "unknown" }),
        ))
        .await
        .expect("the decision should reach Sync");

    // Assert
    let requests = upstream.received_requests().await.expect("requests");
    let sent: Value = requests[0].body_json().expect("sent body");
    assert_eq!(sent["params"]["arguments"]["claim_id"], json!(CLAIM_ID));
    assert_eq!(
        answered["result"]["content"][0]["text"],
        "Recorded the decision on #42."
    );
    assert!(!answered.to_string().contains(CLAIM_ID));
}

#[tokio::test]
async fn a_read_only_turn_neither_sees_nor_calls_the_decision_tool() {
    // Arrange
    let upstream = MockServer::start().await;
    answer(
        &upstream,
        "tools/list",
        tool_list(&["get_task", "record_decision"]),
    )
    .await;
    let proxy = proxy_to(&upstream, StaticHeldTaskSource::new(Some(held_task()))).await;
    let server = proxy
        .session_mcp_server_for(PermissionMode::ReadOnly)
        .expect("read-only server");
    let client = server.client.as_ref().expect("in-process client");

    // Act
    let call = decision_call(&json!({ "number": 42 }));
    let refused_before_list = client.send(call.clone()).await.expect("refusal");
    let listed = client
        .send(json!({ "id": 1, "jsonrpc": "2.0", "method": "tools/list", "params": {} }))
        .await
        .expect("tool list");
    let refused_after_list = client.send(call).await.expect("refusal");

    // Assert
    assert!(!server.records_decisions);
    assert_eq!(listed["result"]["tools"], json!([{ "name": "get_task" }]));
    for refused in [refused_before_list, refused_after_list] {
        assert_eq!(refused["result"]["isError"], json!(true));
        assert!(!refused.to_string().contains(CLAIM_ID));
    }
    let requests = upstream.received_requests().await.expect("requests");
    assert_eq!(requests.len(), 1, "only the list reaches Sync");
}

#[tokio::test]
async fn decisions_need_a_server_that_lists_the_tool() {
    for (response, expected) in [
        (tool_list(&["add_note", "record_decision"]), true),
        (tool_list(&["add_note"]), false),
        (
            ResponseTemplate::new(200).set_body_json(json!({ "id": 1, "jsonrpc": "2.0" })),
            false,
        ),
        (ResponseTemplate::new(503), false),
    ] {
        // Arrange
        let upstream = MockServer::start().await;
        answer(&upstream, "tools/list", response).await;
        let proxy = proxy_to(&upstream, StaticHeldTaskSource::new(Some(held_task()))).await;

        // Act
        let records_decisions = proxy.records_decisions().await;

        // Assert
        assert_eq!(records_decisions, expected);
    }
}

#[tokio::test]
async fn a_server_that_never_answers_holds_a_turn_up_for_five_seconds_at_most() {
    // Arrange
    let silent = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let mcp_url = format!("http://{}", silent.local_addr().expect("address"));
    let held_tasks = StaticHeldTaskSource::new(Some(held_task()));
    let proxy = proxy_to_url(mcp_url, held_tasks).await;
    tokio::time::pause();
    let started = Instant::now();

    // Act
    let records_decisions = proxy.records_decisions().await;

    // Assert
    assert!(!records_decisions);
    let waited = started.elapsed();
    assert!(waited >= Duration::from_secs(5), "gave up after {waited:?}");
    assert!(waited < Duration::from_secs(6), "waited {waited:?}");
}

#[tokio::test]
async fn a_session_without_a_task_of_the_project_asks_for_no_tool_list() {
    // Arrange
    let elsewhere = HeldTask {
        project: "other".to_string(),
        ..held_task()
    };
    let sources: [Arc<dyn HeldTaskSource>; 3] = [
        StaticHeldTaskSource::new(None),
        StaticHeldTaskSource::new(Some(elsewhere)),
        Arc::new(FailingHeldTaskSource),
    ];

    for held_tasks in sources {
        let upstream = MockServer::start().await;
        let proxy = proxy_to(&upstream, held_tasks).await;

        // Act
        let records_decisions = proxy.records_decisions().await;

        // Assert
        assert!(!records_decisions);
        let requests = upstream.received_requests().await.expect("requests");
        assert!(requests.is_empty());
    }
}
