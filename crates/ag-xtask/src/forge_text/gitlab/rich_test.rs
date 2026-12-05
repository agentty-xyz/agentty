//! Tests of the owner's rich text edit: opening the merge request, waiting,
//! and reading what the edit did.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;

use serde_json::json;

use crate::forge_text::confine::Repository;
use crate::forge_text::corpus::{Cleaned, Corpus};
use crate::forge_text::gitlab::rich::{Job, adds_one_letter, rich};
use crate::forge_text::gitlab::state::State;
use crate::forge_text::scripted_test::{ScriptedHost, ok};

/// What the merge request looks like to the host.
struct Remote {
    description: String,
    /// The merge request already open on the branch, if any.
    existing: Option<u64>,
    iid: Option<u64>,
    labels: Vec<String>,
    /// When the description was saved, if it was.
    saved: Option<String>,
}

fn remote() -> Rc<RefCell<Remote>> {
    Rc::new(RefCell::new(Remote {
        description: "Add a letter to this line.\n\n\\/label one\n\n\\/label two".to_string(),
        existing: None,
        iid: Some(5),
        labels: Vec::new(),
        saved: None,
    }))
}

/// What `git` answers: the clone's top, the project's address, or a commit.
fn git(top: &str, arguments: &[String]) -> crate::forge_text::host::Output {
    let has = |word: &str| arguments.iter().any(|argument| argument == word);

    if has("--show-toplevel") {
        ok(&format!("{top}\n"))
    } else if has("get-url") {
        ok("https://gitlab.com/me/check\n")
    } else {
        ok("abc\n")
    }
}

/// A host whose clone is `path`, whose project is `me/check`, and whose merge
/// request is `remote`.
fn host(path: &Path, remote: &Rc<RefCell<Remote>>) -> ScriptedHost {
    let top = path.display().to_string();
    let remote = Rc::clone(remote);

    ScriptedHost::new(Box::new(move |program, arguments, _| {
        if program == "git" {
            return git(&top, arguments);
        }
        if arguments.get(1).map(String::as_str) == Some("graphql") {
            return ok(&json!({"data": {"project": {"mergeRequest": {
                "titleHtml": "<p>t</p>", "descriptionHtml": "<p>d</p>",
                "commits": {"nodes": []},
            }}}})
            .to_string());
        }
        let path = arguments.get(3).map_or("", String::as_str);
        let remote = remote.borrow();
        if path.ends_with("closes_issues") {
            return ok("[]");
        }
        if path.contains("source_branch=") {
            let open = remote.existing.map(|iid| json!({"iid": iid}));
            return ok(&json!(open.into_iter().collect::<Vec<_>>()).to_string());
        }
        if path.contains("/notes") {
            let notes = remote.saved.iter().flat_map(|time| {
                [
                    json!({"system": true, "body": "restored source branch", "created_at": "t0"}),
                    json!({"system": true, "body": "changed the description", "created_at": time}),
                    json!({"system": false, "body": "changed the description", "created_at": "t9"}),
                ]
            });
            return ok(&json!(notes.collect::<Vec<_>>()).to_string());
        }
        if path.ends_with("/merge_requests") {
            return ok(&json!({"iid": remote.iid}).to_string());
        }

        ok(&json!({
            "description": remote.description, "draft": false, "labels": remote.labels,
            "state": "opened", "target_branch": "main", "title": "Edit by hand",
        })
        .to_string())
    }))
}

fn corpus() -> Result<Corpus, serde_json::Error> {
    serde_json::from_value(json!({
        "owner": "o--o",
        "repo": "r--r",
        "cases": [
            { "id": "one", "category": "quick_action", "text": "/label one" },
            { "id": "two", "category": "quick_action", "text": "/label two" },
            { "id": "three", "category": "quick_action", "text": "/label three" },
            { "id": "four", "category": "mention", "text": "@o--o" },
        ],
    }))
}

