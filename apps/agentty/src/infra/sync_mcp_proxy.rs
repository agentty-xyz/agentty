//! Loopback Streamable HTTP Sync MCP proxy for agent sessions.
//!
//! Each running proxy binds `127.0.0.1:0`, authenticates inbound calls with a
//! per-session random bearer secret, forwards requests to Sync's MCP URL using
//! short-lived `ags_` project grants minted through [`PlatformClient`], and
//! enforces claim coordination against the session's held Sync task without
//! exposing `agp_` or upstream `ags_` tokens to the agent process.

use std::collections::HashMap;
use std::fmt;
use std::net::SocketAddr;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, UNIX_EPOCH};

use ag_contracts::{McpBearerToken, McpJsonRpcClient, PermissionMode, SessionMcpServer};
use async_trait::async_trait;
use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use axum::routing::post;
use axum::{Json, Router};
use reqwest::header::ACCEPT;
use reqwest::{Client, ClientBuilder};
use serde_json::{Map, Value, json};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::domain::platform_sync::is_closing_check;
use crate::domain::remote_url::is_direct_url;
use crate::infra::clock::Clock;
use crate::infra::db::{AppRepositories, DbError, PlatformTaskState};
use crate::infra::platform::{
    AccessToken, ClaimId, PlatformClient, SyncError, SyncMcpGrant, SyncMcpToken,
};

/// Maximum JSON-RPC request body accepted by the loopback `/mcp` endpoint.
const MAX_BODY_BYTES: usize = 64 * 1024;
/// Maximum response body buffered from the upstream Sync MCP server (4 MiB).
const MAX_UPSTREAM_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
/// MCP protocol version header forwarded to Sync's Streamable HTTP server.
const MCP_PROTOCOL_VERSION_HEADER: &str = "mcp-protocol-version";
/// MCP server identifier advertised to Sync-enabled agent sessions.
const SYNC_MCP_SERVER_NAME: &str = "agentty-sync";
/// Proactive refresh window before a minted `ags_` token expires (5 minutes).
const REFRESH_LEAD_MS: u64 = 5 * 60 * 1000;
/// Random bytes used to build the per-session loopback bearer secret.
const SECRET_BYTES: usize = 32;
/// MCP tool names permitted when running in [`PermissionMode::ReadOnly`].
const READ_ONLY_SYNC_TOOLS: &[&str] = &[
    "project_context",
    "get_milestone",
    "search_tasks",
    "get_task",
    "list_changes",
];
/// MCP tool with which the agent that holds a task records its decision.
const RECORD_DECISION_TOOL: &str = "record_decision";
/// Maximum duration a turn's start waits for the list of Sync's tools.
const TOOLS_LIST_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum duration waited for a single upstream Sync MCP HTTP call.
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(30);

/// Sync task claim currently held by an Agentty session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HeldTask {
    /// Server-issued claim proof required for mutations on this task.
    pub claim_id: ClaimId,
    /// Whether the task is its milestone's closing check, which the agent
    /// finishes or releases itself.
    pub is_closing_check: bool,
    /// Task number within `project`.
    pub number: u64,
    /// Project key owning the held task.
    pub project: String,
}

