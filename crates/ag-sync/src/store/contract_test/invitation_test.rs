//! Invitations: only the owner invites and revokes, only the invitee accepts
//! or declines, an invitation expires after 14 days, a project keeps to its
//! limits of members and pending invitations, and an account to its limit
//! of pending invitations.

use std::fmt::Debug;

use ag_sync_types::limit::{
    ACCOUNT_INVITATIONS_MAX, INVITATION_TTL_MS, PROJECT_INVITATIONS_MAX, PROJECT_MEMBERS_MAX,
};
use ag_sync_types::model::MemberRole;
use futures_util::future::join_all;

use super::support_test::{OWNER, STRANGER, TestResult, key, owned, project, seed};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::member::{Invitation, InvitationId};
use crate::domain::project::{Project, ProjectAccess, ProjectKey};
use crate::domain::refusal::{Refusal, SyncError};
use crate::service::test_support::PROJECT_KEY;
use crate::store::{Seed, Store};

/// Returns the identifier of invitation `number`.
pub(crate) fn invitation_id(number: u64) -> TestResult<InvitationId> {
    InvitationId::parse(&format!("inv_{number:024x}"))
        .ok_or_else(|| Refusal::invalid("invitation id").into())
}

/// Returns invitation `number` of the account `invitee` that [`OWNER`]
/// makes `offset_ms` after [`TEST_NOW_MS`].
pub(crate) fn invitation(number: u64, invitee: u64, offset_ms: u64) -> TestResult<Invitation> {
    Ok(Invitation::new(
        invitation_id(number)?,
        invitee,
        OWNER,
        TEST_NOW_MS + offset_ms,
    ))
}

/// Returns the project [`seed`] creates as the account `member` asks for
/// it.
pub(crate) fn as_member(member: u64) -> TestResult<ProjectAccess> {
    Ok(ProjectAccess { member, ..key()? })
}

/// Returns whether `outcome` is the refusal `refusal`.
fn refused<Value: Debug>(outcome: &Result<Value, SyncError>, refusal: &Refusal) -> bool {
    matches!(outcome, Err(SyncError::Refused(found)) if found == refusal)
}

/// Makes each account of `accounts` a member of the project [`seed`]
/// creates, through invitations numbered from `first`.
pub(crate) async fn admit(store: &dyn Store, accounts: &[u64], first: u64) -> TestResult {
    for (offset, account) in (first..).zip(accounts) {
        store
            .invite(&key()?, invitation(offset, *account, 0)?)
            .await?;
        store
            .accept_invitation(*account, &invitation_id(offset)?, TEST_NOW_MS)
            .await?;
    }

    Ok(())
}

pub(crate) async fn an_invitee_accepts_into_the_project_and_reads_it_by_its_key(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let key = key()?;
    let invited = store.invite(&key, invitation(1, STRANGER, 10)?).await?;
    let owner_view = store.members(&key, TEST_NOW_MS + 20).await?;
    let received = store.invitations(STRANGER, TEST_NOW_MS + 20).await?;
    let unseen = store.invitations(OWNER, TEST_NOW_MS + 20).await?;
    let before = store
        .find_project(STRANGER, &ProjectKey::parse(PROJECT_KEY)?)
        .await?;

    // Act
    let joined = store
        .accept_invitation(STRANGER, &invitation_id(1)?, TEST_NOW_MS + 30)
        .await?;

    // Assert
    assert_eq!(invited, invitation(1, STRANGER, 10)?);
    assert_eq!(owner_view.invitations, std::slice::from_ref(&invited));
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].invitation, invited);
    assert_eq!(received[0].project, project(PROJECT_KEY)?);
    assert_eq!(unseen, []);
    assert_eq!(before, None);
    assert_eq!(joined, project(PROJECT_KEY)?);
    assert_eq!(
        store
            .find_project(STRANGER, &ProjectKey::parse(PROJECT_KEY)?)
            .await?,
        Some(project(PROJECT_KEY)?)
    );
    let owner_view = store.members(&key, TEST_NOW_MS + 40).await?.to_api();
    let member_view = store
        .members(&as_member(STRANGER)?, TEST_NOW_MS + 40)
        .await?
        .to_api();
    assert_eq!(owner_view.invitations, []);
    assert_eq!(owner_view, member_view);
    let roles: Vec<(u64, MemberRole, u64, u64)> = owner_view
        .members
        .iter()
        .map(|member| {
            (
                member.github_id,
                member.role,
                member.added_by,
                member.added_at_ms,
            )
        })
        .collect();
    assert_eq!(
        roles,
        [
            (OWNER, MemberRole::Owner, OWNER, TEST_NOW_MS),
            (STRANGER, MemberRole::Member, OWNER, TEST_NOW_MS + 30),
        ]
    );
    assert_eq!(store.invitations(STRANGER, TEST_NOW_MS + 40).await?, []);
    assert!(refused(
        &store
            .accept_invitation(STRANGER, &invitation_id(1)?, TEST_NOW_MS + 40)
            .await,
        &Refusal::InvitationNotFound
    ));

    Ok(())
}

