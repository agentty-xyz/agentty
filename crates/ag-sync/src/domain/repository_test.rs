use ag_sync_types::model::MemberRole;

use crate::domain::refusal::Refusal;
use crate::domain::repository::{check, file, first, named, of_session, plan, set_body};

/// The public repository.
const PUBLIC: &str = "acme/app";

/// The private repository.
const INTERNAL: &str = "acme/web";

fn listed() -> Vec<String> {
    vec![PUBLIC.to_owned(), INTERNAL.to_owned()]
}

/// Returns the message of an invalid refusal, and nothing for any other
/// outcome.
fn invalid<T>(result: Result<T, Refusal>) -> String {
    match result {
        Err(Refusal::Invalid(message)) => message,
        _ => String::new(),
    }
}

#[test]
fn check_names_a_repository_or_refuses_naming_the_field() {
    // Act
    let valid = check(" acme/app ");
    let refused = check("github.com/acme/app");

    // Assert
    assert_eq!(valid, Ok(PUBLIC.to_owned()));
    assert!(invalid(refused).starts_with("repository must name a GitHub repository"));
}

#[test]
fn file_answers_the_listed_spelling_or_refuses() {
    // Act
    let filed = file(&listed(), Some("ACME/WEB"));
    let missing = file(&listed(), None);
    let none = file(&[], None);

    // Assert
    assert_eq!(filed, Ok(Some(INTERNAL.to_owned())));
    assert!(invalid(missing).starts_with("repository is required"));
    assert_eq!(none, Ok(None));
}

#[test]
fn named_answers_the_listed_spelling_or_refuses() {
    // Act
    let found = named(&listed(), "Acme/app");
    let unlisted = named(&listed(), "acme/other");

    // Assert
    assert_eq!(found, Ok(PUBLIC.to_owned()));
    assert!(invalid(unlisted).starts_with("repository acme/other is not one of"));
}

#[test]
fn a_session_records_only_a_listed_github_repository() {
    // Act
    let listed_remote = of_session(&listed(), "github.com/acme/web");
    let other_host = of_session(&listed(), "gitlab.com/acme/web");

    // Assert
    assert_eq!(listed_remote, Some(INTERNAL.to_owned()));
    assert_eq!(other_host, None);
}

#[test]
fn only_the_owner_changes_the_list() {
    // Arrange
    let add = vec!["acme/docs".to_owned()];

    // Act
    let member = plan(MemberRole::Member, &listed(), (&add, &[]), &[]);
    let owner = plan(MemberRole::Owner, &listed(), (&add, &[]), &[]);

    // Assert
    assert_eq!(member, Err(Refusal::NotOwner));
    assert_eq!(owner.map(|change| change.added), Ok(add));
}

#[test]
fn a_change_the_rules_refuse_is_invalid() {
    // Arrange
    let remove = vec![INTERNAL.to_owned()];
    let open = vec![(7, INTERNAL.to_owned())];

    // Act
    let refused = plan(MemberRole::Owner, &listed(), (&[], &remove), &open);

    // Assert
    assert_eq!(
        invalid(refused),
        "remove names acme/web, which open tasks name: #7; give them another repository first"
    );
}

#[test]
fn a_new_project_lists_its_first_repositories_once() {
    // Arrange
    let names = vec![PUBLIC.to_owned(), "Acme/App".to_owned()];

    // Act
    let listed = first(&names);
    let empty = first(&[]);
    let refused = first(&["acme".to_owned()]);

    // Assert
    assert_eq!(listed, Ok(vec![PUBLIC.to_owned()]));
    assert_eq!(empty, Ok(Vec::new()));
    assert!(invalid(refused).starts_with("repositories must name a GitHub repository"));
}

#[test]
fn the_body_of_a_set_names_the_repository_it_replaced() {
    // Act
    let first_named = set_body(INTERNAL, None);
    let replaced = set_body(INTERNAL, Some(PUBLIC));

    // Assert
    assert_eq!(first_named, INTERNAL);
    assert_eq!(replaced, "acme/web, was acme/app");
}
