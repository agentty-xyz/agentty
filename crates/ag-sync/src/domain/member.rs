//! Members and invitations: who may read and change a project, and how an
//! account joins and leaves one. Only the owner invites, revokes, removes
//! members, and hands ownership to another member; only the invitee
//! accepts or declines; a member but the owner leaves on its own; an
//! invitation is pending for [`INVITATION_TTL_MS`]; a project has at most
//! [`PROJECT_MEMBERS_MAX`]
//! members and [`PROJECT_INVITATIONS_MAX`] pending invitations, and an
//! account holds at most [`ACCOUNT_INVITATIONS_MAX`]. Every store decides
//! with these rules under the project's lock.

use ag_sync_types::limit::{
    ACCOUNT_INVITATIONS_MAX, INVITATION_TTL_MS, PROJECT_INVITATIONS_MAX, PROJECT_MEMBERS_MAX,
};
use ag_sync_types::model::MemberRole;

use crate::body::{ProjectInvitation, ProjectMember, ProjectMembers};
use crate::domain::project::Project;
use crate::domain::refusal::Refusal;
use crate::domain::secret::{self, INVITATION_ID_PREFIX};
use crate::entropy::Entropy;
use crate::{BoxError, body};

/// Lowercase hexadecimal digits of an invitation identifier after its
/// prefix.
const INVITATION_ID_DIGITS: usize = 24;

/// A member of a project.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Member {
    /// When it became a member, in Unix epoch milliseconds.
    pub added_at_ms: u64,
    /// The account that added it: the owner, or the owner itself.
    pub added_by: u64,
    /// The member's GitHub identifier.
    pub github_id: u64,
    /// What the member may do.
    pub role: MemberRole,
}

impl Member {
    /// Returns the member as the API answers it.
    pub fn to_api(&self) -> ProjectMember {
        ProjectMember {
            added_at_ms: self.added_at_ms,
            added_by: self.added_by,
            github_id: self.github_id,
            role: self.role,
        }
    }
}

/// What names an invitation: [`INVITATION_ID_PREFIX`] and 24 lowercase
/// hexadecimal digits, random and unrelated to its project and invitee.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct InvitationId(String);

impl InvitationId {
    /// Returns a new random identifier from `entropy`.
    ///
    /// # Errors
    ///
    /// Returns an error when `entropy` fails.
    pub fn issue(entropy: &dyn Entropy) -> Result<Self, BoxError> {
        Ok(Self(secret::invitation_id(entropy)?))
    }

    /// Returns `value` as an invitation identifier, or `None` for any other
    /// shape, which names no invitation.
    pub fn parse(value: &str) -> Option<Self> {
        value
            .strip_prefix(INVITATION_ID_PREFIX)
            .is_some_and(|digits| {
                digits.len() == INVITATION_ID_DIGITS
                    && digits
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
            })
            .then(|| Self(value.to_owned()))
    }

    /// Returns the identifier's text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// An invitation to a project.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Invitation {
    /// When it stops being pending.
    pub expires_at_ms: u64,
    /// Names the invitation.
    pub id: InvitationId,
    /// The GitHub identifier of the account it invites.
    pub invitee: u64,
    /// When it was made or last renewed.
    pub invited_at_ms: u64,
    /// The owner that invited.
    pub invited_by: u64,
}

impl Invitation {
    /// Returns the invitation `id` of the account `invitee` that `invited_by`
    /// makes at `now_ms`, pending for [`INVITATION_TTL_MS`].
    pub fn new(id: InvitationId, invitee: u64, invited_by: u64, now_ms: u64) -> Self {
        Self {
            expires_at_ms: now_ms.saturating_add(INVITATION_TTL_MS),
            id,
            invitee,
            invited_at_ms: now_ms,
            invited_by,
        }
    }

    /// Returns whether the invitation is still pending at `now_ms`.
    pub fn is_pending(&self, now_ms: u64) -> bool {
        now_ms < self.expires_at_ms
    }

