//! The MCP endpoint: authentication and project lookup before any MCP
//! handling, the stateless JSON transport, and interoperability with the
//! official SDK's client over real HTTP.

use std::sync::Arc;

use ag_sync_types::limit::MAX_BODY_BYTES;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use rmcp::model::{CallToolRequestParams, GetPromptRequestParams, ProtocolVersion};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::{ClientLifecycleMode, ClientServiceExt};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::body::{CreateProject, CreateToken};
use crate::http::test_support::{Answer, TestResult, send, test_router};
use crate::service::SyncService;
use crate::service::test_support::{
    Harness, OWNER, STRANGER, actor, failing_service, hubot, octocat,
};
use crate::store::contract::support_test::Joinable;

/// The `initialize` request of a client on the last protocol with one.
const INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#;

/// The public name agents reach the service by.
const PUBLIC_HOST: &str = "sync.example.invalid";

/// Returns a harness and a live token for `octocat`.
async fn with_token() -> TestResult<(Harness, String)> {
    let harness = Harness::new().await.map_err(|error| format!("{error:?}"))?;
    let created = harness
        .service
        .create_token(
            octocat().github_id,
            &CreateToken {
                github_login: "octocat".to_owned(),
                name: "laptop".to_owned(),
            },
        )
        .await
        .map_err(|error| format!("{error:?}"))?;

    Ok((harness, created.token))
}

/// Returns an MCP `POST` to `path` with `token` and `body`, on the public
/// host.
fn mcp_request(
    path: &str,
    token: Option<&str>,
    body: impl Into<Body>,
) -> TestResult<Request<Body>> {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::HOST, PUBLIC_HOST)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json, text/event-stream");
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }

    Ok(builder.body(body.into())?)
}

/// Asserts `answer` is the `401` that asks for an access token.
fn assert_challenge(answer: &Answer) -> TestResult {
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    assert_eq!(answer.header(header::WWW_AUTHENTICATE), "Bearer");
    assert_eq!(answer.json()?["error"], "unauthorized");

    Ok(())
}

#[tokio::test]
async fn requests_without_a_live_token_or_its_accounts_project_stop_before_mcp() -> TestResult {
    // Arrange
    let (harness, token) = with_token().await?;
    let router = test_router(Arc::clone(&harness.service));
    let well_formed_unknown = format!("ags_{}", "f".repeat(64));

    // Act
    let missing = send(&router, mcp_request("/mcp/acme", None, INITIALIZE)?).await?;
    let malformed = send(
        &router,
        mcp_request("/mcp/acme", Some("agp_x"), INITIALIZE)?,
    )
    .await?;
    let unknown = send(
        &router,
        mcp_request("/mcp/acme", Some(&well_formed_unknown), INITIALIZE)?,
    )
    .await?;
    let unknown_project = send(
        &router,
        mcp_request("/mcp/missing", Some(&token), INITIALIZE)?,
    )
    .await?;
    let invalid_project = send(
        &router,
        mcp_request("/mcp/Not-A-Key", Some(&token), INITIALIZE)?,
    )
    .await?;
    let strangers = harness
        .service
        .create_token(
            hubot().github_id,
            &CreateToken {
                github_login: "hubot".to_owned(),
                name: "hubot".to_owned(),
            },
        )
        .await
        .map_err(|error| format!("{error:?}"))?;
    let another_accounts = send(
        &router,
        mcp_request("/mcp/acme", Some(&strangers.token), INITIALIZE)?,
    )
    .await?;
    let id = harness
        .service
        .list_tokens(octocat().github_id)
        .await
        .map_err(|error| format!("{error:?}"))?
        .tokens[0]
        .id
        .clone();
    harness
        .service
        .revoke_token(octocat().github_id, &id)
        .await
        .map_err(|error| format!("{error:?}"))?;
    let revoked = send(&router, mcp_request("/mcp/acme", Some(&token), INITIALIZE)?).await?;

    // Assert
    for answer in [&missing, &malformed, &unknown, &revoked] {
        assert_challenge(answer)?;
    }
    for answer in [&unknown_project, &invalid_project, &another_accounts] {
        assert_eq!(answer.status, StatusCode::NOT_FOUND);
        assert_eq!(answer.json()?["message"], "There is no such project");
    }

    Ok(())
}

