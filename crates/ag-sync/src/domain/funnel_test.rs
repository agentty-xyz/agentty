use ag_sync_types::funnel::MAX_WINDOW_MS;

use crate::domain::funnel::{Window, query};
use crate::domain::refusal::Refusal;

#[test]
fn a_query_names_the_window() {
    // Arrange
    let cases = [
        (
            "from_ms=1&to_ms=5",
            Window {
                from_ms: 1,
                to_ms: 5,
            },
        ),
        (
            "to_ms=5&from_ms=1",
            Window {
                from_ms: 1,
                to_ms: 5,
            },
        ),
        (
            "from_ms=1&to_ms=5&from_ms=2",
            Window {
                from_ms: 2,
                to_ms: 5,
            },
        ),
    ];

    for (text, expected) in cases {
        // Act
        let named = query(Some(text));

        // Assert
        assert_eq!(named, Ok(expected), "{text}");
    }
}

#[test]
fn anything_else_is_invalid() {
    // Arrange
    let too_long = format!("from_ms=0&to_ms={}", MAX_WINDOW_MS + 1);
    let cases = [
        (None, "from_ms is required"),
        (Some(""), "from_ms is required"),
        (Some("from_ms=1"), "to_ms is required"),
        (Some("to_ms=1"), "from_ms is required"),
        (
            Some("from_ms=x&to_ms=5"),
            "from_ms must be a time in milliseconds",
        ),
        (
            Some("from_ms=1&to_ms=-5"),
            "to_ms must be a time in milliseconds",
        ),
        (
            Some("from_ms=1&to_ms=5&since=2"),
            "a funnel takes only the from_ms and to_ms parameters",
        ),
        (Some("from_ms=5&to_ms=5"), "from_ms must be less than to_ms"),
        (
            Some(too_long.as_str()),
            "the window must span at most 3650 days",
        ),
    ];

    for (text, message) in cases {
        // Act
        let refused = query(text);

        // Assert
        assert_eq!(refused, Err(Refusal::invalid(message)), "{text:?}");
    }
}
