//! The failure boundary of the endpoint: every refusal and failure becomes a
//! `{ "error", "message" }` body with a safe message, and internal failures
//! are logged, never answered.

use ag_sync_types::error::{ERROR_INTERNAL, ERROR_NOT_FOUND, ERROR_UNAUTHORIZED, ErrorBody};
use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

use crate::domain::refusal::{Refusal, SyncError};

/// The message of every internal failure.
const INTERNAL_MESSAGE: &str = "Something went wrong";

/// A failed request: its status and the body it answers.
#[derive(Debug, Eq, PartialEq)]
pub struct ApiError {
    code: &'static str,
    message: String,
    status: StatusCode,
}

impl ApiError {
    /// A missing, malformed, or wrong credential.
    pub(crate) fn unauthorized() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            ERROR_UNAUTHORIZED,
            "The credential is missing or not valid",
        )
    }

    /// An unknown resource, described by `message`.
    pub fn not_found(message: &str) -> Self {
        Self::new(StatusCode::NOT_FOUND, ERROR_NOT_FOUND, message)
    }

    /// A failure the caller cannot fix, which carries no detail.
    pub(crate) fn internal() -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            ERROR_INTERNAL,
            INTERNAL_MESSAGE,
        )
    }

    fn new(status: StatusCode, code: &'static str, message: &str) -> Self {
        Self {
            code,
            message: message.to_owned(),
            status,
        }
    }
}

impl From<SyncError> for ApiError {
    /// Answers a project the caller is no member of as `404`. The endpoint
    /// reads nothing else that a rule can refuse, so any other refusal is
    /// a failure of the endpoint and answers as one.
    fn from(error: SyncError) -> Self {
        match error {
            SyncError::Refused(Refusal::ProjectNotFound) => {
                Self::not_found("There is no such project")
            }
            SyncError::Refused(refusal) => {
                tracing::error!(?refusal, "request refused unexpectedly");

                Self::internal()
            }
            SyncError::Internal(error) => {
                tracing::error!(%error, "request failed");

                Self::internal()
            }
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code) = (self.status.as_u16(), self.code);
        if self.status.is_client_error() {
            tracing::info!(status, code, "request refused");
        }
        let body = ErrorBody {
            error: self.code.to_owned(),
            message: self.message,
        };
        let mut response = (self.status, Json(body)).into_response();
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));

        response
    }
}

#[cfg(test)]
#[path = "error_test.rs"]
mod tests;
