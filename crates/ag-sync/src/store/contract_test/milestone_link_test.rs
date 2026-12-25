//! The latest link of each held task that a milestone's read answers.

use ag_sync_types::model::TaskLink;

use super::link_test::{change, link};
use super::support_test::{
    TestResult, admin, at, cancellation, claim, create_tasks, key, new_milestone, new_task_in, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::service::test_support::octocat;
use crate::store::{MilestoneLimits, MilestoneView, Store};

/// Returns the number and the link of each task of `view`, in its order.
fn links(view: &MilestoneView) -> Vec<(u64, Option<TaskLink>)> {
    view.tasks
        .iter()
        .map(|entry| (entry.task.number, entry.link.clone()))
        .collect()
}

pub(crate) async fn a_milestones_held_tasks_answer_their_latest_link(
    store: &dyn Store,
) -> TestResult {
    // Arrange: #5 is canceled while held, and #6 is another milestone's.
    seed(store).await?;
    create_tasks(
        store,
        &["Unclaimed", "Two links", "No link", "One link", "Closed"],
    )
    .await?;
    store
        .create_milestone(&key()?, new_milestone("Later")?)
        .await?;
    store
        .create_task(&key()?, new_task_in("Elsewhere", 2)?)
        .await?;
    for (number, targets) in [
        (1, vec!["unclaimed"]),
        (2, vec!["older", "newer"]),
        (4, vec!["only"]),
        (5, vec!["closed"]),
        (6, vec!["elsewhere"]),
    ] {
        let added = targets
            .into_iter()
            .map(|target| link(None, target))
            .collect();
        change(store, number, added, &[]).await?;
    }
    for number in 2..=6 {
        let request = claim(octocat(), &format!("clm_{number}"), at(0), false)?;
        store.claim_task(&key()?, number, request).await?;
    }
    store
        .cancel_task(&key()?, 5, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    let first_two = MilestoneLimits {
        tasks: 2,
        ..MilestoneLimits::ANSWER
    };

    // Act
    let whole = store
        .milestone(&key()?, 1, MilestoneLimits::ANSWER, at(0))
        .await?;
    let limited = store.milestone(&key()?, 1, first_two, at(0)).await?;

    // Assert
    assert_eq!(
        links(&whole),
        [
            (1, None),
            (2, Some(link(None, "newer"))),
            (3, None),
            (4, Some(link(None, "only"))),
            (5, None),
        ],
        "only a held task answers its latest link"
    );
    assert_eq!(
        links(&limited),
        [(1, None), (2, Some(link(None, "newer")))],
        "the limit keeps the order and the links"
    );
    assert_eq!(limited.more_tasks, 3);

    Ok(())
}
