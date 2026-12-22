//! Tokens: storing, listing, revoking, and authenticating.

use super::support_test::TestResult;
use crate::domain::account::Account;
use crate::domain::project::ProjectKey;
use crate::domain::secret::SecretHash;
use crate::domain::token::{
    AuthenticatedToken, LAST_USE_INTERVAL_MS, MCP_TOKEN_TTL_MS, NewToken, Token,
};
use crate::service::test_support::{hubot, octocat};
use crate::store::Store;

pub(crate) fn new_token(
    account: Account,
    id: &str,
    secret: &str,
    created_at_ms: u64,
) -> TestResult<NewToken> {
    Ok(NewToken {
        hash: SecretHash::of(secret),
        token: Token::new(account, id.to_owned(), "laptop", created_at_ms)?,
    })
}

pub(crate) async fn tokens_are_listed_per_account_newest_first(store: &dyn Store) -> TestResult {
    // Arrange
    for (account, id, secret, created_at_ms) in [
        (octocat(), "tok_a", "ags_a", 1),
        (octocat(), "tok_c", "ags_c", 3),
        (octocat(), "tok_b", "ags_b", 3),
        (hubot(), "tok_h", "ags_h", 2),
    ] {
        store
            .create_token(new_token(account, id, secret, created_at_ms)?)
            .await?;
    }

    // Act
    let listed = store.list_tokens(octocat().github_id).await?;
    let nobody = store.list_tokens(9).await?;

    // Assert
    let ids: Vec<&str> = listed.iter().map(|token| token.id.as_str()).collect();
    assert_eq!(ids, ["tok_c", "tok_b", "tok_a"]);
    assert_eq!(nobody, Vec::new());

    Ok(())
}

pub(crate) async fn revoking_stops_only_the_named_token_of_the_account_at_once(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    store
        .create_token(new_token(octocat(), "tok_1", "ags_o", 1)?)
        .await?;
    store
        .create_token(new_token(hubot(), "tok_1", "ags_h", 1)?)
        .await?;

    // Act
    store.revoke_token(octocat().github_id, "tok_1").await?;
    store
        .revoke_token(octocat().github_id, "tok_missing")
        .await?;
    let revoked = store.authenticate(SecretHash::of("ags_o"), 10).await?;
    let kept = store.authenticate(SecretHash::of("ags_h"), 10).await?;

    // Assert
    assert_eq!(revoked, None);
    assert_eq!(
        kept,
        Some(AuthenticatedToken {
            account: hubot(),
            project_key: None,
        })
    );
    assert_eq!(store.list_tokens(octocat().github_id).await?, Vec::new());

    Ok(())
}

pub(crate) async fn revoking_all_stops_every_token_of_the_account_and_no_other(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    for (account, id, secret) in [
        (octocat(), "tok_1", "ags_o1"),
        (octocat(), "tok_2", "ags_o2"),
        (hubot(), "tok_1", "ags_h"),
    ] {
        store
            .create_token(new_token(account, id, secret, 1)?)
            .await?;
    }

    // Act
    store.revoke_all_tokens(octocat().github_id).await?;
    store.revoke_all_tokens(9).await?;
    let first = store.authenticate(SecretHash::of("ags_o1"), 10).await?;
    let second = store.authenticate(SecretHash::of("ags_o2"), 10).await?;
    let kept = store.authenticate(SecretHash::of("ags_h"), 10).await?;

    // Assert
    assert_eq!((first, second), (None, None));
    assert_eq!(
        kept,
        Some(AuthenticatedToken {
            account: hubot(),
            project_key: None,
        })
    );
    assert_eq!(store.list_tokens(octocat().github_id).await?, Vec::new());
    assert_eq!(store.list_tokens(hubot().github_id).await?.len(), 1);

    Ok(())
}

pub(crate) async fn authenticating_records_the_last_use_at_most_once_a_minute(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    store
        .create_token(new_token(octocat(), "tok_1", "ags_o", 1)?)
        .await?;
    let hash = SecretHash::of("ags_o");
    let first_use = 1_000;

    // Act
    let account = store.authenticate(hash, first_use).await?;
    let after_first = store.list_tokens(octocat().github_id).await?;
    store
        .authenticate(hash, first_use + LAST_USE_INTERVAL_MS - 1)
        .await?;
    let within_a_minute = store.list_tokens(octocat().github_id).await?;
    store
        .authenticate(hash, first_use + LAST_USE_INTERVAL_MS)
        .await?;
    let a_minute_later = store.list_tokens(octocat().github_id).await?;
    let unknown = store
        .authenticate(SecretHash::of("ags_x"), first_use)
        .await?;

    // Assert
    assert_eq!(
        account,
        Some(AuthenticatedToken {
            account: octocat(),
            project_key: None,
        })
    );
    assert_eq!(after_first[0].last_used_at_ms, Some(first_use));
    assert_eq!(within_a_minute[0].last_used_at_ms, Some(first_use));
    assert_eq!(
        a_minute_later[0].last_used_at_ms,
        Some(first_use + LAST_USE_INTERVAL_MS)
    );
    assert_eq!(unknown, None);

    Ok(())
}

pub(crate) async fn ephemeral_tokens_are_hidden_scoped_pruned_and_revoked(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    let key = ProjectKey::parse("acme")?;
    let first_hash = SecretHash::of("ags_ephemeral_1");
    let second_hash = SecretHash::of("ags_ephemeral_2");
    store
        .create_token(NewToken {
            hash: first_hash,
            token: Token::ephemeral(octocat(), "tok_e1".to_owned(), key.clone(), 1_000),
        })
        .await?;

    // Act
    let listed = store.list_tokens(octocat().github_id).await?;
    let active = store
        .authenticate(first_hash, 1_000 + MCP_TOKEN_TTL_MS - 1)
        .await?;
    let expired = store
        .authenticate(first_hash, 1_000 + MCP_TOKEN_TTL_MS)
        .await?;
    store
        .create_token(NewToken {
            hash: second_hash,
            token: Token::ephemeral(
                octocat(),
                "tok_e2".to_owned(),
                key.clone(),
                1_000 + MCP_TOKEN_TTL_MS,
            ),
        })
        .await?;
    let still_pruned = store.authenticate(first_hash, 1_001).await?;
    let second_active = store
        .authenticate(second_hash, 1_001 + MCP_TOKEN_TTL_MS)
        .await?;
    store.revoke_all_tokens(octocat().github_id).await?;
    let after_revoke_all = store
        .authenticate(second_hash, 1_001 + MCP_TOKEN_TTL_MS)
        .await?;

    // Assert
    assert_eq!(listed, Vec::new());
    assert_eq!(
        active,
        Some(AuthenticatedToken {
            account: octocat(),
            project_key: Some(key.clone()),
        })
    );
    assert_eq!(expired, None);
    assert_eq!(still_pruned, None);
    assert_eq!(
        second_active,
        Some(AuthenticatedToken {
            account: octocat(),
            project_key: Some(key),
        })
    );
    assert_eq!(after_revoke_all, None);

    Ok(())
}
