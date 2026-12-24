//! How the Postgres store keeps members and invitations: the statements of
//! `project_members` and `project_invitations` and the decoding of their
//! rows. A project is reached through the asking member's row, as
//! [`record::member_project!`] requires, except by accepting, which reaches
//! it only through the invitee's own pending invitation, locked after its
//! project as every change of invitations locks them. Inviting alone takes
//! the invitee's account lock, before the project's row.

use ag_sync_types::model::MemberRole;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, PgPool};

use crate::domain::account::Account;
use crate::domain::block_wait::KnownLogin;
use crate::domain::member::{
    self, Invitation, InvitationId, InviteContext, Member, Members, Received,
};
use crate::domain::project::{Project, ProjectAccess};
use crate::domain::refusal::{Refusal, SyncError};
use crate::store::postgres::failure::undecodable;
use crate::store::postgres::record::{self, column};

/// The columns of `project_invitations i` that [`invitation_of`] reads.
macro_rules! invitation_columns {
    () => {
        "i.id, i.github_id, i.invited_by, i.invited_at_ms, i.expires_at_ms"
    };
}

/// Returns the `id` of the row of the project `access` names and the asking
/// member's role, when that account is one of its members; with `lock`,
/// it locks the project's row `FOR UPDATE` and the member row
/// `FOR KEY SHARE`, as every write does.
async fn member_role(
    connection: &mut PgConnection,
    access: &ProjectAccess,
    lock: bool,
) -> Result<(i64, MemberRole), SyncError> {
    let statement = if lock {
        record::member_project!("p.id, m.role", " FOR UPDATE OF p FOR KEY SHARE OF m")
    } else {
        record::member_project!("p.id, m.role", "")
    };
    let row = record::bind_access(sqlx::query(statement), access)
        .fetch_optional(connection)
        .await?
        .ok_or(Refusal::ProjectNotFound)?;
    let role: String = column(&row, "role")?;

    Ok((column(&row, "id")?, role_of(&role)?))
}

/// Returns the members of the project and, for its owner, its invitations
/// pending at `now_ms`, in one read-only transaction.
pub(crate) async fn members(
    pool: &PgPool,
    access: &ProjectAccess,
    now_ms: u64,
) -> Result<Members, SyncError> {
    let mut read = pool.begin_with(super::store::BEGIN_READ).await?;
    let (project, role) = member_role(&mut read, access, false).await?;
    let rows = sqlx::query(
        "SELECT github_id, role, added_by, added_at_ms FROM project_members WHERE project_id = $1",
    )
    .bind(project)
    .fetch_all(&mut *read)
    .await?;
    let members = rows.iter().map(member_of).collect::<Result<_, _>>()?;
    let invitations = if role == MemberRole::Owner {
        pending(&mut read, project, now_ms).await?
    } else {
        Vec::new()
    };
    read.commit().await?;

    Ok(Members {
        invitations,
        members,
    })
}

/// Returns the logins the members of the project whose row is `project` are
/// known by: of the roster, of their tokens, of the claims they hold there,
/// and of the tasks they created there, each login of a member once.
pub(crate) async fn member_logins(
    connection: &mut PgConnection,
    project: i64,
) -> Result<Vec<KnownLogin>, SyncError> {
    let rows: Vec<(i64, String, i64)> = sqlx::query_as(
        "SELECT k.github_id, k.login, max(k.seen_at_ms) FROM (SELECT id AS github_id, login, \
         added_at_ms AS seen_at_ms FROM roster_members UNION ALL SELECT github_id, github_login \
         COLLATE \"C\", created_at_ms FROM tokens UNION ALL SELECT github_id, github_login \
         COLLATE \"C\", claimed_at_ms FROM claims WHERE project_id = $1 AND ended_at_ms IS NULL \
         UNION ALL SELECT created_by_github_id, created_by COLLATE \"C\", created_at_ms FROM \
         tasks WHERE project_id = $1) k JOIN project_members m ON m.project_id = $1 AND \
         m.github_id = k.github_id GROUP BY k.github_id, k.login",
    )
    .bind(project)
    .fetch_all(connection)
    .await?;

    Ok(rows
        .into_iter()
        .map(|(github_id, github_login, seen_at_ms)| KnownLogin {
            account: Account {
                github_id: github_id.cast_unsigned(),
                github_login,
            },
            seen_at_ms: seen_at_ms.cast_unsigned(),
        })
        .collect())
}

/// Returns the invitations of the project whose row is `project` pending
/// at `now_ms`.
async fn pending(
    connection: &mut PgConnection,
    project: i64,
    now_ms: u64,
) -> Result<Vec<Invitation>, SyncError> {
    let rows = sqlx::query(concat!(
        "SELECT ",
        invitation_columns!(),
        " FROM project_invitations i WHERE i.project_id = $1 AND i.expires_at_ms > $2"
    ))
    .bind(project)
    .bind(record::bound(now_ms))
    .fetch_all(connection)
    .await?;

    rows.iter().map(invitation_of).collect()
}

