//! Tests of collecting what every run used, by task.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use ag_sync_types::usage::{Basis, Figures};
use serde_json::{Value, json};
use tempfile::tempdir;

use crate::attribution::Attribution;
use crate::collection::Collection;
use crate::record::Kind;
use crate::test_support::{START_MS, TestResult, given, noted, response, write};

/// The file of a session.
const SESSION: &str = "project/0a1b2c3d-0000-4000-8000-00000000000f.jsonl";

/// Collects the runs under `folder` for the project `acme`.
fn collect(folder: &Path) -> TestResult<Collection> {
    Ok(Collection::read(folder, "acme", START_MS)?)
}

/// Collects like [`collect`], from `since_ms`, as if the files of the runs
/// `created` had been created in that order.
fn collect_created(folder: &Path, created: &[&str], since_ms: u64) -> TestResult<Collection> {
    let mut collection = Collection::default();
    let mut found = collection.find(folder, since_ms)?;
    for (created_ms, id) in (0..).zip(created) {
        for found in found.iter_mut().filter(|found| found.id == *id) {
            found.created_ms = created_ms;
        }
    }
    collection.count(found, "acme", since_ms);

    Ok(collection)
}

/// Changes what Sync holds, the input of each source of each task, as sending
/// `collection` does.
fn report(collection: &Collection, held: &mut BTreeMap<(u64, String), u64>) {
    for withdrawn in &collection.withdrawn {
        held.remove(withdrawn);
    }
    for (task, reports) in &collection.reports {
        for report in reports {
            let input = report.figures.input_tokens.unwrap_or_default();
            held.insert((*task, report.source.clone()), input);
        }
    }
}

#[test]
fn a_run_is_reported_on_its_task_with_the_cached_part_in_its_input() -> TestResult {
    // Arrange
    let folder = tempdir()?;
    let mut records = noted("r1", &[7]);
    records.push(records[1].clone());
    write(
        folder.path(),
        "project/session/subagents/agent-a1.jsonl",
        &records,
    )?;

    // Act
    let collection = collect(folder.path())?;

    // Assert
    let report = &collection.reports[&7][0];
    assert_eq!(collection.reports[&7].len(), 1);
    assert_eq!(
        report.figures,
        Figures {
            active_seconds: Some(30),
            cached_input_tokens: Some(70),
            cpu_seconds: None,
            input_tokens: Some(100),
            memory_gb_seconds: None,
            output_tokens: Some(5),
        }
    );
    assert_eq!(report.as_of_ms, Some(START_MS + 30_000));
    assert_eq!(report.basis, Some(Basis::Measured));
    assert_eq!(report.label.as_deref(), Some("helper"));
    assert_eq!(report.measured_by.as_deref(), Some("ag-usage"));
    assert_eq!(report.model.as_deref(), Some("model-a"));
    assert_eq!(report.source.len(), 36);
    assert!(collection.left_out.is_empty() && collection.withdrawn.is_empty());

    Ok(())
}

#[test]
fn two_runs_on_one_task_are_two_sources_that_stay_the_same() -> TestResult {
    // Arrange
    let folder = tempdir()?;
    write(
        folder.path(),
        "p/s/subagents/agent-a1.jsonl",
        &noted("r1", &[7]),
    )?;
    write(
        folder.path(),
        "p/s/subagents/x/agent-a2.jsonl",
        &noted("r2", &[7]),
    )?;

    // Act
    let first = collect(folder.path())?;
    let second = collect(folder.path())?;

    // Assert
    let sources: BTreeSet<&str> = first.reports[&7]
        .iter()
        .map(|report| report.source.as_str())
        .collect();
    assert_eq!(sources.len(), 2);
    assert_eq!(first.reports, second.reports);

    Ok(())
}