#[tokio::test]
async fn a_failing_store_answers_internal_before_mcp() -> TestResult {
    // Arrange
    let token = format!("ags_{}", "a".repeat(64));
    let unauthenticated = test_router(failing_service(None));
    let authenticated = test_router(failing_service(Some(octocat())));

    // Act
    let at_authentication = send(
        &unauthenticated,
        mcp_request("/mcp/acme", Some(&token), INITIALIZE)?,
    )
    .await?;
    let at_lookup = send(
        &authenticated,
        mcp_request("/mcp/acme", Some(&token), INITIALIZE)?,
    )
    .await?;

    // Assert
    for answer in [at_authentication, at_lookup] {
        assert_eq!(answer.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(answer.json()?["error"], "internal");
    }

    Ok(())
}

#[tokio::test]
async fn the_public_host_initializes_statelessly_with_plain_json() -> TestResult {
    // Arrange
    let (harness, token) = with_token().await?;
    let router = test_router(harness.service);

    // Act
    let answer = send(&router, mcp_request("/mcp/acme", Some(&token), INITIALIZE)?).await?;

    // Assert
    assert_eq!(answer.status, StatusCode::OK);
    assert!(
        answer
            .header(header::CONTENT_TYPE)
            .starts_with("application/json"),
        "{}",
        answer.header(header::CONTENT_TYPE)
    );
    assert!(answer.headers.get("mcp-session-id").is_none());
    let body: Value = answer.json()?;
    assert_eq!(body["id"], 1);
    assert_eq!(body["result"]["serverInfo"]["name"], "sync");
    assert!(body["result"]["capabilities"]["tools"].is_object());
    assert!(body["result"]["capabilities"]["prompts"].is_object());

    Ok(())
}

#[tokio::test]
async fn a_body_over_the_limit_is_refused_by_the_transport() -> TestResult {
    // Arrange
    let (harness, token) = with_token().await?;
    let router = test_router(harness.service);
    let padding = "x".repeat(MAX_BODY_BYTES);
    let body =
        json!({ "jsonrpc": "2.0", "id": 1, "method": "ping", "params": { "padding": padding } });

    // Act
    let answer = send(
        &router,
        mcp_request("/mcp/acme", Some(&token), serde_json::to_vec(&body)?)?,
    )
    .await?;

    // Assert
    assert_eq!(answer.status, StatusCode::PAYLOAD_TOO_LARGE);

    Ok(())
}

/// Serves `service` on a loopback port and returns the project's MCP URL.
async fn serve(service: Arc<SyncService>) -> TestResult<String> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let address = listener.local_addr()?;
    let router = test_router(service);
    tokio::spawn(async move { axum::serve(listener, router).await });

    Ok(format!("http://{address}/mcp/acme"))
}

/// Returns the text of a tool answer.
fn text_of(result: &rmcp::model::CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|content| content.as_text().map(|text| text.text.clone()))
        .collect()
}

#[tokio::test]
async fn the_official_client_initializes_lists_and_calls_tools() -> TestResult {
    // Arrange
    let (harness, token) = with_token().await?;
    let url = serve(harness.service).await?;
    let transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(url).auth_header(token),
    );

    // Act
    let client = ().serve_with_lifecycle(transport, ClientLifecycleMode::Initialize).await?;
    let instructions = client
        .peer_info()
        .and_then(|info| info.instructions.clone())
        .unwrap_or_default();
    let tools = client.list_all_tools().await?;
    let created = client
        .call_tool(
            CallToolRequestParams::new("create_task").with_arguments(
                json!({ "acceptance_criteria": ["It works"], "human_input": { "level": "none" }, "title": "Add search", "brief": "Goal", "claim": true, "milestone": 1 })
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
            ),
        )
        .await?;
    let refused = client
        .call_tool(
            CallToolRequestParams::new("claim_task").with_arguments(
                json!({ "number": 9 })
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
            ),
        )
        .await?;
    client.cancel().await?;

    // Assert
    assert!(
        instructions.starts_with("Milestone and task text"),
        "{instructions}"
    );
    assert!(instructions.contains("claim_task"), "{instructions}");
    assert!(instructions.contains("record_input"), "{instructions}");
    assert!(instructions.contains("plan_goal"), "{instructions}");
    assert!(instructions.contains("release_task"), "{instructions}");
    assert!(
        instructions.ends_with("\n\nDefault project: acme. You are a member of no other project."),
        "{instructions}"
    );
    assert_eq!(tools.len(), 35);
    for tool in tools.iter().filter(|tool| tool.name != "report_worker") {
        assert!(
            tool.input_schema
                .get("properties")
                .and_then(|properties| properties.get("project"))
                .is_some(),
            "{}",
            tool.name
        );
    }
    assert_eq!(created.is_error, Some(false));
    assert!(
        text_of(&created).contains("claim_id: clm_"),
        "{}",
        text_of(&created)
    );
    assert_eq!(refused.is_error, Some(true));
    assert!(
        text_of(&refused).starts_with("There is no task #9"),
        "{}",
        text_of(&refused)
    );

    Ok(())
}