/// Errors returned when starting or forwarding through [`SyncMcpProxy`].
#[derive(Debug, thiserror::Error)]
pub enum ProxyError {
    /// Binding the loopback listener failed.
    #[error("failed to bind loopback Sync MCP proxy listener: {0}")]
    Bind(#[source] std::io::Error),
    /// Generating the per-session loopback bearer secret failed.
    #[error("failed to generate Sync MCP proxy bearer secret")]
    Entropy,
    /// Querying the local store for the session's held task failed.
    #[error("failed to look up held Sync task: {0}")]
    HeldTaskLookup(#[source] DbError),
    /// Building the upstream HTTP client failed.
    #[error("failed to build HTTP client for Sync MCP proxy")]
    HttpClient,
    /// Minting or refreshing the upstream `ags_` grant failed.
    #[error("failed to mint Sync MCP token: {0}")]
    Mint(#[from] SyncError),
    /// Reaching or reading from the upstream Sync MCP endpoint failed.
    #[error("failed to reach upstream Sync MCP server: {0}")]
    Upstream(#[source] reqwest::Error),
    /// Upstream Sync MCP returned a non-JSON body on a direct JSON call.
    #[error("upstream Sync MCP server returned an invalid JSON payload: {0}")]
    UpstreamBody(#[source] serde_json::Error),
    /// Upstream Sync MCP returned an invalid or empty SSE event stream on a
    /// direct JSON call.
    #[error("upstream Sync MCP server returned an invalid SSE stream")]
    UpstreamSse,
    /// Upstream Sync MCP returned a non-success HTTP status or rejected a
    /// refreshed grant with `401`.
    #[error("upstream Sync MCP server rejected the request with status {status}")]
    UpstreamStatus {
        /// Upstream HTTP status code.
        status: u16,
    },
    /// Upstream Sync MCP response exceeded the allowed memory bound.
    #[error("upstream Sync MCP response exceeded size limit")]
    UpstreamTooLarge,
}

/// Resolves the Sync task currently claimed by the proxied session, if any.
#[async_trait]
pub trait HeldTaskSource: Send + Sync {
    /// Returns the currently held task, or `None` when the session holds none.
    ///
    /// # Errors
    /// Returns [`ProxyError::HeldTaskLookup`] when the backing lookup fails so
    /// coordination fails closed instead of bypassing task protections.
    async fn held_task(&self) -> Result<Option<HeldTask>, ProxyError>;
}

/// [`HeldTaskSource`] backed by Agentty's `platform_tasks` repository table.
pub struct StoreHeldTaskSource {
    platform_url: String,
    repositories: AppRepositories,
    session_id: String,
}

impl StoreHeldTaskSource {
    /// Creates a store-backed held-task lookup scoped to `session_id` and
    /// `platform_url`.
    pub fn new(
        repositories: AppRepositories,
        session_id: impl Into<String>,
        platform_url: impl Into<String>,
    ) -> Self {
        Self {
            platform_url: platform_url.into().trim_end_matches('/').to_string(),
            repositories,
            session_id: session_id.into(),
        }
    }
}

#[async_trait]
impl HeldTaskSource for StoreHeldTaskSource {
    async fn held_task(&self) -> Result<Option<HeldTask>, ProxyError> {
        let Some(row) = self
            .repositories
            .platform_tasks()
            .load_platform_task(&self.session_id)
            .await
            .map_err(ProxyError::HeldTaskLookup)?
        else {
            return Ok(None);
        };
        if row.platform_url.trim_end_matches('/') != self.platform_url
            || row.state != PlatformTaskState::Resolved
        {
            return Ok(None);
        }
        let is_closing_check = is_closing_check(
            row.task_title.as_deref(),
            row.milestone.as_ref().map(|milestone| milestone.number),
        );
        let (Some(claim_id), Some(number), Some(project)) =
            (row.claim_id, row.task_number, row.task_project)
        else {
            return Ok(None);
        };

        Ok(Some(HeldTask {
            claim_id: ClaimId::new(claim_id),
            is_closing_check,
            number,
            project,
        }))
    }
}

/// Caches a project-scoped [`SyncMcpGrant`] and refreshes it proactively
/// before expiry.
pub struct SyncMcpTokenCache {
    access_token: AccessToken,
    cached: Mutex<Option<SyncMcpGrant>>,
    clock: Arc<dyn Clock>,
    platform: Arc<dyn PlatformClient>,
    project: String,
}

impl SyncMcpTokenCache {
    /// Creates an empty grant cache for `project` backed by `platform` and
    /// `clock`.
    pub fn new(
        platform: Arc<dyn PlatformClient>,
        access_token: AccessToken,
        project: impl Into<String>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            access_token,
            cached: Mutex::new(None),
            clock,
            platform,
            project: project.into(),
        }
    }

    /// Returns a fresh [`SyncMcpGrant`], minting a new one when uncached or
    /// within [`REFRESH_LEAD_MS`] of expiration.
    ///
    /// # Errors
    /// Returns [`SyncError`] when minting through [`PlatformClient`] fails.
    pub async fn grant(&self) -> Result<SyncMcpGrant, SyncError> {
        let mut guard = self.cached.lock().await;
        if let Some(existing) = guard.as_ref()
            && Self::is_fresh(existing, self.now_ms())
        {
            return Ok(existing.clone());
        }

        let fresh = self
            .platform
            .mint_sync_mcp_token(&self.access_token, &self.project)
            .await?;
        *guard = Some(fresh.clone());

        Ok(fresh)
    }

    /// Drops any cached grant so the next call forces a fresh mint.
    pub async fn invalidate(&self) {
        let mut guard = self.cached.lock().await;
        *guard = None;
    }

    /// Drops the cached grant only if it still matches `stale_token`.
    async fn invalidate_if_matching(&self, stale_token: &SyncMcpToken) {
        let mut guard = self.cached.lock().await;
        if let Some(existing) = guard.as_ref()
            && &existing.token == stale_token
        {
            *guard = None;
        }
    }

    /// Returns whether `grant` still has more than [`REFRESH_LEAD_MS`] before
    /// expiring at `now_ms`.
    fn is_fresh(grant: &SyncMcpGrant, now_ms: u64) -> bool {
        now_ms.saturating_add(REFRESH_LEAD_MS) < grant.expires_at_ms
    }

    /// Returns wall-clock Unix milliseconds from the injected [`Clock`].
    fn now_ms(&self) -> u64 {
        let elapsed = self
            .clock
            .now_system_time()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();

        u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
    }
}

/// Configuration needed to launch [`SyncMcpProxy`].
pub struct SyncMcpProxyConfig {
    /// Platform access token used solely inside Agentty to mint `ags_` tokens.
    pub access_token: AccessToken,
    /// Wall-clock source used for token expiration checks.
    pub clock: Arc<dyn Clock>,
    /// Lookup for the task claimed by the running session.
    pub held_tasks: Arc<dyn HeldTaskSource>,
    /// Platform API client used to mint Sync MCP tokens.
    pub platform: Arc<dyn PlatformClient>,
    /// Sync project key that this session's proxy serves.
    pub project: String,
}

/// Running loopback Sync MCP proxy server for one session.
pub struct SyncMcpProxy {
    bearer: BearerSecret,
    readonly_bearer: BearerSecret,
    shutdown: CancellationToken,
    state: Arc<ProxyState>,
    url: String,
}

impl SyncMcpProxy {
    /// Starts the proxy on `127.0.0.1:0` with a freshly generated bearer
    /// secret.
    ///
    /// # Errors
    /// Returns [`ProxyError`] if entropy generation, HTTP client construction,
    /// or binding the loopback TCP listener fails.
    pub async fn start(config: SyncMcpProxyConfig) -> Result<Self, ProxyError> {
        let bearer = BearerSecret::generate()?;
        let http = UpstreamHttp::new()?;

        Self::start_with_parts(config, bearer, http, SocketAddr::from(([127, 0, 0, 1], 0))).await
    }

    /// Returns the per-session loopback bearer token expected in
    /// `Authorization`.
    pub fn bearer_token(&self) -> &str {
        self.bearer.expose()
    }

    /// Sends one JSON-RPC request through coordination and upstream forwarding
    /// directly without going over loopback HTTP.
    ///
    /// # Errors
    /// Returns [`ProxyError`] when token minting or upstream forwarding fails
    /// or Sync returns a non-success HTTP status or invalid JSON payload.
    pub async fn forward_json(&self, request: Value) -> Result<Value, ProxyError> {
        self.forward_json_with_mode(request, false).await
    }

    /// Sends one JSON-RPC request in either normal or read-only mode.
    async fn forward_json_with_mode(
        &self,
        request: Value,
        read_only: bool,
    ) -> Result<Value, ProxyError> {
        match self
            .state
            .dispatch_request(request, None, read_only)
            .await?
        {
            DispatchOutcome::LocalJson(value) => Ok(value),
            DispatchOutcome::Upstream(upstream) => {
                if !upstream.status.is_success() {
                    return Err(ProxyError::UpstreamStatus {
                        status: upstream.status.as_u16(),
                    });
                }

                parse_upstream_json(&upstream)
            }
        }
    }

    /// Returns the loopback Streamable HTTP URL (`http://127.0.0.1:{port}/mcp`).
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Builds a [`SessionMcpServer`] descriptor wired directly to this proxy
    /// for loopback HTTP and in-process JSON-RPC dispatch.
    pub fn session_mcp_server(self: &Arc<Self>) -> SessionMcpServer {
        SessionMcpServer {
            bearer_token: McpBearerToken::new(self.bearer.expose().to_string()),
            client: Some(Arc::clone(self) as Arc<dyn McpJsonRpcClient>),
            name: SYNC_MCP_SERVER_NAME.to_string(),
            records_decisions: false,
            url: self.url.clone(),
        }
    }

    /// Builds a [`SessionMcpServer`] scoped to `permission_mode`, returning
    /// `None` in [`PermissionMode::ReadOnlyOffline`] and routing
    /// [`PermissionMode::ReadOnly`] turns to `/mcp/readonly`.
    pub fn session_mcp_server_for(
        self: &Arc<Self>,
        permission_mode: PermissionMode,
    ) -> Option<SessionMcpServer> {
        match permission_mode {
            PermissionMode::AutoEdit => Some(self.session_mcp_server()),
            PermissionMode::ReadOnly => Some(SessionMcpServer {
                bearer_token: McpBearerToken::new(self.readonly_bearer.expose().to_string()),
                client: Some(Arc::new(ReadOnlySyncMcpClient(Arc::clone(self)))),
                name: SYNC_MCP_SERVER_NAME.to_string(),
                records_decisions: false,
                url: format!("{}/readonly", self.url),
            }),
            PermissionMode::ReadOnlyOffline => None,
        }
    }

    /// Returns whether an agent that may edit can record a decision on the
    /// session's task: the session holds one, and Sync lists
    /// [`RECORD_DECISION_TOOL`], which an older server lacks.
    ///
    /// It asks Sync on each call, since the server can change while the
    /// session lives, and a list that fails or takes longer than
    /// [`TOOLS_LIST_TIMEOUT`] reads as one without the tool.
    pub async fn records_decisions(&self) -> bool {
        let held = self.state.held_tasks.held_task().await;
        if !matches!(held, Ok(Some(held)) if held.project == self.state.project) {
            return false;
        }
        let request = json!({
            "id": 1,
            "jsonrpc": "2.0",
            "method": "tools/list",
            "params": {},
        });
        let listed = tokio::time::timeout(TOOLS_LIST_TIMEOUT, self.forward_json(request)).await;

        listed.is_ok_and(|answer| answer.is_ok_and(|payload| lists_record_decision(&payload)))
    }

    /// Internal constructor accepting explicit listener address, secret, and
    /// HTTP clients so tests can exercise bind and failure paths
    /// deterministically.
    async fn start_with_parts(
        config: SyncMcpProxyConfig,
        bearer: BearerSecret,
        http: UpstreamHttp,
        bind_addr: SocketAddr,
    ) -> Result<Self, ProxyError> {
        let listener = TcpListener::bind(bind_addr)
            .await
            .map_err(ProxyError::Bind)?;
        let local_addr = listener.local_addr().map_err(ProxyError::Bind)?;
        let url = format!("http://{local_addr}/mcp");
        let readonly_bearer = BearerSecret::generate()?;

        let token_cache = SyncMcpTokenCache::new(
            config.platform,
            config.access_token,
            config.project.clone(),
            config.clock,
        );
        let state = Arc::new(ProxyState {
            bearer: bearer.clone(),
            held_tasks: config.held_tasks,
            http,
            project: config.project,
            readonly_bearer: readonly_bearer.clone(),
            readonly_tools: RwLock::default(),
            token_cache,
        });
        let router = Router::new()
            .route("/mcp", post(handle_mcp_post))
            .route("/mcp/readonly", post(handle_readonly_mcp_post))
            .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
            .with_state(Arc::clone(&state));
        let shutdown = CancellationToken::new();
        let server_shutdown = shutdown.clone();
        tokio::spawn(async move {
            let server = axum::serve(listener, router).with_graceful_shutdown(async move {
                server_shutdown.cancelled().await;
            });
            let _ = server.await;
        });

        Ok(Self {
            bearer,
            readonly_bearer,
            shutdown,
            state,
            url,
        })
    }
}

impl Drop for SyncMcpProxy {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

impl SyncMcpProxy {
    /// Forwards `request` as JSON-RPC in normal or read-only mode, formatting
    /// proxy errors as strings for [`McpJsonRpcClient`].
    async fn send_client_json(&self, request: Value, read_only: bool) -> Result<Value, String> {
        self.forward_json_with_mode(request, read_only)
            .await
            .map_err(|error| error.to_string())
    }
}

struct ReadOnlySyncMcpClient(Arc<SyncMcpProxy>);

#[async_trait]
impl McpJsonRpcClient for ReadOnlySyncMcpClient {
    async fn send(&self, request: Value) -> Result<Value, String> {
        self.0.send_client_json(request, true).await
    }
}

#[async_trait]
impl McpJsonRpcClient for SyncMcpProxy {
    async fn send(&self, request: Value) -> Result<Value, String> {
        self.send_client_json(request, false).await
    }
}

/// Applies session claim coordination to an outbound Sync MCP JSON-RPC payload.
///
/// Returns `Some(response)` to short-circuit `claim_task`, `finish_task`,
/// `release_task`, and `cancel_task` targeting `held` with an MCP tool error
/// (`isError: true`). Injects `held.claim_id` into `add_note` arguments
/// targeting `held` when omitted or empty, returning `None` so the updated
/// request is forwarded upstream. A `record_decision` on `held` always goes
/// out with `held.claim_id`: the agent was never given it, so any value it
/// sends stands for the session's own.
///
/// A closing check is the exception: only whoever compared the milestone's
/// criteria with what landed may confirm them, so `finish_task` and
/// `release_task` on it are forwarded with `held.claim_id`, the one claim that
/// proves the session holds it. A refused `claim_task` or `cancel_task` on it
/// says so, since the agent was never given a claim.
pub fn coordinate_tool_call(
    request: &mut Value,
    proxy_project: &str,
    held: Option<&HeldTask>,
) -> Option<Value> {
    let held = held?;
    if held.project != proxy_project {
        return None;
    }
    if let Some(items) = request.as_array_mut() {
        return coordinate_batch(items, held);
    }

    coordinate_object(request, held)
}

/// Applies claim coordination across every JSON-RPC request in a batch array.
fn coordinate_batch(items: &mut [Value], held: &HeldTask) -> Option<Value> {
    let mut responses = Vec::with_capacity(items.len());
    let mut any_refused = false;
    for item in &mut *items {
        let refusal = coordinate_object(item, held);
        if refusal.is_some() {
            any_refused = true;
        }
        responses.push(refusal);
    }

    finish_batch(items, responses, any_refused)
}

/// Completes a batch array refusal by aborting any unrefused sibling items.
fn finish_batch(
    items: &[Value],
    responses: Vec<Option<Value>>,
    any_refused: bool,
) -> Option<Value> {
    if !any_refused {
        return None;
    }

    let payload = responses
        .into_iter()
        .zip(items.iter())
        .map(|(refusal, item)| {
            refusal.unwrap_or_else(|| batch_aborted_response(item.get("id").cloned()))
        })
        .collect();

    Some(Value::Array(payload))
}

/// Returns whether `name` is permitted when running in read-only mode.
fn is_read_only_sync_tool_name(name: &str) -> bool {
    READ_ONLY_SYNC_TOOLS.contains(&name)
}

/// Returns whether a `tools/list` entry represents a read-only Sync tool.
fn is_read_only_tool_definition(entry: &Value) -> bool {
    let Some(name) = entry.get("name").and_then(Value::as_str) else {
        return false;
    };

    entry
        .get("annotations")
        .and_then(|annotations| annotations.get("readOnlyHint"))
        .and_then(Value::as_bool)
        .unwrap_or_else(|| is_read_only_sync_tool_name(name))
}

/// Returns whether the `tools/list` answer `payload` offers
/// [`RECORD_DECISION_TOOL`].
fn lists_record_decision(payload: &Value) -> bool {
    payload["result"]["tools"].as_array().is_some_and(|tools| {
        tools
            .iter()
            .any(|tool| tool["name"].as_str() == Some(RECORD_DECISION_TOOL))
    })
}

/// Rejects mutating `tools/call` entries when the proxy serves read-only mode.
fn enforce_readonly_request(
    request: &Value,
    readonly_tools: &RwLock<HashMap<String, bool>>,
) -> Option<Value> {
    if let Some(items) = request.as_array() {
        let mut responses = Vec::with_capacity(items.len());
        let mut any_refused = false;
        for item in items {
            let refusal = enforce_readonly_object(item, readonly_tools);
            if refusal.is_some() {
                any_refused = true;
            }
            responses.push(refusal);
        }

        return finish_batch(items, responses, any_refused);
    }

    enforce_readonly_object(request, readonly_tools)
}

/// Rejects one mutating or unnamed `tools/call` object in read-only mode.
fn enforce_readonly_object(
    request: &Value,
    readonly_tools: &RwLock<HashMap<String, bool>>,
) -> Option<Value> {
    if request.get("method").and_then(Value::as_str) != Some("tools/call") {
        return None;
    }
    let request_id = request.get("id").cloned();
    let tool_name = request
        .get("params")
        .and_then(|params| params.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("<unknown>");
    let allowed = readonly_tools
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .get(tool_name)
        .copied()
        .unwrap_or_else(|| is_read_only_sync_tool_name(tool_name));
    if allowed {
        return None;
    }

    Some(tool_error_response(
        request_id,
        &format!("Sync MCP tool `{tool_name}` is unavailable in read-only mode."),
    ))
}

/// Filters `tools/list` results in place so read-only callers see only
/// read-only Sync tools, and caches `annotations.readOnlyHint` overrides so
/// subsequent `tools/call` checks match `tools/list`.
fn filter_readonly_tools_list(payload: &mut Value, readonly_tools: &RwLock<HashMap<String, bool>>) {
    if let Some(tools) = payload
        .get_mut("result")
        .and_then(|result| result.get_mut("tools"))
        .and_then(Value::as_array_mut)
    {
        let mut overrides = readonly_tools
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        tools.retain(|entry| {
            let allowed = is_read_only_tool_definition(entry);
            if let Some(name) = entry.get("name").and_then(Value::as_str) {
                overrides.insert(name.to_string(), allowed);
            }
            allowed
        });
    }
}

/// Applies claim coordination to a single JSON-RPC request object.
fn coordinate_object(request: &mut Value, held: &HeldTask) -> Option<Value> {
    if request.get("method").and_then(Value::as_str) != Some("tools/call") {
        return None;
    }
    let request_id = request.get("id").cloned();
    let params = request.get_mut("params")?;
    let tool_name = params.get("name").and_then(Value::as_str)?.to_string();
    let arguments = params.get_mut("arguments")?.as_object_mut()?;
    if let Some(project) = arguments.get("project")
        && !project.is_null()
        && project.as_str() != Some(held.project.as_str())
    {
        return None;
    }
    if arguments.get("number").and_then(Value::as_u64) != Some(held.number) {
        return None;
    }

    match tool_name.as_str() {
        "finish_task" | "release_task" if held.is_closing_check => {
            insert_claim_id(arguments, held);
            None
        }
        "cancel_task" | "claim_task" if held.is_closing_check => {
            let message = format!(
                "Task #{} in project `{}` is a closing check that this Agentty session already \
                 holds; `{tool_name}` cannot be called on it from inside the session. When every \
                 criterion holds, call `finish_task` with `criteria_met` naming each one you \
                 confirmed; otherwise record the gap and call `release_task`. Send any `claim_id` \
                 to these two: the session replaces it with its own.",
                held.number, held.project
            );
            Some(tool_error_response(request_id, &message))
        }
        "cancel_task" | "claim_task" | "finish_task" | "release_task" => {
            let mut message = format!(
                "Task #{} in project `{}` is already claimed and managed by this Agentty session; \
                 `{tool_name}` cannot be called on it from inside the session.",
                held.number, held.project
            );
            if arguments.contains_key("work_follows_change") {
                message.push_str(
                    " Agentty finishes the task when the session ends, and the user then confirms \
                     that the work follows a changed decision: make the work follow the new \
                     answer, and tell the user whether it does.",
                );
            }
            Some(tool_error_response(request_id, &message))
        }
        RECORD_DECISION_TOOL => {
            insert_claim_id(arguments, held);
            None
        }
        "add_note" => {
            let needs_claim_id = arguments
                .get("claim_id")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty);
            if needs_claim_id {
                insert_claim_id(arguments, held);
            }
            None
        }
        _ => None,
    }
}

/// Sets the `claim_id` of a tool call's `arguments` to the one of `held`.
fn insert_claim_id(arguments: &mut Map<String, Value>, held: &HeldTask) {
    arguments.insert(
        "claim_id".to_string(),
        Value::String(held.claim_id.expose().to_string()),
    );
}

/// Loopback bearer secret presented by agent child processes to the proxy.
#[derive(Clone)]
struct BearerSecret(String);

impl BearerSecret {
    /// Generates a 32-byte cryptographically random hex secret using
    /// `getrandom`.
    fn generate() -> Result<Self, ProxyError> {
        Self::generate_with(getrandom::fill)
    }

    /// Generates a secret from `fill`, returning [`ProxyError::Entropy`] on
    /// failure.
    fn generate_with(
        fill: fn(&mut [u8]) -> Result<(), getrandom::Error>,
    ) -> Result<Self, ProxyError> {
        let mut bytes = [0_u8; SECRET_BYTES];
        if fill(&mut bytes).is_err() {
            return Err(ProxyError::Entropy);
        }

        Ok(Self(hex::encode(bytes)))
    }

    /// Returns the hex bearer token string.
    fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for BearerSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("BearerSecret(<redacted>)")
    }
}

/// The HTTP clients of the upstream Sync endpoint. They follow no redirect, so
/// `ags_` tokens never leave the validated endpoint.
struct UpstreamHttp {
    /// Client of every endpoint but those of `direct_client`, through the
    /// configured proxy, if any.
    client: Client,
    /// Client without a proxy, for the endpoints [`is_direct_url`] accepts.
    direct_client: Client,
}

impl UpstreamHttp {
    /// Builds the clients.
    fn new() -> Result<Self, ProxyError> {
        Self::with_builder(Client::builder)
    }

    /// Builds the clients that `builder` starts.
    fn with_builder(builder: impl Fn() -> ClientBuilder) -> Result<Self, ProxyError> {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

        Ok(Self {
            client: Self::build(builder())?,
            direct_client: Self::build(builder().no_proxy())?,
        })
    }

    /// Finalizes `builder` into a [`Client`].
    fn build(builder: ClientBuilder) -> Result<Client, ProxyError> {
        builder
            .timeout(UPSTREAM_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| ProxyError::HttpClient)
    }

    /// Returns the client that sends to `mcp_url`. Each grant names its own
    /// endpoint, so each request picks its client.
    fn client_for(&self, mcp_url: &str) -> &Client {
        if is_direct_url(mcp_url) {
            &self.direct_client
        } else {
            &self.client
        }
    }
}

/// Shared state served by the loopback Axum router.
struct ProxyState {
    bearer: BearerSecret,
    held_tasks: Arc<dyn HeldTaskSource>,
    http: UpstreamHttp,
    project: String,
    readonly_bearer: BearerSecret,
    readonly_tools: RwLock<HashMap<String, bool>>,
    token_cache: SyncMcpTokenCache,
}

/// Result of dispatching one JSON-RPC request through [`ProxyState`].
enum DispatchOutcome {
    /// Short-circuited locally by claim coordination.
    LocalJson(Value),
    /// Forwarded to upstream Sync MCP.
    Upstream(UpstreamResponse),
}

/// Raw HTTP response returned by upstream Sync MCP.
struct UpstreamResponse {
    body: Vec<u8>,
    content_type: Option<String>,
    status: StatusCode,
}

impl ProxyState {
    /// Coordinates and dispatches `request`, enforcing read-only mode when
    /// requested and refreshing the upstream grant once if Sync returns `401`.
    async fn dispatch_request(
        &self,
        mut request: Value,
        protocol_version: Option<&str>,
        read_only: bool,
    ) -> Result<DispatchOutcome, ProxyError> {
        if read_only && let Some(refusal) = enforce_readonly_request(&request, &self.readonly_tools)
        {
            return Ok(DispatchOutcome::LocalJson(refusal));
        }

        let held = self.held_tasks.held_task().await?;
        if let Some(refusal) = coordinate_tool_call(&mut request, &self.project, held.as_ref()) {
            return Ok(DispatchOutcome::LocalJson(refusal));
        }

        let is_tools_list =
            read_only && request.get("method").and_then(Value::as_str) == Some("tools/list");
        let upstream = self
            .send_upstream_with_retry(&request, protocol_version)
            .await?;
        if is_tools_list && upstream.status.is_success() {
            let mut payload = parse_upstream_json(&upstream)?;
            filter_readonly_tools_list(&mut payload, &self.readonly_tools);
            return Ok(DispatchOutcome::LocalJson(payload));
        }

        Ok(DispatchOutcome::Upstream(upstream))
    }

    /// Sends `request` upstream with a valid grant, retrying once on HTTP
    /// `401` and surfacing a second `401` as [`ProxyError::UpstreamStatus`].
    async fn send_upstream_with_retry(
        &self,
        request: &Value,
        protocol_version: Option<&str>,
    ) -> Result<UpstreamResponse, ProxyError> {
        let first_grant = self.token_cache.grant().await?;
        let first_response = self
            .send_upstream_once(&first_grant, request, protocol_version)
            .await?;
        if first_response.status != StatusCode::UNAUTHORIZED {
            return Ok(first_response);
        }

        self.token_cache
            .invalidate_if_matching(&first_grant.token)
            .await;
        let refreshed_grant = self.token_cache.grant().await?;
        let refreshed_response = self
            .send_upstream_once(&refreshed_grant, request, protocol_version)
            .await?;
        if refreshed_response.status == StatusCode::UNAUTHORIZED {
            return Err(ProxyError::UpstreamStatus {
                status: StatusCode::UNAUTHORIZED.as_u16(),
            });
        }

        Ok(refreshed_response)
    }

    /// Sends `request` once to `grant.mcp_url` bearing only `grant.token`.
    async fn send_upstream_once(
        &self,
        grant: &SyncMcpGrant,
        request: &Value,
        protocol_version: Option<&str>,
    ) -> Result<UpstreamResponse, ProxyError> {
        let mut builder = self
            .http
            .client_for(&grant.mcp_url)
            .post(&grant.mcp_url)
            .bearer_auth(grant.token.expose())
            .header(ACCEPT, "application/json, text/event-stream")
            .json(request);
        if let Some(version) = protocol_version {
            builder = builder.header(MCP_PROTOCOL_VERSION_HEADER, version);
        }
        let response = builder.send().await.map_err(ProxyError::Upstream)?;
        let status = response.status();
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let body = read_upstream_body(response, MAX_UPSTREAM_RESPONSE_BYTES).await?;

        Ok(UpstreamResponse {
            body,
            content_type,
            status,
        })
    }
}

/// Reads at most `max_bytes` from `response`.
async fn read_upstream_body(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, ProxyError> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(ProxyError::Upstream)? {
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(ProxyError::UpstreamTooLarge);
        }
        body.extend_from_slice(&chunk);
    }

    Ok(body)
}

/// Extracts a JSON-RPC payload from a plain JSON or `text/event-stream`
/// upstream response.
fn parse_upstream_json(upstream: &UpstreamResponse) -> Result<Value, ProxyError> {
    let is_sse = upstream
        .content_type
        .as_deref()
        .and_then(|value| value.split(';').next())
        .is_some_and(|media_type| media_type.trim().eq_ignore_ascii_case("text/event-stream"));
    if !is_sse {
        return serde_json::from_slice(&upstream.body).map_err(ProxyError::UpstreamBody);
    }

    let Ok(text) = std::str::from_utf8(&upstream.body) else {
        return Err(ProxyError::UpstreamSse);
    };
    let mut last_json: Option<Value> = None;
    let mut data_lines = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            flush_sse_event(&mut data_lines, &mut last_json)?;
            continue;
        }
        if let Some(payload) = line.strip_prefix("data:") {
            data_lines.push(payload.strip_prefix(' ').unwrap_or(payload));
        }
    }
    flush_sse_event(&mut data_lines, &mut last_json)?;

    last_json.ok_or(ProxyError::UpstreamSse)
}

/// Parses and records the last JSON event accumulated in `data_lines`.
fn flush_sse_event(
    data_lines: &mut Vec<&str>,
    last_json: &mut Option<Value>,
) -> Result<(), ProxyError> {
    if data_lines.is_empty() {
        return Ok(());
    }
    let joined = data_lines.join("\n");
    data_lines.clear();
    let trimmed = joined.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let parsed: Value = serde_json::from_str(trimmed).map_err(ProxyError::UpstreamBody)?;
    *last_json = Some(parsed);

    Ok(())
}

/// Axum handler for `POST /mcp`.
async fn handle_mcp_post(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    handle_mcp_request(state, headers, payload, false).await
}

/// Axum handler for `POST /mcp/readonly`.
async fn handle_readonly_mcp_post(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    handle_mcp_request(state, headers, payload, true).await
}

/// Shared handler authenticating loopback bearer tokens and dispatching
/// JSON-RPC requests in normal or read-only mode.
async fn handle_mcp_request(
    state: Arc<ProxyState>,
    headers: HeaderMap,
    payload: Result<Json<Value>, JsonRejection>,
    read_only: bool,
) -> Response {
    let expected_bearer = if read_only {
        &state.readonly_bearer
    } else {
        &state.bearer
    };
    if !matches_bearer(&headers, expected_bearer) {
        return unauthorized_response();
    }
    let Ok(Json(request)) = payload else {
        return json_response(StatusCode::BAD_REQUEST, &json!({ "error": "invalid_json" }));
    };
    let protocol_version = headers
        .get(MCP_PROTOCOL_VERSION_HEADER)
        .and_then(|value| value.to_str().ok());

    match state
        .dispatch_request(request, protocol_version, read_only)
        .await
    {
        Ok(DispatchOutcome::LocalJson(payload)) => json_response(StatusCode::OK, &payload),
        Ok(DispatchOutcome::Upstream(upstream)) => upstream_http_response(upstream),
        Err(error) => {
            tracing::warn!(error = %error, "Sync MCP proxy upstream request failed");
            json_response(
                StatusCode::BAD_GATEWAY,
                &json!({
                    "error": "upstream_unavailable",
                    "message": error.to_string(),
                }),
            )
        }
    }
}

/// Checks whether `headers` carries an `Authorization: Bearer <secret>` header
/// matching `expected` in constant time.
fn matches_bearer(headers: &HeaderMap, expected: &BearerSecret) -> bool {
    let Some(raw) = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    let Some(token) = raw
        .strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
    else {
        return false;
    };

    constant_time_eq(token.as_bytes(), expected.expose().as_bytes())
}

/// Compares two byte slices without short-circuiting on mismatched contents.
fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (lhs, rhs) in left.iter().zip(right.iter()) {
        diff |= lhs ^ rhs;
    }