pub(crate) async fn only_the_owner_invites_and_revokes(store: &dyn Store) -> TestResult {
    // Arrange
    seed(store).await?;
    admit(store, &[STRANGER], 1).await?;
    let owner = key()?;
    let member = as_member(STRANGER)?;
    let outsider = as_member(77)?;
    store.invite(&owner, invitation(2, 88, 0)?).await?;

    // Act
    let outcomes = [
        store.invite(&member, invitation(3, 99, 0)?).await,
        store.invite(&outsider, invitation(4, 99, 0)?).await,
        store.invite(&owner, invitation(5, STRANGER, 0)?).await,
        store.invite(&owner, invitation(6, OWNER, 0)?).await,
    ];
    let revocations = [
        store
            .revoke_invitation(&member, &invitation_id(2)?, TEST_NOW_MS)
            .await,
        store
            .revoke_invitation(&outsider, &invitation_id(2)?, TEST_NOW_MS)
            .await,
        store
            .revoke_invitation(&owner, &invitation_id(9)?, TEST_NOW_MS)
            .await,
    ];
    let member_reads = store.members(&member, TEST_NOW_MS).await?;
    let outsider_reads = store.members(&outsider, TEST_NOW_MS).await;
    let revoked = store
        .revoke_invitation(&owner, &invitation_id(2)?, TEST_NOW_MS)
        .await;

    // Assert
    assert!(refused(&outcomes[0], &Refusal::NotOwner));
    assert!(refused(&outcomes[1], &Refusal::ProjectNotFound));
    assert!(refused(&outcomes[2], &Refusal::AlreadyMember));
    assert!(refused(&outcomes[3], &Refusal::AlreadyMember));
    assert!(refused(&revocations[0], &Refusal::NotOwner));
    assert!(refused(&revocations[1], &Refusal::ProjectNotFound));
    assert!(refused(&revocations[2], &Refusal::InvitationNotFound));
    assert_eq!(member_reads.invitations, []);
    assert!(refused(&outsider_reads, &Refusal::ProjectNotFound));
    assert!(revoked.is_ok());
    assert_eq!(store.invitations(88, TEST_NOW_MS).await?, []);
    assert_eq!(store.members(&owner, TEST_NOW_MS).await?.invitations, []);
    assert!(refused(
        &store
            .accept_invitation(88, &invitation_id(2)?, TEST_NOW_MS)
            .await,
        &Refusal::InvitationNotFound
    ));

    Ok(())
}