#[tokio::test]
async fn the_official_client_lists_no_idea_tool_for_a_project_that_does_not_plan() -> TestResult {
    // Arrange
    let (harness, token) = with_token().await?;
    let planning = serve(Arc::clone(&harness.service)).await?;
    let without = serve(Arc::new(harness.unplanned_service())).await?;
    let mut listed = Vec::new();

    // Act
    for url in [planning, without] {
        let transport = StreamableHttpClientTransport::from_config(
            StreamableHttpClientTransportConfig::with_uri(url).auth_header(token.clone()),
        );
        let client = ().serve_with_lifecycle(transport, ClientLifecycleMode::Initialize).await?;
        let tools = client.list_all_tools().await?;
        let (failed, answer) =
            call(&client, "submit_idea", json!({ "text": "Add search" })).await?;
        client.cancel().await?;
        listed.push((
            tools
                .iter()
                .filter(|tool| matches!(&*tool.name, "submit_idea" | "get_idea"))
                .count(),
            tools.len(),
            failed,
            answer.starts_with("This project does not plan ideas"),
        ));
    }

    // Assert
    assert_eq!(listed, [(2, 35, false, false), (0, 33, true, true)]);

    Ok(())
}

#[tokio::test]
async fn the_official_client_lists_the_prompts_and_gets_the_planning_setup_import_and_worker_ones()
-> TestResult {
    // Arrange
    let (harness, token) = with_token().await?;
    let url = serve(harness.service).await?;
    let transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(url).auth_header(token),
    );
    let client = ().serve_with_lifecycle(transport, ClientLifecycleMode::Initialize).await?;
    let goal = json!({ "goal": "Plan the mobile sign-in" })
        .as_object()
        .cloned()
        .unwrap_or_default();

    // Act
    let prompts = client.list_all_prompts().await?;
    let planned = client
        .get_prompt(GetPromptRequestParams::new("plan_goal").with_arguments(goal))
        .await?;
    let unknown = client
        .get_prompt(GetPromptRequestParams::new("plan_everything"))
        .await;
    let without_goal = client
        .get_prompt(GetPromptRequestParams::new("plan_goal"))
        .await;
    let setup = client
        .get_prompt(GetPromptRequestParams::new("setup_repository"))
        .await?;
    let repository = json!({ "repository": "acme/app" })
        .as_object()
        .cloned()
        .unwrap_or_default();
    let imported = client
        .get_prompt(GetPromptRequestParams::new("import_issues").with_arguments(repository))
        .await?;
    let machine = json!({ "worker": "studio", "pool": "home", "max_slots": "2" })
        .as_object()
        .cloned()
        .unwrap_or_default();
    let worker = client
        .get_prompt(GetPromptRequestParams::new("run_worker").with_arguments(machine))
        .await?;
    client.cancel().await?;

    // Assert
    assert_eq!(prompts.len(), 5);
    assert_eq!(prompts[0].name, "plan_goal");
    assert_eq!(prompts[1].name, "setup_repository");
    assert_eq!(prompts[2].name, "import_issues");
    assert_eq!(prompts[3].name, "run_worker");
    assert_eq!(prompts[4].name, "work_tasks");
    let worker_text = worker.messages[0]
        .content
        .as_text()
        .map_or_default(|text| text.text.clone());
    assert!(
        worker_text.contains("the worker `studio` of the pool `home`")
            && worker_text.contains("max_slots 2,"),
        "{worker_text}"
    );
    assert_eq!(imported.messages.len(), 1);
    let imported_text = imported.messages[0]
        .content
        .as_text()
        .map_or_default(|text| text.text.clone());
    assert!(
        imported_text.contains("the repository acme/app"),
        "{imported_text}"
    );
    let setup_text = setup.messages[0]
        .content
        .as_text()
        .map_or_default(|text| text.text.clone());
    assert!(setup_text.contains("Sync project `acme`"), "{setup_text}");
    assert!(
        setup_text.contains("`https://<sync host>/mcp`"),
        "{setup_text}"
    );
    assert_eq!(planned.messages.len(), 1);
    let text = planned.messages[0]
        .content
        .as_text()
        .map_or_default(|text| text.text.clone());
    assert!(text.contains("Goal: Plan the mobile sign-in"), "{text}");
    assert!(text.contains("record_input"), "{text}");
    assert!(
        matches!(&unknown, Err(rmcp::service::ServiceError::McpError(error)) if error.message == "There is no prompt named plan_everything."),
        "{unknown:?}"
    );
    assert!(
        matches!(&without_goal, Err(rmcp::service::ServiceError::McpError(error)) if error.message.starts_with("The argument goal is required")),
        "{without_goal:?}"
    );

    Ok(())
}

/// Calls the tool `name` with `arguments` and returns whether it failed
/// and its text.
async fn call(
    client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
    name: &'static str,
    arguments: Value,
) -> TestResult<(bool, String)> {
    let answer = client
        .call_tool(
            CallToolRequestParams::new(name)
                .with_arguments(arguments.as_object().cloned().unwrap_or_default()),
        )
        .await?;

    Ok((answer.is_error == Some(true), text_of(&answer)))
}

