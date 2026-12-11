use ag_sync_types::model::Actor;

use crate::domain::account::Account;
use crate::domain::refusal::Refusal;

#[test]
fn accounts_read_the_login_and_name_its_field_when_refused() {
    // Arrange
    let actor = Actor {
        github_id: 7,
        github_login: " octocat ".to_owned(),
    };
    let nameless = Actor {
        github_id: 7,
        github_login: String::new(),
    };

    // Act
    let account = Account::from_actor(&actor);
    let refused = Account::from_actor(&nameless);
    let token_owner = Account::new(7, &"x".repeat(101), "github_login");

    // Assert
    assert_eq!(
        account,
        Ok(Account {
            github_id: 7,
            github_login: "octocat".to_owned(),
        })
    );
    assert_eq!(
        refused,
        Err(Refusal::Invalid(
            "actor.github_login must be 1 to 100 characters".to_owned()
        ))
    );
    assert_eq!(
        token_owner,
        Err(Refusal::Invalid(
            "github_login must be 1 to 100 characters".to_owned()
        ))
    );
}