pub(crate) async fn only_the_invitee_answers_and_an_expired_invitation_is_gone(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let key = key()?;
    store.invite(&key, invitation(1, STRANGER, 0)?).await?;
    store.invite(&key, invitation(2, 88, 0)?).await?;
    let expiry = TEST_NOW_MS + INVITATION_TTL_MS;

    // Act
    let by_another = [
        store
            .accept_invitation(OWNER, &invitation_id(1)?, TEST_NOW_MS)
            .await
            .map(|_| ()),
        store
            .decline_invitation(88, &invitation_id(1)?, TEST_NOW_MS)
            .await,
    ];
    let declined = store
        .decline_invitation(88, &invitation_id(2)?, TEST_NOW_MS)
        .await;
    let expired = [
        store
            .accept_invitation(STRANGER, &invitation_id(1)?, expiry)
            .await
            .map(|_| ()),
        store
            .decline_invitation(STRANGER, &invitation_id(1)?, expiry)
            .await,
        store
            .revoke_invitation(&key, &invitation_id(1)?, expiry)
            .await,
    ];

    // Assert
    assert!(
        by_another
            .iter()
            .all(|outcome| refused(outcome, &Refusal::InvitationNotFound))
    );
    assert!(declined.is_ok());
    assert_eq!(store.invitations(88, TEST_NOW_MS).await?, []);
    assert_eq!(store.members(&key, TEST_NOW_MS).await?.members.len(), 1);
    assert!(
        expired
            .iter()
            .all(|outcome| refused(outcome, &Refusal::InvitationNotFound))
    );
    assert_eq!(store.invitations(STRANGER, expiry - 1).await?.len(), 1);
    assert_eq!(store.invitations(STRANGER, expiry).await?, []);
    assert_eq!(store.members(&key, expiry).await?.invitations, []);
    let renewed = store
        .invite(&key, invitation(3, STRANGER, INVITATION_TTL_MS)?)
        .await?;
    assert_eq!(renewed, invitation(3, STRANGER, INVITATION_TTL_MS)?);
    assert!(
        store
            .accept_invitation(STRANGER, &invitation_id(3)?, expiry)
            .await
            .is_ok()
    );

    Ok(())
}

pub(crate) async fn inviting_again_renews_the_pending_invitation(store: &dyn Store) -> TestResult {
    // Arrange
    seed(store).await?;
    let key = key()?;
    store.invite(&key, invitation(1, STRANGER, 0)?).await?;

    // Act
    let renewed = store.invite(&key, invitation(2, STRANGER, 500)?).await?;

    // Assert
    assert_eq!(
        renewed,
        Invitation {
            id: invitation_id(1)?,
            ..invitation(2, STRANGER, 500)?
        }
    );
    assert_eq!(
        store.members(&key, TEST_NOW_MS).await?.invitations,
        [renewed]
    );
    assert!(refused(
        &store
            .accept_invitation(STRANGER, &invitation_id(2)?, TEST_NOW_MS)
            .await,
        &Refusal::InvitationNotFound
    ));

    Ok(())
}

pub(crate) async fn a_project_keeps_to_its_members_and_pending_invitations(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let key = key()?;
    let invitees: Vec<u64> = (100..).take(PROJECT_INVITATIONS_MAX).collect();
    for (number, invitee) in (1..).zip(&invitees) {
        store.invite(&key, invitation(number, *invitee, 0)?).await?;
    }

    // Act
    let past_invitations = store.invite(&key, invitation(50, 99, 0)?).await;
    let renewal = store.invite(&key, invitation(51, 100, 1)?).await;
    for (number, invitee) in (1..).zip(&invitees).take(PROJECT_MEMBERS_MAX - 1) {
        store
            .accept_invitation(*invitee, &invitation_id(number)?, TEST_NOW_MS + 2)
            .await?;
    }
    let last = invitees[PROJECT_MEMBERS_MAX - 1];
    let past_members = store
        .accept_invitation(
            last,
            &invitation_id(u64::try_from(PROJECT_MEMBERS_MAX).unwrap_or_default())?,
            TEST_NOW_MS + 3,
        )
        .await;
    let full = store.invite(&key, invitation(52, 99, 3)?).await;

    // Assert
    let invitations = Refusal::LimitReached(
        "The project has 20 pending invitations, its limit; revoke one first".to_owned(),
    );
    let members = Refusal::LimitReached("The project has 20 members, its limit".to_owned());
    assert!(refused(&past_invitations, &invitations));
    assert!(renewal.is_ok());
    assert!(refused(&past_members, &members));
    assert!(refused(&full, &members));
    assert_eq!(
        store.members(&key, TEST_NOW_MS + 3).await?.members.len(),
        PROJECT_MEMBERS_MAX
    );
    assert_eq!(store.invitations(last, TEST_NOW_MS + 3).await?.len(), 1);

    Ok(())
}

