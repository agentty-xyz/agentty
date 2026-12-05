use serde_json::json;

use crate::{Record, compare};

fn run(case: &str, passes: &[bool], fingerprint: Option<&str>) -> Vec<Record> {
    passes
        .iter()
        .enumerate()
        .map(|(repetition, passed)| {
            let mut record = Record::new(case, repetition);
            record.provider = "harness".to_string();
            record.model = "model-a".to_string();
            record.effort = "High".to_string();
            record.case_fingerprint = fingerprint.map(str::to_string);
            record.grade = Some(json!({"success": passed}));
            record.input_tokens = Some(100);
            record.output_tokens = Some(50);
            record.latency_ms = 1000;

            record
        })
        .collect()
}

#[test]
fn the_table_compares_success_tokens_latency_and_fingerprint_per_case() {
    // Arrange
    let mut baseline = run("alpha", &[true, true, true, true], Some("one"));
    baseline.extend(run("beta", &[true, false], Some("same")));
    let mut candidate = run("alpha", &[true, true, true, false], Some("two"));
    for record in &mut candidate {
        record.output_tokens = Some(80);
        record.latency_ms = 2000;
    }
    candidate.extend(run("beta", &[true, true], Some("same")));

    // Act
    let table = compare(&baseline, &candidate).to_string();

    // Assert
    assert_eq!(
        table,
        "Baseline: harness model-a High. Candidate: harness model-a High.\n\n| Case | Success | \
         Mean tokens | Mean latency (ms) | Fingerprint |\n| --- | --- | --- | --- | --- |\n| \
         alpha | 4/4 (100%) → 3/4 (75%) | 150 → 180 | 1000 → 2000 | changed |\n| beta | 1/2 (50%) \
         → 2/2 (100%) | 150 → 150 | 1000 → 1000 | unchanged |\n"
    );
}

#[test]
fn the_table_follows_the_candidate_and_marks_unknowns() {
    // Arrange
    let mut baseline = run("alpha", &[true], None);
    baseline.extend(run("dropped", &[true], Some("x")));
    let mut candidate = run("alpha", &[false, true, true], Some("two"));
    for record in &mut candidate {
        record.input_tokens = None;
    }
    candidate.extend(run("new-case", &[true], Some("y")));

    // Act
    let table = compare(&baseline, &candidate).to_string();

    // Assert
    assert!(!table.contains("dropped"));
    assert!(
        table
            .contains("| alpha | 1/1 (100%) → 2/3 (67%) | 150 → unknown | 1000 → 1000 | unknown |")
    );
    assert!(table.contains("| new-case | - → 1/1 (100%) | - → 150 | - → 1000 | - |"));
}

#[test]
fn the_header_names_every_setting_and_an_empty_side() {
    // Arrange
    let mut candidate = run("alpha", &[true], Some("x"));
    let mut other = run("alpha", &[true], Some("x"));
    other[0].model = "model-b".to_string();
    candidate.extend(other);

    // Act
    let against_nothing = compare(&[], &candidate).to_string();
    let empty = compare(&[], &[]).to_string();

    // Assert
    assert!(
        against_nothing.starts_with(
            "Baseline: none. Candidate: harness model-a High, harness model-b High.\n"
        )
    );
    assert!(against_nothing.contains("| alpha | - → 2/2 (100%) | - → 150 | - → 1000 | - |"));
    assert_eq!(
        empty,
        "Baseline: none. Candidate: none.\n\n| Case | Success | Mean tokens | Mean latency (ms) | \
         Fingerprint |\n| --- | --- | --- | --- | --- |\n"
    );
}