#[tokio::test]
async fn a_plan_is_filed_in_order_then_changed_and_another_account_cannot_reach_it() -> TestResult {
    // Arrange
    let (harness, token) = with_token().await?;
    let strangers = harness
        .service
        .create_token(
            hubot().github_id,
            &CreateToken {
                github_login: "hubot".to_owned(),
                name: "hubot".to_owned(),
            },
        )
        .await
        .map_err(|error| format!("{error:?}"))?;
    let router = test_router(Arc::clone(&harness.service));
    let url = serve(harness.service).await?;
    let transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(url).auth_header(token.clone()),
    );
    let client = ().serve_with_lifecycle(transport, ClientLifecycleMode::Initialize).await?;
    let task = |title: &str, depends_on: Vec<u64>| json!({ "acceptance_criteria": ["It works"], "human_input": { "level": "none" }, "title": title, "brief": "Goal", "claim": false, "milestone": 1, "depends_on": depends_on });

    // Act
    let first = call(&client, "create_task", task("Write the rules", vec![])).await?;
    let second = call(&client, "create_task", task("Store the changes", vec![1])).await?;
    let third = call(&client, "create_task", task("Show the plan", vec![1, 2])).await?;
    let missing = call(&client, "create_task", task("Lost step", vec![9])).await?;
    let changed = call(
        &client,
        "edit_task_dependencies",
        json!({ "number": 3, "remove": [1], "add": [], "session": "planner" }),
    )
    .await?;
    let cycle = call(
        &client,
        "edit_task_dependencies",
        json!({ "number": 1, "add": [3] }),
    )
    .await?;
    let read = call(&client, "get_task", json!({ "number": 2 })).await?;
    client.cancel().await?;
    let body = json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": { "name": "edit_task_dependencies", "arguments": { "number": 3, "add": [1] } }
    });
    let stranger = send(
        &router,
        mcp_request("/mcp/acme", Some(&strangers.token), body.to_string())?,
    )
    .await?;
    // Assert
    assert!(
        !first.0 && !second.0 && !third.0,
        "{first:?} {second:?} {third:?}"
    );
    assert!(
        second.1.ends_with(
            "#2 can land only after #1 [unclaimed]; it waits on #1.\n#2 waiting on #1 makes the \
             longest chain 2 tasks (was 1). Keep it only if #2's idea needs or conflicts with \
             #1's; shared files are never a reason."
        ),
        "{}",
        second.1
    );
    assert!(
        third.1.ends_with(
            "#3 can land only after #1 [unclaimed] and #2 [unclaimed]; it waits on #1 and #2.\n#3 \
             waiting on #1 is implied by #3 waiting on #2: it adds no order.\n#3 waiting on #2 \
             makes the longest chain 3 tasks (was 2). Keep it only if #3's idea needs or \
             conflicts with #2's; shared files are never a reason."
        ),
        "{}",
        third.1
    );
    assert!(
        missing.0 && missing.1.contains("depends_on names #9"),
        "{missing:?}"
    );
    assert_eq!(
        changed,
        (
            false,
            "#3 can land only after #2 [unclaimed]; it waits on #2.".to_owned()
        )
    );
    assert!(
        cycle.0 && cycle.1.contains("#1 cannot depend on #3"),
        "{cycle:?}"
    );
    assert!(
        read.1.contains(
            "Depends on:\n#1 [unclaimed, M1] Write the rules\nNeeded by:\n#3 [unclaimed, M1, \
             waiting] Show the plan (waits on #2)\n"
        ),
        "{}",
        read.1
    );
    assert_eq!(stranger.status, StatusCode::NOT_FOUND);

    Ok(())
}

/// The first ten tasks of a real plan, as it was filed one by one: the
/// red `main` first, then pull requests whose titles share most words.
const REAL_PLAN: [&str; 10] = [
    "Fix main's red e2e: automatic review lost after an automatic orchestrator turn",
    "Plan PR 6: decide and check node worktree publish readiness",
    "Plan PR 7: push a settled node branch under its lease",
    "Plan PR 7c: run the host's network Git with the repository's configuration ignored",
    "Plan PR 6d: publish node commits under an identity the user consented to",
    "Plan PR 7d: move the session push and the review fetch onto the isolated network runner",
    "Plan PR 31: let a session switch its orchestrator off and on",
    "Plan PR 32: count an orchestrator turn as a reader of the session worktree",
    "Plan PR 33: run an orchestrated session's chat turns read-only on a shared lease",
    "Document graph components in Execution and Durable Components",
];

