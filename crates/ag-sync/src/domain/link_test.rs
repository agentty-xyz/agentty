use ag_sync_types::model::TaskLink;

use crate::domain::link::{
    LinkChange, check_result, event_body, names_pull_request, new_links, plan,
};
use crate::domain::refusal::Refusal;
use crate::domain::task::TaskStatus;
use crate::domain::task::test_support::open_task;

/// A pull request's address.
const PULL: &str = "https://github.com/acme/web/pull/12";

fn link(label: Option<&str>, target: &str) -> TaskLink {
    TaskLink {
        label: label.map(str::to_owned),
        target: target.to_owned(),
    }
}

#[test]
fn a_change_is_decided_by_the_shared_rules_with_syncs_refusals() {
    // Arrange
    let open = open_task(7, "Links");
    let mut done = open_task(7, "Links");
    done.status = TaskStatus::Done;
    let change = LinkChange {
        add: vec![link(None, "sync-links")],
        remove: Vec::new(),
    };
    let bad = LinkChange {
        add: Vec::new(),
        remove: vec![String::new()],
    };

    // Act
    let allowed = plan(&open, &[], &change);
    let closed = plan(&done, &[], &change);
    let invalid = plan(&open, &[], &bad);

    // Assert
    assert_eq!(
        allowed.map(|change| change.added),
        Ok(vec![link(None, "sync-links")])
    );
    assert_eq!(
        closed,
        Err(Refusal::TaskClosed {
            by_merge: false,
            number: 7,
            status: TaskStatus::Done
        })
    );
    assert_eq!(
        invalid,
        Err(Refusal::invalid(
            "remove must hold targets of 1 to 500 characters on one line"
        ))
    );
}

#[test]
fn a_text_names_a_pull_request_only_by_its_address() {
    for (text, named) in [
        (PULL.to_owned(), true),
        (format!("Opened {PULL}."), true),
        (format!("Opened [#12]({PULL}), checks run"), true),
        (format!("- **<{PULL}>**: green"), true),
        (format!("_{PULL}_ and `{PULL}`"), true),
        (format!("See {PULL}/files?w=1#diff, then merge"), true),
        (
            "http://git.example.com/a/b/-/merge_requests/4!".to_owned(),
            true,
        ),
        (
            "https://example.com/a, then https://github.com/o/r/pull/3".to_owned(),
            true,
        ),
        ("Opened #12, the pull request".to_owned(), false),
        ("https://github.com/acme/web/issues/12".to_owned(), false),
        ("https://github.com/acme/web/pull/".to_owned(), false),
        ("Reads http and https \u{2014} no address".to_owned(), false),
        (String::new(), false),
    ] {
        // Act
        let found = names_pull_request(&text);

        // Assert
        assert_eq!(found, named, "{text}");
    }
}

#[test]
fn a_new_task_names_its_links_field_when_they_break_a_rule() {
    // Act
    let kept = new_links(&[link(Some(" pr "), PULL)]);
    let refused = new_links(&[link(None, "")]);

    // Assert
    assert_eq!(kept, Ok(vec![link(Some("pr"), PULL)]));
    assert_eq!(
        refused,
        Err(Refusal::invalid(
            "links must hold targets of 1 to 500 characters on one line"
        ))
    );
}

#[test]
fn a_finish_agrees_with_the_linked_pull_request_and_events_name_the_link() {
    // Arrange
    let links = [link(Some("pull request"), PULL)];

    // Act
    let other = check_result(&links, Some("https://example.com"));

    // Assert
    assert_eq!(check_result(&links, Some(PULL)), Ok(()));
    assert!(matches!(other, Err(Refusal::Invalid(message)) if message.starts_with("result_url ")));
    assert_eq!(event_body(&links[0]), format!("pull request: {PULL}"));
    assert_eq!(event_body(&link(None, "sync-links")), "sync-links");
}
