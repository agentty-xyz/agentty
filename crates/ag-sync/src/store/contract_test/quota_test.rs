//! The limits of what an agent creates for one account: how many projects
//! the account owns and how many it created that UTC day, decided in the
//! step that creates the next one.

use ag_sync_types::limit::{AGENT_PROJECTS_OWNED_MAX, AGENT_PROJECTS_PER_DAY};
use futures_util::future::join_all;

use super::invitation_test::admit;
use super::support_test::{
    OWNER, STRANGER, TestResult, at, key, new_milestone, new_task, owned, project,
};
use crate::clock::rfc3339;
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::activity::DAY_MS;
use crate::domain::project::{Project, ProjectKey};
use crate::domain::refusal::{Refusal, SyncError};
use crate::service::test_support::PROJECT_KEY;
use crate::store::{Seed, Store};

/// The first millisecond of the UTC day the scenarios start on.
const DAY: u64 = 20_000 * DAY_MS;

/// Simultaneous calls of each race.
const RACERS: usize = 8;

/// Returns the project `key` that the account `creator` creates for itself
/// at `at_ms`.
fn made(key: &str, creator: u64, at_ms: u64) -> TestResult<Project> {
    Ok(Project {
        created_at_ms: at_ms,
        created_by: creator,
        id: owned(key, creator)?.project,
        ..project(key)?
    })
}

/// Creates the project `key` within the quota of `creator` at `at_ms`,
/// seeded with one milestone and one task.
async fn create(store: &dyn Store, key: &str, creator: u64, at_ms: u64) -> TestResult<Project> {
    let seed = Seed {
        milestone: Some(new_milestone("Start")?),
        tasks: vec![new_task("First")?],
    };

    store
        .create_project_in_quota(made(key, creator, at_ms)?, seed)
        .await
}

/// Creates `count` projects of [`OWNER`], each on a day of its own before
/// [`DAY`], so that none counts toward the limit of that day.
async fn own_earlier(store: &dyn Store, count: usize) -> TestResult {
    for (number, day) in (0..count).zip(1..) {
        create(
            store,
            &format!("earlier-{number}"),
            OWNER,
            DAY - day * DAY_MS,
        )
        .await?;
    }

    Ok(())
}

/// Returns the keys of the projects the account `member` is a member of.
async fn keys(store: &dyn Store, member: u64) -> TestResult<Vec<String>> {
    Ok(store
        .member_projects(member)
        .await?
        .into_iter()
        .map(|project| project.id.key.as_str().to_owned())
        .collect())
}

/// Returns whether `outcome` is the refusal `refusal`.
fn refused<Value>(outcome: &Result<Value, SyncError>, refusal: &Refusal) -> bool {
    matches!(outcome, Err(SyncError::Refused(found)) if found == refusal)
}

/// Returns the refusal of an account that owns `count` projects.
fn owned_limit(count: usize) -> Refusal {
    Refusal::LimitReached(format!(
        "This account owns {count} projects, and an agent creates one only for an account that \
         owns fewer than {AGENT_PROJECTS_OWNED_MAX}"
    ))
}

/// Returns the refusal of an account that created `count` projects on the
/// UTC day that starts at `day_start_ms`.
fn daily_limit(count: usize, day_start_ms: u64) -> Refusal {
    Refusal::LimitReached(format!(
        "This account created {count} projects today, and an agent creates one only for an \
         account that created fewer than {AGENT_PROJECTS_PER_DAY} in the UTC day. The next day \
         starts at {}",
        rfc3339(day_start_ms + DAY_MS)
    ))
}

pub(crate) async fn the_eleventh_owned_project_is_refused_until_one_is_handed_away(
    store: &dyn Store,
) -> TestResult {
    // Arrange: ten owned projects, the first of them shared with the
    // stranger.
    create(store, PROJECT_KEY, OWNER, DAY - 100 * DAY_MS).await?;
    admit(store, &[STRANGER], 1).await?;
    own_earlier(store, AGENT_PROJECTS_OWNED_MAX - 1).await?;
    let before = keys(store, OWNER).await?;

    // Act
    let eleventh = create(store, "next", OWNER, DAY).await;
    let after = keys(store, OWNER).await?;
    let another = create(store, "strangers", STRANGER, DAY).await;
    store.transfer_ownership(&key()?, STRANGER).await?;
    let handed = create(store, "next", OWNER, DAY).await;
    let filled = create(store, "last", OWNER, DAY).await;
    let seeded = store
        .overview(&owned("next", OWNER)?, 10, 10, at(0))
        .await?;

    // Assert: the refusal created nothing, so its key was free later.
    assert_eq!(before.len(), AGENT_PROJECTS_OWNED_MAX);
    assert!(
        refused(&eleventh, &owned_limit(AGENT_PROJECTS_OWNED_MAX)),
        "{eleventh:?}"
    );
    assert_eq!(after, before);
    assert!(another.is_ok(), "another account has limits of its own");
    assert_eq!(handed?, made("next", OWNER, DAY)?);
    assert!(refused(&filled, &owned_limit(AGENT_PROJECTS_OWNED_MAX)));
    assert_eq!((seeded.milestones.len(), seeded.open.len()), (1, 1));

    Ok(())
}

