use ag_sync_types::limit::INVITATION_TTL_MS;
use ag_sync_types::model::MemberRole;

use crate::BoxError;
use crate::body::{ProjectInvitation, ProjectMember, ProjectMembers};
use crate::domain::member::{
    Departure, Invitation, InvitationId, InviteContext, Member, Members, Received, check_invite,
    check_invitee, check_member_room, check_owner, check_removal, check_transfer,
};
use crate::domain::project::{Project, ProjectId, ProjectKey};
use crate::domain::refusal::Refusal;
use crate::entropy::test_support::{CountingEntropy, FailingEntropy};

/// Returns the identifier of the invitation ending in `digit`.
fn id(digit: char) -> Result<InvitationId, Refusal> {
    InvitationId::parse(&format!("inv_{}", digit.to_string().repeat(24)))
        .ok_or_else(|| Refusal::invalid("id"))
}

fn member(github_id: u64, role: MemberRole, added_at_ms: u64) -> Member {
    Member {
        added_at_ms,
        added_by: 1,
        github_id,
        role,
    }
}

#[test]
fn an_invitation_identifier_is_inv_and_24_lowercase_hexadecimal_digits() {
    // Arrange
    let digits = "0123456789abcdef01234567";
    let cases = [
        (format!("inv_{digits}"), true),
        (format!("tok_{digits}"), false),
        (format!("inv_{}", digits.to_uppercase()), false),
        (format!("inv_{}", "g".repeat(24)), false),
        (format!("inv_{digits}0"), false),
        ("inv_".to_owned(), false),
    ];

    for (value, valid) in cases {
        // Act
        let parsed = InvitationId::parse(&value);

        // Assert
        assert_eq!(parsed.is_some(), valid, "{value}");
        assert!(parsed.is_none_or(|parsed| parsed.as_str() == value));
    }
}

#[test]
fn an_issued_identifier_is_random_and_well_formed() -> Result<(), BoxError> {
    // Arrange
    let entropy = CountingEntropy::default();

    // Act
    let issued = InvitationId::issue(&entropy)?;
    let failed = InvitationId::issue(&FailingEntropy);

    // Assert
    assert_eq!(issued.as_str(), format!("inv_{}", "01".repeat(12)));
    assert_eq!(InvitationId::parse(issued.as_str()), Some(issued));
    assert!(failed.is_err());

    Ok(())
}

#[test]
fn an_invitation_is_pending_for_fourteen_days() -> Result<(), Refusal> {
    // Arrange
    let invitation = Invitation::new(id('a')?, 7, 1, 1_000);

    // Act
    let answered = invitation.to_api();

    // Assert
    assert_eq!(invitation.expires_at_ms, 1_000 + INVITATION_TTL_MS);
    assert!(invitation.is_pending(1_000 + INVITATION_TTL_MS - 1));
    assert!(!invitation.is_pending(1_000 + INVITATION_TTL_MS));
    assert_eq!(
        answered,
        ProjectInvitation {
            expires_at_ms: 1_000 + INVITATION_TTL_MS,
            github_id: 7,
            id: format!("inv_{}", "a".repeat(24)),
            invited_at_ms: 1_000,
            invited_by: 1,
        }
    );

    Ok(())
}

#[test]
fn members_answer_the_owner_first_and_invitations_oldest_first() -> Result<(), Refusal> {
    // Arrange
    let members = Members {
        invitations: vec![
            Invitation::new(id('b')?, 9, 1, 3_000),
            Invitation::new(id('a')?, 8, 1, 2_000),
        ],
        members: vec![
            member(3, MemberRole::Member, 500),
            member(1, MemberRole::Owner, 900),
            member(2, MemberRole::Member, 500),
        ],
    };

    // Act
    let answered = members.to_api();

    // Assert
    assert_eq!(
        answered
            .members
            .iter()
            .map(|member| member.github_id)
            .collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert_eq!(
        answered
            .invitations
            .iter()
            .map(|invitation| invitation.github_id)
            .collect::<Vec<_>>(),
        [8, 9]
    );
    assert_eq!(
        Members {
            invitations: Vec::new(),
            members: vec![member(1, MemberRole::Owner, 900)],
        }
        .to_api(),
        ProjectMembers {
            invitations: Vec::new(),
            members: vec![ProjectMember {
                added_at_ms: 900,
                added_by: 1,
                github_id: 1,
                role: MemberRole::Owner,
            }],
        }
    );

    Ok(())
}

#[test]
fn a_received_invitation_names_its_project_and_owner() -> Result<(), Refusal> {
    // Arrange
    let project = Project {
        agents_decide: true,
        created_by: 1,
        created_at_ms: 10,
        id: ProjectId {
            key: ProjectKey::parse("acme")?,
            owner: 1,
        },
        name: "Acme".to_owned(),
        repositories: Vec::new(),
    };
    let received = Received {
        invitation: Invitation::new(id('c')?, 7, 1, 1_000),
        project: project.clone(),
    };

    // Act
    let answered = received.to_api();

    // Assert
    assert_eq!(answered.owner, 1);
    assert_eq!(answered.project, project.to_api());
    assert_eq!(answered.id, format!("inv_{}", "c".repeat(24)));
    assert_eq!((answered.invited_at_ms, answered.invited_by), (1_000, 1));
    assert_eq!(answered.expires_at_ms, 1_000 + INVITATION_TTL_MS);

    Ok(())
}

/// Returns the context of an invitation to a project whose members are
/// `members` and pending invitations `pending`, whose invitee holds
/// `received_elsewhere` of other projects.
fn context<'a>(
    members: &'a [u64],
    pending: &'a [u64],
    received_elsewhere: usize,
) -> InviteContext<'a> {
    InviteContext {
        members,
        pending,
        received_elsewhere,
    }
}

