use crate::link::{
    Change, GitHubPullRequest, Invalid, Refused, check_result, clean, found_in,
    github_pull_request, is_pull_request, new_links, plan, pull_request,
};
use crate::model::{TaskKind, TaskLink};

/// A pull request's address.
const PULL: &str = "https://github.com/acme/app/pull/12";

/// Another pull request's address.
const OTHER_PULL: &str = "https://github.com/acme/app/pull/13";

fn link(label: Option<&str>, target: &str) -> TaskLink {
    TaskLink {
        label: label.map(str::to_owned),
        target: target.to_owned(),
    }
}

fn targets(links: &[TaskLink]) -> Vec<&str> {
    links.iter().map(|link| link.target.as_str()).collect()
}

fn invalid(refused: Result<Change, Refused>) -> Option<String> {
    match refused {
        Err(Refused::Invalid(invalid)) => Some(invalid.message()),
        _ => None,
    }
}

#[test]
fn a_change_adds_relabels_and_removes_in_the_calls_order() {
    // Arrange
    let current = [
        link(Some("branch"), "sync-links"),
        link(None, "plan.md, section 4"),
    ];
    let add = [
        link(Some("pull request"), PULL),
        link(Some("work branch"), "sync-links"),
        link(Some("the plan"), "notes.md"),
    ];
    let remove = ["plan.md, section 4".to_owned(), "never linked".to_owned()];

    // Act
    let change = plan(true, &current, &add, &remove);

    // Assert
    let change = change.expect("allowed");
    assert_eq!(targets(&change.added), [PULL, "notes.md"]);
    assert_eq!(change.relabeled, [link(Some("work branch"), "sync-links")]);
    assert_eq!(change.removed, ["plan.md, section 4"]);
    assert_eq!(
        change.apply(&current),
        [
            link(Some("work branch"), "sync-links"),
            link(Some("pull request"), PULL),
            link(Some("the plan"), "notes.md"),
        ],
        "a relabeled link keeps its place, the added ones follow"
    );
    assert!(!change.is_empty());
}

#[test]
fn a_change_that_changes_nothing_is_empty() {
    // Arrange
    let current = [link(Some("branch"), "sync-links")];

    // Act
    let same = plan(true, &current, &[link(Some("branch"), " sync-links ")], &[]);
    let absent = plan(true, &current, &[], &["other".to_owned()]);
    let nothing = plan(true, &[], &[], &[]);

    // Assert
    for change in [same, absent, nothing] {
        assert_eq!(change.map(|change| change.is_empty()), Ok(true));
    }
}

#[test]
fn duplicates_collapse_and_a_target_in_both_is_refused() {
    // Arrange
    let add = [
        link(Some("first"), "sync-links"),
        link(Some("second"), "sync-links"),
    ];

    // Act
    let collapsed = plan(true, &[], &add, &["a".to_owned(), "a".to_owned()]);
    let both = plan(true, &[], &add, &["sync-links".to_owned()]);

    // Assert
    assert_eq!(
        collapsed.map(|change| change.added),
        Ok(vec![link(Some("first"), "sync-links")])
    );
    assert_eq!(
        invalid(both).as_deref(),
        Some("add and remove both name sync-links")
    );
}

#[test]
fn values_are_cleaned_and_kept_in_their_limits() {
    // Arrange
    let long_target = "t".repeat(500);
    let longer_target = "t".repeat(501);
    let long_label = "l".repeat(40);
    let longer_label = "l".repeat(41);

    // Act
    let cleaned = clean(&link(Some(" \u{200B} "), "a\nb\u{202E}"));
    let at_limit = clean(&link(Some(&long_label), &long_target));
    let over_target = clean(&link(None, &longer_target));
    let empty_target = clean(&link(None, " \t "));
    let over_label = clean(&link(Some(&longer_label), "a"));
    let bad_remove = plan(true, &[], &[], &[String::new()]);

    // Assert
    assert_eq!(cleaned, Ok(link(None, "a b")));
    assert_eq!(at_limit, Ok(link(Some(&long_label), &long_target)));
    assert_eq!(over_target, Err(Invalid::Target("add")));
    assert_eq!(empty_target, Err(Invalid::Target("add")));
    assert_eq!(over_label, Err(Invalid::Label));
    assert_eq!(
        invalid(bad_remove).as_deref(),
        Some("remove must hold targets of 1 to 500 characters on one line")
    );
    assert_eq!(
        Invalid::Label.message(),
        "add must hold labels of at most 40 characters"
    );
    assert_eq!(
        invalid(plan(true, &[], &[link(None, "")], &[])).as_deref(),
        Some("add must hold targets of 1 to 500 characters on one line")
    );
}

