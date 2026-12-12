use crate::domain::refusal::Refusal;
use crate::domain::roster::{RosterMember, login, same_login};

#[test]
fn a_login_is_plain_ascii_of_a_bounded_length() {
    // Arrange
    let accepted = ["alice", "Bob-2", "a_b.c", &"x".repeat(100)];
    let refused = [
        "",
        "two words",
        "al/ice",
        "ålice",
        "tab\t",
        &"x".repeat(101),
    ];

    // Act
    let accepted: Vec<_> = accepted.iter().map(|value| login(value)).collect();
    let refused: Vec<_> = refused.iter().map(|value| login(value)).collect();

    // Assert
    for value in accepted {
        assert!(value.is_ok(), "{value:?}");
    }
    for value in refused {
        assert!(matches!(value, Err(Refusal::Invalid(message)) if message.starts_with("login ")));
    }
}

#[test]
fn logins_differing_in_letter_case_alone_name_one_member() {
    // Arrange
    let pairs = [("alice", "ALICE", true), ("alice", "alicia", false)];

    for (left, right, expected) in pairs {
        // Act
        let same = same_login(left, right);

        // Assert
        assert_eq!(same, expected, "{left} {right}");
    }
}

#[test]
fn a_member_acts_as_the_account_of_its_identifier_and_login() {
    // Arrange
    let member = RosterMember {
        added_at_ms: 5,
        id: 7,
        login: "alice".to_owned(),
    };

    // Act
    let account = member.account();

    // Assert
    assert_eq!(
        (account.github_id, account.github_login.as_str()),
        (7, "alice")
    );
}
