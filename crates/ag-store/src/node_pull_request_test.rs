//! Stored node pull request states read back as written, and an unknown
//! one is refused.

use ag_session::NodePullRequestState;

use super::{parse_state, state_str};
use crate::DbError;

#[test]
fn every_state_reads_back_as_stored_and_an_unknown_one_is_invalid() {
    // Arrange
    let states = [
        NodePullRequestState::Publishing,
        NodePullRequestState::Pushed,
        NodePullRequestState::Open,
        NodePullRequestState::Merged,
        NodePullRequestState::Closed,
    ];

    // Act
    let read_back = states.map(|state| parse_state(state_str(state)).expect("known"));
    let unknown = parse_state("reopened");

    // Assert
    assert_eq!(read_back, states);
    assert!(matches!(unknown, Err(DbError::InvalidData { .. })));
}
