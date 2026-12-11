//! A project's standing decisions: the owner's answers by topic, who may
//! change them, and the event each change appends.

use ag_sync_types::decision::always_asks_message;
use ag_sync_types::human_input::Topic;
use ag_sync_types::limit::{NOTE_MAX_CHARS, STANDING_DECISION_TEXT_MAX_CHARS};
use ag_sync_types::model::{EventKind, StandingDecision};

use super::support_test::{Joinable, STRANGER, TestResult, key, seed};
use crate::domain::project::ProjectAccess;
use crate::domain::refusal::{Refusal, SyncError};
use crate::service::test_support::{hubot, octocat};
use crate::store::Store;

/// What a scenario reads of an event of a decision: its kind, body, task,
/// milestone, session, and actor.
type Logged = (
    EventKind,
    Option<String>,
    Option<u64>,
    Option<u64>,
    Option<String>,
    String,
);

/// Returns the decision a project keeps for `topic`, as `text` set by
/// `set_by` at `set_at_ms`.
fn decision(topic: Topic, text: &str, set_by: &str, set_at_ms: u64) -> StandingDecision {
    StandingDecision {
        set_at_ms,
        set_by: set_by.to_owned(),
        text: text.to_owned(),
        topic,
    }
}

/// Returns the events of decisions that the project's log holds after
/// `after`, each as [`Logged`].
async fn logged(store: &dyn Store, access: &ProjectAccess, after: u64) -> TestResult<Vec<Logged>> {
    Ok(store
        .changes(access, after, 50)
        .await?
        .events
        .into_iter()
        .map(|event| {
            (
                event.kind,
                event.body,
                event.task,
                event.milestone,
                event.session,
                event.actor,
            )
        })
        .collect())
}

/// Returns the latest `seq` of the project's log.
async fn latest(store: &dyn Store, access: &ProjectAccess) -> TestResult<u64> {
    Ok(store.changes(access, 0, 1).await?.latest_seq)
}

pub(crate) async fn the_owner_sets_edits_lists_and_revokes_decisions_and_each_change_is_an_event(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let before = latest(store, &key()?).await?;
    let empty = store.decisions(&key()?).await?;

    // Act
    let takeover = store
        .set_decision(&key()?, (Topic::Takeover, "Ask first"), &octocat(), 5)
        .await?;
    let merge = store
        .set_decision(&key()?, (Topic::Merge, "  Land it\n"), &octocat(), 6)
        .await?;
    let after_two = latest(store, &key()?).await?;
    let same = store
        .set_decision(&key()?, (Topic::Merge, "Land it"), &octocat(), 7)
        .await?;
    let unchanged = latest(store, &key()?).await?;
    let edited = store
        .set_decision(
            &key()?,
            (Topic::Merge, "Land it, then watch"),
            &octocat(),
            8,
        )
        .await?;
    let listed = store.decisions(&key()?).await?;
    store
        .revoke_decision(&key()?, Topic::Takeover, &octocat(), 9)
        .await?;
    let after_revoke = latest(store, &key()?).await?;
    store
        .revoke_decision(&key()?, Topic::Takeover, &octocat(), 10)
        .await?;
    let revoked_again = latest(store, &key()?).await?;
    let remaining = store.decisions(&key()?).await?;
    let log = logged(store, &key()?, before).await?;

    // Assert
    assert_eq!(empty, []);
    assert_eq!(
        takeover,
        decision(Topic::Takeover, "Ask first", "octocat", 5)
    );
    assert_eq!(merge, decision(Topic::Merge, "Land it", "octocat", 6));
    assert_eq!(
        same, merge,
        "setting the text a topic has keeps who set it and when"
    );
    assert_eq!(unchanged, after_two, "and appends nothing");
    assert_eq!(
        edited,
        decision(Topic::Merge, "Land it, then watch", "octocat", 8)
    );
    assert_eq!(
        listed,
        [
            decision(Topic::Merge, "Land it, then watch", "octocat", 8),
            decision(Topic::Takeover, "Ask first", "octocat", 5),
        ],
        "a list is ordered by topic"
    );
    assert_eq!(after_revoke, after_two + 2);
    assert_eq!(
        revoked_again, after_revoke,
        "revoking a topic with no decision appends nothing"
    );
    assert_eq!(
        remaining,
        [decision(Topic::Merge, "Land it, then watch", "octocat", 8)]
    );
    let octocat_log = |kind, body: &str| {
        (
            kind,
            Some(body.to_owned()),
            None,
            None,
            None,
            "octocat".to_owned(),
        )
    };
    assert_eq!(
        log,
        [
            octocat_log(EventKind::DecisionSet, "takeover: Ask first"),
            octocat_log(EventKind::DecisionSet, "merge: Land it"),
            octocat_log(
                EventKind::DecisionSet,
                "merge: Land it, then watch, was \"Land it\""
            ),
            octocat_log(EventKind::DecisionRevoked, "takeover"),
        ]
    );

    Ok(())
}

