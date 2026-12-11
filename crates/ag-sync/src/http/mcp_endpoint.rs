//! The MCP endpoint: `/mcp/{project_key}` and the keyless `/mcp` over
//! Streamable HTTP without sessions. The access token and the project are
//! checked here, before any MCP handling, and the request reaches the MCP
//! server with the caller in its extensions and without its `Authorization`
//! header.

use std::sync::Arc;

use ag_sync_types::limit::MAX_BODY_BYTES;
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};

use crate::access;
use crate::domain::refusal::{Refusal, SyncError};
use crate::http::AppState;
use crate::http::error::ApiError;
use crate::mcp::{McpCaller, SyncMcp};
use crate::service::SyncService;

/// The MCP server's Streamable HTTP transport.
pub(super) type McpTransport = StreamableHttpService<SyncMcp, NeverSessionManager>;

/// Returns the transport over `service`: stateless, so every request stands
/// alone and needs no session; answering plain JSON for every request that
/// sends nothing before its answer; taking bodies up to [`MAX_BODY_BYTES`];
/// and accepting any `Host`, because the public name, not loopback, reaches
/// it and the access token, not the host, authenticates the caller.
pub(super) fn transport(service: Arc<SyncService>, signs_in: bool) -> McpTransport {
    let server = SyncMcp::new(service, signs_in);
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_sse_keep_alive(None)
        .with_max_request_body_bytes(MAX_BODY_BYTES)
        .disable_allowed_hosts();

    StreamableHttpService::new(
        move || Ok(server.clone()),
        Arc::new(NeverSessionManager::default()),
        config,
    )
}

/// Serves an MCP request for the project its path names: `401` with
/// `WWW-Authenticate: Bearer` without a live access token (naming the
/// sign-in address when the request carries no credential at all), `404` when
/// the key names no project the token's account is a member of, and otherwise
/// the MCP server's answer, whose tools name the project as the account
/// asks for it.
pub(super) async fn serve(
    State(state): State<AppState>,
    Path(project_key): Path<String>,
    request: Request,
) -> Response {
    serve_project(state, Some(project_key), request).await
}

/// Serves an MCP request on the address that names no project: the same
/// credential checks, and no default project, so every tool call names its
/// own.
pub(super) async fn serve_keyless(State(state): State<AppState>, request: Request) -> Response {
    serve_project(state, None, request).await
}

/// Serves `request`, for the project `project_key` names when it is given.
async fn serve_project(
    state: AppState,
    project_key: Option<String>,
    mut request: Request,
) -> Response {
    let token = super::bearer(request.headers()).map(str::to_owned);
    let authenticated = match token {
        // A stored token never holds a dot; a signed access token always does.
        Some(token) if token.contains('.') => Ok(state.access.as_ref().and_then(|access| {
            state
                .service
                .authenticate_access_token(access.tokens.as_ref(), &token)
        })),
        Some(token) => state.service.authenticate(&token).await,
        None => Ok(None),
    };
    let auth = match authenticated {
        Ok(Some(auth)) => auth,
        Ok(None) => return challenge(&state, request.headers(), project_key.as_deref()),
        Err(error) => return ApiError::from(error).into_response(),
    };
    let project = match &project_key {
        Some(key) => {
            match state
                .service
                .project_access(auth.account.github_id, key)
                .await
            {
                Ok(project) => Some(project),
                Err(error) => return ApiError::from(error).into_response(),
            }
        }
        None => None,
    };
    if let Some(project) = &project
        && auth
            .project_key
            .as_ref()
            .is_some_and(|scoped| scoped != &project.project.key)
    {
        return ApiError::from(SyncError::from(Refusal::ProjectNotFound)).into_response();
    }
    request.headers_mut().remove(header::AUTHORIZATION);
    request.extensions_mut().insert(McpCaller {
        account: auth.account,
        project,
        project_scope: auth.project_key,
    });

    state.mcp.handle(request).await.map(Body::new)
}

/// Returns the `401` that asks for an access token. A request that carried
/// no credential also learns where to sign in, so a client starts its
/// browser sign-in; one that carried any, however wrong, gets the plain
/// challenge, so a configuration with a token never opens a browser.
fn challenge(state: &AppState, headers: &HeaderMap, project_key: Option<&str>) -> Response {
    let value = if headers.contains_key(header::AUTHORIZATION) {
        None
    } else {
        state
            .access
            .as_ref()
            .filter(|_| project_key.is_none_or(access::is_project_key))
            .and_then(|access| access.address.sign_in_address(headers, project_key))
            .and_then(|url| {
                HeaderValue::from_str(&format!("Bearer resource_metadata=\"{url}\"")).ok()
            })
    };
    let mut response = ApiError::unauthorized().into_response();
    response.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        value.unwrap_or_else(|| HeaderValue::from_static("Bearer")),
    );

    response
}

#[cfg(test)]
#[path = "mcp_endpoint_test.rs"]
mod tests;
