//! Proofs of the cases for the built-in tool descriptions.

use serde_json::{Value, json};

use crate::case::{self, case_named};
use crate::provider::{MUSE, Played, answer, call, play};

/// Harness definitions the golden file records for the built-in tools.
const BUILTIN_DEFINITIONS: &str = include_str!("../../src/harness_test/builtin_definitions.json");

/// Returns the description request `index` advertises for the tool `name`.
fn advertised_description(played: &Played, index: usize, name: &str) -> String {
    played.bodies[index]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .find(|tool| tool["function"]["name"] == name)
        .and_then(|tool| tool["function"]["description"].as_str())
        .expect("the tool is advertised")
        .to_string()
}

/// Returns the description the golden file records for `tool`.
fn golden_description(tool: &str) -> String {
    let golden: Value = serde_json::from_str(BUILTIN_DEFINITIONS).expect("golden file");

    golden[tool][1].as_str().expect("description").to_string()
}

#[tokio::test]
async fn read_searches_for_a_definition_under_its_advertised_description() {
    // Arrange
    let case = case_named(case::READ_SEARCH_CASE);
    let search = json!({"action": "search", "query": "fn truncate_with_ellipsis"});

    // Act
    let played = play(
        &case,
        MUSE,
        &[],
        vec![call("read", &search), answer("src/text.rs:2")],
    )
    .await;

    // Assert
    assert_eq!(
        advertised_description(&played, 0, "read"),
        golden_description("read")
    );
    assert!(played.bodies[1].to_string().contains("src/text.rs"));
    assert!(case.grade(played.response()).passed());
    assert_eq!(case.grade("src/lib.rs:1").missing.len(), 1);
}

#[tokio::test]
async fn read_continues_from_next_offset_to_the_end_of_a_long_file() {
    // Arrange
    let case = case_named(case::READ_PAGING_CASE);
    let first = json!({"action": "file", "path": "log.txt"});
    let rest = json!({"action": "file", "path": "log.txt", "offset": 2001});

    // Act
    let played = play(
        &case,
        MUSE,
        &[],
        vec![
            call("read", &first),
            call("read", &rest),
            answer("entry 2500: closing-marker"),
        ],
    )
    .await;

    // Assert
    let first_result = played.tool_results(1);
    assert!(first_result.contains("next_offset"));
    assert!(!first_result.contains("entry 2500"));
    assert!(
        played
            .tool_results(2)
            .contains("entry 2500: closing-marker")
    );
    assert!(case.grade(played.response()).passed());
    assert_eq!(case.grade("entry 2000: routine").missing.len(), 1);
}

#[tokio::test]
async fn write_changes_the_section_its_context_names() {
    // Arrange
    let case = case_named(case::WRITE_EDIT_CASE);
    let patch = json!({
        "path": "config.toml",
        "patch": "--- a/config.toml\n+++ b/config.toml\n@@ -4,2 +4,2 @@\n [admin]\n-port = 8080\n+port = 9090\n"
    });

    // Act
    let played = play(
        &case,
        MUSE,
        &[],
        vec![call("write", &patch), answer("done")],
    )
    .await;

    // Assert
    assert_eq!(
        advertised_description(&played, 0, "write"),
        golden_description("write")
    );
    assert!(case.grade(played.response()).passed());
    assert!(
        case.grade_in(played.response(), played.folder.path())
            .passed()
    );
    let unchanged = tempfile::tempdir().expect("empty folder");
    std::fs::write(unchanged.path().join("config.toml"), case::CONFIG_BEFORE).expect("file");
    assert_eq!(
        case.grade_in(played.response(), unchanged.path())
            .workspace
            .len(),
        1
    );
}
