use ag_sync_types::limit::CLOSING_CHECK_QUIET_MS;

use crate::domain::empty_milestone::{EmptyMilestone, LatestClosed, Why};

/// Returns a milestone with criteria whose latest task to close, a done one,
/// closed at 100, and which has been quiet since 150.
fn emptied() -> EmptyMilestone {
    EmptyMilestone {
        any_done: true,
        created_by: "octocat".to_owned(),
        has_criteria: true,
        latest_closed: Some(LatestClosed {
            at_ms: 100,
            is_check: false,
            number: 7,
        }),
        number: 4,
        position: 1,
        quiet_since_ms: 150,
        reopened_at_ms: None,
        title: "Ship".to_owned(),
    }
}

#[test]
fn a_milestone_is_open_for_the_first_reason_that_applies() {
    // Arrange: each milestone has every trait of the ones after it.
    let missing = EmptyMilestone {
        reopened_at_ms: Some(99),
        ..emptied()
    };
    let no_criteria = EmptyMilestone {
        has_criteria: false,
        ..missing.clone()
    };
    let all_canceled = EmptyMilestone {
        any_done: false,
        ..no_criteria.clone()
    };
    let check_ended = EmptyMilestone {
        latest_closed: Some(LatestClosed {
            at_ms: 100,
            is_check: true,
            number: 7,
        }),
        ..all_canceled.clone()
    };
    let reopened = EmptyMilestone {
        reopened_at_ms: Some(100),
        ..check_ended.clone()
    };
    let no_task = EmptyMilestone {
        latest_closed: None,
        ..reopened.clone()
    };

    // Act
    let reasons = [
        &no_task,
        &reopened,
        &check_ended,
        &all_canceled,
        &no_criteria,
        &missing,
    ]
    .map(EmptyMilestone::why);

    // Assert
    assert_eq!(
        reasons,
        [
            Why::NoTask,
            Why::Reopened,
            Why::CheckEnded(7),
            Why::AllCanceled,
            Why::NoCriteria,
            Why::CheckMissing {
                due_at_ms: 150 + CLOSING_CHECK_QUIET_MS
            },
        ]
    );
}

#[test]
fn only_a_milestone_that_misses_its_check_gets_one() {
    // Arrange
    let missing = emptied();
    let reopened = EmptyMilestone {
        reopened_at_ms: Some(120),
        ..emptied()
    };

    // Act
    let times = [missing.check_at_ms(), reopened.check_at_ms()];

    // Assert
    assert_eq!(times, [Some(150 + CLOSING_CHECK_QUIET_MS), None]);
}
