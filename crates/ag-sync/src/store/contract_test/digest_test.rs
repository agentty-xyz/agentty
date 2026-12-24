//! What a digest of agents' decisions reads.

use ag_sync_types::decision_record::DecisionSubject;

use super::recorded_decision_test::{
    approve, choosing, decidable, decide, hold, own, refused, rule, settle,
};
use super::support_test::{STRANGER, TestResult, key, seed};
use crate::domain::decision_record::{DigestDecisions, DigestQuery};
use crate::domain::project::ProjectAccess;
use crate::domain::refusal::Refusal;
use crate::store::Store;

pub(crate) async fn a_digest_reads_the_live_decisions_of_agents_in_its_range_oldest_first(
    store: &dyn Store,
) -> TestResult {
    // Arrange: a rule is no agent's, and the replaced decision ended.
    seed(store).await?;
    hold(store, 1, &decidable()).await?;
    hold(store, 2, &decidable()).await?;
    let first = decide(store, 1, choosing("SQLite", own()), 10).await?;
    let replaced = settle(store, 2, 20).await?;
    approve(store, rule("Prefer SQLite"), 30).await?;
    let second = decide(
        store,
        2,
        choosing("Postgres", DecisionSubject::Forecast),
        40,
    )
    .await?;
    let third = decide(store, 1, choosing("Postgres", own()), 50).await?;
    let read = |after_seq: u64, through_seq: u64, limit: usize| async move {
        let query = DigestQuery {
            after_seq,
            limit,
            through_seq,
        };
        let project = key()?;

        store.digest_decisions(&project, query).await
    };
    let seen = |found: &DigestDecisions| {
        let seqs: Vec<u64> = found.listed.iter().map(|row| row.decision.seq).collect();

        (seqs, found.total, found.last_seq)
    };

    // Act
    let all = read(0, u64::MAX, 50).await?;
    let oldest = read(0, u64::MAX, 1).await?;
    let range = read(first.seq, second.seq, 50).await?;
    let only_replaced = read(first.seq, replaced.seq, 50).await?;
    let stranger = ProjectAccess {
        member: STRANGER,
        project: key()?.project,
    };
    let hidden = store
        .digest_decisions(
            &stranger,
            DigestQuery {
                after_seq: 0,
                limit: 1,
                through_seq: u64::MAX,
            },
        )
        .await;

    // Assert
    assert_eq!(
        seen(&all),
        (vec![first.seq, second.seq, third.seq], 3, Some(third.seq))
    );
    assert_eq!(all.listed[1].decision, second);
    assert_eq!(
        (all.listed[1].number, all.listed[1].title.as_str()),
        (2, "Pick a store")
    );
    assert_eq!(seen(&oldest), (vec![first.seq], 3, Some(third.seq)));
    assert_eq!(seen(&range), (vec![second.seq], 1, Some(second.seq)));
    assert_eq!(only_replaced, DigestDecisions::default());
    assert!(refused(&hidden, &Refusal::ProjectNotFound));

    Ok(())
}
