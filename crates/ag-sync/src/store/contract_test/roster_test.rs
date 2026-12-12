//! The roster: members an operator names, the identifiers issued to them, and
//! the tokens that act as them.

use super::support_test::{TestResult, project};
use crate::domain::project::{Project, ProjectId, ProjectKey};
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::roster::{FIRST_ID, RosterMember};
use crate::domain::secret::SecretHash;
use crate::domain::token::{AuthenticatedToken, NewToken, Token};
use crate::store::{Seed, Store};

/// How many times the race is run.
const RACES: usize = 20;

/// Returns whether `outcome` is the refusal `refusal`.
fn refused<Value>(outcome: &Result<Value, SyncError>, refusal: &Refusal) -> bool {
    matches!(outcome, Err(SyncError::Refused(found)) if found == refusal)
}

/// Returns the token `id` with the secret `secret` for `member`.
fn token_of(member: &RosterMember, id: &str, secret: &str) -> TestResult<NewToken> {
    Ok(NewToken {
        hash: SecretHash::of(secret),
        token: Token::new(member.account(), id.to_owned(), "laptop", 5)?,
    })
}

pub(crate) async fn members_get_ascending_identifiers_and_a_login_is_held_once_in_any_case(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    let first = store.add_roster_member("alice", 10).await?;
    let second = store.add_roster_member("bob", 20).await?;

    // Act
    let same = store.add_roster_member("alice", 30).await;
    let other_case = store.add_roster_member("ALICE", 30).await;
    let roster = store.roster().await?;

    // Assert
    assert!(first.id >= FIRST_ID && second.id > first.id);
    assert_eq!(first.login, "alice");
    assert_eq!(first.added_at_ms, 10);
    assert!(matches!(same, Err(SyncError::Refused(Refusal::Invalid(_)))));
    assert!(matches!(
        other_case,
        Err(SyncError::Refused(Refusal::Invalid(_)))
    ));
    assert_eq!(roster, vec![first, second]);

    Ok(())
}

pub(crate) async fn a_removed_members_identifier_is_never_issued_again(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    let first = store.add_roster_member("alice", 10).await?;
    let last = store.add_roster_member("bob", 20).await?;

    // Act
    store.remove_roster_member(last.id).await?;
    let again = store.add_roster_member("bob", 30).await?;
    let missing = store.remove_roster_member(last.id).await;

    // Assert
    assert!(again.id > last.id);
    assert_eq!(store.roster().await?, vec![first, again]);
    assert!(refused(&missing, &Refusal::MemberNotFound));

    Ok(())
}

pub(crate) async fn a_roster_token_acts_as_its_member_until_the_member_is_removed(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    let alice = store.add_roster_member("alice", 10).await?;
    let bob = store.add_roster_member("bob", 10).await?;
    store
        .create_roster_token(token_of(&alice, "tok_a1", "ags_a1")?)
        .await?;
    store
        .create_roster_token(token_of(&alice, "tok_a2", "ags_a2")?)
        .await?;
    store
        .create_roster_token(token_of(&bob, "tok_b1", "ags_b1")?)
        .await?;

    // Act
    let admitted = store.authenticate(SecretHash::of("ags_a1"), 50).await?;
    store.remove_roster_member(alice.id).await?;
    let first = store.authenticate(SecretHash::of("ags_a1"), 60).await?;
    let second = store.authenticate(SecretHash::of("ags_a2"), 60).await?;
    let kept = store.authenticate(SecretHash::of("ags_b1"), 60).await?;

    // Assert
    assert_eq!(
        admitted,
        Some(AuthenticatedToken {
            account: alice.account(),
            project_key: None,
        })
    );
    assert_eq!((first, second), (None, None));
    assert_eq!(kept.map(|kept| kept.account), Some(bob.account()));
    assert_eq!(store.list_tokens(alice.id).await?, Vec::new());
    assert_eq!(store.list_tokens(bob.id).await?.len(), 1);

    Ok(())
}

pub(crate) async fn a_roster_token_needs_the_account_of_a_member_of_the_roster(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    let alice = store.add_roster_member("alice", 10).await?;
    let stranger = RosterMember {
        added_at_ms: 10,
        id: alice.id + 1,
        login: "alice".to_owned(),
    };
    let renamed = RosterMember {
        login: "alicia".to_owned(),
        ..alice.clone()
    };

    // Act
    let unlisted = store
        .create_roster_token(token_of(&stranger, "tok_1", "ags_1")?)
        .await;
    let other_login = store
        .create_roster_token(token_of(&renamed, "tok_2", "ags_2")?)
        .await;
    store.remove_roster_member(alice.id).await?;
    let removed = store
        .create_roster_token(token_of(&alice, "tok_3", "ags_3")?)
        .await;

    // Assert
    for outcome in [unlisted, other_login, removed] {
        assert!(refused(&outcome, &Refusal::MemberNotFound));
    }
    for secret in ["ags_1", "ags_2", "ags_3"] {
        assert_eq!(store.authenticate(SecretHash::of(secret), 50).await?, None);
    }

    Ok(())
}

pub(crate) async fn a_member_of_a_project_stays_on_the_roster(store: &dyn Store) -> TestResult {
    // Arrange
    let alice = store.add_roster_member("alice", 10).await?;
    store
        .create_roster_token(token_of(&alice, "tok_a1", "ags_a1")?)
        .await?;
    let owned = Project {
        id: ProjectId {
            key: ProjectKey::parse("acme")?,
            owner: alice.id,
        },
        ..project("acme")?
    };
    store.create_project(owned, Seed::default()).await?;

    // Act
    let removed = store.remove_roster_member(alice.id).await;
    let admitted = store.authenticate(SecretHash::of("ags_a1"), 50).await?;

    // Assert
    assert!(matches!(
        removed,
        Err(SyncError::Refused(Refusal::Invalid(_)))
    ));
    assert_eq!(store.roster().await?, vec![alice]);
    assert!(admitted.is_some());

    Ok(())
}

pub(crate) async fn simultaneous_token_creation_and_removal_leave_no_token_of_a_removed_member(
    store: &dyn Store,
) -> TestResult {
    for round in 0..RACES {
        // Arrange
        let member = store
            .add_roster_member(&format!("racer{round}"), 10)
            .await?;
        let secret = format!("ags_race{round}");

        // Act
        let (created, removed) = futures_util::future::join(
            store.create_roster_token(token_of(&member, &format!("tok_{round}"), &secret)?),
            store.remove_roster_member(member.id),
        )
        .await;
        let admitted = store.authenticate(SecretHash::of(&secret), 50).await?;

        // Assert
        removed?;
        assert!(created.is_ok() || refused(&created, &Refusal::MemberNotFound));
        assert_eq!(admitted, None, "round {round}");
        assert_eq!(store.list_tokens(member.id).await?, Vec::new());
    }

    Ok(())
}
