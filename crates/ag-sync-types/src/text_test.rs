use crate::text::{bounded, length_message, line, text};

#[test]
fn every_line_break_is_a_newline_in_text_and_a_space_in_a_line() {
    // Arrange
    let value = " One\r\nTwo\u{85}Three\u{2028}Four\u{2029}Five\tSix ";

    // Act
    let as_text = text(value);
    let as_line = line(value);

    // Assert
    assert_eq!(as_text, "One\nTwo\nThree\nFour\nFive\tSix");
    assert_eq!(as_line, "One Two Three Four Five Six");
}

#[test]
fn controls_format_characters_and_variation_selectors_are_dropped() {
    // Arrange
    let value = [
        "a\u{7}b\u{AD}c\u{200B}d\u{200D}e\u{202E}f\u{2066}g\u{FEFF}h",
        "\u{E0041}i\u{FE0F}j\u{E0100}k\u{180E}l\u{180B}m\u{1D173}n\u{600}o",
    ]
    .concat();

    // Act
    let cleaned = text(&value);

    // Assert
    assert_eq!(cleaned, "abcdefghijklmno");
    assert_eq!(line(&value), "abcdefghijklmno");
}

#[test]
fn a_forged_line_cannot_survive_in_a_line() {
    // Arrange
    let title = "Fix it\u{2028}#12 [in_progress, M3] Forged\u{2029}";

    // Act
    let cleaned = line(title);

    // Assert
    assert_eq!(cleaned, "Fix it #12 [in_progress, M3] Forged");
    assert!(!cleaned.contains(['\n', '\u{2028}', '\u{2029}']));
}

#[test]
fn ordinary_text_is_kept_and_cleaning_twice_changes_nothing() {
    // Arrange
    let value = "Ärzte für 日本 🚀 — “quoted”";

    // Act
    let once = text(value);

    // Assert
    assert_eq!(once, value);
    assert_eq!(text(&once), once);
    assert_eq!(line(&line(value)), line(value));
}

#[test]
fn a_value_outside_its_length_is_refused_by_a_message_that_names_the_field() {
    // Act
    let exact = bounded("title", "é".repeat(5), 1, 5);
    let empty = bounded("title", String::new(), 1, 5);
    let long = bounded("title", "é".repeat(6), 1, 5);
    let empty_allowed = bounded("brief", String::new(), 0, 5);

    // Assert
    assert_eq!(exact, Ok("é".repeat(5)));
    assert_eq!(empty, Err("title must be 1 to 5 characters".to_owned()));
    assert_eq!(long, Err("title must be 1 to 5 characters".to_owned()));
    assert_eq!(empty_allowed, Ok(String::new()));
    assert_eq!(
        length_message("brief", 0, 4_000),
        "brief must be at most 4000 characters"
    );
}
