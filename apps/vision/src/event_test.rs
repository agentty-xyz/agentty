//! The event file: the pull request and action of a `pull_request` event,
//! and the refusal of every other event and of a file that is not one.

use std::fs;

use ag_vision::github::PullRequestRef;
use ag_vision::render::HeadSha;
use serde_json::json;
use tempfile::TempDir;

use super::{Event, InvalidEvent, printable, read, require_pull_request};

/// The head commit of the event's pull request.
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

/// Writes `text` as an event file and returns its directory.
fn event_file(text: &str) -> TempDir {
    let directory = TempDir::new().expect("a temporary directory");
    fs::write(directory.path().join("event.json"), text).expect("the event file");

    directory
}

#[test]
fn reads_the_pull_request_and_the_action_of_a_pull_request_event() {
    // Arrange
    let event = json!({
        "action": "opened",
        "number": 7,
        "pull_request": { "number": 7, "title": "Add login", "head": { "sha": HEAD.to_uppercase() } },
        "repository": { "name": "app", "owner": { "login": "acme" }, "full_name": "acme/app" }
    });
    let directory = event_file(&event.to_string());

    // Act
    let read = read(&directory.path().join("event.json"), Some("pull_request"));

    // Assert
    assert_eq!(
        read,
        Ok(Event {
            action: "opened".to_owned(),
            head: HeadSha::parse(HEAD).expect("a commit hash"),
            pull_request: PullRequestRef {
                number: 7,
                owner: "acme".to_owned(),
                repository: "app".to_owned(),
            },
        })
    );
}

#[test]
fn refuses_every_event_but_pull_request() {
    // Arrange
    let directory = event_file("{}");
    let path = directory.path().join("event.json");

    // Act
    let target = read(&path, Some("pull_request_target"));
    let push = read(&path, Some("push"));
    let unnamed = read(&path, None);

    // Assert
    assert_eq!(
        target,
        Err(InvalidEvent::NotPullRequest(
            "pull_request_target".to_owned()
        ))
    );
    assert_eq!(push, Err(InvalidEvent::NotPullRequest("push".to_owned())));
    assert_eq!(unnamed, Err(InvalidEvent::Unnamed));
    let message = target.err().map(|error| error.to_string());
    assert!(message.is_some_and(|message| message.contains("only pull_request events")));
    assert_eq!(require_pull_request(Some("pull_request")), Ok(()));
}

#[test]
fn refuses_a_file_that_cannot_be_read_or_is_not_a_pull_request_event() {
    // Arrange
    let directory = event_file(r#"{ "action": "opened" }"#);
    let headless = event_file(
        &json!({
            "action": "opened",
            "pull_request": { "number": 7, "head": { "sha": "main" } },
            "repository": { "name": "app", "owner": { "login": "acme" } }
        })
        .to_string(),
    );

    // Act
    let missing = read(&directory.path().join("missing.json"), Some("pull_request"));
    let malformed = read(&directory.path().join("event.json"), Some("pull_request"));
    let no_commit = read(&headless.path().join("event.json"), Some("pull_request"));

    // Assert
    assert_eq!(missing, Err(InvalidEvent::Unreadable));
    assert_eq!(malformed, Err(InvalidEvent::Malformed));
    assert_eq!(no_commit, Err(InvalidEvent::Malformed));
    assert!(
        InvalidEvent::Malformed
            .to_string()
            .contains("GITHUB_EVENT_PATH")
    );
    assert!(
        InvalidEvent::Unreadable
            .to_string()
            .contains("GITHUB_EVENT_PATH")
    );
    assert!(
        InvalidEvent::Unnamed
            .to_string()
            .contains("GITHUB_EVENT_NAME")
    );
}

#[test]
fn prints_only_an_actions_form() {
    // Act
    let printed = [
        "synchronize",
        "ready_for_review",
        "",
        "Opened",
        "opened\n::error::",
        &"a".repeat(65),
    ]
    .map(printable);

    // Assert
    assert_eq!(
        printed,
        [
            "synchronize",
            "ready_for_review",
            "another",
            "another",
            "another",
            "another"
        ]
    );
}