#[test]
fn only_the_owner_invites_an_account_that_is_no_member_within_the_limits() {
    // Arrange
    let members = [1, 2];
    let twenty: Vec<u64> = (100..120).collect();

    // Act
    let outcomes = [
        check_invite(MemberRole::Owner, context(&members, &[], 19), 7),
        check_invite(MemberRole::Member, context(&members, &[], 0), 7),
        check_invite(MemberRole::Owner, context(&members, &[], 0), 2),
        check_invite(MemberRole::Owner, context(&twenty, &[], 0), 7),
        check_invite(MemberRole::Owner, context(&members, &twenty, 0), 7),
        check_invite(MemberRole::Owner, context(&members, &twenty, 20), 119),
        check_invite(MemberRole::Owner, context(&members, &[], 20), 7),
        check_invite(MemberRole::Owner, context(&members, &twenty, 20), 7),
    ];

    // Assert
    assert_eq!(
        outcomes,
        [
            Ok(()),
            Err(Refusal::NotOwner),
            Err(Refusal::AlreadyMember),
            Err(Refusal::LimitReached(
                "The project has 20 members, its limit".to_owned()
            )),
            Err(Refusal::LimitReached(
                "The project has 20 pending invitations, its limit; revoke one first".to_owned()
            )),
            Ok(()),
            Err(Refusal::LimitReached(
                "That account holds 20 pending invitations, its limit".to_owned()
            )),
            Err(Refusal::LimitReached(
                "The project has 20 pending invitations, its limit; revoke one first".to_owned()
            )),
        ]
    );
    assert_eq!(check_owner(MemberRole::Owner), Ok(()));
    assert_eq!(check_member_room(19), Ok(()));
}

#[test]
fn an_invitee_is_a_github_identifier_a_store_keeps() {
    // Arrange
    let identifiers = [1, 0, u64::try_from(i64::MAX).unwrap_or_default(), u64::MAX];

    // Act
    let outcomes = identifiers.map(check_invitee);

    // Assert
    let refused = Err(Refusal::Invalid(
        "github_id must be a GitHub account identifier".to_owned(),
    ));
    assert_eq!(outcomes, [Ok(()), refused.clone(), Ok(()), refused]);
}

#[test]
fn the_owner_removes_any_other_member_and_a_member_but_the_owner_leaves() {
    // Arrange: account 1 owns the project; 2 and 3 are members.
    let owner = MemberRole::Owner;
    let member = MemberRole::Member;

    // Act
    let outcomes = [
        check_removal(1, owner, 2, Some(member)),
        check_removal(2, member, 2, Some(member)),
        check_removal(1, owner, 1, Some(owner)),
        check_removal(2, member, 1, Some(owner)),
        check_removal(2, member, 3, Some(member)),
        check_removal(2, member, 9, None),
        check_removal(1, owner, 9, None),
        check_removal(9, owner, 1, Some(owner)),
    ];

    // Assert
    assert_eq!(
        outcomes,
        [
            Ok(Departure::Removed),
            Ok(Departure::Left),
            Err(Refusal::OwnerCannotLeave),
            Err(Refusal::NotOwner),
            Err(Refusal::NotOwner),
            Err(Refusal::NotOwner),
            Err(Refusal::MemberNotFound),
            Err(Refusal::OwnerCannotLeave),
        ]
    );
}

#[test]
fn only_the_owner_hands_ownership_and_only_to_another_member() {
    // Arrange: account 1 owns the project; 2 and 3 are members; 9 is none.
    let owner = MemberRole::Owner;
    let member = MemberRole::Member;
    let itself = Err(Refusal::Invalid(
        "member must be another member of the project, not its owner".to_owned(),
    ));

    // Act
    let outcomes = [
        check_transfer(1, owner, 2, Some(member)),
        check_transfer(1, owner, 9, None),
        check_transfer(1, owner, 1, Some(owner)),
        check_transfer(2, member, 3, Some(member)),
        check_transfer(2, member, 2, Some(member)),
        check_transfer(2, member, 9, None),
        check_transfer(2, member, 1, Some(owner)),
    ];

    // Assert
    assert_eq!(
        outcomes,
        [
            Ok(()),
            Err(Refusal::MemberNotFound),
            itself,
            Err(Refusal::NotOwner),
            Err(Refusal::NotOwner),
            Err(Refusal::NotOwner),
            Err(Refusal::NotOwner),
        ]
    );
}

#[test]
fn a_departure_notes_why_it_released_a_claim() {
    // Act
    let notes = [
        Departure::Removed.note("octocat"),
        Departure::Left.note("octocat"),
    ];

    // Assert
    assert_eq!(
        notes,
        [
            "Released: octocat was removed from the project.",
            "Released: octocat left the project.",
        ]
    );
}