/// Takes the transaction-scoped advisory lock of the account `github_id`,
/// which inviting it takes before any project's row, so the invitations it
/// holds change one at a time.
pub(super) async fn lock_account(
    connection: &mut PgConnection,
    github_id: u64,
) -> Result<(), SyncError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('sync.account', $1))")
        .bind(record::bound(github_id))
        .execute(connection)
        .await?;

    Ok(())
}

/// Invites `invitation.invitee` to the project for its owner, under the
/// invitee's account lock and then the project's lock, renewing a pending
/// invitation of that account. Only the project's owner takes the account
/// lock: the asking account's role is read first, without a lock. The
/// transaction is `READ COMMITTED`, so each statement after the locks sees
/// what the invitations that held them before committed.
pub(crate) async fn invite(
    pool: &PgPool,
    access: &ProjectAccess,
    invitation: Invitation,
) -> Result<Invitation, SyncError> {
    let mut transaction = pool.begin().await?;
    let (_, role) = member_role(&mut transaction, access, false).await?;
    member::check_owner(role)?;
    lock_account(&mut transaction, invitation.invitee).await?;
    let (project, role) = member_role(&mut transaction, access, true).await?;
    sqlx::query("DELETE FROM project_invitations WHERE project_id = $1 AND expires_at_ms <= $2")
        .bind(project)
        .bind(record::bound(invitation.invited_at_ms))
        .execute(&mut *transaction)
        .await?;
    let members: Vec<i64> =
        sqlx::query_scalar("SELECT github_id FROM project_members WHERE project_id = $1")
            .bind(project)
            .fetch_all(&mut *transaction)
            .await?;
    let pending: Vec<i64> =
        sqlx::query_scalar("SELECT github_id FROM project_invitations WHERE project_id = $1")
            .bind(project)
            .fetch_all(&mut *transaction)
            .await?;
    let received_elsewhere: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM project_invitations WHERE github_id = $1 AND project_id <> $2 AND \
         expires_at_ms > $3",
    )
    .bind(record::bound(invitation.invitee))
    .bind(project)
    .bind(record::bound(invitation.invited_at_ms))
    .fetch_one(&mut *transaction)
    .await?;
    member::check_invite(
        role,
        InviteContext {
            members: &members
                .into_iter()
                .map(i64::cast_unsigned)
                .collect::<Vec<_>>(),
            pending: &pending
                .into_iter()
                .map(i64::cast_unsigned)
                .collect::<Vec<_>>(),
            received_elsewhere: usize::try_from(received_elsewhere).unwrap_or(usize::MAX),
        },
        invitation.invitee,
    )?;
    let row = sqlx::query(concat!(
        "INSERT INTO project_invitations AS i (id, project_id, github_id, invited_by, \
         invited_at_ms, expires_at_ms) VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (project_id, \
         github_id) DO UPDATE SET invited_by = EXCLUDED.invited_by, invited_at_ms = \
         EXCLUDED.invited_at_ms, expires_at_ms = EXCLUDED.expires_at_ms RETURNING ",
        invitation_columns!()
    ))
    .bind(invitation.id.as_str())
    .bind(project)
    .bind(invitation.invitee.cast_signed())
    .bind(invitation.invited_by.cast_signed())
    .bind(invitation.invited_at_ms.cast_signed())
    .bind(invitation.expires_at_ms.cast_signed())
    .fetch_one(&mut *transaction)
    .await?;
    let stored = invitation_of(&row)?;
    transaction.commit().await?;

    Ok(stored)
}

/// Ends the project's invitation `id` pending at `now_ms` for its owner,
/// under the project's lock.
pub(crate) async fn revoke(
    pool: &PgPool,
    access: &ProjectAccess,
    id: &InvitationId,
    now_ms: u64,
) -> Result<(), SyncError> {
    let mut transaction = pool.begin().await?;
    let (project, role) = member_role(&mut transaction, access, true).await?;
    member::check_owner(role)?;
    let deleted = sqlx::query(
        "DELETE FROM project_invitations WHERE id = $1 AND project_id = $2 AND expires_at_ms > $3",
    )
    .bind(id.as_str())
    .bind(project)
    .bind(record::bound(now_ms))
    .execute(&mut *transaction)
    .await?;
    if deleted.rows_affected() == 0 {
        return Err(Refusal::InvitationNotFound.into());
    }
    transaction.commit().await?;

    Ok(())
}

/// Returns the invitations of the account `invitee` pending at `now_ms`,
/// each with its project, oldest first.
pub(crate) async fn received(
    pool: &PgPool,
    invitee: u64,
    now_ms: u64,
) -> Result<Vec<Received>, SyncError> {
    let rows = sqlx::query(concat!(
        "SELECT ",
        invitation_columns!(),
        ", p.key, p.name, p.repositories, p.created_at_ms, p.owner_github_id, \
         p.created_by_github_id, p.agents_decide FROM project_invitations i JOIN projects p ON \
         p.id = i.project_id WHERE i.github_id = $1 AND i.expires_at_ms > $2 ORDER BY \
         i.invited_at_ms, i.id"
    ))
    .bind(record::bound(invitee))
    .bind(record::bound(now_ms))
    .fetch_all(pool)
    .await?;

    rows.iter()
        .map(|row| {
            Ok(Received {
                invitation: invitation_of(row)?,
                project: record::project_of(row)?,
            })
        })
        .collect()
}