#[tokio::test]
async fn a_real_plan_is_filed_in_one_call_and_a_second_filing_is_refused_whole() -> TestResult {
    // Arrange
    let (harness, token) = with_token().await?;
    let strangers = harness
        .service
        .create_token(
            hubot().github_id,
            &CreateToken {
                github_login: "hubot".to_owned(),
                name: "hubot".to_owned(),
            },
        )
        .await
        .map_err(|error| format!("{error:?}"))?;
    let router = test_router(Arc::clone(&harness.service));
    let url = serve(harness.service).await?;
    let transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(url).auth_header(token),
    );
    let client = ().serve_with_lifecycle(transport, ClientLifecycleMode::Initialize).await?;
    let depends_on_new: [&[u64]; 10] =
        [&[], &[1], &[2], &[3], &[2], &[3, 4], &[1], &[7], &[7], &[]];
    let tasks: Vec<Value> = REAL_PLAN
        .iter()
        .zip(depends_on_new)
        .map(|(title, earlier)| {
            json!({
                "acceptance_criteria": ["It works"], "human_input": { "level": "none" }, "title": title, "brief": "Goal",
                "depends_on_new": earlier
            })
        })
        .collect();
    let plan = json!({ "tasks": tasks, "milestone": 1, "session": "planner" });

    // Act
    let filed = call(&client, "create_tasks", plan.clone()).await?;
    let again = call(&client, "create_tasks", plan.clone()).await?;
    let read = call(&client, "get_task", json!({ "number": 6 })).await?;
    client.cancel().await?;
    let body = json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": { "name": "create_tasks", "arguments": plan }
    });
    let stranger = send(
        &router,
        mcp_request("/mcp/acme", Some(&strangers.token), body.to_string())?,
    )
    .await?;

    // Assert
    assert!(!filed.0, "{}", filed.1);
    assert!(
        filed.1.starts_with(
            "Created 10 tasks, all unclaimed: call claim_task with the number of the one you \
             start.\n@1 is #1 Fix main's red e2e"
        ),
        "{}",
        filed.1
    );
    assert!(
        filed.1.contains(
            "@6 is #6 Plan PR 7d: move the session push and the review fetch onto the isolated \
             network runner\n    #6 can land only after #3 [unclaimed] and #4 [unclaimed]; it \
             waits on #3 and #4."
        ),
        "{}",
        filed.1
    );
    assert!(again.0, "{}", again.1);
    assert!(
        again.1.starts_with("Nothing created:")
            && again
                .1
                .contains("Has this title, so claim it or depend on it instead:")
            && !again.1.contains("not_duplicates=[1]"),
        "{}",
        again.1
    );
    assert!(
        read.1.contains("Depends on:\n#3 [unclaimed, M1, waiting]"),
        "{}",
        read.1
    );
    assert_eq!(stranger.status, StatusCode::NOT_FOUND);

    Ok(())
}

#[tokio::test]
async fn an_agent_blocks_and_unblocks_a_task_another_account_cannot_reach() -> TestResult {
    // Arrange
    let (harness, token) = with_token().await?;
    let strangers = harness
        .service
        .create_token(
            hubot().github_id,
            &CreateToken {
                github_login: "hubot".to_owned(),
                name: "hubot".to_owned(),
            },
        )
        .await
        .map_err(|error| format!("{error:?}"))?;
    let router = test_router(Arc::clone(&harness.service));
    let url = serve(harness.service).await?;
    let transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(url).auth_header(token),
    );
    let client = ().serve_with_lifecycle(transport, ClientLifecycleMode::Initialize).await?;
    call(
        &client,
        "create_task",
        json!({ "acceptance_criteria": ["It works"], "human_input": { "level": "none" }, "title": "Sign the app", "brief": "", "claim": false, "milestone": 1 }),
    )
    .await?;

    // Act
    let blocked = call(
        &client,
        "block_task",
        json!({ "number": 1, "reason": "the owner's decision", "session": "triage" }),
    )
    .await?;
    let context = call(&client, "project_context", json!({})).await?;
    let unblocked = call(
        &client,
        "unblock_task",
        json!({ "number": 1, "note": "decided" }),
    )
    .await?;
    client.cancel().await?;
    let body = json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": { "name": "block_task", "arguments": { "number": 1, "reason": "mine" } }
    });
    let stranger = send(
        &router,
        mcp_request("/mcp/acme", Some(&strangers.token), body.to_string())?,
    )
    .await?;

    // Assert
    assert_eq!(
        blocked,
        (
            false,
            "#1 is blocked: the owner's decision. Call unblock_task when it clears.".to_owned()
        )
    );
    assert!(
        context.1.contains(
            "Blocked (1):\n#1 [unclaimed, M1, blocked] Sign the app (blocked: the owner's \
             decision)\n"
        ),
        "{}",
        context.1
    );
    assert_eq!(unblocked, (false, "#1 is no longer blocked.".to_owned()));
    assert_eq!(stranger.status, StatusCode::NOT_FOUND);

    Ok(())
}

#[tokio::test]
async fn the_official_client_works_on_the_sessionless_protocol() -> TestResult {
    // Arrange
    let (harness, token) = with_token().await?;
    let url = serve(harness.service).await?;
    let transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(url).auth_header(token),
    );

    // Act
    let client = ()
        .serve_with_lifecycle(
            transport,
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await?;
    let tools = client.list_all_tools().await?;
    let context = client
        .call_tool(CallToolRequestParams::new("project_context"))
        .await?;
    client.cancel().await?;

    // Assert
    assert_eq!(tools.len(), 35);
    assert!(
        text_of(&context).starts_with("Read at 2026-11-24T10:00:00Z.\nProject acme: Acme"),
        "{}",
        text_of(&context)
    );

    Ok(())
}