#[test]
fn a_response_that_copied_runs_repeat_counts_once() -> TestResult {
    // Arrange
    let folder = tempdir()?;
    let mut copy = noted("r1", &[7]);
    copy.push(response("r2", 40, &json!([])));
    write(folder.path(), "p/agent-a1.jsonl", &noted("r1", &[7]))?;
    write(folder.path(), "p/agent-a2.jsonl", &noted("r1", &[7]))?;
    write(folder.path(), "p/agent-a3.jsonl", &copy)?;

    // Act
    let collection = collect(folder.path())?;

    // Assert
    let total: Option<u64> = collection.reports[&7]
        .iter()
        .map(|report| report.figures.input_tokens)
        .sum();
    assert_eq!(total, Some(200));

    Ok(())
}

#[test]
fn a_copy_that_appears_after_the_first_report_takes_nothing_from_its_original() -> TestResult {
    // Arrange
    let folder = tempdir()?;
    let mut held = BTreeMap::new();
    write(folder.path(), "p/agent-f1.jsonl", &noted("r1", &[7]))?;
    report(
        &collect_created(folder.path(), &["f1"], START_MS)?,
        &mut held,
    );
    let first = held.clone();
    let mut copy = noted("r1", &[7]);
    copy.push(response("r2", 40, &json!([])));
    write(folder.path(), "p/agent-01.jsonl", &copy)?;

    // Act
    let second = collect_created(folder.path(), &["f1", "01"], START_MS)?;
    report(&second, &mut held);

    // Assert
    assert_eq!(second.withdrawn.len(), 0);
    assert_eq!(first.values().sum::<u64>(), 100);
    assert_eq!(held.len(), 2);
    assert_eq!(held.values().sum::<u64>(), 200);
    assert!(
        first
            .iter()
            .all(|(source, input)| held.get(source) == Some(input))
    );

    Ok(())
}

#[test]
fn the_report_of_a_run_that_loses_responses_is_replaced_or_withdrawn() -> TestResult {
    // Act and assert
    for (shared, expected) in [(vec!["r1"], vec![100, 200]), (vec!["r1", "r2"], vec![300])] {
        let folder = tempdir()?;
        let mut held = BTreeMap::new();
        let mut original = noted("r1", &[7]);
        original.push(response("r2", 40, &json!([])));
        write(folder.path(), "p/agent-f1.jsonl", &original)?;
        report(
            &collect_created(folder.path(), &["f1"], START_MS)?,
            &mut held,
        );
        assert_eq!(held.values().copied().collect::<Vec<u64>>(), [200]);

        // The original is older than the reported days by the second time, and
        // the creation times put its copy first, as a restored folder may.
        let mut copy = noted("r1", &[7]);
        copy.extend(shared[1..].iter().map(|id| response(id, 40, &json!([]))));
        copy.push(response("r3", 90, &json!([])));
        write(folder.path(), "p/agent-01.jsonl", &copy)?;
        let since_ms = START_MS + 60_000;
        let second = collect_created(folder.path(), &["01", "f1"], since_ms)?;
        report(&second, &mut held);

        let mut inputs: Vec<u64> = held.into_values().collect();
        inputs.sort_unstable();
        assert_eq!(inputs, expected, "{shared:?}");
        assert!(second.left_out.is_empty());
    }

    Ok(())
}

#[test]
fn a_run_of_no_single_task_that_only_repeats_another_is_not_left_out_twice() -> TestResult {
    // Arrange
    let folder = tempdir()?;
    write(folder.path(), "agent-a1.jsonl", &noted("r1", &[7, 8]))?;
    write(folder.path(), "agent-a2.jsonl", &noted("r1", &[7, 8]))?;

    // Act
    let collection = collect(folder.path())?;

    // Assert
    let tasks: Vec<u64> = collection.withdrawn.iter().map(|(task, _)| *task).collect();
    assert_eq!(collection.left_out.len(), 1);
    assert_eq!(tasks, [7, 7]);

    Ok(())
}

#[test]
fn a_run_that_used_two_models_is_two_sources() -> TestResult {
    // Arrange
    let folder = tempdir()?;
    let mut records = noted("r1", &[7]);
    let mut other = response("r2", 40, &json!([]));
    other["message"]["model"] = json!("model-b");
    records.push(other);
    write(folder.path(), SESSION, &records)?;

    // Act
    let collection = collect(folder.path())?;

    // Assert
    let models: Vec<Option<&str>> = collection.reports[&7]
        .iter()
        .map(|report| report.model.as_deref())
        .collect();
    assert_eq!(models, [Some("model-a"), Some("model-b")]);
    assert_ne!(
        collection.reports[&7][0].source,
        collection.reports[&7][1].source
    );

    Ok(())
}

