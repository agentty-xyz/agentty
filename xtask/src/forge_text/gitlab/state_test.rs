//! Saved-state tests of a GitLab run: resumable files and the readers of API
//! answers.

use serde_json::json;

use crate::forge_text::gitlab::state::{Closing, Note, Pipeline, Record, State};

#[test]
fn a_missing_state_file_is_an_empty_state() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;

    // Act
    let state = State::load(&directory.path().join("state.json"))?;

    // Assert
    assert!(state.records.is_empty());
    assert!(state.notes.is_none());
    assert!(state.closings.is_none());
    assert!(state.pipelines.is_none());
    assert!(state.rich.is_none());

    Ok(())
}

#[test]
fn a_saved_state_loads_again_and_leaves_no_temporary_file() -> Result<(), Box<dyn std::error::Error>>
{
    // Arrange
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("state.json");
    let mut state = State::default();
    state.records.insert(
        "case:cleaned:A".to_string(),
        Record {
            id: "case".to_string(),
            number: Some(7),
            request_id: Some(99),
            role: "A".to_string(),
            variant: "cleaned".to_string(),
            ..Record::default()
        },
    );
    state.closings = Some(Vec::new());

    // Act
    state.save(&path)?;
    let loaded = State::load(&path)?;

    // Assert
    let record = &loaded.records["case:cleaned:A"];
    assert_eq!(record.number, Some(7));
    assert_eq!(record.request_id, Some(99));
    assert!(!record.done);
    assert!(loaded.closings.is_some_and(|closings| closings.is_empty()));
    assert!(!path.with_extension("json.tmp").exists());

    Ok(())
}

#[test]
fn a_state_file_that_is_not_json_is_an_error() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("state.json");
    std::fs::write(&path, "not json")?;

    // Act
    let result = State::load(&path);

    // Assert
    assert!(result.is_err());

    Ok(())
}

#[test]
fn a_state_file_that_cannot_be_read_or_written_is_an_error()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let folder = directory.path().join("state.json");
    std::fs::create_dir(&folder)?;

    // Act
    let loaded = State::load(&folder);
    let saved = State::default().save(&directory.path().join("missing/state.json"));

    // Assert
    assert!(loaded.is_err());
    assert!(saved.is_err());

    Ok(())
}

#[test]
fn only_system_notes_are_kept() {
    // Arrange
    let answer = [
        json!({"id": 1, "system": true, "body": "mentioned in merge request !2", "created_at": "t1"}),
        json!({"id": 2, "system": false, "body": "a person wrote this", "created_at": "t2"}),
        json!({"id": 3, "body": "no flag", "created_at": "t3"}),
        json!({"id": 4, "system": true, "body": "no time"}),
    ];

    // Act
    let notes = Note::system(&answer);

    // Assert
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].id, 1);
    assert_eq!(notes[0].body, "mentioned in merge request !2");
    assert_eq!(notes[0].created_at, "t1");
}

#[test]
fn only_closings_are_kept_with_the_cause_they_name() {
    // Arrange
    let answer = [
        json!({"id": 1, "state": "closed", "created_at": "t1", "source_merge_request_id": 55, "source_commit": null}),
        json!({"id": 2, "state": "reopened", "created_at": "t2"}),
        json!({"id": 3, "state": "closed", "created_at": "t3", "source_commit": "abc"}),
        json!({"id": 4, "state": "closed", "created_at": "t4"}),
        json!({"id": 5, "state": "closed"}),
    ];

    // Act
    let closings = Closing::of(&answer);

    // Assert
    assert_eq!(closings.len(), 3);
    assert_eq!(closings[0].source_merge_request_id, Some(55));
    assert_eq!(closings[0].source_commit, None);
    assert_eq!(closings[1].source_commit.as_deref(), Some("abc"));
    assert_eq!(closings[2].source_merge_request_id, None);
    assert_eq!(closings[2].source_commit, None);
}

#[test]
fn a_pipeline_reads_its_ref() -> Result<(), serde_json::Error> {
    // Act
    let pipeline: Pipeline =
        serde_json::from_value(json!({"id": 1, "ref": "s-case", "sha": "abc", "status": "x"}))?;

    // Assert
    assert_eq!(pipeline.reference, "s-case");
    assert_eq!(serde_json::to_value(&pipeline)?["ref"], "s-case");

    Ok(())
}