fn cleaned() -> Cleaned {
    let body =
        |text: Option<&str>| BTreeMap::from([("pr_body".to_string(), text.map(str::to_string))]);

    BTreeMap::from([
        ("one".to_string(), body(Some("\\/label one"))),
        ("two".to_string(), body(Some("\\/label two"))),
        ("three".to_string(), body(None)),
        ("four".to_string(), body(Some("@o--o"))),
    ])
}

fn job(directory: &Path) -> Result<Job, Box<dyn std::error::Error>> {
    Ok(Job {
        cleaned: cleaned(),
        clone: directory.to_path_buf(),
        corpus: corpus()?,
        repository: Repository::parse_gitlab("me/check")?,
        state: directory.join("state.json"),
    })
}

fn url() -> String {
    "https://gitlab.com/me/check/-/merge_requests/5".to_string()
}

#[test]
fn the_first_run_opens_the_merge_request_and_names_what_the_owner_does()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let remote = remote();
    let host = host(directory.path(), &remote);
    let job = job(directory.path())?;

    // Act
    let result = rich(&host, &job);

    // Assert
    let message = result.err().unwrap_or_default();
    assert!(message.starts_with("waiting for the owner: open "));
    assert!(message.contains(&url()));
    assert!(message.contains("rich text editor"));
    let state = State::load(&job.state)?;
    let opened = state.rich.ok_or("the state holds no edit")?;
    assert_eq!(opened.number, 5);
    assert!(opened.result.is_none());
    assert_eq!(host.inputs("checkout -q -B c-rich-edit"), [""]);
    assert_eq!(host.inputs("commit -q"), ["Add the case file"]);
    let payloads = host.inputs("-X POST");
    assert_eq!(payloads.len(), 1);
    let payload: serde_json::Value = serde_json::from_str(&payloads[0])?;
    assert_eq!(payload["source_branch"], "c-rich-edit");
    assert_eq!(payload["target_branch"], "main");
    assert_eq!(
        payload["description"],
        "Add a letter to this line.\n\n\\/label one\n\n\\/label two"
    );

    Ok(())
}

#[test]
fn a_merge_request_that_is_not_edited_yet_keeps_the_owner_waiting()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let remote = remote();
    let host = host(directory.path(), &remote);
    let job = job(directory.path())?;
    assert!(rich(&host, &job).is_err());

    // Act
    let result = rich(&host, &job);

    // Assert
    assert!(result.is_err_and(|message| message.contains(&url())));
    assert!(
        State::load(&job.state)?
            .rich
            .is_some_and(|edit| edit.result.is_none())
    );

    Ok(())
}

#[test]
fn an_edit_that_kept_the_escapes_and_ran_nothing_is_read_once()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let remote = remote();
    let host = host(directory.path(), &remote);
    let job = job(directory.path())?;
    assert!(rich(&host, &job).is_err());
    remote.borrow_mut().description.insert(1, 'x');

    // Act
    let result = rich(&host, &job);
    let calls = host.lines("glab").len();
    let again = rich(&host, &job);

    // Assert
    assert_eq!(result, Ok(()));
    assert_eq!(again, Ok(()));
    assert_eq!(host.lines("glab").len(), calls);
    let edit = State::load(&job.state)?
        .rich
        .and_then(|edit| edit.result)
        .ok_or("the edit was not read")?;
    assert!(edit.escapes_kept);
    assert!(!edit.quick_action);

    Ok(())
}

#[test]
fn an_edit_that_lost_the_escapes_and_ran_an_action_says_so()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let remote = remote();
    let host = host(directory.path(), &remote);
    let job = job(directory.path())?;
    assert!(rich(&host, &job).is_err());
    {
        let mut edited = remote.borrow_mut();
        edited.description = "Add a letter to this line.\n\n/label one".to_string();
        edited.labels = vec!["one".to_string()];
    }

    // Act
    let result = rich(&host, &job);

    // Assert
    assert_eq!(result, Ok(()));
    let edit = State::load(&job.state)?
        .rich
        .and_then(|edit| edit.result)
        .ok_or("the edit was not read")?;
    assert!(!edit.escapes_kept);
    assert!(edit.quick_action);

    Ok(())
}

