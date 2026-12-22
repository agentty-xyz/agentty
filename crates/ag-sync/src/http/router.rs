//! The router of the HTTP surface: the liveness probe and the MCP endpoint
//! agents call.

use std::sync::Arc;

use ag_sync_types::limit::MAX_BODY_BYTES;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderMap, Method, header};
use axum::middleware::Next;
use axum::response::Response;
use axum::routing::{any, get};
use axum::{Router, middleware};

use super::error::ApiError;
use super::mcp_endpoint;
use crate::access::AccessTokens;
use crate::service::SyncService;

/// Liveness probe, answered without a credential.
pub const HEALTH_PATH: &str = "/healthz";

/// MCP endpoint of one project.
pub const MCP_ROUTE: &str = "/mcp/{project_key}";

/// MCP endpoint that names no project: every call names its own.
pub const MCP_KEYLESS_ROUTE: &str = "/mcp";

/// The port that tells a client without a credential where to sign in.
pub trait SignInAddress: Send + Sync {
    /// Returns the address a request that carried no credential is told to
    /// sign in at, for the MCP address of `project_key`, which is a valid
    /// key, or, when none is given, the one that names no project, as the
    /// request reached it; or `None` when there is none.
    fn sign_in_address(&self, headers: &HeaderMap, project_key: Option<&str>) -> Option<String>;
}

/// What a host adds to the MCP endpoint's sign-in: the verifier of the
/// access tokens it signs, the address a client signs in at, and the routes
/// that serve what that address points to.
pub struct SignIn {
    /// Verifies signed access tokens.
    pub tokens: Arc<dyn AccessTokens>,
    /// Names the sign-in address of a request that carried no credential.
    pub address: Arc<dyn SignInAddress>,
    /// The routes the host serves beside the endpoint.
    pub routes: Router,
}

/// What the endpoint's sign-in needs of a host: the verifier and the address.
#[derive(Clone)]
pub(crate) struct Access {
    pub(super) address: Arc<dyn SignInAddress>,
    pub(super) tokens: Arc<dyn AccessTokens>,
}

/// What every handler shares.
#[derive(Clone)]
pub(crate) struct AppState {
    /// The verifier of signed access tokens and the sign-in address; none
    /// accepts stored tokens only.
    pub(super) access: Option<Access>,
    pub(super) mcp: mcp_endpoint::McpTransport,
    pub(super) service: Arc<SyncService>,
}

/// Returns the service's router: the probe and the MCP endpoint behind
/// stored tokens and, when `sign_in` is given, the access tokens it verifies,
/// with its routes. Every route takes a body of at most [`MAX_BODY_BYTES`].
pub fn router(service: Arc<SyncService>, sign_in: Option<SignIn>) -> Router {
    let (access, routes) = match sign_in {
        Some(SignIn {
            tokens,
            address,
            routes,
        }) => (Some(Access { address, tokens }), routes),
        None => (None, Router::new()),
    };
    let with_sign_in = access.is_some();
    let state = AppState {
        access,
        mcp: mcp_endpoint::transport(Arc::clone(&service), with_sign_in),
        service,
    };

    Router::new()
        .route(HEALTH_PATH, get(health))
        .route(MCP_ROUTE, any(mcp_endpoint::serve))
        .route(MCP_KEYLESS_ROUTE, any(mcp_endpoint::serve_keyless))
        .fallback(not_found)
        .with_state(state.clone())
        .merge(routes)
        .layer(middleware::from_fn_with_state(
            state,
            wake_notices_after_write,
        ))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
}

/// Wakes the workers that send notices after a request that may have written
/// and succeeded: any but a `GET` or `HEAD`, which includes every MCP call. The
/// workers read what changed themselves, so a call that wrote nothing costs
/// them a few reads, each of which loads every project on `SQLite`.
async fn wake_notices_after_write(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let reads = matches!(*request.method(), Method::GET | Method::HEAD);
    let response = next.run(request).await;
    if !reads && response.status().is_success() {
        state.service.wake_notices();
    }

    response
}

/// Answers the liveness probe.
async fn health() -> &'static str {
    "ok"
}

/// Answers a path no route serves.
async fn not_found() -> ApiError {
    ApiError::not_found("There is no such resource")
}

/// Returns the credential of an `Authorization: Bearer` header, whose scheme
/// is case-insensitive, or `None` when the request carries none.
pub(crate) fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, credential) = value.split_once(' ')?;

    (scheme.eq_ignore_ascii_case("bearer") && !credential.is_empty()).then_some(credential)
}
