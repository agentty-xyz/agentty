//! Unit and wiremock tests for [`crate::infra::sync_mcp_proxy`].

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ag_contracts::TaskMilestone;
use async_trait::async_trait;
use axum::http::StatusCode;
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[path = "sync_mcp_proxy_test/changed_decision_test.rs"]
mod changed_decision;
#[path = "sync_mcp_proxy_test/configured_proxy_test.rs"]
mod configured_proxy;
#[path = "sync_mcp_proxy_test/decision_test.rs"]
mod decision;

use super::{
    BearerSecret, HeldTask, HeldTaskSource, ProxyError, StoreHeldTaskSource, SyncMcpProxy,
    SyncMcpProxyConfig, SyncMcpTokenCache, UpstreamHttp, coordinate_tool_call, read_upstream_body,
};
use crate::infra::clock::Clock;
use crate::infra::db::{AppRepositories, Database, DbError, NewPlatformTask, PlatformTaskName};
use crate::infra::platform::{
    AccessToken, ClaimId, MockPlatformClient, PlatformError, SyncError, SyncMcpGrant, SyncMcpToken,
};

/// Test platform access token that must never reach upstream Sync MCP or
/// agents.
const ACCESS_TOKEN: &str = "agp_session-secret";
/// Claim proof held by the session in tests.
const CLAIM_ID: &str = "clm_session-held";
/// Base timestamp in Unix milliseconds (`2026-01-01T00:00:00Z` scale).
const BASE_NOW_MS: u64 = 1_800_000_000_000;

/// Controllable wall clock for token cache expiration tests.
struct FakeClock {
    millis: AtomicU64,
}

impl FakeClock {
    /// Creates a clock starting at `millis` Unix milliseconds.
    fn new(millis: u64) -> Self {
        Self {
            millis: AtomicU64::new(millis),
        }
    }

