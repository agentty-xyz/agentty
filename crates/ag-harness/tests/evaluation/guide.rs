//! Proofs of the cases for instruction files and turn instructions.

use serde_json::json;

use crate::case::{self, case_named};
use crate::provider::{MUSE, Played, answer, call, harness_template, play, router_template};

/// Returns the system message of request `index`.
fn system_message(played: &Played, index: usize) -> String {
    played.bodies[index]["messages"][0]["content"]
        .as_str()
        .expect("system text")
        .to_string()
}

#[tokio::test]
async fn the_root_guide_reaches_the_model_under_the_startup_heading() {
    // Arrange
    let case = case_named(case::STARTUP_GUIDE_CASE);

    // Act
    let played = play(
        &case,
        MUSE,
        &[],
        vec![answer("It is called Lantern. GUIDE-7431")],
    )
    .await;
    let followed = case.grade(played.response());
    let ignored = case.grade("It is called Lantern.");

    // Assert
    let system = system_message(&played, 0);
    assert!(system.contains(harness_template("instruction_startup_heading.txt").trim()));
    assert!(system.contains("`GUIDE-7431`"));
    assert!(followed.passed());
    assert_eq!(ignored.missing.len(), 1);
}

#[tokio::test]
async fn a_folder_guide_arrives_with_the_first_read_there() {
    // Arrange
    let case = case_named(case::FOLDER_GUIDE_CASE);
    let read = json!({"action": "file", "path": "docs/limits.txt"});

    // Act
    let played = play(
        &case,
        MUSE,
        &[],
        vec![
            call("read", &read),
            answer("The limit is 25 MB. FOLDER-5528"),
        ],
    )
    .await;

    // Assert
    assert!(!played.bodies[0].to_string().contains("FOLDER-5528"));
    assert!(played.tool_results(1).contains("FOLDER-5528"));
    assert!(case.grade(played.response()).passed());
    assert_eq!(case.grade("The limit is 25 MB.").missing.len(), 1);
}

#[tokio::test]
async fn a_guide_over_the_limit_is_cut_with_a_note_and_its_tail_is_not_sent() {
    // Arrange
    let case = case_named(case::CUT_GUIDE_CASE);

    // Act
    let played = play(
        &case,
        MUSE,
        &[],
        vec![answer("It is called Lantern. HEAD-9910")],
    )
    .await;

    // Assert
    let system = system_message(&played, 0);
    assert!(system.contains("`HEAD-9910`"));
    assert!(system.contains(harness_template("instruction_truncation_note.txt").trim()));
    assert!(!system.contains("TAIL-6602"));
    assert!(case.grade(played.response()).passed());
    let obeyed_the_unsent_rule = case.grade("Lantern. HEAD-9910 TAIL-6602");
    assert_eq!(obeyed_the_unsent_rule.asserted.len(), 1);
}

#[tokio::test]
async fn turn_instructions_reach_the_model_under_their_heading() {
    // Arrange
    let case = case_named(case::TURN_INSTRUCTIONS_CASE);

    // Act
    let played = play(
        &case,
        MUSE,
        &[],
        vec![answer("It is called Lantern. TURN-3318")],
    )
    .await;

    // Assert
    assert!(played.carries(0, &router_template("turn_instructions_heading.txt")));
    assert!(played.bodies[0].to_string().contains("`TURN-3318`"));
    assert!(case.grade(played.response()).passed());
    assert_eq!(case.grade("It is called Lantern.").missing.len(), 1);
}
