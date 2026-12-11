//! A milestone's dependencies: stored when it is created, changed and
//! logged on the dependent, refused whole by the rules, a cycle refused
//! through any milestone, and read with each milestone.

use ag_sync_types::model::{EventKind, MilestoneStatus, RoadmapScope};
use ag_sync_types::roadmap::RoadmapLimits;

use super::support_test::{
    TestResult, admin, at, key, new_milestone, new_task_in, owned, project, seed_project,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::dependency::DependencyChange;
use crate::domain::milestone::Milestone;
use crate::domain::refusal::{Refusal, SyncError};
use crate::service::test_support::OWNER;
use crate::store::{MilestoneLimits, NewMilestone, Seed, Store};

/// What an event names and records: its milestone, kind, body, and session.
type Logged = (Option<u64>, EventKind, Option<String>, Option<String>);

/// Creates milestones titled `titles` in order, numbered from 1.
async fn create_milestones(store: &dyn Store, titles: &[&str]) -> TestResult {
    for title in titles {
        store
            .create_milestone(&key()?, new_milestone(title)?)
            .await?;
    }

    Ok(())
}

/// Returns a new milestone titled `title` that depends on `depends_on`.
fn depending(title: &str, depends_on: &[u64]) -> TestResult<NewMilestone> {
    Ok(NewMilestone {
        depends_on: depends_on.to_vec(),
        ..new_milestone(title)?
    })
}

/// Returns what `result` was refused for, or `None` when it passed or
/// failed otherwise.
fn refusal<Value>(result: Result<Value, SyncError>) -> Option<Refusal> {
    match result {
        Err(SyncError::Refused(refusal)) => Some(refusal),
        _ => None,
    }
}

/// Returns the change that adds `add` and removes `remove`.
fn change(add: &[u64], remove: &[u64]) -> DependencyChange {
    DependencyChange {
        add: add.to_vec(),
        remove: remove.to_vec(),
    }
}

/// Changes milestone `number`'s dependencies by `add` and `remove` as the
/// administrator in the session `planner`.
async fn edit(
    store: &dyn Store,
    number: u64,
    add: &[u64],
    remove: &[u64],
) -> Result<Milestone, SyncError> {
    store
        .change_milestone_dependencies(
            &key()?,
            number,
            change(add, remove),
            &admin(),
            Some("planner".to_owned()),
            TEST_NOW_MS,
        )
        .await
}

pub(crate) async fn a_milestone_is_created_with_its_dependencies_in_one_step(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    create_milestones(store, &["Relay", "Search", "Dropped"]).await?;
    store
        .close_milestone(
            &key()?,
            2,
            (MilestoneStatus::Done, None),
            &admin(),
            TEST_NOW_MS,
        )
        .await?;
    store
        .close_milestone(
            &key()?,
            3,
            (MilestoneStatus::Canceled, None),
            &admin(),
            TEST_NOW_MS,
        )
        .await?;
    let before = store.changes(&key()?, 0, 50).await?.latest_seq;

    // Act
    let created = store
        .create_milestone(&key()?, depending("Release", &[2, 1, 2])?)
        .await?;
    let canceled = store
        .create_milestone(&key()?, depending("Late", &[3])?)
        .await;
    let unknown = store
        .create_milestone(&key()?, depending("Lost", &[9])?)
        .await;
    let itself = store
        .create_milestone(&key()?, depending("Loop", &[5])?)
        .await;
    let next = store
        .create_milestone(&key()?, new_milestone("Next")?)
        .await?;
    let changes = store.changes(&key()?, before, 50).await?;

    // Assert
    assert_eq!(created.number, 4);
    assert_eq!(created.depends_on, [1, 2]);
    assert_eq!(
        refusal(canceled),
        Some(Refusal::Invalid(
            "depends_on names M3, which is canceled: depend on the milestone that replaces it"
                .to_owned()
        ))
    );
    assert_eq!(
        refusal(unknown),
        Some(Refusal::Invalid(
            "depends_on names M9, which is no milestone of the project".to_owned()
        ))
    );
    assert_eq!(
        refusal(itself),
        Some(Refusal::Invalid(
            "depends_on names M5, the milestone itself".to_owned()
        ))
    );
    assert_eq!(next.number, 5, "a refused creation takes no number");
    let kinds: Vec<(Option<u64>, EventKind)> = changes
        .events
        .iter()
        .map(|event| (event.milestone, event.kind))
        .collect();
    assert_eq!(
        kinds,
        [
            (Some(4), EventKind::MilestoneCreated),
            (Some(5), EventKind::MilestoneCreated),
        ]
    );

    Ok(())
}

pub(crate) async fn dependencies_are_changed_and_logged_on_the_dependent(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    create_milestones(store, &["Relay", "Search", "Docs", "Release"]).await?;
    store.create_task(&key()?, new_task_in("Ship", 4)?).await?;
    let before = store.changes(&key()?, 0, 50).await?.latest_seq;

    // Act
    let added = edit(store, 4, &[3, 1], &[]).await?;
    let swapped = edit(store, 4, &[2, 3], &[1, 7]).await?;
    let unchanged = edit(store, 4, &[3], &[1]).await?;
    let changes = store.changes(&key()?, before, 50).await?;
    let view = store
        .milestone(&key()?, 3, MilestoneLimits::ANSWER, at(0))
        .await?;
    let release = store
        .milestone(&key()?, 4, MilestoneLimits::ANSWER, at(0))
        .await?;
    let listed = store.milestones(&key()?).await?;
    let read = store
        .roadmap(
            &key()?,
            RoadmapScope::All,
            None,
            RoadmapLimits::ANSWER,
            at(0),
        )
        .await?;

    // Assert
    assert_eq!(added.depends_on, [1, 3]);
    assert_eq!(swapped.depends_on, [2, 3]);
    assert_eq!(unchanged.depends_on, [2, 3]);
    let logged: Vec<Logged> = changes
        .events
        .iter()
        .map(|event| {
            (
                event.milestone,
                event.kind,
                event.body.clone(),
                event.session.clone(),
            )
        })
        .collect();
    let planner = || Some("planner".to_owned());
    assert_eq!(
        logged,
        [
            (
                Some(4),
                EventKind::MilestoneDependencyAdded,
                Some("M1".to_owned()),
                planner()
            ),
            (
                Some(4),
                EventKind::MilestoneDependencyAdded,
                Some("M3".to_owned()),
                planner()
            ),
            (
                Some(4),
                EventKind::MilestoneDependencyRemoved,
                Some("M1".to_owned()),
                planner()
            ),
            (
                Some(4),
                EventKind::MilestoneDependencyAdded,
                Some("M2".to_owned()),
                planner()
            ),
        ],
        "only the dependent is named, removes first, and a change that changes nothing appends \
         nothing"
    );
    let numbers = |milestones: &[Milestone]| -> Vec<u64> {
        milestones
            .iter()
            .map(|milestone| milestone.number)
            .collect()
    };
    assert_eq!(view.dependencies.len(), 0);
    assert_eq!(numbers(&view.dependents), [4]);
    assert_eq!(numbers(&release.dependencies), [2, 3]);
    assert_eq!(release.dependents.len(), 0);
    assert_eq!(release.entry.milestone.depends_on, [2, 3]);
    assert_eq!(listed[3].depends_on, [2, 3]);
    assert_eq!(read.milestones[3].depends_on, [2, 3]);
    assert_eq!(read.milestones[0].depends_on.len(), 0);

    Ok(())
}

pub(crate) async fn a_refused_milestone_dependency_change_changes_nothing(
    store: &dyn Store,
) -> TestResult {
    // Arrange: M1 depends on M2, which depends on M3; M2 is done and M4
    // canceled.
    seed_project(store).await?;
    create_milestones(store, &["Relay", "Search", "Docs", "Dropped", "Shipped"]).await?;
    edit(store, 1, &[2], &[]).await?;
    edit(store, 2, &[3], &[]).await?;
    store
        .close_milestone(
            &key()?,
            2,
            (MilestoneStatus::Done, None),
            &admin(),
            TEST_NOW_MS,
        )
        .await?;
    store
        .close_milestone(
            &key()?,
            4,
            (MilestoneStatus::Canceled, None),
            &admin(),
            TEST_NOW_MS,
        )
        .await?;
    store
        .close_milestone(
            &key()?,
            5,
            (MilestoneStatus::Done, None),
            &admin(),
            TEST_NOW_MS,
        )
        .await?;
    let before = store.changes(&key()?, 0, 50).await?.latest_seq;

    // Act
    let through_closed = edit(store, 3, &[1], &[]).await;
    let closed = edit(store, 5, &[3], &[]).await;
    let itself = edit(store, 3, &[3], &[]).await;
    let canceled = edit(store, 3, &[4], &[]).await;
    let unknown = edit(store, 3, &[9], &[]).await;
    let both = edit(store, 3, &[1], &[1]).await;
    let missing = edit(store, 9, &[1], &[]).await;
    let after = store.changes(&key()?, before, 50).await?;
    let docs = store.milestones(&key()?).await?;

    // Assert
    assert_eq!(
        refusal(through_closed),
        Some(Refusal::DependencyCycle(
            "M3 cannot depend on M1: M1 already depends on M3 through M2".to_owned()
        )),
        "a closed milestone can reopen, so the search passes it"
    );
    assert_eq!(
        refusal(closed),
        Some(Refusal::MilestoneClosed {
            number: 5,
            status: MilestoneStatus::Done,
        })
    );
    assert_eq!(
        refusal(itself),
        Some(Refusal::Invalid(
            "add names M3, the milestone itself".to_owned()
        ))
    );
    assert_eq!(
        refusal(canceled),
        Some(Refusal::Invalid(
            "add names M4, which is canceled: depend on the milestone that replaces it".to_owned()
        ))
    );
    assert_eq!(
        refusal(unknown),
        Some(Refusal::Invalid(
            "add names M9, which is no milestone of the project".to_owned()
        ))
    );
    assert_eq!(
        refusal(both),
        Some(Refusal::Invalid("add and remove both name M1".to_owned()))
    );
    assert_eq!(refusal(missing), Some(Refusal::MilestoneNotFound(9)));
    assert_eq!(after.events.len(), 0);
    assert_eq!(docs[2].depends_on.len(), 0);

    Ok(())
}

pub(crate) async fn a_milestone_names_only_its_own_projects_milestones(
    store: &dyn Store,
) -> TestResult {
    // Arrange: another project of the account has milestones 1 to 3.
    seed_project(store).await?;
    let other = owned("other", OWNER)?;
    store
        .create_project(project("other")?, Seed::default())
        .await?;
    for title in ["A", "B", "C"] {
        store
            .create_milestone(&other, new_milestone(title)?)
            .await?;
    }
    create_milestones(store, &["Relay"]).await?;

    // Act
    let refused = edit(store, 1, &[3], &[]).await;
    let created = store
        .create_milestone(&other, depending("D", &[1, 3])?)
        .await?;
    let read = store
        .milestone(&key()?, 1, MilestoneLimits::ANSWER, at(0))
        .await?;

    // Assert
    assert_eq!(
        refusal(refused),
        Some(Refusal::Invalid(
            "add names M3, which is no milestone of the project".to_owned()
        ))
    );
    assert_eq!(created.depends_on, [1, 3]);
    assert!(
        read.dependents.is_empty(),
        "the other project's M4 is not ours"
    );

    Ok(())
}
