//! Saved-state tests: roles, resumable files, and snapshot parsing.

use serde_json::json;

use crate::forge_text::state::{Record, Role, State};

#[test]
fn roles_name_their_letters_methods_and_channels() -> Result<(), String> {
    // Assert
    for role in Role::ALL {
        assert_eq!(Role::parse(role.code())?, role);
    }
    assert_eq!(Role::Title.merge_method(), "squash");
    assert_eq!(Role::Body.merge_method(), "squash");
    assert_eq!(Role::Commit.merge_method(), "rebase");
    assert_eq!(Role::Title.channels(), ("pr_title", "squash_subject"));
    assert_eq!(Role::Body.channels(), ("pr_body", "squash_message"));
    assert_eq!(
        Role::Commit.channels(),
        ("commit_message", "commit_message")
    );
    assert!(Role::parse("D").is_err());

    Ok(())
}

#[test]
fn roles_name_the_channels_gitlab_reads_them_through() {
    // Assert
    assert_eq!(
        Role::Title.gitlab_channels(),
        ("mr_title", "squash_subject")
    );
    assert_eq!(Role::Body.gitlab_channels(), ("mr_body", "squash_message"));
    assert_eq!(
        Role::Commit.gitlab_channels(),
        ("commit_message", "commit_message")
    );
}

#[test]
fn a_missing_state_file_is_an_empty_state() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;

    // Act
    let state = State::load(&directory.path().join("state.json"))?;

    // Assert
    assert!(state.prs.is_empty());
    assert!(state.runs.is_none());

    Ok(())
}

#[test]
fn a_saved_state_loads_again_and_leaves_no_temporary_file() -> Result<(), Box<dyn std::error::Error>>
{
    // Arrange
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("state.json");
    let mut state = State::default();
    let mut record = Record::new("case", "cleaned", Role::Body);
    record.number = Some(7);
    state.prs.insert("case:cleaned:B".to_string(), record);
    state.runs = Some(Vec::new());

    // Act
    state.save(&path)?;
    let loaded = State::load(&path)?;

    // Assert
    assert_eq!(loaded.prs["case:cleaned:B"].number, Some(7));
    assert_eq!(loaded.prs["case:cleaned:B"].role, "B");
    assert!(loaded.runs.is_some());
    assert!(loaded.timelines.is_none());
    assert_eq!(std::fs::read_dir(directory.path())?.count(), 1);

    Ok(())
}

#[test]
fn an_unreadable_or_unwritable_state_is_an_error() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let broken = directory.path().join("broken.json");
    std::fs::write(&broken, "{")?;

    // Assert
    assert!(State::load(&broken).is_err());
    assert!(State::load(directory.path()).is_err());
    assert!(
        State::default()
            .save(&directory.path().join("missing/state.json"))
            .is_err()
    );

    Ok(())
}

#[test]
fn snapshots_parse_from_the_graphql_shape() -> Result<(), serde_json::Error> {
    // Arrange
    let pull = json!({
        "titleHTML": "t",
        "bodyHTML": "",
        "isDraft": true,
        "closingIssuesReferences": { "nodes": [{ "number": 1 }] },
        "commits": { "nodes": [{ "commit": {
            "oid": "abc", "messageHeadlineHTML": "h", "messageBodyHTML": "b"
        } }] }
    });

    // Act
    let snapshot: crate::forge_text::state::PullSnapshot = serde_json::from_value(pull)?;

    // Assert
    assert_eq!(snapshot.title_html, "t");
    assert_eq!(snapshot.body_html, "");
    assert!(snapshot.draft);
    assert_eq!(snapshot.closing.nodes[0].number, 1);
    assert_eq!(snapshot.commits.nodes[0].commit.headline_html, "h");

    Ok(())
}