    /// Advances the wall clock to `millis` Unix milliseconds.
    fn set(&self, millis: u64) {
        self.millis.store(millis, Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now_instant(&self) -> Instant {
        Instant::now()
    }

    fn now_system_time(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_millis(self.millis.load(Ordering::SeqCst))
    }
}

/// Fixed held-task double.
struct StaticHeldTaskSource {
    held: Mutex<Option<HeldTask>>,
}

impl StaticHeldTaskSource {
    /// Creates a held-task source initially returning `held`.
    fn new(held: Option<HeldTask>) -> Arc<Self> {
        Arc::new(Self {
            held: Mutex::new(held),
        })
    }
}

#[async_trait]
impl HeldTaskSource for StaticHeldTaskSource {
    async fn held_task(&self) -> Result<Option<HeldTask>, ProxyError> {
        Ok(self.held.lock().await.clone())
    }
}

/// Held-task lookup double that simulates a store failure.
struct FailingHeldTaskSource;

#[async_trait]
impl HeldTaskSource for FailingHeldTaskSource {
    async fn held_task(&self) -> Result<Option<HeldTask>, ProxyError> {
        Err(ProxyError::HeldTaskLookup(DbError::InvalidData {
            entity: "session_platform_task",
            reason: "corrupt row".to_string(),
        }))
    }
}

/// Returns a sample [`HeldTask`] for project `agentty` task `#42`.
fn held_task() -> HeldTask {
    HeldTask {
        claim_id: ClaimId::new(CLAIM_ID.to_string()),
        is_closing_check: false,
        number: 42,
        project: "agentty".to_string(),
    }
}

/// Returns a [`SyncMcpGrant`] pointing at `mcp_url`.
fn grant_with(token: &str, mcp_url: &str, expires_at_ms: u64) -> SyncMcpGrant {
    SyncMcpGrant {
        expires_at_ms,
        mcp_url: mcp_url.to_string(),
        token: SyncMcpToken::new(token.to_string()),
    }
}

/// Launches a [`SyncMcpProxy`] wired to `platform`, `clock`, and `held_tasks`.
async fn start_proxy(
    platform: MockPlatformClient,
    clock: Arc<dyn Clock>,
    held_tasks: Arc<dyn HeldTaskSource>,
) -> SyncMcpProxy {
    SyncMcpProxy::start(SyncMcpProxyConfig {
        access_token: AccessToken::new(ACCESS_TOKEN.to_string()),
        clock,
        held_tasks,
        platform: Arc::new(platform),
        project: "agentty".to_string(),
    })
    .await
    .expect("proxy should start")
}

#[tokio::test]
async fn token_cache_reuses_valid_grant_refreshes_near_expiry_and_invalidates() {
    // Arrange
    let clock = Arc::new(FakeClock::new(BASE_NOW_MS));
    let mut platform = MockPlatformClient::new();
    platform
        .expect_mint_sync_mcp_token()
        .times(1)
        .returning(|_, project| {
            assert_eq!(project, "agentty");
            Ok(grant_with(
                "ags_first",
                "https://sync.example.com/mcp/agentty",
                BASE_NOW_MS + 600_000,
            ))
        });
    platform
        .expect_mint_sync_mcp_token()
        .times(1)
        .returning(|_, _| {
            Ok(grant_with(
                "ags_second",
                "https://sync.example.com/mcp/agentty",
                BASE_NOW_MS + 1_200_000,
            ))
        });
    platform
        .expect_mint_sync_mcp_token()
        .times(1)
        .returning(|_, _| {
            Ok(grant_with(
                "ags_third",
                "https://sync.example.com/mcp/agentty",
                BASE_NOW_MS + 1_800_000,
            ))
        });
    let cache = SyncMcpTokenCache::new(
        Arc::new(platform),
        AccessToken::new(ACCESS_TOKEN.to_string()),
        "agentty",
        Arc::clone(&clock) as Arc<dyn Clock>,
    );

    // Act & Assert — initial mint, cached reuse, proactive refresh inside 5m
    // lead, explicit invalidation, and stale-token mismatch preservation.
    assert_eq!(
        cache.grant().await.expect("first").token.expose(),
        "ags_first"
    );
    clock.set(BASE_NOW_MS + 299_999);
    assert_eq!(
        cache.grant().await.expect("cached").token.expose(),
        "ags_first"
    );
    clock.set(BASE_NOW_MS + 300_000);
    assert_eq!(
        cache.grant().await.expect("refreshed").token.expose(),
        "ags_second"
    );

    cache.invalidate().await;
    assert_eq!(
        cache.grant().await.expect("re-minted").token.expose(),
        "ags_third"
    );
    cache
        .invalidate_if_matching(&SyncMcpToken::new("ags_wrong".to_string()))
        .await;
    assert_eq!(
        cache.grant().await.expect("still cached").token.expose(),
        "ags_third"
    );
}

#[test]
fn coordinate_tool_call_enforces_claim_rules_and_leaves_unrelated_calls_alone() {
    // Arrange
    let held = held_task();

    // Act & Assert — unrelated methods, tasks, or project overrides pass
    // through untouched.
    for mut request in [
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} }),
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "claim_task", "arguments": { "number": 99 } } }),
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "claim_task", "arguments": { "number": 42, "project": "other" } } }),
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "add_note", "arguments": { "number": 42, "project": "other", "text": "x" } } }),
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "get_task", "arguments": { "number": 42 } } }),
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "add_note" } }),
    ] {
        assert!(coordinate_tool_call(&mut request, "agentty", Some(&held)).is_none());
    }
    let mut call = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "claim_task", "arguments": { "number": 42 } } });
    assert!(coordinate_tool_call(&mut call, "agentty", None).is_none());
    assert!(coordinate_tool_call(&mut call, "other", Some(&held)).is_none());

    // Self-claim, finish, release, and cancel on held task are refused.
    for tool_name in ["cancel_task", "claim_task", "finish_task", "release_task"] {
        let mut request = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": { "name": tool_name, "arguments": { "number": 42 } },
        });
        let refusal = coordinate_tool_call(&mut request, "agentty", Some(&held))
            .expect("conflicting lifecycle call should be refused");
        assert_eq!(refusal["id"], json!(7));
        assert_eq!(refusal["result"]["isError"], json!(true));
        let text = refusal["result"]["content"][0]["text"]
            .as_str()
            .expect("error text");
        assert!(text.contains(tool_name));
    }

    // `add_note` on held task injects `claim_id` when omitted/null-project and
    // keeps explicit values.
    let mut add_note = json!({
        "jsonrpc": "2.0",
        "id": 8,
        "method": "tools/call",
        "params": { "name": "add_note", "arguments": { "number": 42, "project": null, "text": "hello" } },
    });
    assert!(coordinate_tool_call(&mut add_note, "agentty", Some(&held)).is_none());
    assert_eq!(add_note["params"]["arguments"]["claim_id"], json!(CLAIM_ID));

    let mut explicit_note = json!({
        "jsonrpc": "2.0",
        "id": 9,
        "method": "tools/call",
        "params": { "name": "add_note", "arguments": { "number": 42, "claim_id": "clm_explicit", "project": "agentty", "text": "hi" } },
    });
    assert!(coordinate_tool_call(&mut explicit_note, "agentty", Some(&held)).is_none());
    assert_eq!(
        explicit_note["params"]["arguments"]["claim_id"],
        json!("clm_explicit")
    );
}