pub(crate) async fn a_decision_refuses_text_outside_its_limits_and_a_topic_a_person_always_answers(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let before = latest(store, &key()?).await?;
    let longest = "x".repeat(STANDING_DECISION_TEXT_MAX_CHARS);
    let set = |topic, text: &str| {
        let text = text.to_owned();

        async move {
            store
                .set_decision(&key()?, (topic, &text), &octocat(), 5)
                .await
        }
    };

    // Act
    let empty = set(Topic::Merge, " \n ").await;
    let too_long = set(
        Topic::Merge,
        &"x".repeat(STANDING_DECISION_TEXT_MAX_CHARS + 1),
    )
    .await;
    let nothing_logged = latest(store, &key()?).await?;
    let always_asked = {
        let mut refused = Vec::new();
        for topic in [
            Topic::DataDeletion,
            Topic::Spending,
            Topic::Release,
            Topic::PublicApiBreak,
        ] {
            refused.push((
                set(topic, "Do it").await,
                store.revoke_decision(&key()?, topic, &octocat(), 6).await,
            ));
        }

        refused
    };
    let at_the_limit = set(Topic::DependencyBump, &longest).await?;
    let log = logged(store, &key()?, before).await?;

    // Assert
    for refused in [&empty, &too_long] {
        assert!(
            matches!(refused, Err(SyncError::Refused(Refusal::Invalid(message)))
                if message == "text must be 1 to 2000 characters"),
            "{refused:?}"
        );
    }
    assert_eq!(nothing_logged, before, "a refused change appends nothing");
    for (topic, (set, revoke)) in [
        Topic::DataDeletion,
        Topic::Spending,
        Topic::Release,
        Topic::PublicApiBreak,
    ]
    .into_iter()
    .zip(always_asked)
    {
        let message = always_asks_message(topic);
        assert!(
            matches!(&set, Err(SyncError::Refused(Refusal::AlwaysAsks(found))) if *found == message),
            "{set:?}"
        );
        assert!(
            matches!(&revoke, Err(SyncError::Refused(Refusal::AlwaysAsks(found))) if *found == message),
            "{revoke:?}"
        );
    }
    assert_eq!(at_the_limit.text, longest);
    assert_eq!(
        store.decisions(&key()?).await?,
        [at_the_limit],
        "a text of 2,000 characters is kept whole"
    );
    let [(kind, Some(body), None, None, None, _)] = log.as_slice() else {
        return Err(SyncError::Internal(
            format!("one event of the decision set: {log:?}").into(),
        ));
    };
    assert_eq!(*kind, EventKind::DecisionSet);
    assert_eq!(body.chars().count(), NOTE_MAX_CHARS);
    assert!(body.starts_with("dependency_bump: xxx") && body.ends_with("x…"));

    Ok(())
}

/// Only the owner sets, edits, or revokes a decision; every member lists
/// them, and an account that is no member finds no project.
pub(crate) async fn only_the_owner_changes_the_decisions_and_every_member_lists_them(
    store: &dyn Joinable,
) -> TestResult {
    // Arrange
    seed(store).await?;
    store.join(&key()?.project, STRANGER).await?;
    let member = ProjectAccess {
        member: STRANGER,
        project: key()?.project,
    };
    store
        .set_decision(&key()?, (Topic::Merge, "Land it"), &octocat(), 5)
        .await?;
    let before = latest(store, &key()?).await?;

    // Act
    let set = store
        .set_decision(&member, (Topic::Merge, "Land anything"), &hubot(), 6)
        .await;
    let first = store
        .set_decision(&member, (Topic::Takeover, "Take it"), &hubot(), 6)
        .await;
    let revoked = store
        .revoke_decision(&member, Topic::Merge, &hubot(), 7)
        .await;
    let always_asks = store
        .set_decision(&member, (Topic::Spending, "Spend it"), &hubot(), 8)
        .await;
    let unchanged = latest(store, &key()?).await?;
    let listed = store.decisions(&member).await?;
    store.leave(&key()?.project, STRANGER).await?;
    let gone = store.decisions(&member).await;

    // Assert
    for refused in [&set, &first, &always_asks] {
        assert!(
            matches!(refused, Err(SyncError::Refused(Refusal::NotOwner))),
            "{refused:?}"
        );
    }
    assert!(
        matches!(revoked, Err(SyncError::Refused(Refusal::NotOwner))),
        "{revoked:?}"
    );
    assert_eq!(unchanged, before, "a refused change appends nothing");
    assert_eq!(listed, [decision(Topic::Merge, "Land it", "octocat", 5)]);
    assert!(
        matches!(gone, Err(SyncError::Refused(Refusal::ProjectNotFound))),
        "{gone:?}"
    );

    Ok(())
}
