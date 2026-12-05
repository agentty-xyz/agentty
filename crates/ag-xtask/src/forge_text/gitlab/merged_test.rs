//! Tests of merging the saved states of several runs.

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::forge_text::gitlab::merged::Merged;
use crate::forge_text::gitlab::state::{Closing, Note, Pipeline, Record, Rich, Snapshot, State};

fn record(id: &str, number: u64) -> (String, Record) {
    (
        format!("{id}:cleaned:A"),
        Record {
            id: id.to_string(),
            number: Some(number),
            role: "A".to_string(),
            variant: "cleaned".to_string(),
            ..Record::default()
        },
    )
}

fn snapshot() -> Snapshot {
    Snapshot {
        closes: Vec::new(),
        commits: Vec::new(),
        description: String::new(),
        description_html: String::new(),
        draft: false,
        labels: Vec::new(),
        state: "opened".to_string(),
        target_branch: "main".to_string(),
        title: String::new(),
        title_html: String::new(),
    }
}

/// A finished run: the notes, closings, and pipelines are read.
fn finished(id: u64) -> State {
    State {
        closings: Some(vec![Closing {
            created_at: "t".to_string(),
            id,
            source_commit: None,
            source_merge_request_id: Some(id),
        }]),
        notes: Some(BTreeMap::from([(
            "issues/1".to_string(),
            vec![Note {
                body: "mentioned in merge request !2".to_string(),
                created_at: "t".to_string(),
                id,
            }],
        )])),
        pipelines: Some(vec![Pipeline {
            id,
            reference: "s-case".to_string(),
            sha: "abc".to_string(),
            status: "success".to_string(),
        }]),
        ..State::default()
    }
}

fn save(directory: &tempfile::TempDir, name: &str, state: &State) -> Result<PathBuf, String> {
    let path = directory.path().join(name);
    state.save(&path)?;

    Ok(path)
}

#[test]
fn the_states_of_every_run_are_merged_and_a_replaced_record_is_remembered()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let mut first = finished(1);
    first.records.extend([record("one", 1), record("two", 2)]);
    let mut second = finished(2);
    second.records.extend([record("two", 22)]);
    let paths = [
        save(&directory, "first.json", &first)?,
        save(&directory, "second.json", &second)?,
    ];

    // Act
    let merged = Merged::load(&paths)?;

    // Assert
    assert_eq!(merged.records.len(), 2);
    assert_eq!(merged.records["two:cleaned:A"].number, Some(22));
    assert_eq!(merged.superseded.len(), 1);
    assert_eq!(merged.superseded[0].number, Some(2));
    assert_eq!(merged.closings.len(), 2);
    assert_eq!(merged.notes.len(), 2);
    assert_eq!(merged.pipelines.len(), 2);
    assert!(merged.rich.is_none());

    Ok(())
}

#[test]
fn the_owners_edit_survives_a_later_run_that_has_none() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let mut first = finished(1);
    first.rich = Some(Rich {
        before: snapshot(),
        edited_at: None,
        number: 5,
        result: None,
    });
    let second = finished(2);
    let paths = [
        save(&directory, "first.json", &first)?,
        save(&directory, "second.json", &second)?,
    ];

    // Act
    let merged = Merged::load(&paths)?;

    // Assert
    assert_eq!(merged.rich.map(|rich| rich.number), Some(5));

    Ok(())
}

#[test]
fn a_later_edit_replaces_an_earlier_one() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let mut first = finished(1);
    first.rich = Some(Rich {
        before: snapshot(),
        edited_at: None,
        number: 5,
        result: None,
    });
    let mut second = finished(2);
    second.rich = Some(Rich {
        before: snapshot(),
        edited_at: None,
        number: 6,
        result: None,
    });
    let paths = [
        save(&directory, "first.json", &first)?,
        save(&directory, "second.json", &second)?,
    ];

    // Act
    let merged = Merged::load(&paths)?;

    // Assert
    assert_eq!(merged.rich.map(|rich| rich.number), Some(6));

    Ok(())
}

#[test]
fn runs_that_did_not_finish_are_refused() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let mut partial = finished(1);
    partial.closings = None;
    let paths = [
        save(&directory, "first.json", &State::default())?,
        save(&directory, "second.json", &partial)?,
    ];

    // Act
    let result = Merged::load(&paths);

    // Assert
    assert_eq!(
        result.err(),
        Some(
            "no state file holds the notes, closings, and pipelines: a run did not finish"
                .to_string()
        )
    );

    Ok(())
}

#[test]
fn a_state_file_that_cannot_be_read_is_an_error() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let paths = [directory.path().join("missing").join("state.json")];
    std::fs::create_dir(directory.path().join("missing"))?;
    std::fs::create_dir(&paths[0])?;

    // Act
    let result = Merged::load(&paths);

    // Assert
    assert!(result.is_err());

    Ok(())
}
