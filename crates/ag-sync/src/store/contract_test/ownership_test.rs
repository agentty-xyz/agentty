//! Ownership: the owner hands the project to another member, which owns it
//! from then on for every reader, and the former owner stays a member that
//! may leave.

use ag_sync_types::model::MemberRole;

use super::invitation_test::{admit, as_member, invitation, invitation_id};
use super::support_test::{
    OWNER, STRANGER, TestResult, at, claim, create_tasks, key, owned, project, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::member::{Departure, Invitation};
use crate::domain::project::{Project, ProjectAccess, ProjectKey};
use crate::domain::refusal::{Refusal, SyncError};
use crate::service::test_support::{PROJECT_KEY, hubot, octocat};
use crate::store::{Seed, Store};

/// A third account, a member of the project besides the stranger.
const THIRD: u64 = 777;

/// An account with a pending invitation to the project, which is no
/// member.
const INVITEE: u64 = 4_242;

/// Returns whether `outcome` is the refusal `refusal`.
fn refused<Value>(outcome: &Result<Value, SyncError>, refusal: &Refusal) -> bool {
    matches!(outcome, Err(SyncError::Refused(found)) if found == refusal)
}

/// Returns the project as the account `member` asks for it once the
/// stranger owns it.
fn handed(member: u64) -> TestResult<ProjectAccess> {
    Ok(ProjectAccess {
        member,
        ..owned(PROJECT_KEY, STRANGER)?
    })
}

/// Seeds the project with tasks 1 and 2, makes the stranger and [`THIRD`]
/// members, has the stranger hold task 1, and invites [`INVITEE`].
async fn shared(store: &dyn Store) -> TestResult {
    seed(store).await?;
    create_tasks(store, &["One", "Two"]).await?;
    admit(store, &[STRANGER, THIRD], 1).await?;
    store
        .claim_task(
            &as_member(STRANGER)?,
            1,
            claim(hubot(), "clm_1", at(0), false)?,
        )
        .await?;
    store.invite(&key()?, invitation(9, INVITEE, 0)?).await?;

    Ok(())
}

/// Returns the invitation `number` of the account 31 that the stranger
/// makes as the project's owner.
fn later(number: u64) -> TestResult<Invitation> {
    Ok(Invitation::new(
        invitation_id(number)?,
        31,
        STRANGER,
        TEST_NOW_MS,
    ))
}

/// Returns each member of the project as `access` reads it, in the order
/// the API answers them, with its role and who added it.
async fn roles(
    store: &dyn Store,
    access: &ProjectAccess,
) -> TestResult<Vec<(u64, MemberRole, u64)>> {
    Ok(store
        .members(access, TEST_NOW_MS)
        .await?
        .to_api()
        .members
        .into_iter()
        .map(|member| (member.github_id, member.role, member.added_by))
        .collect())
}

pub(crate) async fn the_owner_hands_the_project_to_a_member_that_every_reader_sees_at_once(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    shared(store).await?;
    let before = store.changes(&key()?, 0, 200).await?.latest_seq;

    // Act
    store.transfer_ownership(&key()?, STRANGER).await?;

    // Assert: the stranger owns it, the former owner is a member, and the
    // project's owner moved with them.
    let found = store
        .find_project(OWNER, &ProjectKey::parse(PROJECT_KEY)?)
        .await?
        .map(|project| project.id.owner);
    assert_eq!(found, Some(STRANGER));
    assert_eq!(
        roles(store, &handed(OWNER)?).await?,
        [
            (STRANGER, MemberRole::Owner, OWNER),
            (THIRD, MemberRole::Member, OWNER),
            (OWNER, MemberRole::Member, OWNER),
        ]
    );
    assert_eq!(
        store.changes(&handed(OWNER)?, 0, 200).await?.latest_seq,
        before,
        "handing ownership on appends no event"
    );
    let holder = store
        .task(&handed(THIRD)?, 1, None)
        .await?
        .entry
        .hold
        .map(|hold| hold.account.github_id);
    assert_eq!(holder, Some(STRANGER), "claims stay");
    let pending: Vec<u64> = store
        .members(&handed(STRANGER)?, TEST_NOW_MS)
        .await?
        .invitations
        .iter()
        .map(|invitation| invitation.invitee)
        .collect();
    assert_eq!(
        pending,
        [INVITEE],
        "the new owner sees the pending invitation"
    );
    assert!(
        store
            .members(&handed(OWNER)?, TEST_NOW_MS)
            .await?
            .invitations
            .is_empty(),
        "the former owner sees invitations no more"
    );
    let received: Vec<(u64, u64)> = store
        .invitations(INVITEE, TEST_NOW_MS)
        .await?
        .iter()
        .map(|received| (received.project.id.owner, received.invitation.invited_by))
        .collect();
    assert_eq!(received, [(STRANGER, OWNER)]);
    assert!(
        refused(
            &store.members(&key()?, TEST_NOW_MS).await,
            &Refusal::ProjectNotFound
        ),
        "a request that found the project under its former owner finds nothing"
    );

    Ok(())
}

pub(crate) async fn the_new_owner_alone_manages_the_project_and_the_former_owner_may_leave(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    shared(store).await?;
    store.transfer_ownership(&key()?, STRANGER).await?;

    // Act
    let former_invites = store.invite(&handed(OWNER)?, later(20)?).await;
    let former_transfers = store.transfer_ownership(&handed(OWNER)?, THIRD).await;
    let former_removes = store
        .remove_member(&handed(OWNER)?, THIRD, &octocat(), TEST_NOW_MS)
        .await;
    let owner_invites = store.invite(&handed(STRANGER)?, later(21)?).await;
    let owner_leaves = store
        .remove_member(&handed(STRANGER)?, STRANGER, &hubot(), TEST_NOW_MS)
        .await;
    let former_leaves = store
        .remove_member(&handed(OWNER)?, OWNER, &octocat(), TEST_NOW_MS)
        .await?;

    // Assert
    assert!(refused(&former_invites, &Refusal::NotOwner));
    assert!(refused(&former_transfers, &Refusal::NotOwner));
    assert!(refused(&former_removes, &Refusal::NotOwner));
    assert!(owner_invites.is_ok(), "{owner_invites:?}");
    assert!(refused(&owner_leaves, &Refusal::OwnerCannotLeave));
    assert_eq!(former_leaves, Departure::Left);
    assert_eq!(
        store
            .find_project(OWNER, &ProjectKey::parse(PROJECT_KEY)?)
            .await?,
        None
    );
    assert_eq!(
        roles(store, &handed(STRANGER)?).await?,
        [
            (STRANGER, MemberRole::Owner, OWNER),
            (THIRD, MemberRole::Member, OWNER),
        ]
    );

    Ok(())
}

pub(crate) async fn only_the_owner_hands_ownership_and_only_to_another_member(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    shared(store).await?;
    let third = as_member(THIRD)?;

    // Act
    let outcomes = [
        store.transfer_ownership(&third, STRANGER).await,
        store.transfer_ownership(&third, THIRD).await,
        store.transfer_ownership(&third, OWNER).await,
        store.transfer_ownership(&third, INVITEE).await,
        store.transfer_ownership(&key()?, INVITEE).await,
        store.transfer_ownership(&key()?, 31).await,
        store.transfer_ownership(&key()?, OWNER).await,
        store
            .transfer_ownership(&as_member(INVITEE)?, INVITEE)
            .await,
    ];

    // Assert
    let expected = [
        Refusal::NotOwner,
        Refusal::NotOwner,
        Refusal::NotOwner,
        Refusal::NotOwner,
        Refusal::MemberNotFound,
        Refusal::MemberNotFound,
        Refusal::Invalid("member must be another member of the project, not its owner".to_owned()),
        Refusal::ProjectNotFound,
    ];
    for (outcome, refusal) in outcomes.iter().zip(&expected) {
        assert!(refused(outcome, refusal), "{outcome:?} is not {refusal:?}");
    }
    assert_eq!(
        roles(store, &key()?).await?,
        [
            (OWNER, MemberRole::Owner, OWNER),
            (THIRD, MemberRole::Member, OWNER),
            (STRANGER, MemberRole::Member, OWNER),
        ],
        "a refusal changes nothing"
    );

    Ok(())
}

pub(crate) async fn a_project_keeps_the_account_that_created_it_when_ownership_moves(
    store: &dyn Store,
) -> TestResult {
    // Arrange: one project made by its owner, and one that the third account
    // made for the stranger to own.
    shared(store).await?;
    let made_for = Project {
        created_by: THIRD,
        id: owned("made-for", STRANGER)?.project,
        ..project("made-for")?
    };
    store.create_project(made_for, Seed::default()).await?;
    let creators = |projects: Vec<Project>| -> Vec<(String, u64, u64)> {
        projects
            .into_iter()
            .map(|project| {
                (
                    project.id.key.as_str().to_owned(),
                    project.id.owner,
                    project.created_by,
                )
            })
            .collect()
    };

    // Act
    let before = creators(store.member_projects(STRANGER).await?);
    store.transfer_ownership(&key()?, STRANGER).await?;
    let found = store
        .find_project(OWNER, &ProjectKey::parse(PROJECT_KEY)?)
        .await?;
    let listed = creators(
        store
            .list_projects(STRANGER, at(0))
            .await?
            .into_iter()
            .map(|listed| listed.project)
            .collect(),
    );
    let members = creators(store.member_projects(OWNER).await?);
    let invited = creators(
        store
            .invitations(INVITEE, TEST_NOW_MS)
            .await?
            .into_iter()
            .map(|received| received.project)
            .collect(),
    );

    // Assert: the owner changed, the creator did not, in every read.
    assert_eq!(
        before,
        [
            (PROJECT_KEY.to_owned(), OWNER, OWNER),
            ("made-for".to_owned(), STRANGER, THIRD),
        ]
    );
    assert_eq!(
        found.map(|project| (project.id.owner, project.created_by)),
        Some((STRANGER, OWNER))
    );
    assert_eq!(
        listed,
        [
            (PROJECT_KEY.to_owned(), STRANGER, OWNER),
            ("made-for".to_owned(), STRANGER, THIRD),
        ]
    );
    assert_eq!(members, [(PROJECT_KEY.to_owned(), STRANGER, OWNER)]);
    assert_eq!(invited, [(PROJECT_KEY.to_owned(), STRANGER, OWNER)]);

    Ok(())
}
