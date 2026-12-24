//! A milestone's usage: the totals of its tasks added up, whatever their
//! state, with how many of all its tasks reported each figure.

use ag_sync_types::usage::{MilestoneTotal, MilestoneUsage, Total, Totals};

use super::invitation_test::as_member;
use super::support_test::{
    STRANGER, TestResult, admin, cancellation, key, new_milestone, new_task, new_task_in, owned,
};
use super::usage_test::{full, refused, send, shared, tokens};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::refusal::Refusal;
use crate::service::test_support::{hubot, octocat};
use crate::store::Store;

pub(crate) async fn a_milestones_usage_is_the_sum_of_its_tasks_totals_with_their_coverage(
    store: &dyn Store,
) -> TestResult {
    // Arrange: #1 has three sources, the canceled #2 one, #3 none, and #4 is
    // another milestone's.
    shared(store).await?;
    store.create_task(&key()?, new_task("Three")?).await?;
    store
        .create_milestone(&key()?, new_milestone("Later")?)
        .await?;
    store.create_task(&key()?, new_task_in("Four", 2)?).await?;
    let unreported = store.milestone_usage(&key()?, 1).await?;
    for (number, account, report) in [
        (1, octocat(), full("run-1")),
        (1, octocat(), tokens("run-2", 7)),
        (1, hubot(), tokens("run-1", 5)),
        (2, octocat(), tokens("run-1", 0)),
        (4, octocat(), tokens("run-1", 40)),
    ] {
        send(store, number, &account, report, TEST_NOW_MS).await?;
    }
    store
        .cancel_task(&key()?, 2, &cancellation(), &octocat(), TEST_NOW_MS)
        .await?;

    // Act: read, then again after #4 moved in and a report of #2 went.
    let usage = store.milestone_usage(&as_member(STRANGER)?, 1).await?;
    let mut task_sums = Vec::new();
    for number in 1..=3 {
        let totals = Totals::of(&store.task_usage(&key()?, number).await?);
        task_sums.push(totals.input_tokens.map(|total| total.sum));
    }
    store
        .set_task_milestone(&key()?, 4, 1, &admin(), TEST_NOW_MS)
        .await?;
    store
        .remove_usage(&key()?, 2, (octocat().github_id, "run-1"))
        .await?;
    let moved = store.milestone_usage(&key()?, 1).await?;
    let left = store.milestone_usage(&key()?, 2).await?;

    // Assert
    let once = |sum| {
        Some(MilestoneTotal {
            tasks: 1,
            total: Total {
                estimated: 1,
                sources: 1,
                sum,
                unstated: 0,
            },
        })
    };
    let input = |sum, sources| {
        Some(MilestoneTotal {
            tasks: 2,
            total: Total {
                estimated: 1,
                sources,
                sum,
                unstated: sources - 1,
            },
        })
    };
    let expected = MilestoneUsage {
        active_seconds: once(1),
        cached_input_tokens: once(0),
        cpu_seconds: once(2),
        input_tokens: input(1_000_000_000_012, 4),
        memory_gb_seconds: once(1_000_000_000),
        output_tokens: once(4),
        tasks: 3,
    };
    assert_eq!(unreported, MilestoneUsage::of(3, []));
    assert_eq!(usage, expected);
    assert_eq!(task_sums, [Some(1_000_000_000_012), Some(0), None]);
    assert_eq!(
        moved,
        MilestoneUsage {
            input_tokens: input(1_000_000_000_052, 4),
            tasks: 4,
            ..expected
        }
    );
    assert_eq!(left, MilestoneUsage::default());

    Ok(())
}

pub(crate) async fn a_milestones_usage_needs_a_milestone_of_the_project_and_a_member(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    shared(store).await?;
    let outsider = as_member(STRANGER + 1)?;
    let missing = owned("missing", octocat().github_id)?;

    for (project, number, refusal) in [
        (key()?, 9, Refusal::MilestoneNotFound(9)),
        (outsider, 1, Refusal::ProjectNotFound),
        (missing, 1, Refusal::ProjectNotFound),
    ] {
        // Act
        let read = store.milestone_usage(&project, number).await;

        // Assert
        assert!(refused(&read, &refusal), "{read:?}");
    }

    Ok(())
}
