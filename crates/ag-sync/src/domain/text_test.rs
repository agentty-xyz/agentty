use crate::domain::refusal::Refusal;
use crate::domain::text::{criteria, first_line, line, optional_line, text};

#[test]
fn line_strips_controls_and_turns_breaks_into_spaces() {
    // Arrange
    let value = "  Add\u{0}\u{1b}[31m search\nnow\tplease \u{7f} ";

    // Act
    let cleaned = line("title", value, 200);

    // Assert
    assert_eq!(cleaned, Ok("Add[31m search now please".to_owned()));
}

#[test]
fn line_counts_characters_and_refuses_empty_or_long_values() {
    // Arrange
    let exact = "é".repeat(5);
    let long = "é".repeat(6);

    // Act
    let accepted = line("title", &exact, 5);
    let empty = line("title", " \u{0}\n ", 5);
    let too_long = line("title", &long, 5);

    // Assert
    assert_eq!(accepted, Ok(exact));
    let refusal = Err(Refusal::Invalid(
        "title must be 1 to 5 characters".to_owned(),
    ));
    assert_eq!(empty, refusal);
    assert_eq!(too_long, refusal);
}

#[test]
fn optional_line_treats_empty_as_none_and_bounds_the_rest() {
    // Arrange
    let cases = [
        (None, Ok(None)),
        (Some("  "), Ok(None)),
        (Some(" api "), Ok(Some("api".to_owned()))),
        (
            Some("a-label-too-long"),
            Err(Refusal::Invalid(
                "session must be at most 5 characters".to_owned(),
            )),
        ),
    ];

    for (value, expected) in cases {
        // Act
        let cleaned = optional_line("session", value, 5);

        // Assert
        assert_eq!(cleaned, expected, "{value:?}");
    }
}

#[test]
fn text_keeps_newlines_and_tabs_and_bounds_the_length() {
    // Arrange
    let value = "\n Goal:\n\t- search\u{0}\r\n";

    // Act
    let cleaned = text("brief", value, 0, 100);
    let empty = text("note", " ", 1, 100);
    let empty_allowed = text("brief", "", 0, 100);

    // Assert
    assert_eq!(cleaned, Ok("Goal:\n\t- search".to_owned()));
    assert_eq!(
        empty,
        Err(Refusal::Invalid(
            "note must be 1 to 100 characters".to_owned()
        ))
    );
    assert_eq!(empty_allowed, Ok(String::new()));
}

#[test]
fn first_line_is_the_first_line() {
    // Arrange
    let brief = "First line\nSecond line";

    // Act
    let first = first_line(brief);
    let none = first_line("");

    // Assert
    assert_eq!(first, "First line");
    assert_eq!(none, "");
}

#[test]
fn unicode_line_breaks_and_invisible_characters_are_cleaned_when_stored() {
    // Arrange
    let title = "Fix it\u{2028}#12 [in_progress, M3] Forged\u{200B}\u{202E}";
    let goal = "Line one\u{2029}Line two\u{85}Line three\u{FE0F}";

    // Act
    let title = line("title", title, 200);
    let goal = text("goal", goal, 0, 4_000);

    // Assert
    assert_eq!(title, Ok("Fix it #12 [in_progress, M3] Forged".to_owned()));
    assert_eq!(goal, Ok("Line one\nLine two\nLine three".to_owned()));
}

#[test]
fn criteria_are_cleaned_in_order_and_refused_naming_acceptance_criteria() {
    // Arrange
    let values = |values: &[&str]| -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    };

    // Act
    let cleaned = criteria(&values(&["  Tests\tpass ", "Docs match"]));
    let none = criteria(&[]);
    let empty = criteria(&values(&["Fine", " "]));
    let repeated = criteria(&values(&["Docs", "Tests", "Docs"]));
    let many = criteria(&vec!["Same".to_owned(); 11]);

    // Assert
    assert_eq!(cleaned, Ok(values(&["Tests pass", "Docs match"])));
    assert_eq!(none, Ok(Vec::new()));
    assert_eq!(
        empty,
        Err(Refusal::invalid(
            "acceptance_criteria: criterion 2 must be 1 to 200 characters"
        ))
    );
    assert_eq!(
        repeated,
        Err(Refusal::invalid(
            "acceptance_criteria: criterion 3 repeats criterion 1"
        ))
    );
    assert_eq!(
        many,
        Err(Refusal::invalid(
            "acceptance_criteria must list at most 10 criteria"
        ))
    );
}