/// Accepts the invitation `id` of the account `invitee` pending at
/// `now_ms`, in one transaction: the invitation, then its project's row
/// `FOR UPDATE`, then the invitation again `FOR UPDATE`, so a revocation or
/// another acceptance that came first leaves none to accept.
pub(crate) async fn accept(
    pool: &PgPool,
    invitee: u64,
    id: &InvitationId,
    now_ms: u64,
) -> Result<Project, SyncError> {
    let mut transaction = pool.begin().await?;
    let project: i64 = sqlx::query_scalar(
        "SELECT project_id FROM project_invitations WHERE id = $1 AND github_id = $2 AND \
         expires_at_ms > $3",
    )
    .bind(id.as_str())
    .bind(record::bound(invitee))
    .bind(record::bound(now_ms))
    .fetch_optional(&mut *transaction)
    .await?
    .ok_or(Refusal::InvitationNotFound)?;
    let row = sqlx::query(
        "SELECT p.key, p.name, p.repositories, p.created_at_ms, p.owner_github_id, \
         p.created_by_github_id, p.agents_decide FROM projects p WHERE p.id = $1 FOR UPDATE",
    )
    .bind(project)
    .fetch_one(&mut *transaction)
    .await?;
    let joined = record::project_of(&row)?;
    let invited_by: i64 = sqlx::query_scalar(
        "SELECT invited_by FROM project_invitations WHERE id = $1 AND github_id = $2 AND \
         project_id = $3 AND expires_at_ms > $4 FOR UPDATE",
    )
    .bind(id.as_str())
    .bind(record::bound(invitee))
    .bind(project)
    .bind(record::bound(now_ms))
    .fetch_optional(&mut *transaction)
    .await?
    .ok_or(Refusal::InvitationNotFound)?;
    let members: i64 =
        sqlx::query_scalar("SELECT count(*) FROM project_members WHERE project_id = $1")
            .bind(project)
            .fetch_one(&mut *transaction)
            .await?;
    member::check_member_room(usize::try_from(members).unwrap_or(usize::MAX))?;
    sqlx::query("DELETE FROM project_invitations WHERE id = $1")
        .bind(id.as_str())
        .execute(&mut *transaction)
        .await?;
    sqlx::query(
        "INSERT INTO project_members (project_id, github_id, role, added_by, added_at_ms) VALUES \
         ($1, $2, 'member', $3, $4)",
    )
    .bind(project)
    .bind(invitee.cast_signed())
    .bind(invited_by)
    .bind(now_ms.cast_signed())
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;

    Ok(joined)
}

/// Ends the invitation `id` of the account `invitee` pending at `now_ms`.
pub(crate) async fn decline(
    pool: &PgPool,
    invitee: u64,
    id: &InvitationId,
    now_ms: u64,
) -> Result<(), SyncError> {
    let deleted = sqlx::query(
        "DELETE FROM project_invitations WHERE id = $1 AND github_id = $2 AND expires_at_ms > $3",
    )
    .bind(id.as_str())
    .bind(record::bound(invitee))
    .bind(record::bound(now_ms))
    .execute(pool)
    .await?;
    if deleted.rows_affected() == 0 {
        return Err(Refusal::InvitationNotFound.into());
    }

    Ok(())
}

/// Returns the role `text` stores.
pub(crate) fn role_of(text: &str) -> Result<MemberRole, SyncError> {
    match text {
        "owner" => Ok(MemberRole::Owner),
        "member" => Ok(MemberRole::Member),
        _ => Err(undecodable()),
    }
}

/// Returns the member a row of `project_members` holds.
fn member_of(row: &PgRow) -> Result<Member, SyncError> {
    let role: String = column(row, "role")?;
    let github_id: i64 = column(row, "github_id")?;
    let added_by: i64 = column(row, "added_by")?;
    let added_at_ms: i64 = column(row, "added_at_ms")?;

    Ok(Member {
        added_at_ms: added_at_ms.cast_unsigned(),
        added_by: added_by.cast_unsigned(),
        github_id: github_id.cast_unsigned(),
        role: role_of(&role)?,
    })
}

/// Returns the invitation a row with [`invitation_columns!`] holds.
fn invitation_of(row: &PgRow) -> Result<Invitation, SyncError> {
    let id: String = column(row, "id")?;
    let github_id: i64 = column(row, "github_id")?;
    let invited_by: i64 = column(row, "invited_by")?;
    let invited_at_ms: i64 = column(row, "invited_at_ms")?;
    let expires_at_ms: i64 = column(row, "expires_at_ms")?;

    Ok(Invitation {
        expires_at_ms: expires_at_ms.cast_unsigned(),
        id: InvitationId::parse(&id).ok_or_else(undecodable)?,
        invitee: github_id.cast_unsigned(),
        invited_at_ms: invited_at_ms.cast_unsigned(),
        invited_by: invited_by.cast_unsigned(),
    })
}

#[cfg(test)]
#[path = "invitation_test.rs"]
mod tests;
