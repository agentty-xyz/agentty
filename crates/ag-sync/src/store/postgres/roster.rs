//! How the Postgres store keeps the roster: the statements of
//! `roster_members`, and what removing a member does to its tokens.

use sqlx::PgPool;
use sqlx::postgres::PgRow;

use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::roster::{self, RosterMember};
use crate::domain::token::{NewToken, Token};
use crate::store::postgres::invitation::lock_account;
use crate::store::postgres::record::{self, column};

/// Adds a member with `login` at `now_ms`, unless a member holds the login
/// in any letter case, and returns it with the identifier the database
/// issued.
pub(super) async fn add(
    pool: &PgPool,
    login: &str,
    now_ms: u64,
) -> Result<RosterMember, SyncError> {
    let row = sqlx::query(
        "INSERT INTO roster_members (login, added_at_ms) VALUES ($1, $2) ON CONFLICT DO NOTHING \
         RETURNING id",
    )
    .bind(login)
    .bind(record::bound(now_ms))
    .fetch_optional(pool)
    .await?;
    let row = row.ok_or_else(roster::login_taken)?;
    let id: i64 = column(&row, "id")?;

    Ok(RosterMember {
        added_at_ms: now_ms,
        id: id.cast_unsigned(),
        login: login.to_owned(),
    })
}

/// Returns the roster, the earliest added first.
pub(super) async fn list(pool: &PgPool) -> Result<Vec<RosterMember>, SyncError> {
    let rows = sqlx::query("SELECT id, login, added_at_ms FROM roster_members ORDER BY id")
        .fetch_all(pool)
        .await?;

    rows.iter().map(member_of).collect()
}

/// Removes the member `id` and its tokens in one transaction, under the
/// account's lock that accepting an invitation takes too, unless it belongs
/// to a project. Creating a project takes no such lock, so a project made by
/// the member in the instant of its removal may outlive it; the identifier is
/// never issued again, and the member has no token left to act with.
pub(super) async fn remove(pool: &PgPool, id: u64) -> Result<(), SyncError> {
    let mut transaction = pool.begin().await?;
    lock_account(&mut transaction, id).await?;
    let listed = sqlx::query("SELECT id FROM roster_members WHERE id = $1 FOR UPDATE")
        .bind(record::bound(id))
        .fetch_optional(&mut *transaction)
        .await?;
    if listed.is_none() {
        return Err(Refusal::MemberNotFound.into());
    }
    let belongs = sqlx::query("SELECT 1 FROM project_members WHERE github_id = $1 LIMIT 1")
        .bind(record::bound(id))
        .fetch_optional(&mut *transaction)
        .await?;
    if belongs.is_some() {
        return Err(roster::still_in_a_project().into());
    }
    sqlx::query("DELETE FROM tokens WHERE github_id = $1")
        .bind(record::bound(id))
        .execute(&mut *transaction)
        .await?;
    sqlx::query("DELETE FROM roster_members WHERE id = $1")
        .bind(record::bound(id))
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;

    Ok(())
}

/// Stores `token` when the roster holds its account, in one statement that
/// locks the member's row first, so removing the member either ends the token
/// too or finds that the roster lacks the account.
pub(super) async fn create_token(pool: &PgPool, token: NewToken) -> Result<Token, SyncError> {
    let record = &token.token;
    let stored = sqlx::query(
        "INSERT INTO tokens (hash, id, github_id, github_login, name, created_at_ms) SELECT \
         $1::bytea, $2::text, r.id, r.login, $3::text, $4::bigint FROM roster_members r WHERE \
         r.id = $5 AND r.login = $6 FOR SHARE OF r",
    )
    .bind(token.hash.as_bytes())
    .bind(&record.id)
    .bind(&record.name)
    .bind(record::bound(record.created_at_ms))
    .bind(record::bound(record.account.github_id))
    .bind(&record.account.github_login)
    .execute(pool)
    .await?;
    if stored.rows_affected() == 0 {
        return Err(Refusal::MemberNotFound.into());
    }

    Ok(token.token)
}

/// Returns the member a row of `roster_members` holds.
fn member_of(row: &PgRow) -> Result<RosterMember, SyncError> {
    let id: i64 = column(row, "id")?;
    let added_at_ms: i64 = column(row, "added_at_ms")?;

    Ok(RosterMember {
        added_at_ms: added_at_ms.cast_unsigned(),
        id: id.cast_unsigned(),
        login: column(row, "login")?,
    })
}