#[test]
fn a_run_that_names_two_tasks_is_left_out_and_its_first_report_withdrawn() -> TestResult {
    // Arrange
    let folder = tempdir()?;
    write(folder.path(), SESSION, &noted("r1", &[7, 8]))?;

    // Act
    let collection = collect(folder.path())?;

    // Assert
    assert!(collection.reports.is_empty());
    assert_eq!(collection.left_out.len(), 1);
    let left_out = &collection.left_out[0];
    assert_eq!(
        left_out.attribution,
        Attribution::Several(BTreeSet::from([7, 8]))
    );
    assert_eq!(left_out.kind, Kind::Session);
    assert_eq!(left_out.figures.input_tokens, Some(100));
    assert_eq!(collection.withdrawn.len(), 1);
    assert_eq!(collection.withdrawn[0].0, 7);

    Ok(())
}

#[test]
fn the_time_of_a_run_without_any_request_is_unknown() -> TestResult {
    // Arrange
    let folder = tempdir()?;
    write(folder.path(), SESSION, &[response("r1", 1, &json!([]))])?;

    // Act
    let collection = collect(folder.path())?;

    // Assert
    assert_eq!(collection.left_out[0].attribution, Attribution::Unnamed);
    assert_eq!(collection.left_out[0].figures.active_seconds, None);

    Ok(())
}

#[test]
fn runs_that_ended_earlier_and_other_files_are_passed_over() -> TestResult {
    // Arrange
    let folder = tempdir()?;
    write(folder.path(), SESSION, &noted("r1", &[7]))?;
    write(folder.path(), "p/s/journal.jsonl", &noted("r2", &[7]))?;
    write(folder.path(), "p/s/agent-a1.json", &noted("r3", &[7]))?;
    write(folder.path(), "p/agent-a2.jsonl", &[given(100, "Wait")])?;

    // Act
    let collection = Collection::read(folder.path(), "acme", START_MS + 31_000)?;

    // Assert
    assert!(collection.reports.is_empty() && collection.left_out.is_empty());

    Ok(())
}

#[test]
fn a_run_that_cannot_be_counted_is_listed_while_it_is_recent() -> TestResult {
    // Arrange
    let folder = tempdir()?;
    let mut nameless = noted("r1", &[7]);
    nameless[1]["message"]["model"] = json!("a secret model");
    write(folder.path(), SESSION, &nameless)?;
    write(folder.path(), "agent-new.jsonl", &[Value::Null])?;
    write(folder.path(), "agent-old.jsonl", &[Value::Null])?;
    let old = File::options()
        .write(true)
        .open(folder.path().join("agent-old.jsonl"))?;
    old.set_modified(UNIX_EPOCH + Duration::from_secs(1))?;

    // Act
    let collection = collect(folder.path())?;

    // Assert
    assert!(collection.reports.is_empty() && collection.left_out.is_empty());
    let files: Vec<&Path> = collection
        .unreadable
        .iter()
        .map(|(file, _)| file.as_path())
        .collect();
    assert_eq!(files, [Path::new("agent-new.jsonl"), Path::new(SESSION)]);
    let reasons: Vec<&str> = collection
        .unreadable
        .iter()
        .map(|(_, reason)| reason.as_str())
        .collect();
    assert_eq!(reasons[0], "line 1: not a JSON record with a type");
    assert!(reasons[1].starts_with("model must be"), "{}", reasons[1]);
    assert!(!reasons[1].contains("secret"));

    Ok(())
}

#[test]
fn a_folder_that_is_missing_is_an_error() -> TestResult {
    // Arrange
    let folder = tempdir()?;
    let missing = folder.path().join("missing");
    fs::create_dir_all(folder.path().join("empty"))?;

    // Act
    let read = Collection::read(&missing, "acme", 0);

    // Assert
    assert!(read.is_err());
    assert!(collect(folder.path())?.reports.is_empty());

    Ok(())
}