#[test]
fn the_agent_finishes_or_releases_a_closing_check_with_only_the_criteria_it_names() {
    // Arrange
    let held = HeldTask {
        is_closing_check: true,
        ..held_task()
    };
    let call = |tool_name: &str, arguments: Value| {
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": { "name": tool_name, "arguments": arguments },
        })
    };

    // Act & Assert: the call goes to Sync as the agent wrote it, with the
    // session's own claim in place of one the agent cannot know.
    for (tool_name, mut arguments) in [
        (
            "finish_task",
            json!({ "number": 42, "criteria_met": [1, 2], "summary": "Compared." }),
        ),
        ("finish_task", json!({ "number": 42, "summary": "A gap." })),
        (
            "release_task",
            json!({ "number": 42, "claim_id": "unknown", "note": "Waits for #43." }),
        ),
    ] {
        let mut request = call(tool_name, arguments.clone());
        assert!(coordinate_tool_call(&mut request, "agentty", Some(&held)).is_none());
        arguments["claim_id"] = json!(CLAIM_ID);
        assert_eq!(request, call(tool_name, arguments));
    }

    // Claiming it again or canceling it stays refused, and the refusal says
    // how the check ends instead.
    for tool_name in ["cancel_task", "claim_task"] {
        let mut request = call(tool_name, json!({ "number": 42 }));
        let refusal = coordinate_tool_call(&mut request, "agentty", Some(&held))
            .expect("the call should be refused");
        assert_eq!(refusal["result"]["isError"], json!(true));
        assert_eq!(
            refusal["result"]["content"][0]["text"],
            json!(format!(
                "Task #42 in project `agentty` is a closing check that this Agentty session \
                 already holds; `{tool_name}` cannot be called on it from inside the session. \
                 When every criterion holds, call `finish_task` with `criteria_met` naming each \
                 one you confirmed; otherwise record the gap and call `release_task`. Send any \
                 `claim_id` to these two: the session replaces it with its own."
            ))
        );
    }
}

#[tokio::test]
async fn the_stored_title_and_milestone_mark_a_held_closing_check() {
    // Arrange
    let database = Database::open_in_memory()
        .await
        .expect("in-memory db should open");
    let project_id = database
        .projects()
        .upsert_project("/repo", Some("main".to_string()))
        .await
        .expect("project");
    database
        .sessions()
        .insert_session("sess-1", "gpt-5", "main", "Review", project_id)
        .await
        .expect("session");
    let repositories = AppRepositories::from(database);
    let tasks = repositories.platform_tasks();
    tasks
        .begin_platform_task(NewPlatformTask {
            brief: "Check",
            platform_url: "https://platform.example",
            session_id: "sess-1",
            title: "Check",
        })
        .await
        .expect("begin");
    let milestone = TaskMilestone {
        goal: String::new(),
        number: 4,
        title: "Ship it".to_string(),
    };
    tasks
        .hold_platform_task(
            "sess-1",
            PlatformTaskName {
                milestone: Some(&milestone),
                number: 42,
                project: "agentty",
                task_context: None,
                title: "Check the criteria of M4 before it closes",
                url: None,
            },
            CLAIM_ID,
        )
        .await
        .expect("hold");
    let source = StoreHeldTaskSource::new(repositories, "sess-1", "https://platform.example");

    // Act
    let held = source.held_task().await.expect("lookup");

    // Assert
    assert_eq!(
        held,
        Some(HeldTask {
            is_closing_check: true,
            ..held_task()
        })
    );
}

