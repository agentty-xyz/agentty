use serde_json::json;

use crate::error::{
    ERROR_ALREADY_MEMBER, ERROR_ALWAYS_ASKS, ERROR_CLAIM_LOST, ERROR_DEPENDENCY_CYCLE,
    ERROR_HUMAN_INPUT_REQUIRED, ERROR_IDEA_LIMIT, ERROR_IDEA_NOT_PROPOSED, ERROR_INTERNAL,
    ERROR_INVALID_REQUEST, ERROR_LIMIT_REACHED, ERROR_METHOD_NOT_ALLOWED, ERROR_MILESTONE_CLOSED,
    ERROR_MILESTONE_OPEN, ERROR_MILESTONE_REQUIRED, ERROR_NO_HUMAN_INPUT, ERROR_NOT_FOUND,
    ERROR_NOT_OWNER, ERROR_OWNER_CANNOT_LEAVE, ERROR_PAYLOAD_TOO_LARGE, ERROR_PLANNING_OFF,
    ERROR_PROJECT_EXISTS, ERROR_TASK_CLOSED, ERROR_TASK_IN_PROGRESS, ERROR_TASK_UNCLAIMED,
    ERROR_UNAUTHORIZED, ERROR_WORKER_ONLINE, ErrorBody,
};

/// Result type for tests.
type TestResult = Result<(), serde_json::Error>;

#[test]
fn error_codes_are_stable() {
    // Arrange
    let codes = [
        ERROR_UNAUTHORIZED,
        ERROR_NOT_FOUND,
        ERROR_METHOD_NOT_ALLOWED,
        ERROR_PROJECT_EXISTS,
        ERROR_TASK_CLOSED,
        ERROR_TASK_UNCLAIMED,
        ERROR_TASK_IN_PROGRESS,
        ERROR_CLAIM_LOST,
        ERROR_MILESTONE_CLOSED,
        ERROR_MILESTONE_OPEN,
        ERROR_MILESTONE_REQUIRED,
        ERROR_DEPENDENCY_CYCLE,
        ERROR_NO_HUMAN_INPUT,
        ERROR_HUMAN_INPUT_REQUIRED,
        ERROR_PAYLOAD_TOO_LARGE,
        ERROR_INVALID_REQUEST,
        ERROR_NOT_OWNER,
        ERROR_ALREADY_MEMBER,
        ERROR_LIMIT_REACHED,
        ERROR_OWNER_CANNOT_LEAVE,
        ERROR_ALWAYS_ASKS,
        ERROR_IDEA_LIMIT,
        ERROR_IDEA_NOT_PROPOSED,
        ERROR_PLANNING_OFF,
        ERROR_WORKER_ONLINE,
        ERROR_INTERNAL,
    ];

    // Act
    let joined = codes.join(",");

    // Assert
    assert_eq!(
        joined,
        "unauthorized,not_found,method_not_allowed,project_exists,task_closed,task_unclaimed,\
         task_in_progress,claim_lost,milestone_closed,milestone_open,milestone_required,\
         dependency_cycle,no_human_input,human_input_required,payload_too_large,invalid_request,\
         not_owner,already_member,limit_reached,owner_cannot_leave,always_asks,idea_limit,\
         idea_not_proposed,planning_off,worker_online,internal"
    );
}

#[test]
fn an_error_body_has_stable_json() -> TestResult {
    // Arrange
    let error = ErrorBody {
        error: ERROR_NOT_FOUND.to_owned(),
        message: "There is no such project".to_owned(),
    };

    // Act
    let value = serde_json::to_value(&error)?;

    // Assert
    assert_eq!(
        value,
        json!({ "error": "not_found", "message": "There is no such project" })
    );
    assert_eq!(serde_json::from_value::<ErrorBody>(value)?, error);

    Ok(())
}

#[test]
fn an_error_body_serializes_to_exact_bytes() -> TestResult {
    // Arrange
    let error = ErrorBody {
        error: ERROR_NOT_FOUND.to_owned(),
        message: "There is no such project".to_owned(),
    };

    // Act
    let bytes = serde_json::to_string(&error)?;

    // Assert
    assert_eq!(
        bytes,
        r#"{"error":"not_found","message":"There is no such project"}"#
    );

    Ok(())
}
