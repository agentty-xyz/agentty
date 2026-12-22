use ag_sync_types::model::{Actor, Wait};

use crate::domain::account::Account;
use crate::domain::block_wait::{KnownLogin, Standing, check, check_at, member};
use crate::domain::refusal::Refusal;

/// The refusal of a login that names no member.
const NOT_A_MEMBER: &str = "member must be the login of a current member of this project who has \
                            a token, or has filed or holds a task in it; for anyone else, leave \
                            waits_on and member out and name the person in reason";

fn account(github_id: u64, github_login: &str) -> Account {
    Account {
        github_id,
        github_login: github_login.to_owned(),
    }
}

fn known(github_id: u64, github_login: &str, seen_at_ms: u64) -> KnownLogin {
    KnownLogin {
        account: account(github_id, github_login),
        seen_at_ms,
    }
}

fn on(github_id: u64, github_login: &str) -> Wait {
    Wait::Person {
        github_id,
        github_login: github_login.to_owned(),
    }
}

#[test]
fn a_login_names_the_member_seen_with_it_last_in_any_case() {
    // Arrange: the login `mona` passed from account 7 to account 8.
    let logins = [
        known(8, "mona", 30),
        known(7, "mona", 10),
        known(7, "lisa", 20),
    ];
    let cases = [
        ("mona", Some((8, "mona"))),
        (" @Mona\n", Some((8, "mona"))),
        ("LISA", Some((7, "lisa"))),
        ("hubot", None),
        ("@", None),
        ("", None),
    ];

    for (login, expected) in cases {
        // Act
        let named = member(login, &logins);

        // Assert
        assert_eq!(
            named,
            expected
                .map(|(github_id, github_login)| Actor {
                    github_id,
                    github_login: github_login.to_owned(),
                })
                .ok_or_else(|| Refusal::Invalid(NOT_A_MEMBER.to_owned())),
            "{login}"
        );
    }
}

#[test]
fn a_check_date_is_a_date_or_a_time_and_anything_else_names_both_forms() {
    // Act
    let date = check_at("2026-12-24");
    let time = check_at("2026-12-24T09:00:00Z");
    let words = check_at("next week");

    // Assert
    assert_eq!(date, Ok(1_798_070_400_000));
    assert_eq!(time, Ok(1_798_102_800_000));
    assert_eq!(
        words,
        Err(Refusal::Invalid(
            "check_at must be a date, as YYYY-MM-DD, or an RFC 3339 time, such as \
             2026-12-24T09:00:00Z"
                .to_owned()
        ))
    );
}

#[test]
fn one_member_blocks_five_tasks_on_another_and_any_number_on_itself() {
    // Arrange
    let actor = account(1, "octocat");
    let limit = Err(Refusal::LimitReached(
        "You already block 5 open tasks on mona, the most one member may block on another: \
         unblock one with unblock_task, or gather what they must do in one blocked task and make \
         this one depend on it with edit_task_dependencies"
            .to_owned(),
    ));
    let no_member = Err(Refusal::Invalid(NOT_A_MEMBER.to_owned()));
    let cases = [
        (on(7, "mona"), true, 4, Ok(())),
        (on(7, "mona"), true, 5, limit.clone()),
        (on(7, "mona"), true, 6, limit),
        (on(7, "mona"), false, 0, no_member.clone()),
        (on(1, "octocat"), true, 50, Ok(())),
        (on(1, "octocat"), false, 0, no_member),
        (Wait::Outside, false, 50, Ok(())),
        (Wait::Date, false, 50, Ok(())),
    ];

    for (wait, is_member, others, expected) in cases {
        // Act
        let decided = check(&wait, &actor, Standing { is_member, others });

        // Assert
        assert_eq!(decided, expected, "{wait:?} {is_member} {others}");
    }
}