pub(crate) async fn the_fourth_creation_of_a_utc_day_is_refused_until_the_next_day(
    store: &dyn Store,
) -> TestResult {
    // Arrange: one project of the day before, and the day's three, the first
    // of them in its first millisecond.
    create(store, "day-before", OWNER, DAY - 1).await?;
    for (number, offset_ms) in (0..AGENT_PROJECTS_PER_DAY).zip(0..) {
        create(store, &format!("today-{number}"), OWNER, DAY + offset_ms).await?;
    }
    let before = keys(store, OWNER).await?;

    // Act
    let fourth = create(store, "fourth", OWNER, DAY + DAY_MS - 1).await;
    let after = keys(store, OWNER).await?;
    let another = create(store, "strangers", STRANGER, DAY + 10).await;
    let next_day = create(store, "fourth", OWNER, DAY + DAY_MS).await;

    // Assert
    assert_eq!(before.len(), AGENT_PROJECTS_PER_DAY + 1);
    assert!(
        refused(&fourth, &daily_limit(AGENT_PROJECTS_PER_DAY, DAY)),
        "{fourth:?}"
    );
    assert_eq!(after, before);
    assert!(another.is_ok(), "another account has a day of its own");
    assert!(next_day.is_ok(), "{next_day:?}");

    Ok(())
}

pub(crate) async fn creations_outside_the_quota_count_that_day_and_handing_them_away_resets_nothing(
    store: &dyn Store,
) -> TestResult {
    // Arrange: every creation of the day is outside the quota, and one of
    // them makes a project for the stranger to own.
    store
        .create_project(made(PROJECT_KEY, OWNER, TEST_NOW_MS)?, Seed::default())
        .await?;
    let made_for = Project {
        id: owned("made-for", STRANGER)?.project,
        ..made("made-for", OWNER, TEST_NOW_MS)?
    };
    store.create_project(made_for, Seed::default()).await?;
    let two = create(store, "within", OWNER, TEST_NOW_MS).await;
    let day_start_ms = TEST_NOW_MS - TEST_NOW_MS % DAY_MS;

    // Act
    let full = create(store, "next", OWNER, TEST_NOW_MS).await;
    admit(store, &[STRANGER], 1).await?;
    store.transfer_ownership(&key()?, STRANGER).await?;
    let handed = create(store, "next", OWNER, TEST_NOW_MS).await;
    let receiver = create(store, "strangers", STRANGER, TEST_NOW_MS).await;

    // Assert
    let limit = daily_limit(AGENT_PROJECTS_PER_DAY, day_start_ms);
    assert!(two.is_ok(), "{two:?}");
    assert!(refused(&full, &limit), "{full:?}");
    assert!(refused(&handed, &limit), "{handed:?}");
    assert!(receiver.is_ok(), "owning a project is not creating it");

    Ok(())
}

pub(crate) async fn a_taken_key_is_refused_before_a_limit_and_a_plain_creation_passes_both(
    store: &dyn Store,
) -> TestResult {
    // Arrange: an account at both limits, and a key another account took.
    own_earlier(store, AGENT_PROJECTS_OWNED_MAX - AGENT_PROJECTS_PER_DAY).await?;
    for number in 0..AGENT_PROJECTS_PER_DAY {
        create(store, &format!("today-{number}"), OWNER, DAY).await?;
    }
    create(store, "taken", STRANGER, DAY).await?;

    // Act
    let own_key = create(store, "today-0", OWNER, DAY).await;
    let taken = create(store, "taken", OWNER, DAY).await;
    let limited = create(store, "plain", OWNER, DAY).await;
    let plain = store
        .create_project(made("plain", OWNER, DAY)?, Seed::default())
        .await;
    let past = create(store, "past", OWNER, DAY + DAY_MS).await;
    let found = store
        .find_project(OWNER, &ProjectKey::parse("taken")?)
        .await?;

    // Assert
    assert!(refused(&own_key, &Refusal::ProjectExists), "{own_key:?}");
    assert!(refused(&taken, &Refusal::ProjectExists), "{taken:?}");
    assert!(
        refused(&limited, &owned_limit(AGENT_PROJECTS_OWNED_MAX)),
        "{limited:?}"
    );
    assert!(plain.is_ok(), "{plain:?}");
    assert!(
        refused(&past, &owned_limit(AGENT_PROJECTS_OWNED_MAX + 1)),
        "{past:?}"
    );
    assert_eq!(found, None);

    Ok(())
}

pub(crate) async fn simultaneous_creations_by_one_account_keep_to_both_limits(
    store: &dyn Store,
) -> TestResult {
    // Arrange: the owner is one short of the projects it may own, and the
    // stranger owns none.
    own_earlier(store, AGENT_PROJECTS_OWNED_MAX - 1).await?;
    let race = async |creator: u64| -> TestResult<Vec<Result<Project, SyncError>>> {
        let names: Vec<String> = (0..RACERS)
            .map(|racer| format!("race-{creator}-{racer}"))
            .collect();

        Ok(join_all(names.iter().map(|name| create(store, name, creator, DAY))).await)
    };

    // Act
    let by_owner = race(OWNER).await?;
    let by_stranger = race(STRANGER).await?;

    // Assert
    for (outcomes, creator, granted, limit) in [
        (by_owner, OWNER, 1, owned_limit(AGENT_PROJECTS_OWNED_MAX)),
        (
            by_stranger,
            STRANGER,
            AGENT_PROJECTS_PER_DAY,
            daily_limit(AGENT_PROJECTS_PER_DAY, DAY),
        ),
    ] {
        let created = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
        let over = outcomes
            .iter()
            .filter(|outcome| refused(outcome, &limit))
            .count();
        assert_eq!((created, over), (granted, RACERS - granted), "{outcomes:?}");
        let raced = keys(store, creator)
            .await?
            .into_iter()
            .filter(|key| key.starts_with("race-"))
            .count();
        assert_eq!(raced, granted);
    }

    Ok(())
}