pub(crate) async fn simultaneous_acceptances_and_a_revocation_settle_once(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let key = key()?;
    let members: Vec<u64> = (200..).take(PROJECT_MEMBERS_MAX - 2).collect();
    admit(store, &members, 10).await?;
    let racers: Vec<u64> = (300..306).collect();
    for (number, racer) in (1..).zip(&racers) {
        store.invite(&key, invitation(number, *racer, 0)?).await?;
    }
    let ids: Vec<InvitationId> = (1..=6).map(invitation_id).collect::<Result<_, _>>()?;

    // Act
    let accepted = join_all(
        racers
            .iter()
            .zip(&ids)
            .map(|(racer, id)| store.accept_invitation(*racer, id, TEST_NOW_MS)),
    );
    let revoked = store.revoke_invitation(&key, &ids[0], TEST_NOW_MS);
    let (accepted, revoked) = futures_util::join!(accepted, revoked);

    // Assert
    let joined = accepted.iter().filter(|outcome| outcome.is_ok()).count();
    assert_eq!(joined, 1, "{accepted:?}");
    assert!(accepted.iter().all(|outcome| {
        outcome.is_ok()
            || refused(outcome, &Refusal::InvitationNotFound)
            || refused(
                outcome,
                &Refusal::LimitReached("The project has 20 members, its limit".to_owned()),
            )
    }));
    let first_joined = accepted[0].is_ok();
    assert_eq!(revoked.is_ok(), !first_joined, "{revoked:?}");
    assert_eq!(
        store.members(&key, TEST_NOW_MS).await?.members.len(),
        PROJECT_MEMBERS_MAX
    );

    Ok(())
}

pub(crate) async fn an_invitee_reads_its_invitations_the_oldest_first(
    store: &dyn Store,
) -> TestResult {
    // Arrange: the stranger invited to `acme` after account 77's `beta`.
    seed(store).await?;
    let beta = owned("beta", 77)?;
    store
        .create_project(
            Project {
                id: beta.project.clone(),
                ..project("beta")?
            },
            Seed::default(),
        )
        .await?;
    store.invite(&key()?, invitation(1, STRANGER, 10)?).await?;
    store
        .invite(
            &beta,
            Invitation::new(invitation_id(2)?, STRANGER, 77, TEST_NOW_MS),
        )
        .await?;

    // Act
    let received = store.invitations(STRANGER, TEST_NOW_MS + 20).await?;

    // Assert
    let keys: Vec<(&str, u64)> = received
        .iter()
        .map(|received| (received.project.id.key.as_str(), received.project.id.owner))
        .collect();
    assert_eq!(keys, [("beta", 77), (PROJECT_KEY, OWNER)]);

    Ok(())
}

/// The refusal of an invitee that holds [`ACCOUNT_INVITATIONS_MAX`]
/// pending invitations.
pub(crate) fn account_full() -> Refusal {
    Refusal::LimitReached("That account holds 20 pending invitations, its limit".to_owned())
}

/// Creates `count` projects `p0`, `p1`, …, each owned by an account of its
/// own from 500 on, and returns them as their owners ask for them.
pub(crate) async fn other_projects(
    store: &dyn Store,
    count: usize,
) -> TestResult<Vec<ProjectAccess>> {
    let mut projects = Vec::new();
    for (index, owner) in (500..).take(count).enumerate() {
        let access = owned(&format!("p{index}"), owner)?;
        store
            .create_project(
                Project {
                    id: access.project.clone(),
                    ..project("p0")?
                },
                Seed::default(),
            )
            .await?;
        projects.push(access);
    }

    Ok(projects)
}

