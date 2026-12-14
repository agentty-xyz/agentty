//! The pull request a GitHub Actions `pull_request` event names, read from
//! the event file the job's `GITHUB_EVENT_PATH` points at.
//!
//! Only `pull_request` events are reviewed: `pull_request_target` would run
//! with a write token and secrets on a fork's change, so it is refused like
//! any other event, whether the event file or the flags name the pull
//! request.

use std::fs;
use std::path::Path;

use ag_vision::github::PullRequestRef;
use ag_vision::render::HeadSha;
use serde::Deserialize;
use thiserror::Error;

/// The only event a review runs on.
const PULL_REQUEST_EVENT: &str = "pull_request";

/// What an event file names.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Event {
    /// The event's action, such as `opened`.
    pub(crate) action: String,
    /// The head commit the event is about, which the job checks out.
    pub(crate) head: HeadSha,
    /// The pull request it is about.
    pub(crate) pull_request: PullRequestRef,
}

/// Returns the pull request, head commit, and action of the `pull_request`
/// event `name` that `path` holds.
///
/// # Errors
///
/// Returns [`InvalidEvent`] when the event is not named `pull_request`, or
/// the file cannot be read or is not such an event.
pub(crate) fn read(path: &Path, name: Option<&str>) -> Result<Event, InvalidEvent> {
    require_pull_request(name)?;
    let text = fs::read_to_string(path).map_err(|_| InvalidEvent::Unreadable)?;
    let payload: Payload = serde_json::from_str(&text).map_err(|_| InvalidEvent::Malformed)?;
    let head = HeadSha::parse(&payload.pull_request.head.sha).ok_or(InvalidEvent::Malformed)?;

    Ok(Event {
        action: payload.action,
        head,
        pull_request: PullRequestRef {
            number: payload.pull_request.number,
            owner: payload.repository.owner.login,
            repository: payload.repository.name,
        },
    })
}

/// Checks that the event `name` is `pull_request`.
///
/// # Errors
///
/// Returns [`InvalidEvent`] when it is another event or is not known.
pub(crate) fn require_pull_request(name: Option<&str>) -> Result<(), InvalidEvent> {
    match name {
        Some(PULL_REQUEST_EVENT) => Ok(()),
        Some(other) => Err(InvalidEvent::NotPullRequest(printable(other))),
        None => Err(InvalidEvent::Unnamed),
    }
}

/// Returns `action` when it is an event action's form, lowercase letters
/// and `_`, or a placeholder, so printing it adds no text of its own.
pub(crate) fn printable(action: &str) -> String {
    let plain = !action.is_empty()
        && action.len() <= 64
        && action
            .chars()
            .all(|character| character.is_ascii_lowercase() || character == '_');
    if plain {
        action.to_owned()
    } else {
        "another".to_owned()
    }
}

/// The parts of a `pull_request` event a review reads.
#[derive(Deserialize)]
struct Payload {
    action: String,
    pull_request: PullRequestPayload,
    repository: RepositoryPayload,
}

#[derive(Deserialize)]
struct PullRequestPayload {
    head: HeadPayload,
    number: u64,
}

#[derive(Deserialize)]
struct HeadPayload {
    sha: String,
}

#[derive(Deserialize)]
struct RepositoryPayload {
    name: String,
    owner: OwnerPayload,
}

#[derive(Deserialize)]
struct OwnerPayload {
    login: String,
}

/// The event file names no pull request to review. No reason quotes the
/// file.
#[derive(Debug, Eq, Error, PartialEq)]
pub(crate) enum InvalidEvent {
    /// The event is not `pull_request`.
    #[error(
        "GITHUB_EVENT_NAME is {0}: Agentty Vision reviews only pull_request events, never \
         pull_request_target"
    )]
    NotPullRequest(String),
    /// The event's name is not known.
    #[error("GITHUB_EVENT_NAME is not set: set it to pull_request")]
    Unnamed,
    /// The event file cannot be read.
    #[error("the event file GITHUB_EVENT_PATH names cannot be read")]
    Unreadable,
    /// The event file is not a `pull_request` event.
    #[error(
        "the event file GITHUB_EVENT_PATH names is not a pull_request event with an action, a \
         pull request number and head commit, and a repository"
    )]
    Malformed,
}

#[cfg(test)]
#[path = "event_test.rs"]
mod tests;