#[test]
fn coordinate_tool_call_handles_json_rpc_batches_safely() {
    // Arrange
    let held = held_task();

    // Act & Assert — allowed batch injects `claim_id` on `add_note` and
    // forwards.
    let mut allowed_batch = json!([
        { "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} },
        { "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "add_note", "arguments": { "number": 42, "text": "note" } } },
    ]);
    assert!(coordinate_tool_call(&mut allowed_batch, "agentty", Some(&held)).is_none());
    assert_eq!(
        allowed_batch[1]["params"]["arguments"]["claim_id"],
        json!(CLAIM_ID)
    );

    // Mixed batch containing a held-task refusal aborts locally without
    // forwarding.
    let mut mixed_batch = json!([
        { "jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": {} },
        { "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": { "name": "cancel_task", "arguments": { "number": 42 } } },
    ]);
    let refusal = coordinate_tool_call(&mut mixed_batch, "agentty", Some(&held))
        .expect("batch containing held-task cancel should abort");
    assert_eq!(refusal[0]["id"], json!(3));
    assert_eq!(refusal[0]["error"]["code"], json!(-32000));
    assert_eq!(refusal[1]["id"], json!(4));
    assert_eq!(refusal[1]["result"]["isError"], json!(true));
}

/// Whether `request` gets the proxy's own answer to a body that is not JSON.
async fn is_rejected_as_invalid_json(request: RequestBuilder) -> bool {
    let Ok(response) = request.send().await else {
        return false;
    };
    if response.status() != StatusCode::BAD_REQUEST {
        return false;
    }

    response
        .json::<Value>()
        .await
        .is_ok_and(|body| body == json!({ "error": "invalid_json" }))
}

#[tokio::test]
async fn proxy_enforces_loopback_bearer_auth_and_rejects_bad_json() {
    // Arrange
    let proxy = start_proxy(
        MockPlatformClient::new(),
        Arc::new(FakeClock::new(BASE_NOW_MS)),
        StaticHeldTaskSource::new(None),
    )
    .await;
    let http = Client::new();

    // Act & Assert — missing/wrong bearer gets 401 WWW-Authenticate: Bearer.
    for bad_auth in [
        None,
        Some("Basic abc"),
        Some("Bearer wrong"),
        Some("Bearer"),
    ] {
        let mut request = http
            .post(proxy.url())
            .json(&json!({ "jsonrpc": "2.0", "id": 1 }));
        if let Some(value) = bad_auth {
            request = request.header("authorization", value);
        }
        let response = request.send().await.expect("auth check");
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response
                .headers()
                .get("www-authenticate")
                .and_then(|value| value.to_str().ok()),
            Some("Bearer")
        );
    }

    // Invalid JSON returns 400.
    let bad_json = http
        .post(proxy.url())
        .bearer_auth(proxy.bearer_token())
        .body("not-json");
    assert!(is_rejected_as_invalid_json(bad_json).await);

    // Dropping the proxy closes the loopback listener deterministically.
    // Another test's server may take the freed port, so only this proxy's own
    // answer counts as it still listening: a silent server ends the probe with
    // its timeout, and any other answer has another body.
    let probe = http
        .post(proxy.url())
        .bearer_auth(proxy.bearer_token())
        .body("not-json")
        .timeout(Duration::from_millis(500));
    drop(proxy);
    tokio::time::timeout(Duration::from_secs(2), async {
        while is_rejected_as_invalid_json(
            probe.try_clone().expect("the probe's body is not a stream"),
        )
        .await
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("proxy listener should close after drop");
}

#[tokio::test]
async fn proxy_coordinates_claims_forwards_protocol_version_and_retries_401() {
    // Arrange
    let upstream = MockServer::start().await;
    let mcp_url = format!("{}/mcp/agentty", upstream.uri());
    Mock::given(method("POST"))
        .and(path("/mcp/agentty"))
        .and(header("authorization", "Bearer ags_stale"))
        .and(header("mcp-protocol-version", "2025-11-25"))
        .respond_with(ResponseTemplate::new(401))
        .expect(1)
        .mount(&upstream)
        .await;
    let first_url = mcp_url.clone();
    let second_url = mcp_url.clone();

    let mut platform = MockPlatformClient::new();
    platform
        .expect_mint_sync_mcp_token()
        .times(1)
        .returning(move |_, _| Ok(grant_with("ags_stale", &first_url, BASE_NOW_MS + 600_000)));
    platform
        .expect_mint_sync_mcp_token()
        .times(1)
        .returning(move |_, _| {
            Ok(grant_with(
                "ags_fresh",
                &second_url,
                BASE_NOW_MS + 1_200_000,
            ))
        });

    let proxy = start_proxy(
        platform,
        Arc::new(FakeClock::new(BASE_NOW_MS)),
        StaticHeldTaskSource::new(Some(held_task())),
    )
    .await;
    let http = Client::new();

    // Act & Assert — held task refusal returns 200 JSON locally.
    let refused = http
        .post(proxy.url())
        .bearer_auth(proxy.bearer_token())
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "finish_task", "arguments": { "number": 42, "summary": "done" } },
        }))
        .send()
        .await
        .expect("refused finish");
    assert_eq!(refused.status(), StatusCode::OK);
    let refused_body: Value = refused.json().await.expect("refusal json");
    assert_eq!(refused_body["result"]["isError"], json!(true));

    // `add_note` triggers 401 retry, injects `claim_id`, forwards
    // `MCP-Protocol-Version`, and swaps to `ags_fresh`.
    let expected_forward = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "add_note",
            "arguments": { "claim_id": CLAIM_ID, "number": 42, "text": "progress" },
        },
    });
    Mock::given(method("POST"))
        .and(path("/mcp/agentty"))
        .and(header("authorization", "Bearer ags_fresh"))
        .and(header("mcp-protocol-version", "2025-11-25"))
        .and(body_json(&expected_forward))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/json")
                .set_body_json(json!({ "jsonrpc": "2.0", "id": 3, "result": { "ok": true } })),
        )
        .expect(1)
        .mount(&upstream)
        .await;

    let forwarded = http
        .post(proxy.url())
        .bearer_auth(proxy.bearer_token())
        .header("mcp-protocol-version", "2025-11-25")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "add_note", "arguments": { "number": 42, "text": "progress" } },
        }))
        .send()
        .await
        .expect("forwarded add_note");
    assert_eq!(forwarded.status(), StatusCode::OK);
    let forwarded_json: Value = forwarded.json().await.expect("forwarded json");
    assert_eq!(forwarded_json["result"]["ok"], json!(true));

    let received = upstream.received_requests().await.expect("requests");
    for recorded in received {
        let auth = recorded
            .headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        assert!(!auth.contains(ACCESS_TOKEN));
        assert!(!auth.contains(proxy.bearer_token()));
    }
}

