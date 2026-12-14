//! Changes that race: the project's lock lets exactly one of them decide
//! at a time.

use ag_sync_types::milestone::Placement;
use ag_sync_types::model::EventKind;
use futures_util::future::join_all;

use super::support_test::{
    RELAY_GOAL, TestResult, at, claim, key, new_milestone, new_task, owned, project, seed,
    seed_repository, start,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::project::{Project, ProjectKey};
use crate::domain::refusal::{Refusal, SyncError};
use crate::service::test_support::{PROJECT_KEY, hubot, octocat};
use crate::store::{NewTask, Seed, Store};

/// Simultaneous calls of each race.
const RACERS: usize = 8;

/// Accounts that each create a project under one key at once: exactly one
/// owns it, and it has that one member.
pub(crate) async fn simultaneous_creations_of_one_key_make_one_project(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    let owners: Vec<u64> = (1..).take(RACERS).collect();
    let mut projects = Vec::new();
    for owner in &owners {
        projects.push(Project {
            id: owned(PROJECT_KEY, *owner)?.project,
            ..project(PROJECT_KEY)?
        });
    }

    // Act
    let outcomes = join_all(
        projects
            .into_iter()
            .map(|project| store.create_project(project, Seed::default())),
    )
    .await;

    // Assert
    let winners: Vec<u64> = outcomes
        .iter()
        .filter_map(|outcome| outcome.as_ref().ok())
        .map(|created| created.id.owner)
        .collect();
    let refused = outcomes
        .iter()
        .filter(|outcome| matches!(outcome, Err(SyncError::Refused(Refusal::ProjectExists))))
        .count();
    assert_eq!((winners.len(), refused), (1, RACERS - 1), "{outcomes:?}");
    let winner = winners
        .first()
        .copied()
        .ok_or_else(|| SyncError::Internal("no creation won".into()))?;
    let key = ProjectKey::parse(PROJECT_KEY)?;
    for owner in owners {
        let found = store.find_project(owner, &key).await?;
        assert_eq!(found.is_some(), owner == winner, "{owner}");
    }
    let access = owned(PROJECT_KEY, winner)?;
    assert_eq!(store.members(&access, TEST_NOW_MS).await?.members.len(), 1);

    Ok(())
}

pub(crate) async fn simultaneous_claims_grant_exactly_one(store: &dyn Store) -> TestResult {
    // Arrange
    seed(store).await?;
    store.create_task(&key()?, new_task("Contested")?).await?;
    let key = key()?;
    let mut requests = Vec::new();
    for racer in 0..RACERS {
        let account = if racer % 2 == 0 { octocat() } else { hubot() };
        requests.push(claim(account, &format!("clm_{racer}"), at(0), false)?);
    }

    // Act
    let outcomes = join_all(
        requests
            .into_iter()
            .map(|request| store.claim_task(&key, 1, request)),
    )
    .await;
    let changes = store.changes(&key, 1, 50).await?;

    // Assert
    let granted = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
    let held = outcomes
        .iter()
        .filter(|outcome| {
            matches!(
                outcome,
                Err(SyncError::Refused(Refusal::TaskHeld { number: 1, .. }))
            )
        })
        .count();
    assert_eq!((granted, held), (1, RACERS - 1), "{outcomes:?}");
    let kinds: Vec<EventKind> = changes.events.iter().map(|event| event.kind).collect();
    assert_eq!(kinds, [EventKind::TaskCreated, EventKind::TaskClaimed]);

    Ok(())
}

pub(crate) async fn simultaneous_guarded_creates_make_one_task(store: &dyn Store) -> TestResult {
    // Arrange
    seed(store).await?;
    let key = key()?;
    let mut tasks = Vec::new();
    for _ in 0..RACERS {
        tasks.push(NewTask {
            guard: Some(Vec::new()),
            ..new_task("Rate limit the login endpoint")?
        });
    }

    // Act
    let outcomes = join_all(tasks.into_iter().map(|task| store.create_task(&key, task))).await;
    let overview = store.overview(&key, 10, 50, at(0)).await?;

    // Assert
    let created = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
    let refused = outcomes
        .iter()
        .filter(|outcome| {
            matches!(
                outcome,
                Err(SyncError::Refused(Refusal::PossibleDuplicates { blocking, named }))
                    if blocking.iter().map(|task| task.number).eq([1]) && named.is_empty()
            )
        })
        .count();
    assert_eq!((created, refused), (1, RACERS - 1), "{outcomes:?}");
    assert_eq!(overview.open.len(), 1);
    assert_eq!(overview.latest_seq, 2);

    Ok(())
}

pub(crate) async fn simultaneous_creates_number_tasks_and_events_without_gaps(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let key = key()?;
    let mut tasks = Vec::new();
    for racer in 0..RACERS {
        let task = new_task(&format!("Task {racer}"))?;
        tasks.push(if racer % 2 == 0 {
            NewTask {
                claim: Some(claim(octocat(), &format!("clm_{racer}"), at(0), false)?),
                ..task
            }
        } else {
            task
        });
    }

    // Act
    let outcomes = join_all(tasks.into_iter().map(|task| store.create_task(&key, task))).await;
    let changes = store.changes(&key, 0, 50).await?;

    // Assert
    let mut numbers = Vec::new();
    for outcome in outcomes {
        numbers.push(outcome?.value.task.number);
    }
    numbers.sort_unstable();
    let expected: Vec<u64> = (1..=8).collect();
    assert_eq!(numbers, expected);
    let seqs: Vec<u64> = changes.events.iter().map(|event| event.seq).collect();
    let expected: Vec<u64> = (1..=13).collect();
    assert_eq!(seqs, expected);
    assert_eq!(changes.latest_seq, 13);

    Ok(())
}

pub(crate) async fn simultaneous_starts_of_the_same_work_hold_it_once(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_repository(store, RELAY_GOAL).await?;
    let mut starts = Vec::new();
    for racer in 0..RACERS {
        let account = if racer % 2 == 0 { octocat() } else { hubot() };
        starts.push(start(
            &account,
            &format!("clm_{racer}"),
            "Fix the oven reconnect",
            at(0),
        )?);
    }

    // Act
    let project = key()?;
    let outcomes = join_all(
        starts
            .into_iter()
            .map(|work| store.start_work(&project, work)),
    )
    .await;
    let overview = store.overview(&key()?, 10, 50, at(0)).await?;

    // Assert
    let created = outcomes
        .iter()
        .filter(|outcome| matches!(outcome, Ok(started) if started.created))
        .count();
    let refused = outcomes
        .iter()
        .filter(|outcome| {
            matches!(
                outcome,
                Err(SyncError::Refused(Refusal::TaskInProgress { project, task, .. }))
                    if project == "acme" && task.number == 1
            )
        })
        .count();
    assert_eq!((created, refused), (1, RACERS - 1), "{outcomes:?}");
    assert_eq!(overview.open.len(), 1);
    let kinds: Vec<EventKind> = overview.events.iter().map(|event| event.kind).collect();
    assert_eq!(
        kinds,
        [
            EventKind::MilestoneCreated,
            EventKind::TaskCreated,
            EventKind::TaskClaimed
        ]
    );

    Ok(())
}

/// Simultaneous milestone moves serialize under the project lock, keeping
/// open milestone positions a dense permutation of `1..=N`.
pub(crate) async fn simultaneous_milestone_moves_serialize_and_keep_dense_positions(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    for title in ["Two", "Three", "Four"] {
        store
            .create_milestone(&key()?, new_milestone(title)?)
            .await?;
    }
    let project_key = key()?;
    let first_actor = octocat();
    let second_actor = hubot();

    // Act
    let (first, second) = tokio::join!(
        store.move_milestone(
            &project_key,
            4,
            Placement::Before(2),
            &first_actor,
            None,
            TEST_NOW_MS,
        ),
        store.move_milestone(
            &project_key,
            1,
            Placement::After(3),
            &second_actor,
            None,
            TEST_NOW_MS,
        ),
    );
    let listed = store.milestones(&key()?).await?;
    let changes = store.changes(&key()?, 4, 10).await?;

    // Assert
    first?;
    second?;
    let mut positions: Vec<u64> = listed.iter().map(|milestone| milestone.position).collect();
    assert_eq!(positions.len(), 4);
    positions.sort_unstable();
    assert_eq!(positions, vec![1, 2, 3, 4]);
    let kinds: Vec<EventKind> = changes.events.iter().map(|event| event.kind).collect();
    assert_eq!(
        kinds,
        [EventKind::MilestoneMoved, EventKind::MilestoneMoved]
    );

    Ok(())
}
