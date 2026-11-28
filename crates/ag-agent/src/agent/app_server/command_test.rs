//! Codex app-server command argument tests.

use super::toml_basic_string;

#[test]
fn tool_values_are_quoted_as_valid_toml_basic_strings() {
    // Arrange
    let cases = [
        ("-j4", r#""-j4""#),
        ("say \"hi\"", r#""say \"hi\"""#),
        ("C:\\path", r#""C:\\path""#),
        ("line\nnext\ttab", r#""line\u000Anext\u0009tab""#),
        ("del\u{7f}", r#""del\u007F""#),
        ("é", "\"é\""),
    ];

    for (value, expected) in cases {
        // Act
        let quoted = toml_basic_string(value);

        // Assert
        assert_eq!(quoted, expected, "{value:?}");
        let parsed: toml::Value = toml::from_str(&format!("value = {quoted}")).expect("valid TOML");
        assert_eq!(parsed["value"].as_str(), Some(value));
    }
}
