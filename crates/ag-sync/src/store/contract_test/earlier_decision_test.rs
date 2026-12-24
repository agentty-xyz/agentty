//! The decisions a new question is compared with, and the vectors the
//! embedder fills for them.

use ag_sync_types::decision_record::DecisionRecord;

use super::recorded_decision_test::{approve, choosing, decidable, decide, hold, own, rule};
use super::support_test::{TestResult, key, seed};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::earlier_decision::{Compared, EarlierQuery};
use crate::embedding::{PendingDecision, Position};
use crate::service::test_support::octocat;
use crate::store::Store;

/// The model the scenarios store vectors of.
const MODEL: &str = "test-model@1";

/// Returns `decision` as the embedder reads it.
fn waiting(decision: &DecisionRecord) -> TestResult<PendingDecision> {
    Ok(PendingDecision {
        position: Position {
            created_at_ms: decision.at_ms,
            number: decision.seq,
            project: key()?.project.key.as_str().to_owned(),
        },
        question: decision.question.clone(),
    })
}

pub(crate) async fn a_live_decision_waits_for_the_vector_of_its_question_in_the_embedders_order(
    store: &dyn Store,
) -> TestResult {
    // Arrange: the second rule is the older one, and the third is revoked.
    seed(store).await?;
    let newer = approve(store, rule("Prefer SQLite"), 20).await?;
    let older = approve(store, rule("Prefer files"), 10).await?;
    let revoked = approve(store, rule("Prefer nothing"), 5).await?;
    store
        .revoke_rule(&key()?, revoked.seq, &octocat(), TEST_NOW_MS + 30)
        .await?;
    let before = store.changes(&key()?, 0, 1).await?.latest_seq;
    let missing = PendingDecision {
        position: Position {
            number: 99,
            ..waiting(&newer)?.position
        },
        ..waiting(&newer)?
    };
    let elsewhere = PendingDecision {
        position: Position {
            project: "elsewhere".to_owned(),
            ..waiting(&newer)?.position
        },
        ..waiting(&newer)?
    };

    // Act
    let all = store.pending_decision_embeddings(MODEL, None, 10).await?;
    let first = store.pending_decision_embeddings(MODEL, None, 1).await?;
    let rest = store
        .pending_decision_embeddings(MODEL, Some(&first[0].position), 10)
        .await?;
    let stored = [
        store
            .store_decision_embedding(&waiting(&newer)?, "other@1", &[1.0, 1.0])
            .await?,
        store
            .store_decision_embedding(&waiting(&newer)?, MODEL, &[0.0, 1.0])
            .await?,
        store
            .store_decision_embedding(&waiting(&revoked)?, MODEL, &[1.0, 0.0])
            .await?,
        store
            .store_decision_embedding(&missing, MODEL, &[1.0, 0.0])
            .await?,
        store
            .store_decision_embedding(&elsewhere, MODEL, &[1.0, 0.0])
            .await?,
    ];
    let left = store.pending_decision_embeddings(MODEL, None, 10).await?;
    let other_model = store
        .pending_decision_embeddings("other@1", None, 10)
        .await?;
    let after = store.changes(&key()?, 0, 1).await?.latest_seq;

    // Assert
    assert_eq!(all, [waiting(&older)?, waiting(&newer)?]);
    assert_eq!(first, [waiting(&older)?]);
    assert_eq!(rest, [waiting(&newer)?]);
    assert_eq!(stored, [true, true, false, false, false]);
    assert_eq!(left, [waiting(&older)?]);
    assert_eq!(other_model, [waiting(&older)?, waiting(&newer)?]);
    assert_eq!(after, before, "a vector is no event");

    Ok(())
}

pub(crate) async fn a_question_is_compared_with_every_rule_and_the_newest_other_live_decisions(
    store: &dyn Store,
) -> TestResult {
    // Arrange: a rule older than every decision, a revoked rule, and
    // decisions on the asking task #1 and on #2.
    seed(store).await?;
    let kept = approve(store, rule("Prefer SQLite"), 1).await?;
    let revoked = approve(store, rule("Prefer files"), 2).await?;
    store
        .revoke_rule(&key()?, revoked.seq, &octocat(), TEST_NOW_MS + 3)
        .await?;
    hold(store, 1, &decidable()).await?;
    hold(store, 2, &decidable()).await?;
    let old = decide(store, 2, choosing("SQLite", own()), 10).await?;
    let new = decide(store, 2, choosing("Postgres", own()), 20).await?;
    decide(store, 1, choosing("Postgres", own()), 30).await?;
    store
        .store_decision_embedding(&waiting(&new)?, MODEL, &[0.0, 1.0])
        .await?;
    let query = EarlierQuery {
        agents_since_ms: TEST_NOW_MS + 10,
        limit: 500,
        model: Some(MODEL),
        task: 1,
    };
    let without = |decision: &DecisionRecord| Compared {
        decision: decision.clone(),
        vector: None,
    };

    // Act
    let all = store.earlier_decisions(&key()?, query).await?;
    let newest = store
        .earlier_decisions(&key()?, EarlierQuery { limit: 1, ..query })
        .await?;
    let recent = store
        .earlier_decisions(
            &key()?,
            EarlierQuery {
                agents_since_ms: TEST_NOW_MS + 11,
                ..query
            },
        )
        .await?;
    let no_model = store
        .earlier_decisions(
            &key()?,
            EarlierQuery {
                model: None,
                ..query
            },
        )
        .await?;

    // Assert
    let embedded = Compared {
        vector: Some(vec![0.0, 1.0]),
        ..without(&new)
    };
    assert_eq!(all, [embedded.clone(), without(&old), without(&kept)]);
    assert_eq!(
        newest,
        [embedded.clone(), without(&kept)],
        "the limit never leaves out a rule"
    );
    assert_eq!(recent, [embedded, without(&kept)]);
    assert_eq!(no_model, [without(&new), without(&old), without(&kept)]);

    Ok(())
}