    diff == 0
}

/// Converts an [`UpstreamResponse`] into an Axum HTTP response without copying
/// cookies or upstream authentication headers.
fn upstream_http_response(upstream: UpstreamResponse) -> Response {
    let mut response = Response::new(axum::body::Body::from(upstream.body));
    *response.status_mut() = upstream.status;
    if let Some(content_type) = upstream.content_type
        && let Ok(header_value) = HeaderValue::from_str(&content_type)
    {
        response.headers_mut().insert(CONTENT_TYPE, header_value);
    }

    response
}

/// Builds an HTTP `401 Unauthorized` response with `WWW-Authenticate: Bearer`.
fn unauthorized_response() -> Response {
    let mut response = json_response(
        StatusCode::UNAUTHORIZED,
        &json!({ "error": "unauthorized" }),
    );
    response
        .headers_mut()
        .insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));

    response
}

/// Serializes `value` cleanly as an `application/json` HTTP response.
fn json_response(status: StatusCode, value: &Value) -> Response {
    let bytes = serde_json::to_vec(value).unwrap_or_default();
    let mut response = Response::new(axum::body::Body::from(bytes));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

    response
}

/// Builds an MCP `tools/call` result payload flagging a tool execution error.
fn tool_error_response(id: Option<Value>, message: &str) -> Value {
    json!({
        "id": id.unwrap_or(Value::Null),
        "jsonrpc": "2.0",
        "result": {
            "content": [{
                "text": message,
                "type": "text",
            }],
            "isError": true,
        },
    })
}

/// Builds a JSON-RPC error entry for sibling batch items aborted because
/// another item in the batch targeted the held task.
fn batch_aborted_response(id: Option<Value>) -> Value {
    json!({
        "error": {
            "code": -32000,
            "message": "Batch aborted because another entry targeted the session's held Sync task.",
        },
        "id": id.unwrap_or(Value::Null),
        "jsonrpc": "2.0",
    })
}

#[cfg(test)]
#[path = "sync_mcp_proxy_test.rs"]
mod tests;