#[tokio::test]
async fn proxy_passes_through_202_and_maps_repeated_upstream_401_to_502() {
    // Arrange
    let upstream = MockServer::start().await;
    let url = format!("{}/mcp/agentty", upstream.uri());
    let first_url = url.clone();
    let second_url = url.clone();
    let mut platform = MockPlatformClient::new();
    platform
        .expect_mint_sync_mcp_token()
        .times(1)
        .returning(move |_, _| Ok(grant_with("ags_notify", &first_url, BASE_NOW_MS + 600_000)));
    platform
        .expect_mint_sync_mcp_token()
        .times(1)
        .returning(move |_, _| Ok(grant_with("ags_bad", &second_url, BASE_NOW_MS + 600_000)));
    Mock::given(method("POST"))
        .and(path("/mcp/agentty"))
        .respond_with(ResponseTemplate::new(202))
        .expect(1)
        .mount(&upstream)
        .await;
    let proxy = start_proxy(
        platform,
        Arc::new(FakeClock::new(BASE_NOW_MS)),
        StaticHeldTaskSource::new(None),
    )
    .await;

    // Act — 202 without Content-Type passes through, while persistent upstream
    // 401 after refresh maps to 502 Bad Gateway rather than local 401.
    let accepted = Client::new()
        .post(proxy.url())
        .bearer_auth(proxy.bearer_token())
        .json(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        .send()
        .await
        .expect("accepted notification");

    upstream.reset().await;
    Mock::given(method("POST"))
        .and(path("/mcp/agentty"))
        .respond_with(ResponseTemplate::new(401))
        .expect(2)
        .mount(&upstream)
        .await;
    let persistent_401 = Client::new()
        .post(proxy.url())
        .bearer_auth(proxy.bearer_token())
        .json(&json!({ "jsonrpc": "2.0", "id": 9, "method": "tools/list" }))
        .send()
        .await
        .expect("502 on persistent 401");

    // Assert
    assert_eq!(accepted.status(), StatusCode::ACCEPTED);
    assert!(accepted.headers().get("content-type").is_none());
    assert_eq!(persistent_401.status(), StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn proxy_forward_json_handles_success_refusal_and_upstream_errors() {
    // Arrange
    let upstream = MockServer::start().await;
    let url = format!("{}/mcp/agentty", upstream.uri());
    let grant_url = url.clone();

    let mut platform = MockPlatformClient::new();
    platform
        .expect_mint_sync_mcp_token()
        .times(1)
        .returning(move |_, _| Ok(grant_with("ags_ok", &grant_url, BASE_NOW_MS + 600_000)));
    let proxy = start_proxy(
        platform,
        Arc::new(FakeClock::new(BASE_NOW_MS)),
        StaticHeldTaskSource::new(Some(held_task())),
    )
    .await;

    // Act & Assert
    let refusal = proxy
        .forward_json(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "claim_task", "arguments": { "number": 42 } },
        }))
        .await
        .expect("local refusal");
    assert_eq!(refusal["result"]["isError"], json!(true));

    Mock::given(method("POST"))
        .and(path("/mcp/agentty"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "ok": true })))
        .expect(2)
        .mount(&upstream)
        .await;
    assert_eq!(
        proxy
            .forward_json(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }))
            .await
            .expect("ok json"),
        json!({ "ok": true })
    );
    let proxy = Arc::new(proxy);
    let descriptor = proxy.session_mcp_server();
    assert_eq!(descriptor.name, "agentty-sync");
    assert_eq!(descriptor.url, proxy.url());
    assert_eq!(descriptor.bearer_token.expose(), proxy.bearer_token());
    let client = descriptor.client.as_ref().expect("in-process client");
    assert_eq!(
        client
            .send(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }))
            .await
            .expect("client send ok"),
        json!({ "ok": true })
    );

    upstream.reset().await;
    Mock::given(method("POST"))
        .and(path("/mcp/agentty"))
        .respond_with(ResponseTemplate::new(200).set_body_string("not-json"))
        .expect(2)
        .mount(&upstream)
        .await;
    let body_error = proxy
        .forward_json(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }))
        .await
        .expect_err("invalid json");
    assert!(matches!(body_error, ProxyError::UpstreamBody(_)));
    let client_error = client
        .send(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }))
        .await
        .expect_err("client send error");
    assert!(client_error.contains("invalid JSON"));

    upstream.reset().await;
    Mock::given(method("POST"))
        .and(path("/mcp/agentty"))
        .respond_with(ResponseTemplate::new(500))
        .expect(1)
        .mount(&upstream)
        .await;
    let status_error = proxy
        .forward_json(json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/list" }))
        .await
        .expect_err("upstream 500");
    assert!(matches!(
        status_error,
        ProxyError::UpstreamStatus { status: 500 }
    ));
}

