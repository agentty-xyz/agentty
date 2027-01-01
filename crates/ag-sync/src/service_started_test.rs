//! The order of the tasks ready to take among milestones that block the same
//! one, and the reminder of the milestones that are started and unfinished.

use ag_sync_types::human_input::Forecast;
use ag_sync_types::model::TaskKind;
use ag_sync_types::worker::{MemoryPressure, WorkerReport};

use super::TaskRequest;
use super::test_support::{Harness, OWNER, failing_service, octocat};
use crate::body::WorkerNext;
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::dependency::DependencyChange;
use crate::domain::refusal::SyncError;
use crate::domain::started::{StartedMilestone, StartedMilestones};

/// Result type of the suite.
type TestResult = Result<(), SyncError>;

/// The repository of every task of the suite.
const WIDGETS: &str = "octo/widgets";

/// Returns a request for the task `title` under `milestone`, after the tasks
/// `depends_on`.
fn task(title: &str, milestone: u64, depends_on: &[u64]) -> TaskRequest {
    TaskRequest {
        acceptance_criteria: vec!["It works".to_owned()],
        brief: format!("Goal of {title}"),
        claim: false,
        depends_on: depends_on.to_vec(),
        follows_up: None,
        found_in: None,
        human_input: Some(Forecast::none()),
        kind: TaskKind::Task,
        links: Vec::new(),
        milestone,
        not_duplicates: Vec::new(),
        repository: Some(WIDGETS.to_owned()),
        session: None,
        research: ag_sync_types::research::Draft::default(),
        title: title.to_owned(),
        worker: None,
    }
}

/// Returns a harness with the open milestones 1 to `count`, in this order,
/// whose project lists [`WIDGETS`].
async fn with_milestones(count: u64) -> Result<Harness, SyncError> {
    let harness = Harness::new().await?;
    harness
        .service
        .change_repositories(
            &harness.project,
            &octocat(),
            (&[WIDGETS.to_owned()], &[]),
            None,
        )
        .await?;
    for number in 2..=count {
        harness
            .service
            .create_milestone(
                &harness.project,
                &octocat(),
                (&format!("Goal {number}"), "", &[]),
                &[],
                (None, None),
            )
            .await?;
    }

    Ok(harness)
}

/// Makes milestone `number` depend on the milestones `add`.
async fn depend(harness: &Harness, number: u64, add: Vec<u64>) -> TestResult {
    let change = DependencyChange {
        add,
        remove: Vec::new(),
    };
    harness
        .service
        .edit_milestone_dependencies(&harness.project, &octocat(), number, (change, None))
        .await?;

    Ok(())
}

/// Files `request` and returns the task's number.
async fn file(harness: &Harness, request: TaskRequest) -> Result<u64, SyncError> {
    let created = harness
        .service
        .create_task(&harness.project, &octocat(), &request)
        .await?;

    Ok(created.task.number)
}

/// Claims task `number` and returns the milestones the answer reminds of.
async fn claim(harness: &Harness, number: u64) -> Result<StartedMilestones, SyncError> {
    let granted = harness
        .service
        .claim_task(&harness.project, &octocat(), number, None, false, None)
        .await?;

    Ok(granted.others_started)
}

/// Returns the tasks under "Ready to take", and the one a worker's report
/// answers.
async fn ready(harness: &Harness) -> Result<(Vec<u64>, Option<u64>), SyncError> {
    let context = harness.service.context(&harness.project, "octocat").await?;
    let report = WorkerReport {
        cores: 8,
        disk_floor_gb: None,
        disk_free_gb: 120,
        disk_total_gb: 500,
        load_1m: 1.0,
        load_5m: 1.0,
        load_15m: 1.0,
        max_slots: 4,
        memory_pressure: MemoryPressure::Normal,
        name: "studio".to_owned(),
        pool: "home".to_owned(),
        repositories: vec![WIDGETS.to_owned()],
    };
    let next = match harness.service.report_worker(OWNER, report).await?.next {
        WorkerNext::Take(task) => Some(task.number),
        WorkerNext::NoSlots(_) | WorkerNext::NothingReady | WorkerNext::Settle(_) => None,
    };
    let numbers = context
        .board
        .unclaimed
        .iter()
        .map(|task| task.number)
        .collect();

    Ok((numbers, next))
}

