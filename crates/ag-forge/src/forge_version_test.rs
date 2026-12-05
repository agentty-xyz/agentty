//! Unit tests for forge version parsing.

use super::ToolVersion;

#[test]
fn parse_keeps_major_minor_patch_of_release_and_suffixed_versions() {
    // Arrange
    let cases = [
        ("18.1.1-ee", ToolVersion::new(18, 1, 1)),
        ("17.0.0-pre", ToolVersion::new(17, 0, 0)),
        ("15.6.0", ToolVersion::new(15, 6, 0)),
        ("v1.133.0", ToolVersion::new(1, 133, 0)),
        ("19.7.0+build.5", ToolVersion::new(19, 7, 0)),
    ];

    for (token, expected) in cases {
        // Act
        let version = ToolVersion::parse(token);

        // Assert
        assert_eq!(version, Some(expected), "{token}");
    }
}

#[test]
fn parse_refuses_tokens_that_are_not_three_plain_numbers() {
    // Arrange
    let cases = [
        "",
        "glab",
        "1.2",
        "1.2.3.4",
        "1..3",
        "1.2.x",
        "+1.2.3",
        "-1.2.3",
        "1.2.3x",
        "99999999999999999999.0.0",
        "(093bdd1b8)",
    ];

    for token in cases {
        // Act
        let version = ToolVersion::parse(token);

        // Assert
        assert_eq!(version, None, "{token:?}");
    }
}

#[test]
fn find_in_reads_the_first_version_token_of_a_line() {
    // Arrange
    let text = "glab 1.133.0 (093bdd1b8)\nhttps://example.com/releases/v2.0.0\n";

    // Act
    let version = ToolVersion::find_in(text);

    // Assert
    assert_eq!(version, Some(ToolVersion::new(1, 133, 0)));
}

#[test]
fn find_in_refuses_text_without_a_version() {
    // Arrange
    let text = "glab (dev)\n";

    // Act
    let version = ToolVersion::find_in(text);

    // Assert
    assert_eq!(version, None);
}

#[test]
fn versions_compare_by_their_numbers_not_their_text() {
    // Arrange
    let older = ToolVersion::new(15, 5, 9);
    let newer = ToolVersion::new(15, 10, 0);

    // Act
    let ordered = older < newer;

    // Assert
    assert!(ordered);
    assert_eq!(newer.to_string(), "15.10.0");
}