#[tokio::test]
async fn proxy_forward_json_parses_sse_streams_and_fails_closed_on_held_lookup_errors() {
    // Arrange
    let upstream = MockServer::start().await;
    let url = format!("{}/mcp/agentty", upstream.uri());
    let mut platform = MockPlatformClient::new();
    platform
        .expect_mint_sync_mcp_token()
        .times(1)
        .returning(move |_, _| Ok(grant_with("ags_sse", &url, BASE_NOW_MS + 600_000)));
    let proxy = start_proxy(
        platform,
        Arc::new(FakeClock::new(BASE_NOW_MS)),
        StaticHeldTaskSource::new(None),
    )
    .await;

    // Act & Assert — priming empty event + multi-line JSON SSE frame succeeds.
    Mock::given(method("POST"))
        .and(path("/mcp/agentty"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            "id: 1\ndata:\n\nevent: message\ndata: {\"jsonrpc\":\"2.0\",\ndata: \"id\":1}\n\n",
            "text/event-stream; charset=utf-8",
        ))
        .expect(1)
        .mount(&upstream)
        .await;
    assert_eq!(
        proxy
            .forward_json(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
            .await
            .expect("sse response"),
        json!({ "jsonrpc": "2.0", "id": 1 })
    );

    // Invalid UTF-8, empty SSE stream, and malformed JSON data fail cleanly.
    for (body, is_body_err) in [
        (b"\xff\xfe".as_slice(), false),
        (b"event: ping\n\n".as_slice(), false),
        (b"data: not-json\n\n".as_slice(), true),
    ] {
        upstream.reset().await;
        Mock::given(method("POST"))
            .and(path("/mcp/agentty"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
            .expect(1)
            .mount(&upstream)
            .await;
        let error = proxy
            .forward_json(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }))
            .await
            .expect_err("invalid sse");
        if is_body_err {
            assert!(matches!(error, ProxyError::UpstreamBody(_)));
        } else {
            assert!(matches!(error, ProxyError::UpstreamSse));
        }
    }

    // Held-task lookup error fails closed (502 / HeldTaskLookup) without
    // calling upstream.
    let failing_proxy = start_proxy(
        MockPlatformClient::new(),
        Arc::new(FakeClock::new(BASE_NOW_MS)),
        Arc::new(FailingHeldTaskSource),
    )
    .await;
    let lookup_error = failing_proxy
        .forward_json(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call" }))
        .await
        .expect_err("lookup failure");
    assert!(matches!(lookup_error, ProxyError::HeldTaskLookup(_)));
}

#[tokio::test]
async fn proxy_reports_mint_unreachable_and_oversized_upstream_failures() {
    // Arrange — failing mint yields 502 Bad Gateway over HTTP.
    let mut failing_mint = MockPlatformClient::new();
    failing_mint
        .expect_mint_sync_mcp_token()
        .times(1)
        .returning(|_, _| Err(SyncError::Failed(PlatformError::Unreachable)));
    let failing_proxy = start_proxy(
        failing_mint,
        Arc::new(FakeClock::new(BASE_NOW_MS)),
        StaticHeldTaskSource::new(None),
    )
    .await;

    // Act & Assert
    let bad_gateway = Client::new()
        .post(failing_proxy.url())
        .bearer_auth(failing_proxy.bearer_token())
        .json(&json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/list" }))
        .send()
        .await
        .expect("502 response");
    assert_eq!(bad_gateway.status(), StatusCode::BAD_GATEWAY);

    // Bounded reader rejects responses larger than `max_bytes`.
    let upstream = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/big"))
        .respond_with(ResponseTemplate::new(200).set_body_string("0123456789"))
        .expect(1)
        .mount(&upstream)
        .await;
    let big_response = Client::new()
        .get(format!("{}/big", upstream.uri()))
        .send()
        .await
        .expect("big response");
    assert!(matches!(
        read_upstream_body(big_response, 4).await,
        Err(ProxyError::UpstreamTooLarge)
    ));

    // An unreachable upstream yields `ProxyError::Upstream`. Nothing can
    // listen on port 0, whereas another test's server can take a port freed
    // after binding.
    let mut dead_platform = MockPlatformClient::new();
    dead_platform
        .expect_mint_sync_mcp_token()
        .times(1)
        .returning(|_, _| {
            Ok(grant_with(
                "ags_dead",
                "http://127.0.0.1:0/mcp/agentty",
                BASE_NOW_MS + 600_000,
            ))
        });
    let dead_proxy = start_proxy(
        dead_platform,
        Arc::new(FakeClock::new(BASE_NOW_MS)),
        StaticHeldTaskSource::new(None),
    )
    .await;
    let upstream_error = dead_proxy
        .forward_json(json!({ "jsonrpc": "2.0", "id": 6, "method": "tools/list" }))
        .await
        .expect_err("unreachable upstream");
    assert!(matches!(upstream_error, ProxyError::Upstream(_)));
}

#[tokio::test]
async fn store_held_task_source_and_startup_failures_match_contracts() {
    // Arrange — SQLite store with claimed task + trailing slash + wrong
    // platform.
    let database = Database::open_in_memory()
        .await
        .expect("in-memory db should open");
    let project_id = database
        .projects()
        .upsert_project("/repo", Some("main".to_string()))
        .await
        .expect("project");
    database
        .sessions()
        .insert_session("sess-1", "gpt-5", "main", "Review", project_id)
        .await
        .expect("session");
    let repositories = AppRepositories::from(database);

    let matching_source =
        StoreHeldTaskSource::new(repositories.clone(), "sess-1", "https://platform.example/");
    let wrong_platform =
        StoreHeldTaskSource::new(repositories.clone(), "sess-1", "https://other.example");
    assert_eq!(matching_source.held_task().await.expect("lookup"), None);

    // Act & Assert
    repositories
        .platform_tasks()
        .begin_platform_task(NewPlatformTask {
            brief: "Fix thing",
            platform_url: "https://platform.example/",
            session_id: "sess-1",
            title: "Fix thing",
        })
        .await
        .expect("begin");
    assert_eq!(matching_source.held_task().await.expect("lookup"), None);

    repositories
        .platform_tasks()
        .hold_platform_task(
            "sess-1",
            PlatformTaskName {
                milestone: None,
                number: 42,
                project: "agentty",
                task_context: None,
                title: "Fix thing",
                url: None,
            },
            CLAIM_ID,
        )
        .await
        .expect("hold");
    assert_eq!(
        matching_source.held_task().await.expect("lookup"),
        Some(held_task())
    );
    assert_eq!(wrong_platform.held_task().await.expect("lookup"), None);

    // Resolved row without claim returns `Ok(None)`.
    repositories
        .platform_tasks()
        .take_platform_task_claim("sess-1", "https://platform.example/")
        .await
        .expect("take claim");
    assert_eq!(matching_source.held_task().await.expect("lookup"), None);

    // Secret entropy, redacted Debug, HTTP client builder, and bind errors.
    let http = UpstreamHttp::new().expect("http clients");
    let secret = BearerSecret::generate().expect("secret");
    assert_eq!(secret.expose().len(), 64);
    assert_eq!(format!("{secret:?}"), "BearerSecret(<redacted>)");
    assert!(matches!(
        BearerSecret::generate_with(|_| Err(getrandom::Error::UNSUPPORTED)),
        Err(ProxyError::Entropy)
    ));
    assert!(matches!(
        UpstreamHttp::with_builder(|| Client::builder().user_agent("\n")),
        Err(ProxyError::HttpClient)
    ));

    let occupied = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("occupied listener");
    let occupied_addr = occupied.local_addr().expect("local addr");
    let bind_result = SyncMcpProxy::start_with_parts(
        SyncMcpProxyConfig {
            access_token: AccessToken::new(ACCESS_TOKEN.to_string()),
            clock: Arc::new(FakeClock::new(BASE_NOW_MS)),
            held_tasks: StaticHeldTaskSource::new(None),
            platform: Arc::new(MockPlatformClient::new()),
            project: "agentty".to_string(),
        },
        secret,
        http,
        occupied_addr,
    )
    .await;
    assert!(matches!(bind_result, Err(ProxyError::Bind(_))));
}

async fn mount_readonly_upstream(upstream: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/"))
        .and(body_json(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/list",
            "params": {},
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "tools": [
                    { "missing_name": true },
                    { "name": "search_tasks" },
                    { "name": "add_note" },
                    { "name": "custom_ro", "annotations": { "readOnlyHint": true } },
                    { "name": "get_milestone", "annotations": { "readOnlyHint": false } }
                ]
            }
        })))
        .expect(1)
        .mount(upstream)
        .await;
    Mock::given(method("POST"))
        .and(path("/"))
        .and(body_json(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "custom_ro", "arguments": { "number": 42 } },
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "result": { "content": [{ "type": "text", "text": "task-42" }] }
        })))
        .expect(2)
        .mount(upstream)
        .await;
}

