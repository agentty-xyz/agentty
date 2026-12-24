//! How many live rules a project keeps.

use ag_sync_types::decision_record::RuleDraft;
use ag_sync_types::limit::RULES_MAX;

use super::recorded_decision_test::{approve, rule};
use super::support_test::{TestResult, key, seed};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::refusal::{Refusal, SyncError};
use crate::service::test_support::octocat;
use crate::store::Store;

pub(crate) async fn a_project_keeps_a_limited_number_of_live_rules(
    store: &dyn Store,
) -> TestResult {
    // Arrange: the rules that end leave their places to others.
    seed(store).await?;
    let first = approve(store, rule("Prefer SQLite"), 1).await?;
    for _ in 1..RULES_MAX {
        approve(store, rule("Prefer SQLite"), 2).await?;
    }
    let before = store.changes(&key()?, 0, 1).await?.latest_seq;

    // Act
    let one_more = approve(store, rule("Prefer files"), 3).await;
    let unchanged = store.changes(&key()?, 0, 1).await?.latest_seq;
    let replacing = RuleDraft {
        replaces: Some(first.seq),
        ..rule("Prefer Postgres")
    };
    let replaced = approve(store, replacing, 4).await?;
    let still_full = approve(store, rule("Prefer files"), 5).await;
    store
        .revoke_rule(&key()?, replaced.seq, &octocat(), TEST_NOW_MS + 6)
        .await?;
    let after_a_revocation = approve(store, rule("Prefer files"), 7).await;

    // Assert
    for refused in [&one_more, &still_full] {
        assert!(
            matches!(
                refused,
                Err(SyncError::Refused(Refusal::LimitReached(why)))
                    if why.contains("at most 20 live rules")
            ),
            "{refused:?}"
        );
    }
    assert_eq!(unchanged, before, "a refused rule appends nothing");
    assert!(after_a_revocation.is_ok(), "{after_a_revocation:?}");

    Ok(())
}
