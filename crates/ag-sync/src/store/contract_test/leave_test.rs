//! Leaving: the owner removes a member and a member leaves on its own; its
//! live claims end with a note, its work stays, and the project is gone for
//! it at once.

use ag_sync_types::block::Request;
use ag_sync_types::model::{Blocked, EventKind, Wait};

use super::invitation_test::{admit, as_member, invitation, invitation_id};
use super::support_test::{
    OWNER, STRANGER, TestResult, at, claim, create_tasks, key, owned, project, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::claim::Note;
use crate::domain::member::Departure;
use crate::domain::project::{Project, ProjectKey};
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::service::test_support::{PROJECT_KEY, hubot, octocat};
use crate::store::{Seed, Store};

/// A third account, a member of the project besides the stranger.
const THIRD: u64 = 777;

/// Returns whether `outcome` is the refusal `refusal`.
fn refused<Value>(outcome: &Result<Value, SyncError>, refusal: &Refusal) -> bool {
    matches!(outcome, Err(SyncError::Refused(found)) if found == refusal)
}

/// Seeds the project with tasks 1 to 4, makes the stranger and [`THIRD`]
/// members, and has the stranger hold tasks 3 and 1 and [`THIRD`] task 2.
async fn held(store: &dyn Store) -> TestResult {
    seed(store).await?;
    create_tasks(store, &["One", "Two", "Three", "Four"]).await?;
    admit(store, &[STRANGER, THIRD], 1).await?;
    let third = crate::domain::account::Account {
        github_id: THIRD,
        github_login: "mona".to_owned(),
    };
    for (number, account, claim_id) in [
        (3, hubot(), "clm_3"),
        (1, hubot(), "clm_1"),
        (2, third, "clm_2"),
    ] {
        store
            .claim_task(
                &as_member(account.github_id)?,
                number,
                claim(account, claim_id, at(0), false)?,
            )
            .await?;
    }

    Ok(())
}

pub(crate) async fn the_owner_removes_a_member_whose_claims_end_and_whose_work_stays(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    held(store).await?;
    let before = store.changes(&key()?, 0, 200).await?.latest_seq;

    // Act
    let departure = store
        .remove_member(&key()?, STRANGER, &octocat(), TEST_NOW_MS + 5)
        .await?;

    // Assert: tasks 1 and 3 are free, task 2 still held, the events say why.
    assert_eq!(departure, Departure::Removed);
    let mut holders = Vec::new();
    for number in 1..=4 {
        let view = store.task(&key()?, number, None).await?;
        holders.push(view.entry.hold.map(|hold| hold.account.github_id));
    }
    assert_eq!(holders, [None, Some(THIRD), None, None]);
    let changes = store.changes(&key()?, before, 200).await?;
    let released: Vec<_> = changes
        .events
        .iter()
        .map(|event| {
            (
                event.kind,
                event.task,
                event.actor.as_str(),
                event.session.as_deref(),
                event.body.as_deref(),
                event.at_ms,
            )
        })
        .collect();
    assert_eq!(
        released,
        [
            (
                EventKind::ClaimReleased,
                Some(1),
                "octocat",
                None,
                Some("Released: hubot was removed from the project."),
                TEST_NOW_MS + 5,
            ),
            (
                EventKind::ClaimReleased,
                Some(3),
                "octocat",
                None,
                Some("Released: hubot was removed from the project."),
                TEST_NOW_MS + 5,
            ),
        ]
    );
    let events = store.changes(&key()?, 0, 200).await?.events;
    assert!(
        events
            .iter()
            .any(|event| event.kind == EventKind::TaskClaimed && event.actor == "hubot"),
        "the removed member's history stays"
    );
    let members: Vec<u64> = store
        .members(&key()?, TEST_NOW_MS + 5)
        .await?
        .members
        .iter()
        .map(|member| member.github_id)
        .collect();
    assert!(!members.contains(&STRANGER));
    assert_eq!(members.len(), 2);

    Ok(())
}

/// Returns the block of `reason` on `wait`, checked a day after
/// [`TEST_NOW_MS`], when it was set.
fn blocked(reason: &str, wait: Wait) -> Blocked {
    Blocked {
        check_at_ms: Some(TEST_NOW_MS + 86_400_000),
        reason: reason.to_owned(),
        since_ms: TEST_NOW_MS,
        waits_on: wait,
    }
}

pub(crate) async fn the_waits_on_a_departing_member_become_outside_waits(
    store: &dyn Store,
) -> TestResult {
    // Arrange: tasks 4 and 1 wait on the stranger, 2 on another member, and 3
    // on a date.
    held(store).await?;
    let on = |github_id, github_login: &str| Wait::Person {
        github_id,
        github_login: github_login.to_owned(),
    };
    for (number, reason, wait) in [
        (4, "the answer", on(STRANGER, "hubot")),
        (1, "the review", on(STRANGER, "hubot")),
        (2, "the key", on(THIRD, "mona")),
        (3, "the embargo", Wait::Date),
    ] {
        let request = Request::Block {
            check_at_ms: Some(TEST_NOW_MS + 86_400_000),
            reason: reason.to_owned(),
            wait,
        };
        store
            .set_task_blocked(&key()?, number, request, &octocat(), None, TEST_NOW_MS)
            .await?;
    }
    let before = store.changes(&key()?, 0, 200).await?.latest_seq;

    // Act
    store
        .remove_member(&as_member(STRANGER)?, STRANGER, &hubot(), TEST_NOW_MS + 5)
        .await?;

    // Assert
    let mut blocks = Vec::new();
    for number in 1..=4 {
        blocks.push(store.task(&key()?, number, None).await?.entry.task.blocked);
    }
    assert_eq!(
        blocks,
        [
            blocked("the review", Wait::Outside),
            blocked("the key", on(THIRD, "mona")),
            blocked("the embargo", Wait::Date),
            blocked("the answer", Wait::Outside),
        ]
        .map(Some)
    );
    let logged: Vec<_> = store
        .changes(&key()?, before, 200)
        .await?
        .events
        .into_iter()
        .filter(|event| event.kind != EventKind::ClaimReleased)
        .map(|event| (event.kind, event.task, event.actor, event.body, event.at_ms))
        .collect();
    let changed = |number, reason: &str| {
        (
            EventKind::TaskBlocked,
            Some(number),
            "hubot".to_owned(),
            Some(format!(
                "{reason} (waits on outside, check at 2026-11-25): hubot is no longer a member"
            )),
            TEST_NOW_MS + 5,
        )
    };
    assert_eq!(
        logged,
        [changed(1, "the review"), changed(4, "the answer")],
        "each wait that changed says why"
    );

    Ok(())
}

pub(crate) async fn a_removed_member_reaches_the_project_no_more(store: &dyn Store) -> TestResult {
    // Arrange
    held(store).await?;
    let stranger = as_member(STRANGER)?;
    let key_name = ProjectKey::parse(PROJECT_KEY)?;

    // Act
    store
        .remove_member(&key()?, STRANGER, &octocat(), TEST_NOW_MS)
        .await?;

    // Assert
    assert_eq!(store.find_project(STRANGER, &key_name).await?, None);
    assert!(
        store
            .list_projects(STRANGER, at(0))
            .await?
            .iter()
            .all(|listed| listed.project.id.key != key_name)
    );
    assert!(refused(
        &store.task(&stranger, 2, None).await,
        &Refusal::ProjectNotFound
    ));
    assert!(refused(
        &store.changes(&stranger, 0, 10).await,
        &Refusal::ProjectNotFound
    ));
    assert!(refused(
        &store
            .claim_task(&stranger, 4, claim(hubot(), "clm_4", at(0), false)?)
            .await,
        &Refusal::ProjectNotFound
    ));
    assert!(refused(
        &store.members(&stranger, TEST_NOW_MS).await,
        &Refusal::ProjectNotFound
    ));
    assert!(refused(
        &store
            .remove_member(&stranger, STRANGER, &hubot(), TEST_NOW_MS)
            .await,
        &Refusal::ProjectNotFound
    ));
    assert!(
        refused(
            &store
                .add_note(
                    &stranger,
                    3,
                    SecretHash::of("clm_3"),
                    &hubot(),
                    Note::new("Still here"),
                    TEST_NOW_MS,
                )
                .await,
            &Refusal::ProjectNotFound
        ),
        "the claim it held proves nothing once it is gone"
    );

    Ok(())
}

pub(crate) async fn a_member_leaves_and_only_the_owner_removes_others(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    held(store).await?;
    let third = as_member(THIRD)?;

    // Act
    let owner_leaves = store
        .remove_member(&key()?, OWNER, &octocat(), TEST_NOW_MS)
        .await;
    let member_removes_owner = store
        .remove_member(&third, OWNER, &hubot(), TEST_NOW_MS)
        .await;
    let member_removes_member = store
        .remove_member(&third, STRANGER, &hubot(), TEST_NOW_MS)
        .await;
    let owner_removes_stranger = store
        .remove_member(&key()?, 4_242, &octocat(), TEST_NOW_MS)
        .await;
    let outsider = store
        .remove_member(&as_member(4_242)?, 4_242, &octocat(), TEST_NOW_MS)
        .await;
    let refused_members = store.members(&key()?, TEST_NOW_MS).await?.members.len();
    let left = store
        .remove_member(&third, THIRD, &hubot(), TEST_NOW_MS + 1)
        .await?;

    // Assert
    assert!(refused(&owner_leaves, &Refusal::OwnerCannotLeave));
    assert!(refused(&member_removes_owner, &Refusal::NotOwner));
    assert!(refused(&member_removes_member, &Refusal::NotOwner));
    assert!(refused(&owner_removes_stranger, &Refusal::MemberNotFound));
    assert!(refused(&outsider, &Refusal::ProjectNotFound));
    assert_eq!(refused_members, 3, "a refusal changes nothing");
    assert_eq!(left, Departure::Left);
    assert_eq!(store.task(&key()?, 2, None).await?.entry.hold, None);
    let last = store
        .changes(&key()?, 0, 200)
        .await?
        .events
        .pop()
        .map(|event| (event.actor, event.body));
    assert_eq!(
        last,
        Some((
            "hubot".to_owned(),
            Some("Released: mona left the project.".to_owned())
        ))
    );
    assert_eq!(
        store
            .find_project(THIRD, &ProjectKey::parse(PROJECT_KEY)?)
            .await?,
        None
    );

    Ok(())
}

pub(crate) async fn a_removed_member_rejoins_through_a_new_invitation(
    store: &dyn Store,
) -> TestResult {
    // Arrange: the stranger also belongs to another project, which it keeps.
    held(store).await?;
    let other = owned("other", 77)?;
    store
        .create_project(
            Project {
                id: other.project.clone(),
                ..project("other")?
            },
            Seed::default(),
        )
        .await?;
    store
        .invite(
            &other,
            crate::domain::member::Invitation::new(invitation_id(50)?, STRANGER, 77, TEST_NOW_MS),
        )
        .await?;
    store
        .accept_invitation(STRANGER, &invitation_id(50)?, TEST_NOW_MS)
        .await?;
    store
        .remove_member(&key()?, STRANGER, &octocat(), TEST_NOW_MS)
        .await?;

    // Act
    store.invite(&key()?, invitation(60, STRANGER, 1)?).await?;
    store
        .accept_invitation(STRANGER, &invitation_id(60)?, TEST_NOW_MS + 1)
        .await?;

    // Assert
    assert!(
        store
            .find_project(STRANGER, &ProjectKey::parse("other")?)
            .await?
            .is_some()
    );
    let rejoined = store
        .members(&key()?, TEST_NOW_MS + 1)
        .await?
        .members
        .into_iter()
        .find(|member| member.github_id == STRANGER)
        .map(|member| (member.role, member.added_at_ms));
    assert_eq!(
        rejoined,
        Some((ag_sync_types::model::MemberRole::Member, TEST_NOW_MS + 1))
    );
    assert_eq!(store.task(&key()?, 1, None).await?.entry.hold, None);

    Ok(())
}