#[tokio::test]
async fn readonly_http_endpoint_filters_tools_list_and_blocks_mutations() {
    // Arrange
    let upstream = MockServer::start().await;
    mount_readonly_upstream(&upstream).await;
    let mut platform = MockPlatformClient::new();
    let mcp_url = upstream.uri();
    platform
        .expect_mint_sync_mcp_token()
        .times(1)
        .returning(move |_, _| Ok(grant_with("ags_readonly", &mcp_url, BASE_NOW_MS + 600_000)));
    let proxy = Arc::new(
        start_proxy(
            platform,
            Arc::new(FakeClock::new(BASE_NOW_MS)),
            StaticHeldTaskSource::new(None),
        )
        .await,
    );
    let read_only = proxy
        .session_mcp_server_for(ag_contracts::PermissionMode::ReadOnly)
        .expect("read only server");
    let client = Client::new();

    // Act
    let writable_rejected = client
        .post(proxy.url())
        .bearer_auth(read_only.bearer_token.expose())
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} }))
        .send()
        .await
        .expect("writable endpoint response")
        .status();
    let listed: Value = client
        .post(&read_only.url)
        .bearer_auth(read_only.bearer_token.expose())
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} }))
        .send()
        .await
        .expect("list status")
        .json()
        .await
        .expect("list body");
    let refused_hint_override: Value = client
        .post(&read_only.url)
        .bearer_auth(read_only.bearer_token.expose())
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": { "name": "get_milestone", "arguments": { "number": 42 } },
        }))
        .send()
        .await
        .expect("write refusal")
        .json()
        .await
        .expect("write refusal body");
    let forwarded_read: Value = client
        .post(&read_only.url)
        .bearer_auth(read_only.bearer_token.expose())
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "custom_ro", "arguments": { "number": 42 } },
        }))
        .send()
        .await
        .expect("read forward")
        .json()
        .await
        .expect("read forward body");
    let direct_read: Value = read_only
        .client
        .as_ref()
        .expect("readonly client")
        .send(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "custom_ro", "arguments": { "number": 42 } },
        }))
        .await
        .expect("direct read response");

    // Assert
    assert_eq!(writable_rejected, StatusCode::UNAUTHORIZED);
    let names: Vec<_> = listed["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert_eq!(names, vec!["search_tasks", "custom_ro"]);
    assert_eq!(
        refused_hint_override["result"]["isError"],
        Value::Bool(true)
    );
    assert_eq!(forwarded_read["result"]["content"][0]["text"], "task-42");
    assert_eq!(direct_read["result"]["content"][0]["text"], "task-42");
}

