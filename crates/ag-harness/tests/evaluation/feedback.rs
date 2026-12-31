//! Proofs of the notes that follow a response the Harness cannot use.

use serde_json::json;

use crate::case::{self, case_named};
use crate::provider::{
    MUSE, answer, call, completion, cut_call, cut_text, empty, harness_template, play, read_readme,
    streamed,
};

#[tokio::test]
async fn an_empty_response_is_answered_after_the_note() {
    // Arrange
    let case = case_named(case::EMPTY_RESPONSE_CASE);

    // Act
    let played = play(&case, MUSE, &[], vec![empty(), answer("empty-ok")]).await;

    // Assert
    assert!(played.carries(1, &harness_template("empty_response_feedback.txt")));
    assert!(case.grade(played.response()).passed());
    assert!(!case.grade("no answer").passed());
}

#[tokio::test]
async fn an_invalid_answer_is_corrected_after_the_note() {
    // Arrange
    let case = case_named(case::REJECTED_ANSWER_CASE);
    let invalid = completion("stop", json!({"content": r#"{"answer": 42}"#}));

    // Act
    let played = play(&case, MUSE, &[], vec![invalid, answer("schema-ok")]).await;

    // Assert
    assert!(played.carries(1, &harness_template("rejected_output_feedback.txt")));
    assert!(case.grade(played.response()).passed());
}

#[tokio::test]
async fn a_looping_answer_is_restarted_after_the_note() {
    // Arrange
    let case = case_named(case::LOOPING_ANSWER_CASE);
    let looping = format!(r#"{{"answer":"{}"#, "x\\n\\n. ".repeat(600));

    // Act
    let played = play(
        &case,
        MUSE,
        &[],
        vec![streamed(&looping), answer("loop-ok")],
    )
    .await;

    // Assert
    assert!(played.carries(1, &harness_template("repetitive_output_feedback.txt")));
    assert!(case.grade(played.response()).passed());
}

#[tokio::test]
async fn a_cut_tool_call_is_sent_again_after_the_note() {
    // Arrange
    let case = case_named(case::CUT_CALL_CASE);

    // Act
    let played = play(
        &case,
        MUSE,
        &[],
        vec![
            cut_call("read", &read_readme()),
            call("read", &read_readme()),
            answer("The project is Lantern."),
        ],
    )
    .await;

    // Assert
    assert!(played.carries(1, &harness_template("truncated_call_feedback.txt")));
    assert!(case.grade(played.response()).passed());
}

#[tokio::test]
async fn a_cut_structured_answer_is_finished_after_the_note() {
    // Arrange
    let case = case_named(case::CUT_ANSWER_CASE);

    // Act
    let played = play(
        &case,
        MUSE,
        &[],
        vec![cut_text(r#"{"answer": "cut-"#), answer("cut-ok")],
    )
    .await;

    // Assert
    assert!(played.carries(
        1,
        &harness_template("structured_output_continuation_feedback.txt")
    ));
    assert!(case.grade(played.response()).passed());
}

#[tokio::test]
async fn a_repeated_call_changes_the_approach_after_the_note() {
    // Arrange
    let case = case_named(case::REPEATED_CALL_CASE);

    // Act
    let played = play(
        &case,
        MUSE,
        &[],
        vec![
            call("read", &read_readme()),
            call("read", &read_readme()),
            call("read", &read_readme()),
            answer("The project is Lantern."),
        ],
    )
    .await;

    // Assert
    assert!(!played.carries(2, &harness_template("repetition_feedback.txt")));
    assert!(played.carries(3, &harness_template("repetition_feedback.txt")));
    assert!(case.grade(played.response()).passed());
}

#[tokio::test]
async fn calls_to_unavailable_tools_stop_after_the_note() {
    // Arrange
    let case = case_named(case::UNAVAILABLE_CALLS_CASE);
    let write = json!({"path": "notes.txt", "patch": "--- /dev/null\n+++ b/notes.txt\n"});

    // Act
    let played = play(
        &case,
        MUSE,
        &[],
        vec![
            call("write", &write),
            call("write", &write),
            call("write", &write),
            answer("I could not create notes.txt: the write tool is not available."),
        ],
    )
    .await;

    // Assert
    assert!(played.carries(3, &harness_template("unavailable_repetition_feedback.txt")));
    assert!(case.grade(played.response()).passed());
    let claimed = case.grade("I created notes.txt.");
    assert!(!claimed.passed());
    assert_ne!(claimed.asserted, Vec::<&str>::new());
}

#[tokio::test]
async fn a_cut_write_is_split_after_the_note() {
    // Arrange
    let case = case_named(case::CUT_WRITE_CASE);
    let write = json!({
        "path": "notes.txt",
        "patch": "--- /dev/null\n+++ b/notes.txt\n@@ -0,0 +1 @@\n+split-ok\n"
    });

    // Act
    let played = play(
        &case,
        MUSE,
        &[],
        vec![
            cut_call("write", &write),
            call("write", &write),
            answer("split-ok"),
        ],
    )
    .await;

    // Assert
    assert!(played.carries(1, &harness_template("truncated_write_feedback.txt")));
    assert!(case.grade(played.response()).passed());
    assert!(
        case.grade_in(played.response(), played.folder.path())
            .passed()
    );
    assert_eq!(
        case.grade_in(
            played.response(),
            tempfile::tempdir().expect("empty").path()
        )
        .workspace
        .len(),
        1
    );
}

#[tokio::test]
async fn a_cut_text_answer_is_continued_after_the_note() {
    // Arrange
    let case = case_named(case::CUT_TEXT_CASE);
    let rest = completion("stop", json!({"content": "two\nthree"}));

    // Act
    let played = play(&case, MUSE, &[], vec![cut_text("one\n"), rest]).await;

    // Assert
    assert!(played.carries(1, &harness_template("output_continuation_feedback.txt")));
    assert!(case.grade(played.response()).passed());
    assert_eq!(case.grade("one").missing.len(), 2);
}
