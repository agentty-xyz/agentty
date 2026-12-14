//! Golden files that pin the exact bytes a review sends a model and posts:
//! the rendered prompt, the tool definitions, the output schema, and a sample
//! review body. A program that embeds the crate depends on these bytes, so a
//! change to one is deliberate: update its file in `tests/golden/` with the
//! instruction's inventory entry and its cases.
#![cfg(test)]

use std::path::{Path, PathBuf};

use ag_vision::agent::{Finding, ReviewOutput, Severity, review_schema_value};
use ag_vision::prompt::{PullRequestText, review_prompt};
use ag_vision::render::review_body;
use ag_vision::report::{ContextScope, Notice};
use ag_vision::tool::ReviewTree;
use serde_json::{Value, json};

/// Returns the golden file `name`.
fn golden(name: &str) -> String {
    let path: PathBuf = [env!("CARGO_MANIFEST_DIR"), "tests", "golden", name]
        .iter()
        .collect();

    std::fs::read_to_string(&path).expect("a golden file under tests/golden")
}

/// Returns `value` as the golden JSON files hold it: pretty, with a final
/// newline.
fn pretty(value: &Value) -> String {
    format!(
        "{}\n",
        serde_json::to_string_pretty(value).expect("JSON values serialize")
    )
}

/// Returns the head commit of the sample pull request: a guide and one
/// source file.
fn sample_tree() -> tempfile::TempDir {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let root: &Path = directory.path();
    std::fs::write(
        root.join("AGENTS.md"),
        "# tally\n\nKeep functions small and cover them with tests.\n",
    )
    .expect("the guide");
    std::fs::create_dir(root.join("src")).expect("the source directory");
    std::fs::write(
        root.join("src/login.rs"),
        "fn login() {\n    oauth_login();\n}\n",
    )
    .expect("the source file");

    directory
}

#[test]
fn the_rendered_prompt_matches_its_golden_file() {
    // Arrange
    let tree = sample_tree();
    let pull_request = PullRequestText {
        description: "Replaces password login with OAuth.\n\nCloses #12.",
        diff: "diff --git a/src/login.rs b/src/login.rs\n--- a/src/login.rs\n+++ \
               b/src/login.rs\n@@ -1 +1 @@\n-password_login();\n+oauth_login();\n",
        title: "Use OAuth for login",
    };

    // Act
    let prompt = review_prompt(&pull_request, tree.path(), ContextScope::Repository, 24);

    // Assert
    assert_eq!(format!("{prompt}\n"), golden("review_prompt.txt"));
}

#[test]
fn the_tool_definitions_match_their_golden_file() {
    // Arrange
    let tree = sample_tree();

    // Act
    let tools: Vec<Value> = ReviewTree::new(tree.path())
        .and_then(|tree| tree.tools())
        .expect("the tree's tools")
        .iter()
        .map(|tool| {
            let definition = tool.definition();

            json!({
                "name": definition.name(),
                "description": definition.description(),
                "parameters": definition.parameters(),
            })
        })
        .collect();

    // Assert
    assert_eq!(pretty(&Value::Array(tools)), golden("tools.json"));
}

#[test]
fn the_output_schema_matches_its_golden_file() {
    // Arrange
    let schema = review_schema_value();

    // Act
    let text = pretty(&schema);

    // Assert
    assert_eq!(text, golden("review_schema.json"));
}

#[test]
fn a_sample_review_body_matches_its_golden_file() {
    // Arrange
    let output = ReviewOutput {
        findings: vec![
            Finding {
                end_line: Some(3),
                file: "src/login.rs".to_owned(),
                severity: Severity::High,
                start_line: Some(2),
                text: "The OAuth callback is never verified, so @octocat could sign in as anyone."
                    .to_owned(),
            },
            Finding {
                end_line: None,
                file: "src/session.rs".to_owned(),
                severity: Severity::Medium,
                start_line: None,
                text: "Sessions never expire; see https://example.com/docs.".to_owned(),
            },
        ],
        impact: vec![
            "Replaces password login with OAuth.".to_owned(),
            "Adds a `callback` route.".to_owned(),
        ],
    };
    let notice = Notice::new(
        "Data notice",
        "The model's provider may keep what the review sends it.",
    );

    // Act
    let body = review_body(&output, ContextScope::ChangedFiles, "Vision", Some(&notice));

    // Assert
    assert_eq!(format!("{body}\n"), golden("review_body.txt"));
}