#[tokio::test]
async fn readonly_client_handles_permission_modes_and_refuses_batches() {
    // Arrange
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {}
        })))
        .expect(1)
        .mount(&upstream)
        .await;
    let mut platform = MockPlatformClient::new();
    let mcp_url = upstream.uri();
    platform
        .expect_mint_sync_mcp_token()
        .times(1)
        .returning(move |_, _| Ok(grant_with("ags_empty", &mcp_url, BASE_NOW_MS + 1_000)));
    platform
        .expect_mint_sync_mcp_token()
        .times(1)
        .returning(|_, _| Err(SyncError::SyncDisabled));
    let proxy = Arc::new(
        start_proxy(
            platform,
            Arc::new(FakeClock::new(BASE_NOW_MS)),
            StaticHeldTaskSource::new(None),
        )
        .await,
    );

    // Act
    let offline = proxy.session_mcp_server_for(ag_contracts::PermissionMode::ReadOnlyOffline);
    let auto_edit = proxy
        .session_mcp_server_for(ag_contracts::PermissionMode::AutoEdit)
        .expect("auto edit server");
    let read_only = proxy
        .session_mcp_server_for(ag_contracts::PermissionMode::ReadOnly)
        .expect("read only server");
    let client = read_only.client.as_ref().expect("readonly client");
    let empty_list = client
        .send(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} }))
        .await
        .expect("empty tools list");
    let mint_err = client
        .send(json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "get_task", "arguments": { "number": 42 } },
        }))
        .await
        .expect_err("second call without valid grant fails");
    let refused_batch = client
        .send(json!([
            {
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": "get_task", "arguments": { "number": 42 } },
            },
            {
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "arguments": {} },
            }
        ]))
        .await
        .expect("batch response");

    // Assert
    assert!(offline.is_none());
    assert!(auto_edit.url.ends_with("/mcp"));
    assert!(read_only.url.ends_with("/mcp/readonly"));
    assert_eq!(empty_list["result"], json!({}));
    assert_ne!(mint_err, "");
    assert_eq!(refused_batch[0]["error"]["code"], json!(-32000));
    assert_eq!(refused_batch[1]["result"]["isError"], Value::Bool(true));
    assert!(
        refused_batch[1]["result"]["content"][0]["text"]
            .as_str()
            .expect("error message")
            .contains("<unknown>")
    );
}
