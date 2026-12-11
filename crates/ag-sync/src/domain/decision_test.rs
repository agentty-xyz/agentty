use ag_sync_types::decision::always_asks_message;
use ag_sync_types::human_input::Topic;
use ag_sync_types::model::{MemberRole, StandingDecision};

use crate::domain::account::Account;
use crate::domain::decision::{revoke, set, topic};
use crate::domain::refusal::Refusal;

fn octocat() -> Account {
    Account {
        github_id: 1,
        github_login: "octocat".to_owned(),
    }
}

fn kept(text: &str) -> StandingDecision {
    StandingDecision {
        set_at_ms: 5,
        set_by: "hubot".to_owned(),
        text: text.to_owned(),
        topic: Topic::Merge,
    }
}

#[test]
fn the_owner_sets_a_decision_by_the_rules_of_the_crate() {
    // Act
    let first = set(
        MemberRole::Owner,
        (Topic::Merge, "Land it"),
        None,
        (&octocat(), 9),
    );
    let same = set(
        MemberRole::Owner,
        (Topic::Merge, "Land it"),
        Some(&kept("Land it")),
        (&octocat(), 9),
    );

    // Assert
    let stored = first.expect("stored");
    assert_eq!(stored.body.as_deref(), Some("merge: Land it"));
    assert_eq!(stored.decision.set_by, "octocat");
    assert_eq!(stored.decision.set_at_ms, 9);
    let unchanged = same.expect("unchanged");
    assert_eq!(unchanged.body, None);
    assert_eq!(unchanged.decision, kept("Land it"));
}

#[test]
fn a_member_that_is_not_the_owner_is_refused() {
    // Act
    let set = set(
        MemberRole::Member,
        (Topic::Merge, "Land it"),
        None,
        (&octocat(), 9),
    );
    let revoked = revoke(MemberRole::Member, Topic::Merge, None);

    // Assert
    assert_eq!(set, Err(Refusal::NotOwner));
    assert_eq!(revoked, Err(Refusal::NotOwner));
}

#[test]
fn a_topic_a_person_always_answers_is_refused_with_its_message() {
    // Arrange
    let refusal = Refusal::AlwaysAsks(always_asks_message(Topic::Spending));

    // Act
    let set = set(
        MemberRole::Owner,
        (Topic::Spending, "Spend it"),
        None,
        (&octocat(), 9),
    );
    let revoked = revoke(MemberRole::Owner, Topic::Spending, None);

    // Assert
    assert_eq!(set, Err(refusal.clone()));
    assert_eq!(revoked, Err(refusal));
}

#[test]
fn a_text_outside_its_limits_is_refused_naming_text() {
    // Act
    let refused = set(
        MemberRole::Owner,
        (Topic::Merge, " "),
        None,
        (&octocat(), 9),
    );

    // Assert
    assert_eq!(
        refused,
        Err(Refusal::Invalid(
            "text must be 1 to 2000 characters".to_owned()
        ))
    );
}

#[test]
fn revoking_names_the_topic_only_when_a_decision_is_kept() {
    // Act
    let some = revoke(MemberRole::Owner, Topic::Merge, Some(&kept("Land it")));
    let none = revoke(MemberRole::Owner, Topic::Merge, None);

    // Assert
    assert_eq!(some, Ok(Some("merge".to_owned())));
    assert_eq!(none, Ok(None));
}

#[test]
fn a_topic_is_one_of_the_seven_or_refused_naming_topic() {
    // Act
    let named = topic("dependency_bump");
    let unknown = topic("lunch");

    // Assert
    assert_eq!(named, Ok(Topic::DependencyBump));
    assert_eq!(
        unknown,
        Err(Refusal::Invalid(
            "topic must be one of merge, takeover, dependency_bump, data_deletion, spending, \
             release, public_api_break"
                .to_owned()
        ))
    );
}