#[test]
fn every_field_a_quick_action_can_change_counts() -> Result<(), Box<dyn std::error::Error>> {
    for change in ["labels", "state", "target", "title", "draft"] {
        // Arrange
        let directory = tempfile::tempdir()?;
        let remote = remote();
        let changing = Rc::clone(&remote);
        let top = directory.path().display().to_string();
        let host = ScriptedHost::new(Box::new(move |program, arguments, _| {
            if program == "git" {
                return git(&top, arguments);
            }
            if arguments.get(1).map(String::as_str) == Some("graphql") {
                return ok(
                    &json!({"data": {"project": {"mergeRequest": {"commits": {"nodes": []}}}}})
                        .to_string(),
                );
            }
            let path = arguments.get(3).map_or("", String::as_str);
            if path.ends_with("closes_issues") {
                return ok("[]");
            }
            if path.contains("source_branch=") || path.contains("/notes") {
                return ok("[]");
            }
            if path.ends_with("/merge_requests") {
                return ok("{\"iid\":5}");
            }
            let edited = changing.borrow().description.len() > 60;
            let pick = |name: &str, plain: serde_json::Value, changed: serde_json::Value| {
                if edited && name == change {
                    changed
                } else {
                    plain
                }
            };

            ok(&json!({
                "description": changing.borrow().description,
                "draft": pick("draft", json!(false), json!(true)),
                "labels": pick("labels", json!([]), json!(["x"])),
                "state": pick("state", json!("opened"), json!("closed")),
                "target_branch": pick("target", json!("main"), json!("other")),
                "title": pick("title", json!("t"), json!("changed")),
            })
            .to_string())
        }));
        let job = job(directory.path())?;
        assert!(rich(&host, &job).is_err());
        remote.borrow_mut().description.push_str("\n\nmore text");

        // Act
        let result = rich(&host, &job);

        // Assert
        assert_eq!(result, Ok(()), "{change}");
        let edit = State::load(&job.state)?
            .rich
            .and_then(|edit| edit.result)
            .ok_or("the edit was not read")?;
        assert!(edit.quick_action, "{change}");
    }

    Ok(())
}

#[test]
fn a_merge_request_without_a_number_is_an_error() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let remote = remote();
    remote.borrow_mut().iid = None;
    let host = host(directory.path(), &remote);
    let job = job(directory.path())?;

    // Act
    let result = rich(&host, &job);

    // Assert
    assert_eq!(
        result,
        Err("The new merge request has no number".to_string())
    );
    assert!(State::load(&job.state)?.rich.is_none());

    Ok(())
}

#[test]
fn a_clone_that_is_not_the_project_stops_before_anything_is_pushed()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let other = tempfile::tempdir()?;
    let remote = remote();
    let host = host(other.path(), &remote);
    let job = job(directory.path())?;

    // Act
    let result = rich(&host, &job);

    // Assert
    assert!(result.is_err_and(|message| message.contains("is not a repository of its own")));
    assert_eq!(host.lines("push"), Vec::<String>::new());

    Ok(())
}

#[test]
fn a_state_file_that_cannot_be_read_is_an_error() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let remote = remote();
    let host = host(directory.path(), &remote);
    let job = job(directory.path())?;
    std::fs::write(&job.state, "not json")?;

    // Act
    let result = rich(&host, &job);

    // Assert
    assert!(result.is_err());
    assert_eq!(host.lines("glab"), Vec::<String>::new());

    Ok(())
}

/// The text the run posts for the test corpus.
const POSTED: &str = "Add a letter to this line.\n\n\\/label one\n\n\\/label two";

/// What `rich` made of a merge request already open on the branch.
struct Open {
    host: ScriptedHost,
    result: Result<(), String>,
    state: State,
}