#[tokio::test]
async fn the_official_client_is_refused_without_a_token() -> TestResult {
    // Arrange
    let (harness, _token) = with_token().await?;
    let url = serve(harness.service).await?;
    let transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(url),
    );

    // Act
    let client = ().serve_with_lifecycle(transport, ClientLifecycleMode::Initialize).await;

    // Assert
    assert!(client.is_err());

    Ok(())
}

#[tokio::test]
async fn a_members_token_reaches_a_joined_project_by_its_key() -> TestResult {
    // Arrange: the stranger a member of the owner's `acme`, with a token,
    // and the owner's `beta`, which the stranger did not join.
    let (harness, _owners_token) = with_token().await?;
    harness
        .store
        .join(&harness.project.project, STRANGER)
        .await
        .map_err(|error| format!("{error:?}"))?;
    harness
        .service
        .create_project(
            OWNER,
            &CreateProject {
                actor: actor(),
                key: "beta".to_owned(),
                name: "Beta".to_owned(),
                repositories: Vec::new(),
            },
        )
        .await
        .map_err(|error| format!("{error:?}"))?;
    let members = harness
        .service
        .create_token(
            STRANGER,
            &CreateToken {
                github_login: "hubot".to_owned(),
                name: "hubot".to_owned(),
            },
        )
        .await
        .map_err(|error| format!("{error:?}"))?;
    let router = test_router(Arc::clone(&harness.service));
    let create = json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": { "name": "create_task", "arguments": {
            "acceptance_criteria": ["It works"], "human_input": { "level": "none" }, "title": "Shared work", "brief": "Goal",
            "claim": false, "milestone": 1
        } }
    })
    .to_string();
    let token = Some(members.token.as_str());

    // Act
    let shared = send(&router, mcp_request("/mcp/acme", token, create)?).await?;
    let not_joined = send(&router, mcp_request("/mcp/beta", token, INITIALIZE)?).await?;
    let filed = harness
        .service
        .task_detail(&harness.project, 1)
        .await
        .map_err(|error| format!("{error:?}"))?;

    // Assert
    assert_eq!(shared.status, StatusCode::OK);
    assert_eq!(shared.json()?["result"]["isError"], false);
    assert_eq!(filed.task.title, "Shared work");
    assert_eq!(filed.task.created_by, "hubot", "the event names the member");
    assert_eq!(not_joined.status, StatusCode::NOT_FOUND);
    assert_eq!(not_joined.json()?["error"], "not_found");

    Ok(())
}

#[tokio::test]
async fn a_removed_members_token_reaches_the_project_by_neither_its_key_nor_project() -> TestResult
{
    // Arrange: the stranger joined the owner's `acme` and owns `hubot`,
    // and its token reaches `acme` both ways.
    let (harness, _owners_token) = with_token().await?;
    harness
        .store
        .join(&harness.project.project, STRANGER)
        .await
        .map_err(|error| format!("{error:?}"))?;
    harness
        .service
        .create_project(
            STRANGER,
            &CreateProject {
                actor: actor(),
                key: "hubot".to_owned(),
                name: "Hubot".to_owned(),
                repositories: Vec::new(),
            },
        )
        .await
        .map_err(|error| format!("{error:?}"))?;
    let members = harness
        .service
        .create_token(
            STRANGER,
            &CreateToken {
                github_login: "hubot".to_owned(),
                name: "hubot".to_owned(),
            },
        )
        .await
        .map_err(|error| format!("{error:?}"))?;
    let router = test_router(Arc::clone(&harness.service));
    let token = Some(members.token.as_str());
    let read = || {
        json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": "get_milestone", "arguments": {
                "number": 1, "project": "acme"
            } }
        })
        .to_string()
    };
    let before_key = send(&router, mcp_request("/mcp/acme", token, INITIALIZE)?).await?;
    let before_project = send(&router, mcp_request("/mcp/hubot", token, read())?).await?;

    // Act
    harness
        .service
        .remove_member(
            &harness.project,
            &STRANGER.to_string(),
            &crate::body::TaskAction { actor: actor() },
        )
        .await
        .map_err(|error| format!("{error:?}"))?;
    let by_key = send(&router, mcp_request("/mcp/acme", token, INITIALIZE)?).await?;
    let by_project = send(&router, mcp_request("/mcp/hubot", token, read())?).await?;
    let own = send(&router, mcp_request("/mcp/hubot", token, INITIALIZE)?).await?;

    // Assert
    assert_eq!(before_key.status, StatusCode::OK);
    assert_eq!(before_project.json()?["result"]["isError"], false);
    assert_eq!(by_key.status, StatusCode::NOT_FOUND);
    assert_eq!(by_key.json()?["error"], "not_found");
    let refused = by_project.json()?;
    assert_eq!(refused["result"]["isError"], true);
    assert_eq!(
        refused["result"]["content"][0]["text"],
        "No project you are a member of has the key given as project. Call project_context \
         without project to see the keys you can name."
    );
    assert_eq!(
        own.status,
        StatusCode::OK,
        "the token reaches its other projects"
    );

    Ok(())
}