/// Returns invitation `number` of `invitee` by the owner of `access`,
/// `offset_ms` after [`TEST_NOW_MS`].
pub(crate) fn invitation_by(
    access: &ProjectAccess,
    number: u64,
    invitee: u64,
    offset_ms: u64,
) -> TestResult<Invitation> {
    Ok(Invitation::new(
        invitation_id(number)?,
        invitee,
        access.project.owner,
        TEST_NOW_MS + offset_ms,
    ))
}

pub(crate) async fn an_account_keeps_to_its_limit_of_pending_invitations(
    store: &dyn Store,
) -> TestResult {
    // Arrange: the stranger holds the limit of invitations, one per project.
    let projects = other_projects(store, ACCOUNT_INVITATIONS_MAX + 1).await?;
    let full = &projects[..ACCOUNT_INVITATIONS_MAX];
    let last = &projects[ACCOUNT_INVITATIONS_MAX];
    for (number, access) in (1..).zip(full) {
        store
            .invite(access, invitation_by(access, number, STRANGER, 0)?)
            .await?;
    }

    // Act
    let past_limit = store
        .invite(last, invitation_by(last, 100, STRANGER, 1)?)
        .await;
    let renewal = store
        .invite(&full[0], invitation_by(&full[0], 101, STRANGER, 1)?)
        .await;
    let other_invitee = store.invite(last, invitation_by(last, 102, 77, 1)?).await;
    store
        .decline_invitation(STRANGER, &invitation_id(2)?, TEST_NOW_MS + 2)
        .await?;
    let after_decline = store
        .invite(last, invitation_by(last, 103, STRANGER, 3)?)
        .await;
    let again_full = store
        .invite(&full[1], invitation_by(&full[1], 104, STRANGER, 3)?)
        .await;
    let after_expiry = store
        .invite(
            &full[1],
            invitation_by(&full[1], 105, STRANGER, INVITATION_TTL_MS + 1)?,
        )
        .await;

    // Assert
    assert!(refused(&past_limit, &account_full()), "{past_limit:?}");
    assert!(renewal.is_ok(), "{renewal:?}");
    assert!(other_invitee.is_ok(), "{other_invitee:?}");
    assert!(after_decline.is_ok(), "{after_decline:?}");
    assert!(refused(&again_full, &account_full()), "{again_full:?}");
    assert!(after_expiry.is_ok(), "{after_expiry:?}");
    assert_eq!(
        store
            .invitations(STRANGER, TEST_NOW_MS + INVITATION_TTL_MS + 1)
            .await?
            .len(),
        2
    );

    Ok(())
}

pub(crate) async fn simultaneous_invitations_of_one_account_keep_to_its_limit(
    store: &dyn Store,
) -> TestResult {
    // Arrange: the stranger holds one invitation short of its limit, and
    // four more projects invite it at once.
    let projects = other_projects(store, ACCOUNT_INVITATIONS_MAX + 3).await?;
    let (held, racing) = projects.split_at(ACCOUNT_INVITATIONS_MAX - 1);
    for (number, access) in (1..).zip(held) {
        store
            .invite(access, invitation_by(access, number, STRANGER, 0)?)
            .await?;
    }

    // Act
    let invited = join_all((100..).zip(racing).map(|(number, access)| async move {
        store
            .invite(access, invitation_by(access, number, STRANGER, 0)?)
            .await
    }))
    .await;

    // Assert
    let stored = invited.iter().filter(|outcome| outcome.is_ok()).count();
    assert_eq!(stored, 1, "{invited:?}");
    assert!(
        invited
            .iter()
            .all(|outcome| outcome.is_ok() || refused(outcome, &account_full()))
    );
    assert_eq!(
        store.invitations(STRANGER, TEST_NOW_MS).await?.len(),
        ACCOUNT_INVITATIONS_MAX
    );

    Ok(())
}
