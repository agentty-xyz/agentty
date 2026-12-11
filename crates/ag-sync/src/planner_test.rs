//! The planner port and the fake that stands in for it.

use super::test_support::{FakePlanner, failure, valid_proposal};
use super::{PlanFailure, Planner, PlanningInput};
use crate::domain::refusal::SyncError;
use crate::service::test_support::{Harness, octocat};

#[test]
fn a_run_that_timed_out_says_so_without_naming_any_text() {
    // Act
    let failed = PlanFailure::timed_out();

    // Assert
    assert_eq!(failed.reason, "The planner did not answer in time");
}

#[tokio::test]
async fn the_fake_answers_its_script_in_order_then_fails_and_records_what_it_read()
-> Result<(), SyncError> {
    // Arrange
    let harness = Harness::new().await?;
    let idea = harness
        .service
        .submit_idea(&harness.project, "Add search", &octocat())
        .await?;
    let input = PlanningInput {
        access: harness.project.clone(),
        idea,
    };
    let planner = FakePlanner::answering(vec![Ok(valid_proposal()), Err(failure("No budget"))]);

    // Act
    let first = planner.plan(input.clone()).await;
    let second = planner.plan(input.clone()).await;
    let third = planner.plan(input.clone()).await;

    // Assert
    assert_eq!(first, Ok(valid_proposal()));
    assert_eq!(second, Err(failure("No budget")));
    assert_eq!(third, Err(failure("Nothing is scripted")));
    assert_eq!(planner.seen(), vec![input.clone(), input.clone(), input]);

    Ok(())
}