#[tokio::test]
async fn milestones_that_block_the_same_one_give_their_tasks_in_their_own_order() -> TestResult {
    // Arrange: M3 and M4 block M1, and M2 blocks nothing. #2 of M4 starts the
    // longest chain, and #1 of M4 has the lowest number.
    let harness = with_milestones(4).await?;
    depend(&harness, 1, vec![3, 4]).await?;
    file(&harness, task("Cache the oven state", 4, &[])).await?;
    file(&harness, task("Add a widget export", 4, &[])).await?;
    file(&harness, task("Publish the export format", 4, &[2])).await?;
    file(&harness, task("Tune the colors", 2, &[])).await?;
    file(&harness, task("Draw the sidebar", 3, &[])).await?;
    file(&harness, task("Rename the settings", 3, &[])).await?;

    // Act
    let before = ready(&harness).await?;
    harness
        .service
        .move_milestone(&harness.project, &octocat(), 4, (Some(3), None), None)
        .await?;
    let after = ready(&harness).await?;

    // Assert
    assert_eq!(before, (vec![5, 6, 2, 1, 4], Some(5)));
    assert_eq!(after, (vec![2, 1, 5, 6, 4], Some(2)));

    Ok(())
}

#[tokio::test]
async fn a_lower_effective_position_wins_over_the_own_position() -> TestResult {
    // Arrange: M3 blocks M1, so it comes before M2, which is placed first.
    let harness = with_milestones(3).await?;
    depend(&harness, 1, vec![3]).await?;
    file(&harness, task("Tune the colors", 2, &[])).await?;
    file(&harness, task("Draw the sidebar", 3, &[])).await?;

    // Act
    let order = ready(&harness).await?;

    // Assert
    assert_eq!(order, (vec![2, 1], Some(2)));

    Ok(())
}

#[tokio::test]
async fn only_the_first_claim_of_a_milestone_names_the_other_started_ones() -> TestResult {
    // Arrange: M1 has two tasks more to take, M2 two.
    let harness = with_milestones(2).await?;
    for (title, milestone) in [
        ("Cache the oven state", 1),
        ("Add a widget export", 1),
        ("Draw the sidebar", 2),
        ("Tune the colors", 2),
    ] {
        file(&harness, task(title, milestone, &[])).await?;
    }

    // Act
    let alone = claim(&harness, 1).await?;
    harness.clock.advance(1_000);
    let second = claim(&harness, 3).await?;
    let later = claim(&harness, 4).await?;

    // Assert
    assert_eq!(alone, StartedMilestones::default());
    assert_eq!(
        second,
        StartedMilestones {
            listed: vec![StartedMilestone {
                can_start: 1,
                number: 1,
                open: 2,
                since_ms: TEST_NOW_MS,
                title: "Oven and diffs".to_owned(),
            }],
            more: 0,
        }
    );
    assert_eq!(later, StartedMilestones::default());

    Ok(())
}

#[tokio::test]
async fn a_task_created_claimed_names_the_started_milestones_and_an_unclaimed_one_none()
-> TestResult {
    // Arrange: M1 is started, and #2 is a checkpoint that can start.
    let harness = with_milestones(2).await?;
    file(&harness, task("Cache the oven state", 1, &[])).await?;
    file(
        &harness,
        TaskRequest {
            human_input: None,
            kind: TaskKind::Checkpoint,
            ..task("Plan the next oven work", 1, &[])
        },
    )
    .await?;
    claim(&harness, 1).await?;
    let create = |request: TaskRequest| {
        let service = &harness.service;
        let project = &harness.project;

        async move { service.create_task(project, &octocat(), &request).await }
    };

    // Act
    let unclaimed = create(task("Draw the sidebar", 2, &[])).await?;
    let claimed = create(TaskRequest {
        claim: true,
        ..task("Tune the colors", 2, &[])
    })
    .await?;

    // Assert
    assert_eq!(unclaimed.others_started, StartedMilestones::default());
    let named: Vec<(u64, u64, u64)> = claimed
        .others_started
        .listed
        .iter()
        .map(|milestone| (milestone.number, milestone.open, milestone.can_start))
        .collect();
    assert_eq!(named, [(1, 2, 1)]);

    Ok(())
}

#[tokio::test]
async fn a_milestone_whose_tasks_all_wait_is_not_named() -> TestResult {
    // Arrange: M1 is started and then waits on M3, so #2 cannot start.
    let harness = with_milestones(3).await?;
    file(&harness, task("Cache the oven state", 1, &[])).await?;
    file(&harness, task("Add a widget export", 1, &[])).await?;
    file(&harness, task("Draw the sidebar", 2, &[])).await?;
    claim(&harness, 1).await?;
    depend(&harness, 1, vec![3]).await?;

    // Act
    let started = claim(&harness, 3).await?;

    // Assert
    assert_eq!(started, StartedMilestones::default());

    Ok(())
}

#[tokio::test]
async fn a_store_that_does_not_answer_leaves_the_reminder_out() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;

    // Act
    let started = failing_service(None)
        .started_milestones(&harness.project, 1)
        .await;

    // Assert
    assert_eq!(started, StartedMilestones::default());

    Ok(())
}
