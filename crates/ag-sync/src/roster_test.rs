use std::sync::Arc;

use crate::clock::Clock;
use crate::clock::test_support::ManualClock;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::token::AuthenticatedToken;
use crate::entropy::test_support::{CountingEntropy, FailingEntropy};
use crate::roster::Roster;
use crate::service::SyncService;
use crate::service::test_support::STALE_AFTER_MS;
use crate::store::Store;
use crate::store::memory::MemoryStore;
use crate::store::test_support::FailingStore;

type TestResult = Result<(), SyncError>;

/// A roster over an in-memory store, with the service that admits the
/// tokens it creates.
struct Fixture {
    clock: ManualClock,
    roster: Roster,
    service: SyncService,
}

impl Fixture {
    fn new() -> Self {
        Self::over(
            Arc::new(MemoryStore::default()),
            Arc::new(CountingEntropy::default()),
        )
    }

    fn over(store: Arc<dyn Store>, entropy: Arc<dyn crate::entropy::Entropy>) -> Self {
        let clock = ManualClock::new();
        let service = SyncService::new(
            Arc::clone(&store),
            Arc::new(clock.clone()),
            Arc::new(CountingEntropy::default()),
            STALE_AFTER_MS,
            Arc::new(tokio::sync::Notify::new()),
        );

        Self {
            roster: Roster::new(store, Arc::new(clock.clone()), entropy),
            clock,
            service,
        }
    }
}

/// Returns whether `outcome` is `Invalid` with the message `message`.
fn invalid<Value>(outcome: Result<Value, SyncError>, message: &str) -> bool {
    matches!(outcome, Err(SyncError::Refused(Refusal::Invalid(found))) if found == message)
}

/// Returns whether `outcome` is the refusal `refusal`.
fn refused<Value>(outcome: Result<Value, SyncError>, refusal: &Refusal) -> bool {
    matches!(outcome, Err(SyncError::Refused(found)) if &found == refusal)
}

#[tokio::test]
async fn a_member_is_added_listed_and_removed_by_its_login() -> TestResult {
    // Arrange
    let fixture = Fixture::new();
    let roster = &fixture.roster;

    // Act
    let alice = roster.add("alice").await?;
    let bob = roster.add("bob").await?;
    let duplicate = roster.add("Alice").await;
    let malformed = roster.add("two words").await;
    roster.remove("BOB").await?;
    let listed = roster.list().await?;
    let missing = roster.remove("bob").await;

    // Assert
    assert_eq!(alice.added_at_ms, fixture.clock.now_ms());
    assert_ne!(alice.id, bob.id);
    assert!(matches!(
        duplicate,
        Err(SyncError::Refused(Refusal::Invalid(_)))
    ));
    assert!(matches!(
        malformed,
        Err(SyncError::Refused(Refusal::Invalid(_)))
    ));
    assert_eq!(listed, vec![alice.clone()]);
    assert!(refused(missing, &Refusal::MemberNotFound));
    assert_eq!(roster.member("ALICE").await?, alice);
    assert!(refused(
        roster.member("bob").await,
        &Refusal::MemberNotFound
    ));

    Ok(())
}

#[tokio::test]
async fn a_token_is_shown_once_is_listed_without_its_secret_and_maps_to_its_member() -> TestResult {
    // Arrange
    let fixture = Fixture::new();
    let alice = fixture.roster.add("alice").await?;
    fixture.roster.add("bob").await?;

    // Act
    let created = fixture.roster.create_token("ALICE", "laptop").await?;
    let admitted = fixture.service.authenticate(&created.token).await?;
    let listed = fixture.roster.tokens("alice").await?;
    let others = fixture.roster.tokens("bob").await?;

    // Assert
    assert!(created.token.starts_with("ags_"));
    assert_eq!(created.token.len(), "ags_".len() + 64);
    assert_eq!(
        admitted,
        Some(AuthenticatedToken {
            account: alice.account(),
            project_key: None,
        })
    );
    assert_eq!(listed.tokens.len(), 1);
    assert_eq!(listed.tokens[0].id, created.summary.id);
    assert_eq!(listed.tokens[0].name, "laptop");
    assert_eq!(others.tokens, Vec::new());

    Ok(())
}

#[tokio::test]
async fn a_revoked_token_stops_working_and_one_the_member_lacks_is_refused() -> TestResult {
    // Arrange
    let fixture = Fixture::new();
    fixture.roster.add("alice").await?;
    fixture.roster.add("bob").await?;
    let created = fixture.roster.create_token("alice", "laptop").await?;

    // Act
    let other_members = fixture
        .roster
        .revoke_token("bob", &created.summary.id)
        .await;
    let unknown = fixture.roster.revoke_token("alice", "tok_missing").await;
    let admitted = fixture.service.authenticate(&created.token).await?;
    fixture
        .roster
        .revoke_token("alice", &created.summary.id)
        .await?;
    let revoked = fixture.service.authenticate(&created.token).await?;

    // Assert
    for outcome in [other_members, unknown] {
        assert!(invalid(outcome, "token_id names no token of the member"));
    }
    assert!(admitted.is_some());
    assert_eq!(revoked, None);

    Ok(())
}

#[tokio::test]
async fn removing_a_member_ends_its_tokens() -> TestResult {
    // Arrange
    let fixture = Fixture::new();
    fixture.roster.add("alice").await?;
    let created = fixture.roster.create_token("alice", "laptop").await?;

    // Act
    fixture.roster.remove("alice").await?;
    let admitted = fixture.service.authenticate(&created.token).await?;
    let again = fixture.roster.create_token("alice", "laptop").await;

    // Assert
    assert_eq!(admitted, None);
    assert!(refused(again, &Refusal::MemberNotFound));

    Ok(())
}

#[tokio::test]
async fn a_token_command_for_a_missing_member_or_with_a_bad_name_is_refused() -> TestResult {
    // Arrange
    let fixture = Fixture::new();
    fixture.roster.add("alice").await?;

    // Act
    let unknown = fixture.roster.create_token("carol", "laptop").await;
    let unnamed = fixture.roster.create_token("alice", " ").await;
    let listed = fixture.roster.tokens("carol").await;
    let revoked = fixture.roster.revoke_token("carol", "tok_1").await;

    // Assert
    assert!(refused(unknown, &Refusal::MemberNotFound));
    assert!(invalid(unnamed, "name must be 1 to 100 characters"));
    assert!(refused(listed, &Refusal::MemberNotFound));
    assert!(refused(revoked, &Refusal::MemberNotFound));

    Ok(())
}

#[tokio::test]
async fn a_token_needs_the_random_source_and_every_command_the_store() -> TestResult {
    // Arrange
    let broken_entropy = Fixture::over(Arc::new(MemoryStore::default()), Arc::new(FailingEntropy));
    broken_entropy.roster.add("alice").await?;
    let broken_store = Fixture::over(
        Arc::new(FailingStore::default()),
        Arc::new(CountingEntropy::default()),
    )
    .roster;

    // Act
    let without_entropy = broken_entropy.roster.create_token("alice", "laptop").await;
    let outcomes = [
        broken_store.add("alice").await.err(),
        broken_store.list().await.err(),
        broken_store.remove("alice").await.err(),
        broken_store.create_token("alice", "laptop").await.err(),
        broken_store.tokens("alice").await.err(),
        broken_store.revoke_token("alice", "tok_1").await.err(),
    ];

    // Assert
    assert!(matches!(without_entropy, Err(SyncError::Internal(_))));
    for outcome in outcomes {
        assert!(matches!(outcome, Some(SyncError::Internal(_))));
    }

    Ok(())
}