#[tokio::test]
async fn a_hand_over_reaches_every_token_at_once_and_only_the_new_owner_manages() -> TestResult {
    // Arrange: the stranger joined the owner's `acme`, and both hold a
    // token.
    let (harness, owners_token) = with_token().await?;
    harness
        .store
        .join(&harness.project.project, STRANGER)
        .await
        .map_err(|error| format!("{error:?}"))?;
    let strangers = harness
        .service
        .create_token(
            STRANGER,
            &CreateToken {
                github_login: "hubot".to_owned(),
                name: "hubot".to_owned(),
            },
        )
        .await
        .map_err(|error| format!("{error:?}"))?;
    let router = test_router(Arc::clone(&harness.service));
    let edit = |repository: &str| {
        json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": "edit_project_repositories", "arguments": {
                "add": [repository]
            } }
        })
        .to_string()
    };

    // Act
    harness
        .service
        .transfer_ownership(&harness.project, &STRANGER.to_string())
        .await
        .map_err(|error| format!("{error:?}"))?;
    let former = send(
        &router,
        mcp_request("/mcp/acme", Some(&owners_token), edit("octo/former"))?,
    )
    .await?
    .json()?;
    let heir = send(
        &router,
        mcp_request("/mcp/acme", Some(&strangers.token), edit("octo/heir"))?,
    )
    .await?
    .json()?;

    // Assert
    assert_eq!(former["result"]["isError"], true);
    assert_eq!(
        former["result"]["content"][0]["text"],
        "Only the project's owner manages its invitations, its members, and its repositories, and \
         removes another account's usage report."
    );
    assert_eq!(heir["result"]["isError"], false, "{heir}");

    Ok(())
}

#[tokio::test]
async fn another_account_cannot_cancel_a_task_of_the_project() -> TestResult {
    // Arrange
    let (harness, _token) = with_token().await?;
    let strangers = harness
        .service
        .create_token(
            hubot().github_id,
            &CreateToken {
                github_login: "hubot".to_owned(),
                name: "hubot".to_owned(),
            },
        )
        .await
        .map_err(|error| format!("{error:?}"))?;
    let router = test_router(harness.service);
    let body = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "cancel_task", "arguments": { "number": 1, "reason": "mine" } }
    });

    // Act
    let stranger = send(
        &router,
        mcp_request("/mcp/acme", Some(&strangers.token), body.to_string())?,
    )
    .await?;

    // Assert
    assert_eq!(stranger.status, StatusCode::NOT_FOUND);

    Ok(())
}

#[tokio::test]
async fn an_ephemeral_mcp_token_reaches_only_its_scoped_project() -> TestResult {
    // Arrange
    let (harness, _token) = with_token().await?;
    let _other = harness
        .service
        .create_project(
            octocat().github_id,
            &CreateProject {
                actor: actor(),
                key: "other".to_owned(),
                name: "Other".to_owned(),
                repositories: Vec::new(),
            },
        )
        .await
        .map_err(|error| format!("{error:?}"))?;
    let scoped = harness
        .service
        .create_mcp_token(
            &harness.project,
            &crate::body::CreateMcpToken {
                github_login: "octocat".to_owned(),
            },
        )
        .await
        .map_err(|error| format!("{error:?}"))?;
    let router = test_router(harness.service);
    let body = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "project_context", "arguments": {} }
    });

    // Act
    let allowed = send(
        &router,
        mcp_request("/mcp/acme", Some(&scoped.token), body.to_string())?,
    )
    .await?;
    let cross_project = send(
        &router,
        mcp_request("/mcp/other", Some(&scoped.token), body.to_string())?,
    )
    .await?;

    // Assert
    assert_eq!(allowed.status, StatusCode::OK);
    assert_eq!(cross_project.status, StatusCode::NOT_FOUND);

    Ok(())
}

/// Serves `service` on a loopback port and returns the MCP URL that names no
/// project.
async fn serve_keyless(service: Arc<SyncService>) -> TestResult<String> {
    let url = serve(service).await?;

    Ok(url.trim_end_matches("/acme").to_owned())
}

/// Creates the project `key` of `octocat`, listing `repositories`.
async fn project_listing(service: &SyncService, key: &str, repositories: &[&str]) -> TestResult {
    service
        .create_project(
            octocat().github_id,
            &CreateProject {
                actor: actor(),
                key: key.to_owned(),
                name: key.to_owned(),
                repositories: repositories.iter().map(|name| (*name).to_owned()).collect(),
            },
        )
        .await
        .map_err(|error| format!("{error:?}"))?;

    Ok(())
}