/// A merge request already open on the branch, saved with `description` and
/// carrying `labels`, and what `rich` made of it.
fn read_open(description: &str, labels: &[&str]) -> Result<Open, Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let remote = remote();
    {
        let mut live = remote.borrow_mut();
        live.existing = Some(9);
        live.saved = Some("2026-12-05T03:44:06.249Z".to_string());
        live.description = description.to_string();
        live.labels = labels.iter().map(ToString::to_string).collect();
    }
    let host = host(directory.path(), &remote);
    let job = job(directory.path())?;
    let result = rich(&host, &job);

    Ok(Open {
        host,
        result,
        state: State::load(&job.state)?,
    })
}

#[test]
fn an_edit_already_made_on_the_open_merge_request_is_read_from_gitlab()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let edited = POSTED.replacen("line.", "line.h", 1);

    // Act
    let Open {
        host,
        result,
        state,
    } = read_open(&edited, &[])?;

    // Assert
    assert_eq!(result, Ok(()));
    let edit = state.rich.ok_or("the state holds no edit")?;
    assert_eq!(edit.number, 9);
    assert_eq!(edit.before.description, POSTED);
    let read = edit.result.ok_or("the edit was not read")?;
    assert!(read.escapes_kept);
    assert!(!read.quick_action);
    assert_eq!(host.lines("push"), Vec::<String>::new());
    assert_eq!(host.inputs("-X POST"), Vec::<String>::new());

    Ok(())
}

#[test]
fn a_changed_label_on_the_open_merge_request_counts_as_a_quick_action()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let edited = POSTED.replacen("line.", "line.h", 1);

    // Act
    let Open { result, state, .. } = read_open(&edited, &["one"])?;

    // Assert
    assert_eq!(result, Ok(()));
    let read = state
        .rich
        .and_then(|edit| edit.result)
        .ok_or("the edit was not read")?;
    assert!(read.quick_action);

    Ok(())
}

#[test]
fn an_edit_elsewhere_than_the_first_line_cannot_be_read() -> Result<(), Box<dyn std::error::Error>>
{
    // Arrange
    let edited = POSTED.replacen("Add a letter", "Add letters", 1);

    // Act
    let Open { result, state, .. } = read_open(&edited, &[])?;

    // Assert
    assert!(result.is_err_and(|message| message.contains("one letter added")));
    assert!(state.rich.is_none());

    Ok(())
}

#[test]
fn an_editor_that_dropped_the_escapes_is_read_as_such() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let edited = POSTED
        .replacen("line.", "line.h", 1)
        .replace("\\/label one", "/label one");

    // Act
    let Open { result, state, .. } = read_open(&edited, &[])?;

    // Assert
    assert_eq!(result, Ok(()));
    let read = state
        .rich
        .and_then(|edit| edit.result)
        .ok_or("the edit was not read")?;
    assert!(!read.escapes_kept);
    assert!(!read.quick_action);

    Ok(())
}

#[test]
fn an_open_merge_request_never_saved_keeps_the_owner_waiting()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let remote = remote();
    remote.borrow_mut().existing = Some(9);
    let host = host(directory.path(), &remote);
    let job = job(directory.path())?;

    // Act
    let result = rich(&host, &job);

    // Assert
    assert!(result.is_err_and(|message| message.contains("merge_requests/9")));
    let edit = State::load(&job.state)?
        .rich
        .ok_or("the state holds no edit")?;
    assert_eq!(edit.number, 9);
    assert!(edit.result.is_none());
    assert_eq!(host.inputs("-X POST"), Vec::<String>::new());

    Ok(())
}

#[test]
fn only_one_added_character_makes_an_edit() {
    // Arrange
    let text = "ab\u{e9}";

    // Act and assert
    assert!(adds_one_letter(text, "abc\u{e9}"));
    assert!(adds_one_letter(text, "a\u{e9}b\u{e9}"));
    assert!(adds_one_letter(text, "ab\u{e9}\u{e9}"));
    assert!(!adds_one_letter(text, text));
    assert!(!adds_one_letter(text, "abxy\u{e9}"));
    assert!(!adds_one_letter(text, "ab"));
}
