use axum::body::to_bytes;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::IntoResponse;
use serde_json::{Value, json};

use super::ApiError;
use crate::domain::refusal::{Refusal, SyncError};

/// Result type of the suite.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Returns the status and JSON body `error` answers.
async fn answered(error: ApiError) -> Result<(StatusCode, Value), Box<dyn std::error::Error>> {
    let response = error.into_response();
    let status = response.status();
    assert_eq!(
        response
            .headers()
            .get(header::CACHE_CONTROL)
            .map(HeaderValue::as_bytes),
        Some(b"no-store".as_slice())
    );
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .map(HeaderValue::as_bytes),
        Some(b"application/json".as_slice())
    );
    let body = to_bytes(response.into_body(), usize::MAX).await?;

    Ok((status, serde_json::from_slice(&body)?))
}

#[tokio::test]
async fn a_project_the_caller_is_no_member_of_answers_not_found() -> TestResult {
    // Arrange
    let error = ApiError::from(SyncError::Refused(Refusal::ProjectNotFound));

    // Act
    let answer = answered(error).await?;

    // Assert
    assert_eq!(answer.0, StatusCode::NOT_FOUND);
    assert_eq!(
        answer.1,
        json!({ "error": "not_found", "message": "There is no such project" })
    );

    Ok(())
}

#[tokio::test]
async fn a_missing_credential_answers_unauthorized() -> TestResult {
    // Act
    let answer = answered(ApiError::unauthorized()).await?;

    // Assert
    assert_eq!(answer.0, StatusCode::UNAUTHORIZED);
    assert_eq!(
        answer.1,
        json!({ "error": "unauthorized", "message": "The credential is missing or not valid" })
    );

    Ok(())
}

#[tokio::test]
async fn failures_and_unexpected_refusals_answer_internal_without_detail() -> TestResult {
    // Arrange
    let failures = [
        SyncError::Internal("password=hunter".into()),
        SyncError::Refused(Refusal::TaskNotFound(7)),
    ];

    for failure in failures {
        // Act
        let answer = answered(ApiError::from(failure)).await?;

        // Assert
        assert_eq!(answer.0, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            answer.1,
            json!({ "error": "internal", "message": "Something went wrong" })
        );
    }

    Ok(())
}
