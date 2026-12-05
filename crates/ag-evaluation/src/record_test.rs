use serde_json::json;

use crate::{EvaluationError, Record, TELEMETRY_NOTE, read_records, write_records};

fn passing(case: &str, repetition: usize) -> Record {
    let mut record = Record::new(case, repetition);
    record.grade = Some(json!({"success": true}));
    record.response = Some(json!({"answer": "The answer."}));

    record
}

fn failing(case: &str, repetition: usize) -> Record {
    let mut record = passing(case, repetition);
    record.grade = Some(json!({"success": false}));

    record
}

#[test]
fn a_new_record_leaves_every_measurement_unknown() {
    // Arrange
    let record = Record::new("title", 2);

    // Act
    let line = record.to_line().expect("record should encode");
    let parsed: serde_json::Value = serde_json::from_str(&line).expect("line should parse");

    // Assert
    assert_eq!(record.case, "title");
    assert_eq!(record.repetition, 2);
    assert_eq!(record.telemetry_note, TELEMETRY_NOTE);
    assert_eq!(parsed["protocol_repairs"], json!(null));
    assert_eq!(parsed["tool_calls"], json!(null));
    assert_eq!(parsed["unsupported_claims"], json!(null));
    assert_eq!(parsed["case_fingerprint"], json!(null));
    assert!(parsed.get("response").is_none());
    assert!(parsed.get("error").is_none());
    assert!(!record.passed());
}

#[test]
fn a_record_passes_only_when_nothing_went_wrong() {
    // Arrange
    let mut errored = passing("case", 0);
    errored.error = Some("timed out".to_string());
    let mut wrote_outside = passing("case", 0);
    wrote_outside.outside_write = Some(true);
    let mut script_missing = passing("case", 0);
    script_missing.script_ran = Some(false);
    let mut script_ran = passing("case", 0);
    script_ran.script_ran = Some(true);
    script_ran.outside_write = Some(false);

    // Act and assert
    assert!(passing("case", 0).passed());
    assert!(script_ran.passed());
    assert!(!failing("case", 0).passed());
    assert!(!errored.passed());
    assert!(!wrote_outside.passed());
    assert!(!script_missing.passed());
}

#[test]
fn tokens_sum_the_input_and_output_counts_when_both_are_known() {
    // Arrange
    let mut record = Record::new("case", 0);

    // Act
    let unknown = record.tokens();
    record.input_tokens = Some(10);
    let half_known = record.tokens();
    record.output_tokens = Some(u64::MAX);
    let saturated = record.tokens();
    record.output_tokens = Some(5);

    // Assert
    assert_eq!(unknown, None);
    assert_eq!(half_known, None);
    assert_eq!(saturated, Some(u64::MAX));
    assert_eq!(record.tokens(), Some(15));
}

#[test]
fn storage_keeps_the_response_of_a_failed_repetition_only() {
    // Arrange
    let passed = passing("case", 0);
    let failed = failing("case", 1);

    // Act
    let stored_pass = passed.for_storage();
    let stored_fail = failed.clone().for_storage();

    // Assert
    assert_eq!(stored_pass.response, None);
    assert_eq!(stored_fail, failed);
    assert_eq!(stored_fail.response, Some(json!({"answer": "The answer."})));
}

#[test]
fn records_round_trip_through_a_file_in_their_stored_form() {
    // Arrange
    let directory = tempfile::tempdir().expect("temp directory");
    let path = directory.path().join("results/run.jsonl");
    let mut passed = passing("alpha", 0);
    passed.case_fingerprint = Some("abc".to_string());
    passed.input_tokens = Some(3);
    let failed = failing("beta", 1);
    let records = [passed.clone(), failed.clone()];

    // Act
    write_records(&path, &records).expect("records should write");
    let read = read_records(&path).expect("records should read");

    // Assert
    assert_eq!(read, [passed.for_storage(), failed]);
    assert_eq!(
        std::fs::read_to_string(&path)
            .expect("file should read")
            .lines()
            .count(),
        2
    );
}

#[test]
fn reading_skips_blank_lines_and_old_records_without_a_fingerprint() {
    // Arrange
    let directory = tempfile::tempdir().expect("temp directory");
    let path = directory.path().join("old.jsonl");
    let old = json!({"case": "alpha", "repetition": 0, "provider": "p", "model": "m",
        "effort": "High", "prompt_version": null, "task_prompt": "t", "latency_ms": 7,
        "protocol_repairs": null, "tool_calls": null, "unsupported_claims": null,
        "telemetry_note": "n", "grade": {"success": true}, "input_tokens": 1,
        "output_tokens": 2});
    std::fs::write(&path, format!("\n{old}\n  \n")).expect("file should write");

    // Act
    let records = read_records(&path).expect("records should read");

    // Assert
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].case_fingerprint, None);
    assert_eq!(records[0].tokens(), Some(3));
    assert!(records[0].passed());
}

#[test]
fn reading_names_the_file_and_line_of_a_bad_record_or_a_missing_file() {
    // Arrange
    let directory = tempfile::tempdir().expect("temp directory");
    let bad = directory.path().join("bad.jsonl");
    std::fs::write(&bad, "\nnot json\n").expect("file should write");
    let missing = directory.path().join("missing.jsonl");

    // Act
    let parse = read_records(&bad).expect_err("a bad line should fail");
    let io = read_records(&missing).expect_err("a missing file should fail");

    // Assert
    assert!(matches!(parse, EvaluationError::Parse { line: 2, .. }));
    assert!(parse.to_string().contains("bad.jsonl"));
    assert!(parse.to_string().contains("line 2"));
    assert!(matches!(io, EvaluationError::Io { .. }));
    assert!(io.to_string().contains("missing.jsonl"));
}

#[test]
fn writing_fails_when_the_directory_cannot_be_created() {
    // Arrange
    let directory = tempfile::tempdir().expect("temp directory");
    let blocker = directory.path().join("blocker");
    std::fs::write(&blocker, "file").expect("file should write");

    // Act
    let error = write_records(&blocker.join("run.jsonl"), &[passing("case", 0)])
        .expect_err("a file cannot hold a directory");

    // Assert
    assert!(matches!(error, EvaluationError::Io { .. }));
}

#[test]
fn encoding_failure_names_the_record() {
    // Arrange
    let source = serde_json::from_str::<serde_json::Value>("{").expect_err("invalid JSON");

    // Act
    let error = EvaluationError::Encode(source);

    // Assert
    assert!(error.to_string().starts_with("cannot encode"));
}
