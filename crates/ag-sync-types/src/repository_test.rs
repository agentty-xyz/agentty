use crate::repository::{Change, check, file, find, of_remote, plan, same};

/// The documentation repository.
const DOCS: &str = "acme/docs";

/// The application repository.
const APP: &str = "acme/app";

fn names(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[test]
fn a_repository_is_an_owner_and_a_name_as_github_spells_them() {
    // Arrange
    let valid = [
        "acme/docs",
        "a/b",
        "Owner-1/name.with_all-kinds",
        "o/.github",
        "o/..x",
        &format!("{}/{}", "o".repeat(39), "n".repeat(100)),
    ];
    let invalid = [
        "",
        "acme",
        "/name",
        "owner/",
        "-owner/name",
        "own_er/name",
        "owner/na me",
        "owner/name/more",
        "owner/.",
        "owner/..",
        "github.com/owner/name",
        "https://github.com/o/n",
        &format!("{}/n", "o".repeat(40)),
        &format!("o/{}", "n".repeat(101)),
    ];

    // Act
    let checked_valid: Vec<_> = valid.iter().map(|value| check("add", value)).collect();
    let checked_invalid: Vec<_> = invalid.iter().map(|value| check("add", value)).collect();

    // Assert
    for (value, checked) in valid.iter().zip(checked_valid) {
        assert_eq!(checked.as_deref(), Ok(*value), "{value:?}");
    }
    for (value, checked) in invalid.iter().zip(checked_invalid) {
        let message = checked.expect_err(value);
        assert!(
            message.starts_with("add must name a GitHub repository as owner/name"),
            "{message}"
        );
    }
}

#[test]
fn a_repository_is_trimmed() {
    // Arrange
    let value = "  acme/docs \n";

    // Act
    let checked = check("repository", value);

    // Assert
    assert_eq!(checked.as_deref(), Ok(DOCS));
}

#[test]
fn names_are_the_same_repository_without_regard_to_case() {
    // Arrange
    let listed = names(&[DOCS, APP]);

    // Act
    let found = find(&listed, "ACME/App");

    // Assert
    assert!(same("ACME/docs", DOCS));
    assert!(!same(DOCS, APP));
    assert_eq!(found.map(String::as_str), Some(APP));
    assert_eq!(find(&listed, "acme/other"), None);
}

#[test]
fn a_github_remote_names_the_listed_repository() {
    // Arrange
    let listed = names(&["ACME/docs", APP]);

    // Act
    let public = of_remote(&listed, "github.com/acme/docs");
    let upper_host = of_remote(&listed, "GitHub.com/acme/app");

    // Assert
    assert_eq!(public.map(String::as_str), Some("ACME/docs"));
    assert_eq!(upper_host.map(String::as_str), Some(APP));
}

#[test]
fn any_other_remote_names_no_repository() {
    // Arrange
    let listed = names(&[DOCS]);
    let remotes = [
        "gitlab.com/acme/docs",
        "github.com/acme/other",
        "github.com/acme/docs/extra",
        "github.com",
        "github.com/acme",
    ];

    // Act
    let found: Vec<_> = remotes
        .iter()
        .map(|remote| of_remote(&listed, remote))
        .collect();

    // Assert
    assert!(found.iter().all(Option::is_none), "{found:?}");
}

#[test]
fn a_new_task_names_the_listed_spelling_of_its_repository() {
    // Arrange
    let listed = names(&[DOCS, APP]);

    // Act
    let filed = file(&listed, Some("ACME/app"));

    // Assert
    assert_eq!(filed, Ok(Some(APP.to_owned())));
}

#[test]
fn a_new_task_names_none_while_the_project_lists_none() {
    // Arrange
    let listed: Vec<String> = Vec::new();

    // Act
    let filed = file(&listed, None);

    // Assert
    assert_eq!(filed, Ok(None));
}

#[test]
fn a_new_task_must_name_a_listed_repository() {
    // Arrange
    let listed = names(&[DOCS, APP]);

    // Act
    let missing = file(&listed, None);
    let unlisted = file(&listed, Some("acme/other"));
    let malformed = file(&listed, Some("acme"));
    let none_listed = file(&[], Some(DOCS));

    // Assert
    assert_eq!(
        missing,
        Err(
            "repository is required: name the repository the work is done in, one of acme/docs, \
             acme/app"
                .to_owned()
        )
    );
    assert_eq!(
        unlisted,
        Err(
            "repository acme/other is not one of the project's repositories: name one of \
             acme/docs, acme/app"
                .to_owned()
        )
    );
    assert!(
        malformed
            .expect_err("malformed")
            .starts_with("repository must name a GitHub repository")
    );
    assert_eq!(
        none_listed,
        Err(
            "repository acme/docs is not one of the project's repositories: it lists none, so \
             leave repository out"
                .to_owned()
        )
    );
}

#[test]
fn a_change_removes_first_and_adds_after_the_others_in_the_calls_order() {
    // Arrange
    let current = names(&[DOCS, APP, "acme/old"]);
    let add = names(&["acme/second", "acme/first", "ACME/docs"]);
    let remove = names(&["ACME/OLD", "acme/never-listed"]);

    // Act
    let change = plan(&current, &add, &remove, &[]);

    // Assert
    let change = change.expect("allowed");
    assert_eq!(
        change,
        Change {
            added: names(&["acme/second", "acme/first"]),
            removed: names(&["acme/old"]),
        }
    );
    assert!(!change.is_empty());
    assert_eq!(
        change.apply(&current),
        names(&[DOCS, APP, "acme/second", "acme/first"])
    );
}

#[test]
fn duplicates_in_a_change_collapse_to_the_first() {
    // Arrange
    let add = names(&["acme/Docs", DOCS, " acme/docs "]);

    // Act
    let change = plan(&[], &add, &[], &[]);

    // Assert
    assert_eq!(change.map(|change| change.added), Ok(names(&["acme/Docs"])));
}

#[test]
fn a_change_that_leaves_the_list_as_it_was_is_empty() {
    // Arrange
    let current = names(&[DOCS]);

    // Act
    let change = plan(&current, &names(&[DOCS]), &names(&[APP]), &[]);

    // Assert
    let change = change.expect("allowed");
    assert!(change.is_empty());
    assert_eq!(change.apply(&current), current);
}

#[test]
fn a_change_names_some_repository() {
    // Act
    let change = plan(&names(&[DOCS]), &[], &[], &[]);

    // Assert
    assert_eq!(
        change,
        Err("add or remove must name a repository".to_owned())
    );
}

#[test]
fn a_change_refuses_invalid_names_naming_the_field() {
    // Act
    let bad_add = plan(&[], &names(&["acme"]), &[], &[]);
    let bad_remove = plan(&[], &[], &names(&["https://github.com/o/n"]), &[]);

    // Assert
    assert!(
        bad_add
            .expect_err("add")
            .starts_with("add must name a GitHub repository")
    );
    assert!(
        bad_remove
            .expect_err("remove")
            .starts_with("remove must name a GitHub repository")
    );
}

#[test]
fn a_change_refuses_a_repository_in_both_lists() {
    // Act
    let change = plan(&names(&[DOCS]), &names(&[APP]), &names(&["ACME/App"]), &[]);

    // Assert
    assert_eq!(change, Err("add and remove both name acme/app".to_owned()));
}

#[test]
fn a_change_refuses_more_than_twenty_names_in_a_list() {
    // Arrange
    let many: Vec<String> = (0..21).map(|index| format!("o/r{index}")).collect();

    // Act
    let adding = plan(&[], &many, &[], &[]);
    let removing = plan(&[], &[], &many, &[]);

    // Assert
    assert_eq!(
        adding,
        Err("add names 21 repositories; it names at most 20".to_owned())
    );
    assert_eq!(
        removing,
        Err("remove names 21 repositories; it names at most 20".to_owned())
    );
}

#[test]
fn a_project_lists_at_most_twenty_repositories() {
    // Arrange
    let current: Vec<String> = (0..19).map(|index| format!("o/r{index}")).collect();

    // Act
    let twentieth = plan(&current, &names(&["o/twentieth"]), &[], &[]);
    let past = plan(&current, &names(&["o/a", "o/b"]), &[], &[]);
    let swapped = plan(&current, &names(&["o/a", "o/b"]), &names(&["o/r0"]), &[]);

    // Assert
    assert!(twentieth.is_ok());
    assert_eq!(
        past,
        Err("add would make the project list 21 repositories; it lists at most 20".to_owned())
    );
    assert!(swapped.is_ok());
}

#[test]
fn a_repository_open_tasks_name_is_not_removed() {
    // Arrange
    let current = names(&[DOCS, APP]);
    let open: Vec<(u64, String)> = [3, 4, 7, 9, 12, 15, 20]
        .into_iter()
        .map(|number| (number, APP.to_owned()))
        .chain([(5, DOCS.to_owned())])
        .collect();

    // Act
    let many = plan(&current, &[], &names(&["acme/APP"]), &open);
    let one = plan(&current, &[], &names(&[DOCS]), &open);

    // Assert
    assert_eq!(
        many,
        Err(
            "remove names acme/app, which open tasks name: #3, #4, #7, #9, #12, 2 more; give them \
             another repository first"
                .to_owned()
        )
    );
    assert_eq!(
        one,
        Err(
            "remove names acme/docs, which open tasks name: #5; give them another repository first"
                .to_owned()
        )
    );
}