#[tokio::test]
async fn the_address_that_names_no_project_stops_without_a_live_token_before_mcp() -> TestResult {
    // Arrange
    let (harness, token) = with_token().await?;
    let router = test_router(Arc::clone(&harness.service));
    let unknown = format!("ags_{}", "f".repeat(64));
    let failing = test_router(failing_service(None));

    // Act
    let missing = send(&router, mcp_request("/mcp", None, INITIALIZE)?).await?;
    let wrong = send(&router, mcp_request("/mcp", Some(&unknown), INITIALIZE)?).await?;
    let live = send(&router, mcp_request("/mcp", Some(&token), INITIALIZE)?).await?;
    let unreadable = send(&failing, mcp_request("/mcp", Some(&token), INITIALIZE)?).await?;

    // Assert
    assert_challenge(&missing)?;
    assert_challenge(&wrong)?;
    assert_eq!(live.status, StatusCode::OK);
    assert_eq!(live.json()?["result"]["serverInfo"]["name"], "sync");
    assert_eq!(unreadable.status, StatusCode::INTERNAL_SERVER_ERROR);

    Ok(())
}

#[tokio::test]
async fn the_official_client_works_in_the_project_of_its_repository_on_the_keyless_address()
-> TestResult {
    // Arrange
    let (harness, token) = with_token().await?;
    project_listing(&harness.service, "oven", &["acme/oven"]).await?;
    project_listing(&harness.service, "site", &["acme/site"]).await?;
    let url = serve_keyless(harness.service).await?;
    let transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(url).auth_header(token),
    );

    // Act
    let client = ().serve_with_lifecycle(transport, ClientLifecycleMode::Initialize).await?;
    let instructions = client
        .peer_info()
        .and_then(|info| info.instructions.clone())
        .unwrap_or_default();
    let tools = client.list_all_tools().await?;
    let unnamed = call(&client, "project_context", json!({})).await?;
    let found = call(
        &client,
        "project_context",
        json!({ "working_repository": "acme/oven" }),
    )
    .await?;
    let created = call(
        &client,
        "create_task",
        json!({
            "acceptance_criteria": ["It works"],
            "human_input": { "level": "none" },
            "title": "Add search",
            "brief": "Goal",
            "claim": true,
            "milestone": 1,
            "repository": "acme/site",
            "working_repository": "acme/site",
        }),
    )
    .await?;
    let setup = client
        .get_prompt(GetPromptRequestParams::new("setup_repository"))
        .await?;
    client.cancel().await?;

    // Assert
    assert!(
        instructions.ends_with("Your projects: acme, oven, site."),
        "{instructions}"
    );
    assert!(
        instructions.contains("working_repository=owner/name"),
        "{instructions}"
    );
    assert_eq!(tools.len(), 35);
    assert!(unnamed.0, "{}", unnamed.1);
    assert!(
        unnamed
            .1
            .contains("Your projects: acme (none), oven (acme/oven), site (acme/site)."),
        "{}",
        unnamed.1
    );
    assert!(!found.0, "{}", found.1);
    assert!(
        found.1.starts_with("In project oven:\nRead at "),
        "{}",
        found.1
    );
    assert!(!created.0, "{}", created.1);
    assert!(created.1.starts_with("In project site:\n"), "{}", created.1);
    assert!(created.1.contains("claim_id: clm_"), "{}", created.1);
    let setup_text = setup.messages[0]
        .content
        .as_text()
        .map_or_default(|text| text.text.clone());
    assert!(
        setup_text.contains("its Sync project, the one that lists this repository"),
        "{setup_text}"
    );

    Ok(())
}

#[tokio::test]
async fn an_ephemeral_token_chooses_only_its_bound_project_on_the_keyless_address() -> TestResult {
    // Arrange
    let (harness, _token) = with_token().await?;
    project_listing(&harness.service, "oven", &["acme/oven"]).await?;
    let scoped = harness
        .service
        .create_mcp_token(
            &harness.project,
            &crate::body::CreateMcpToken {
                github_login: "octocat".to_owned(),
            },
        )
        .await
        .map_err(|error| format!("{error:?}"))?;
    let router = test_router(harness.service);
    let body = |arguments: Value| {
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "project_context", "arguments": arguments }
        })
        .to_string()
    };

    // Act
    let initialized = send(
        &router,
        mcp_request("/mcp", Some(&scoped.token), INITIALIZE)?,
    )
    .await?;
    let bound = send(
        &router,
        mcp_request(
            "/mcp",
            Some(&scoped.token),
            body(json!({ "project": "acme" })),
        )?,
    )
    .await?;
    let outside = send(
        &router,
        mcp_request(
            "/mcp",
            Some(&scoped.token),
            body(json!({ "working_repository": "acme/oven" })),
        )?,
    )
    .await?;

    // Assert
    assert_eq!(initialized.status, StatusCode::OK);
    let bound = bound.json()?;
    assert_eq!(bound["result"]["isError"], false, "{bound}");
    let outside = outside.json()?;
    assert_eq!(outside["result"]["isError"], true, "{outside}");
    let text = outside["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(
        text.starts_with("No project you are a member of lists the repository acme/oven."),
        "{text}"
    );
    assert!(!text.contains("oven ("), "{text}");

    Ok(())
}

#[path = "mcp_endpoint_usage_test.rs"]
mod usage;
