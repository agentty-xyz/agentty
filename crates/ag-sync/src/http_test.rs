use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header};
use serde_json::json;

use super::bearer;
use super::test_support::{TestResult, send, test_router};
use crate::service::test_support::failing_service;

#[tokio::test]
async fn the_probe_answers_without_a_credential() -> TestResult {
    // Arrange
    let router = test_router(failing_service(None));

    // Act
    let answer = send(&router, Request::get("/healthz").body(Body::empty())?).await?;

    // Assert
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.body, "ok");

    Ok(())
}

#[tokio::test]
async fn an_unknown_path_answers_the_error_body() -> TestResult {
    // Arrange
    let router = test_router(failing_service(None));

    // Act
    let answer = send(&router, Request::get("/").body(Body::empty())?).await?;

    // Assert
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    assert_eq!(
        answer.json()?,
        json!({ "error": "not_found", "message": "There is no such resource" })
    );
    assert_eq!(answer.header(header::CACHE_CONTROL), "no-store");

    Ok(())
}

#[test]
fn bearer_reads_only_a_bearer_credential() -> TestResult {
    // Arrange
    let cases: [(Option<HeaderValue>, Option<&str>); 6] = [
        (None, None),
        (
            Some(HeaderValue::from_static("Bearer secret")),
            Some("secret"),
        ),
        (
            Some(HeaderValue::from_static("bearer secret")),
            Some("secret"),
        ),
        (Some(HeaderValue::from_static("Basic secret")), None),
        (Some(HeaderValue::from_static("Bearer")), None),
        (Some(HeaderValue::from_static("Bearer ")), None),
    ];
    let mut opaque = HeaderMap::new();
    opaque.insert(
        header::AUTHORIZATION,
        HeaderValue::from_bytes(b"Bearer \xff")?,
    );

    for (value, expected) in cases {
        let mut headers = HeaderMap::new();
        if let Some(value) = value {
            headers.insert(header::AUTHORIZATION, value);
        }

        // Act
        let credential = bearer(&headers);

        // Assert
        assert_eq!(credential, expected);
    }
    assert_eq!(bearer(&opaque), None);

    Ok(())
}