#[test]
fn a_task_keeps_at_most_five_links_and_a_call_names_at_most_five() {
    // Arrange
    let five: Vec<TaskLink> = (1..=5).map(|n| link(None, &format!("l{n}"))).collect();
    let six: Vec<TaskLink> = (1..=6).map(|n| link(None, &format!("l{n}"))).collect();
    let six_targets: Vec<String> = (1..=6).map(|n| format!("l{n}")).collect();

    // Act
    let full = plan(true, &[], &five, &[]);
    let too_many_added = plan(true, &[], &six, &[]);
    let too_many_removed = plan(true, &five, &[], &six_targets);
    let sixth = plan(true, &five, &[link(None, "l6")], &[]);
    let swapped = plan(true, &five, &[link(None, "l6")], &["l1".to_owned()]);

    // Assert
    assert_eq!(full.map(|change| change.added.len()), Ok(5));
    assert_eq!(
        invalid(too_many_added).as_deref(),
        Some("add must name at most 5 links")
    );
    assert_eq!(
        invalid(too_many_removed).as_deref(),
        Some("remove must name at most 5 links")
    );
    assert_eq!(
        invalid(sixth).as_deref(),
        Some("add would make 6 links; a task keeps at most 5")
    );
    assert_eq!(
        swapped.map(|change| targets(&change.apply(&five)).join(" ")),
        Ok("l2 l3 l4 l5 l6".to_owned())
    );
}

#[test]
fn a_closed_task_changes_no_link_after_its_values_are_checked() {
    // Act
    let closed = plan(false, &[], &[link(None, "a")], &[]);
    let closed_and_invalid = plan(false, &[], &[link(None, "")], &[]);

    // Assert
    assert_eq!(closed, Err(Refused::TaskClosed));
    assert!(invalid(closed_and_invalid).is_some());
}

#[test]
fn a_task_links_one_pull_request() {
    // Arrange
    let current = [link(Some("pull request"), PULL)];

    // Act
    let second = plan(true, &current, &[link(None, OTHER_PULL)], &[]);
    let two_at_once = plan(true, &[], &[link(None, OTHER_PULL), link(None, PULL)], &[]);
    let replaced = plan(
        true,
        &current,
        &[link(None, OTHER_PULL)],
        &[PULL.to_owned()],
    );
    let relabeled = plan(true, &current, &[link(Some("the change"), PULL)], &[]);

    // Assert
    assert_eq!(
        invalid(second).as_deref(),
        Some(
            "add names a second pull request, and the task links \
             https://github.com/acme/app/pull/12: one task leads to one pull \
             request, so create a task for the other one"
        )
    );
    assert!(
        invalid(two_at_once)
            .is_some_and(|message| message.contains(&format!("the task links {OTHER_PULL}")))
    );
    assert_eq!(
        replaced.map(|change| targets(&change.apply(&current)).join(" ")),
        Ok(OTHER_PULL.to_owned())
    );
    assert_eq!(
        relabeled.map(|change| change.relabeled),
        Ok(vec![link(Some("the change"), PULL)])
    );
}

#[test]
fn pull_requests_are_told_by_their_address() {
    // Arrange
    let cases = [
        (PULL, true),
        (
            "http://github.example.com/team/repo/pull/7?tab=files#top",
            true,
        ),
        (
            "https://gitlab.com/group/sub/repo/-/merge_requests/42",
            true,
        ),
        ("https://bitbucket.org/team/repo/pull-requests/3", true),
        ("https://github.com/acme/app/pull/", false),
        ("https://github.com/acme/app/pull/12a", false),
        ("https://github.com/acme/pull/12", false),
        ("https://github.com/acme/app/issues/12", false),
        ("https://gitlab.com/group/repo/merge_requests/42", false),
        ("https://gitlab.com/-/merge_requests/42", false),
        ("https://bitbucket.org/pull-requests/3", false),
        ("github.com/acme/app/pull/12", false),
        ("sync-links", false),
    ];

    for (target, expected) in cases {
        // Act
        let found = is_pull_request(target);

        // Assert
        assert_eq!(found, expected, "{target}");
    }
}

#[test]
fn a_github_pull_request_is_read_from_every_form_of_its_address() {
    // Arrange
    let targets = [
        PULL,
        "http://github.com/acme/app/pull/12",
        "https://GitHub.COM/acme/app/pull/12",
        "https://github.com/acme/app/pull/12/",
        "https://github.com/acme/app/pull/12/files",
        "https://github.com/acme/app/pull/12/commits/0a1b2c",
        "https://github.com/acme/app/pull/12?tab=files",
        "https://github.com/acme/app/pull/12#discussion_r1",
        "https://github.com/acme/app/pull/12/files?w=1#diff",
    ];

    for target in targets {
        // Act
        let read = github_pull_request(target);

        // Assert
        assert_eq!(
            read,
            Some(GitHubPullRequest {
                number: 12,
                repository: "acme/app".to_owned(),
            }),
            "{target}"
        );
        assert!(is_pull_request(target), "{target}");
    }
}