    /// Returns the invitation as its project's owner reads it.
    pub fn to_api(&self) -> ProjectInvitation {
        ProjectInvitation {
            expires_at_ms: self.expires_at_ms,
            github_id: self.invitee,
            id: self.id.as_str().to_owned(),
            invited_at_ms: self.invited_at_ms,
            invited_by: self.invited_by,
        }
    }
}

/// A pending invitation as its invitee reads it, with its project.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Received {
    /// The invitation.
    pub invitation: Invitation,
    /// The project it invites to.
    pub project: Project,
}

impl Received {
    /// Returns the invitation as the API answers its invitee.
    pub fn to_api(&self) -> body::Invitation {
        body::Invitation {
            expires_at_ms: self.invitation.expires_at_ms,
            id: self.invitation.id.as_str().to_owned(),
            invited_at_ms: self.invitation.invited_at_ms,
            invited_by: self.invitation.invited_by,
            owner: self.project.id.owner,
            project: self.project.to_api(),
        }
    }
}

/// A project's members and pending invitations, as a store reads them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Members {
    /// Its invitations pending at the time of the read, empty unless the
    /// reader is its owner.
    pub invitations: Vec<Invitation>,
    /// The members, the owner first.
    pub members: Vec<Member>,
}

impl Members {
    /// Returns the members and invitations as the API answers
    /// them: the owner first, then by when each was added; the invitations
    /// oldest first.
    pub fn to_api(&self) -> ProjectMembers {
        let mut members = self.members.clone();
        members.sort_by_key(|member| {
            (
                member.role != MemberRole::Owner,
                member.added_at_ms,
                member.github_id,
            )
        });
        let mut invitations = self.invitations.clone();
        invitations.sort_by(|left, right| {
            (left.invited_at_ms, &left.id).cmp(&(right.invited_at_ms, &right.id))
        });

        ProjectMembers {
            invitations: invitations.iter().map(Invitation::to_api).collect(),
            members: members.iter().map(Member::to_api).collect(),
        }
    }
}

/// Checks that `github_id`, the account to invite, is a GitHub identifier
/// a store keeps: from 1 to `i64::MAX`.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `github_id` for any other.
pub fn check_invitee(github_id: u64) -> Result<(), Refusal> {
    if github_id == 0 || i64::try_from(github_id).is_err() {
        return Err(Refusal::invalid(
            "github_id must be a GitHub account identifier",
        ));
    }

    Ok(())
}

/// What an invitation is decided against: the project's members and its
/// invitations pending at the time, by account, and how many invitations
/// of other projects the invitee holds pending at the time.
#[derive(Clone, Copy, Debug)]
pub struct InviteContext<'a> {
    /// The identifiers of the project's members.
    pub members: &'a [u64],
    /// The identifiers of those with a pending invitation.
    pub pending: &'a [u64],
    /// How many invitations the invitee holds to other projects.
    pub received_elsewhere: usize,
}

/// Decides whether the member of role `role` may invite `invitee` to a
/// project in `context`. Inviting an account with a pending invitation
/// renews it, which takes no new place among the project's pending ones or
/// the invitee's.
///
/// # Errors
///
/// Refuses with `NotOwner` for any role but the owner's, `AlreadyMember`
/// for a member, and `LimitReached` when the project has
/// [`PROJECT_MEMBERS_MAX`] members or [`PROJECT_INVITATIONS_MAX`] pending
/// invitations, or the invitee holds [`ACCOUNT_INVITATIONS_MAX`] pending
/// invitations of other projects. That refusal names no other project.
pub fn check_invite(
    role: MemberRole,
    context: InviteContext<'_>,
    invitee: u64,
) -> Result<(), Refusal> {
    check_owner(role)?;
    if context.members.contains(&invitee) {
        return Err(Refusal::AlreadyMember);
    }
    check_member_room(context.members.len())?;
    if context.pending.contains(&invitee) {
        return Ok(());
    }
    if context.pending.len() >= PROJECT_INVITATIONS_MAX {
        return Err(Refusal::LimitReached(format!(
            "The project has {PROJECT_INVITATIONS_MAX} pending invitations, its limit; revoke one \
             first"
        )));
    }
    if context.received_elsewhere >= ACCOUNT_INVITATIONS_MAX {
        return Err(Refusal::LimitReached(format!(
            "That account holds {ACCOUNT_INVITATIONS_MAX} pending invitations, its limit"
        )));
    }

    Ok(())
}

