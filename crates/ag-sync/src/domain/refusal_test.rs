use ag_sync_types::human_input::{When, required_message};

use crate::BoxError;
use crate::domain::refusal::{Gated, Refusal, SyncError};

#[test]
fn errors_wrap_refusals_and_failures() {
    // Arrange
    let refusal = Refusal::invalid("title must be 1 to 200 characters");
    let failure: BoxError = "store is unavailable".into();

    // Act
    let refused = SyncError::from(refusal.clone());
    let failed = SyncError::from(failure);

    // Assert
    assert!(matches!(refused, SyncError::Refused(inner) if inner == refusal));
    assert!(
        matches!(failed, SyncError::Internal(error) if error.to_string() == "store is unavailable")
    );
}

#[test]
fn a_task_of_a_call_names_its_position_only_on_an_invalid_value() {
    // Arrange
    let invalid = Refusal::invalid("title must be 1 to 200 characters");
    let other = Refusal::TaskNotFound(3);

    // Act
    let named = invalid.at(2);
    let unchanged = other.clone().at(2);

    // Assert
    assert_eq!(
        named,
        Refusal::invalid("@2: title must be 1 to 200 characters")
    );
    assert_eq!(unchanged, other);
}

#[test]
fn a_gated_refusal_names_the_input_and_the_page_to_answer_it_on() {
    // Arrange
    let gated = Gated {
        number: 3,
        project: "acme".to_owned(),
        what: "Which repository?".to_owned(),
        when: When::BeforeStart,
        work: None,
    };

    // Act
    let message = gated.message("/projects/acme/tasks/3");

    // Assert
    assert_eq!(
        message,
        required_message(
            3,
            "Which repository?",
            When::BeforeStart,
            "/projects/acme/tasks/3"
        )
    );
    assert!(message.contains("/projects/acme/tasks/3"));
    assert!(message.contains("Which repository?"));
}