#[test]
fn an_address_that_is_no_github_pull_request_gives_none() {
    // Arrange
    let targets = [
        "https://gitlab.com/group/sub/repo/-/merge_requests/42",
        "https://gitlab.com/acme/app/pull/12",
        "https://bitbucket.org/acme/app/pull-requests/3",
        "https://github.example.com/acme/app/pull/12",
        "https://github.com.example.com/acme/app/pull/12",
        "https://www.github.com/acme/app/pull/12",
        "https://github.com@example.com/acme/app/pull/12",
        "https://github.com:8443/acme/app/pull/12",
        "https://example.com/?u=github.com/acme/app/pull/12",
        "ssh://github.com/acme/app/pull/12",
        "github.com/acme/app/pull/12",
        "https://github.com",
        "https://github.com/acme",
        "https://github.com/acme/app",
        "https://github.com/acme/app/pull",
        "https://github.com/acme/app/pull/",
        "https://github.com/acme/app/pull/?12",
        "https://github.com/acme/app/pull/+12",
        "https://github.com/acme/app/pull/12a",
        "https://github.com/acme/app/pull/99999999999999999999",
        "https://github.com/acme/app/pulls/12",
        "https://github.com/acme/app/issues/12",
        "https://github.com/acme/pull/12",
        "https://github.com/ac me/app/pull/12",
        "https://github.com//app/pull/12",
        "sync-links",
        "",
    ];

    for target in targets {
        // Act
        let read = github_pull_request(target);

        // Assert
        assert_eq!(read, None, "{target}");
    }
}

#[test]
fn a_github_pull_request_is_compared_by_number_and_repository_in_any_case() {
    // Arrange
    let read = github_pull_request("https://github.com/Acme/App/pull/12").expect("a pull request");

    // Act
    let same = read.is("acme/app", 12);
    let other_number = read.is("acme/app", 13);
    let other_repository = read.is("acme/web", 12);

    // Assert
    assert!(same);
    assert!(!other_number);
    assert!(!other_repository);
}

#[test]
fn a_task_that_links_a_pull_request_finishes_with_it_or_with_no_result() {
    // Arrange
    let links = [link(Some("branch"), "sync-links"), link(None, PULL)];

    // Act
    let same = check_result(&links, Some(PULL));
    let none = check_result(&links, None);
    let other = check_result(&links, Some(OTHER_PULL));
    let unlinked = check_result(&links[..1], Some(OTHER_PULL));

    // Assert
    assert_eq!(pull_request(&links), Some(&links[1]));
    assert_eq!(same, Ok(()));
    assert_eq!(none, Ok(()));
    assert_eq!(
        other,
        Err(
            "result_url must be the task's pull request, https://github.com/acme/app/pull/12: one \
             task leads to one pull request"
                .to_owned()
        )
    );
    assert_eq!(unlinked, Ok(()));
}

#[test]
fn a_new_task_takes_its_links_as_a_change_of_none() {
    // Act
    let links = new_links(&[link(None, "sync-links"), link(None, " sync-links ")]);
    let six: Vec<TaskLink> = (1..=6).map(|n| link(None, &format!("l{n}"))).collect();
    let too_many = new_links(&six);
    let two_pulls = new_links(&[link(None, PULL), link(None, OTHER_PULL)]);

    // Assert
    assert_eq!(links, Ok(vec![link(None, "sync-links")]));
    assert_eq!(too_many, Err(Invalid::TooManyNamed("add")));
    assert!(matches!(two_pulls, Err(Invalid::SecondPullRequest { .. })));
}

#[test]
fn only_a_bug_names_where_it_was_found() {
    // Arrange
    let run = link(Some(" ci "), "https://github.com/o/r/actions/runs/7");

    // Act
    let bug = found_in(TaskKind::Bug, Some(&run));
    let none = found_in(TaskKind::Bug, None);
    let task = found_in(TaskKind::Task, Some(&run));
    let unnamed = found_in(TaskKind::Task, None);
    let empty = found_in(TaskKind::Bug, Some(&link(None, " ")));
    let checkpoint = found_in(TaskKind::Checkpoint, Some(&run));
    let research = found_in(TaskKind::Research, Some(&run));
    let review = found_in(TaskKind::Review, Some(&run));

    // Assert
    assert_eq!(
        bug,
        Ok(Some(link(
            Some("ci"),
            "https://github.com/o/r/actions/runs/7"
        )))
    );
    assert_eq!(none, Ok(None));
    assert_eq!(
        task,
        Err("found_in names where a bug was found, and a task of kind task has none".to_owned())
    );
    assert_eq!(unnamed, Ok(None));
    assert_eq!(
        checkpoint,
        Err(
            "found_in names where a bug was found, and a task of kind checkpoint has none"
                .to_owned()
        )
    );
    assert_eq!(
        research,
        Err(
            "found_in names where a bug was found, and a task of kind research has none".to_owned()
        )
    );
    assert_eq!(
        review,
        Err("found_in names where a bug was found, and a task of kind review has none".to_owned())
    );
    assert_eq!(
        empty,
        Err("found_in must hold targets of 1 to 500 characters on one line".to_owned())
    );
}
