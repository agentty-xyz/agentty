//! The roster's use cases: who a self-hosted Sync names as its members, and
//! the static tokens each holds. An operator manages them; no tool or route
//! of the endpoint reaches them.

use std::sync::Arc;

use crate::body::{CreatedToken, TokenList};
use crate::clock::Clock;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::roster::{self, RosterMember};
use crate::domain::secret::{self, SecretHash};
use crate::domain::token::{NewToken, Token};
use crate::entropy::Entropy;
use crate::store::Store;

/// The roster's use cases over a store, a clock, and a random source.
pub struct Roster {
    clock: Arc<dyn Clock>,
    entropy: Arc<dyn Entropy>,
    store: Arc<dyn Store>,
}

impl Roster {
    /// Returns the roster's use cases over `store`, reading the time from
    /// `clock` and secrets from `entropy`.
    pub fn new(store: Arc<dyn Store>, clock: Arc<dyn Clock>, entropy: Arc<dyn Entropy>) -> Self {
        Self {
            clock,
            entropy,
            store,
        }
    }

    /// Adds the member `login` to the roster.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: `Invalid` naming `login` when it is malformed
    /// or held by a member, or an internal failure of the store.
    pub async fn add(&self, login: &str) -> Result<RosterMember, SyncError> {
        let login = roster::login(login)?;

        self.store
            .add_roster_member(&login, self.clock.now_ms())
            .await
    }

    /// Returns the roster, the earliest added first.
    ///
    /// # Errors
    ///
    /// Returns an internal failure of the store.
    pub async fn list(&self) -> Result<Vec<RosterMember>, SyncError> {
        self.store.roster().await
    }

    /// Removes the member `login` from the roster and revokes its tokens,
    /// unless it belongs to a project.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: `MemberNotFound` for a login the roster lacks,
    /// `Invalid` for a member of a project, or an internal failure of the
    /// store.
    pub async fn remove(&self, login: &str) -> Result<(), SyncError> {
        let member = self.member(login).await?;

        self.store.remove_roster_member(member.id).await
    }

    /// Creates a token named `name` for the member `login` and answers it
    /// once: the store keeps only its hash.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: `MemberNotFound` for a login the roster lacks,
    /// `Invalid` naming `name` when it is empty or too long, or an internal
    /// failure of the store or the random source.
    pub async fn create_token(&self, login: &str, name: &str) -> Result<CreatedToken, SyncError> {
        let member = self.member(login).await?;
        let id = secret::token_id(self.entropy.as_ref())?;
        let token = Token::new(member.account(), id, name, self.clock.now_ms())?;
        let secret = secret::token(self.entropy.as_ref())?;
        let stored = self
            .store
            .create_roster_token(NewToken {
                hash: SecretHash::of(&secret),
                token,
            })
            .await?;

        Ok(CreatedToken {
            summary: stored.to_api(),
            token: secret,
        })
    }

    /// Returns the live tokens of the member `login`, newest first.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: `MemberNotFound` for a login the roster lacks,
    /// or an internal failure of the store.
    pub async fn tokens(&self, login: &str) -> Result<TokenList, SyncError> {
        let member = self.member(login).await?;
        let tokens = self.store.list_tokens(member.id).await?;

        Ok(TokenList {
            tokens: tokens.iter().map(Token::to_api).collect(),
        })
    }

    /// Revokes the token `token_id` of the member `login`, which stops
    /// working at once.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: `MemberNotFound` for a login the roster lacks,
    /// `Invalid` naming `token_id` when the member holds no such token, or an
    /// internal failure of the store.
    pub async fn revoke_token(&self, login: &str, token_id: &str) -> Result<(), SyncError> {
        let member = self.member(login).await?;
        let held = self.store.list_tokens(member.id).await?;
        if !held.iter().any(|token| token.id == token_id) {
            return Err(Refusal::invalid("token_id names no token of the member").into());
        }

        self.store.revoke_token(member.id, token_id).await
    }

    /// Returns the member `login` names, whatever its letter case.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError`]: `MemberNotFound` for a login the roster lacks,
    /// or an internal failure of the store.
    pub async fn member(&self, login: &str) -> Result<RosterMember, SyncError> {
        self.store
            .roster()
            .await?
            .into_iter()
            .find(|member| roster::same_login(&member.login, login))
            .ok_or_else(|| Refusal::MemberNotFound.into())
    }
}

#[cfg(test)]
#[path = "roster_test.rs"]
mod tests;
