//! Markdown code-fence delimiter sizing unit tests.

use crate::fence::{diff_fence, fenced_file};

#[test]
/// Ensures the fence is at least three backticks and outgrows the longest
/// backtick run in the payload.
fn test_diff_fence_outgrows_longest_backtick_run() {
    // Arrange
    let cases = [
        ("", "```"),
        ("plain `code` text", "```"),
        ("before ```` after `` end", "`````"),
    ];

    for (content, expected_fence) in cases {
        // Act
        let fence = diff_fence(content);

        // Assert
        assert_eq!(fence, expected_fence, "{content:?}");
    }
}

#[test]
/// Ensures a fenced file names its JSON-encoded path and outgrows the
/// backtick runs in its text, which loses only its trailing newlines.
fn fenced_file_labels_the_path_and_fences_the_text() {
    // Arrange
    let text = "Use ```rust``` fences.\n\n";

    // Act
    let fenced = fenced_file("docs/\"a\".md", text);

    // Assert
    assert_eq!(
        fenced,
        "File \"docs/\\\"a\\\".md\":\n\n````text\nUse ```rust``` fences.\n````"
    );
}