/// Decides whether the member of role `role` may change the project's
/// invitations.
///
/// # Errors
///
/// Refuses with `NotOwner` for any role but the owner's.
pub fn check_owner(role: MemberRole) -> Result<(), Refusal> {
    if role == MemberRole::Owner {
        Ok(())
    } else {
        Err(Refusal::NotOwner)
    }
}

/// Decides whether a project with `members` members takes one more.
///
/// # Errors
///
/// Refuses with `LimitReached` when it has [`PROJECT_MEMBERS_MAX`].
pub fn check_member_room(members: usize) -> Result<(), Refusal> {
    if members >= PROJECT_MEMBERS_MAX {
        return Err(Refusal::LimitReached(format!(
            "The project has {PROJECT_MEMBERS_MAX} members, its limit"
        )));
    }

    Ok(())
}

/// How an account stops being a member of a project.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Departure {
    /// The owner removed it.
    Removed,
    /// It left on its own.
    Left,
}

impl Departure {
    /// Returns the note of the `claim_released` event that ends a claim of
    /// the departing account, whose claim recorded the login `login`.
    pub fn note(self, login: &str) -> String {
        match self {
            Self::Removed => format!("Released: {login} was removed from the project."),
            Self::Left => format!("Released: {login} left the project."),
        }
    }
}

/// Decides whether the member `asker`, of role `asker_role`, may make the
/// account `departing`, of role `departing_role` in the project or `None`
/// when it is no member, stop being a member: a member leaves on its own,
/// and the owner removes any other member.
///
/// # Errors
///
/// Refuses with `OwnerCannotLeave` when the departing account is the owner,
/// `NotOwner` when a member that is not the owner names another account,
/// and `MemberNotFound` when the owner names an account that is no member.
pub fn check_removal(
    asker: u64,
    asker_role: MemberRole,
    departing: u64,
    departing_role: Option<MemberRole>,
) -> Result<Departure, Refusal> {
    if departing != asker {
        check_owner(asker_role)?;
    }
    match departing_role {
        None => Err(Refusal::MemberNotFound),
        Some(MemberRole::Owner) => Err(Refusal::OwnerCannotLeave),
        Some(MemberRole::Member) if departing == asker => Ok(Departure::Left),
        Some(MemberRole::Member) => Ok(Departure::Removed),
    }
}

/// Decides whether the member `asker`, of role `asker_role`, may hand
/// ownership of the project to the account `heir`, of role `heir_role` in
/// the project or `None` when it is no member.
///
/// # Errors
///
/// Refuses with `NotOwner` when the asker is not the owner, whomever it
/// names, `MemberNotFound` when `heir` is no member, and `Invalid` naming
/// `member` when `heir` is the owner itself.
pub fn check_transfer(
    asker: u64,
    asker_role: MemberRole,
    heir: u64,
    heir_role: Option<MemberRole>,
) -> Result<(), Refusal> {
    check_owner(asker_role)?;
    match heir_role {
        None => Err(Refusal::MemberNotFound),
        Some(_) if heir == asker => Err(Refusal::Invalid(
            "member must be another member of the project, not its owner".to_owned(),
        )),
        Some(_) => Ok(()),
    }
}

#[cfg(test)]
#[path = "member_test.rs"]
mod tests;
