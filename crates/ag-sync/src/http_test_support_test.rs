//! Drives the router in process, the way the platform and agents call it.

use std::sync::Arc;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Request, StatusCode, header};
use serde_json::Value;
use tower::ServiceExt;

use super::{SignIn, SignInAddress, router};
use crate::access::test_support::FakeAccessTokens;
use crate::service::SyncService;

/// Result type of the HTTP suites.
pub(crate) type TestResult<Value = ()> = Result<Value, Box<dyn std::error::Error>>;

/// An answer: its status, headers, and body.
pub(crate) struct Answer {
    pub(crate) body: Bytes,
    pub(crate) headers: HeaderMap,
    pub(crate) status: StatusCode,
}

impl Answer {
    /// Returns the body as JSON.
    pub(crate) fn json(&self) -> TestResult<Value> {
        Ok(serde_json::from_slice(&self.body)?)
    }

    /// Returns the header `name` as text, or an empty text.
    pub(crate) fn header(&self, name: header::HeaderName) -> &str {
        self.headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
    }
}

/// The sign-in address of the fake: the request's `Host` and the project's
/// key, or `-` when the address names none.
pub(crate) struct FakeSignInAddress;

impl SignInAddress for FakeSignInAddress {
    fn sign_in_address(&self, headers: &HeaderMap, project_key: Option<&str>) -> Option<String> {
        let host = headers.get(header::HOST)?.to_str().ok()?;

        Some(format!(
            "https://{host}/sign-in/{}",
            project_key.unwrap_or("-")
        ))
    }
}

/// Returns the router over `service`, which takes stored tokens only.
pub(crate) fn test_router(service: Arc<SyncService>) -> Router {
    router(service, None)
}

/// Returns the router over `service` with the fake signed access tokens and
/// the fake sign-in address.
pub(crate) fn test_router_with_tokens(service: Arc<SyncService>) -> Router {
    let sign_in = SignIn {
        tokens: Arc::new(FakeAccessTokens),
        address: Arc::new(FakeSignInAddress),
        routes: Router::new(),
    };

    router(service, Some(sign_in))
}

/// Sends `request` to `router` and collects the answer.
pub(crate) async fn send(router: &Router, request: Request<Body>) -> TestResult<Answer> {
    let response = router.clone().oneshot(request).await?;
    let (parts, body) = response.into_parts();

    Ok(Answer {
        body: axum::body::to_bytes(body, usize::MAX).await?,
        headers: parts.headers,
        status: parts.status,
    })
}
