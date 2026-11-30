use std::fmt::Write as _;

use super::{MIN_LOOP_BYTES, RepetitionGuard};

/// Returns `count` bytes of text in which no 50-byte chunk repeats.
fn varied_text(count: usize) -> String {
    let mut text = String::new();
    let mut index = 0_u32;
    while text.len() < count {
        let _ = write!(text, "word {index:08x}, ");
        index += 1;
    }
    text.truncate(count);

    text
}

/// Pushes `unit` repeatedly in small fragments, as a stream delivers it,
/// and returns how many bytes the guard read before reporting a loop, or
/// `None` when it read `limit` bytes without one.
fn bytes_until_loop(guard: &mut RepetitionGuard, unit: &str, limit: usize) -> Option<usize> {
    let mut pushed = 0;
    while pushed < limit {
        pushed += unit.len();
        if guard.push(unit) {
            return Some(pushed);
        }
    }

    None
}

#[test]
fn detects_the_filler_loops_of_a_runaway_json_answer() {
    // Arrange: the filler observed inside a JSON string field of runaway
    // native structured output, with its newlines escaped.
    for unit in [r"\n", r"\n.\n", r"---\n\n.\n\n", "(Done.) "] {
        let mut guard = RepetitionGuard::default();
        assert!(!guard.push(r#"{"answer":"I changed the parser and ran its tests.\n\n"#));

        // Act
        let read = bytes_until_loop(&mut guard, unit, 20_000);

        // Assert: the loop is caught soon after it covers the minimum span.
        assert!(read.is_some(), "no loop detected for {unit:?}");
        let read = read.unwrap_or_default();
        assert!(
            read >= MIN_LOOP_BYTES - 60,
            "{unit:?} caught after {read} bytes"
        );
        assert!(
            read <= MIN_LOOP_BYTES + 100,
            "{unit:?} caught after {read} bytes"
        );
    }
}

#[test]
fn detects_a_loop_after_long_varied_text() {
    // Arrange: enough varied text first that older history is trimmed.
    let mut guard = RepetitionGuard::default();
    assert!(!guard.push(&varied_text(30_000)));

    // Act
    let read = bytes_until_loop(&mut guard, r"\n\n.", 20_000);

    // Assert
    assert!(read.is_some());
}

#[test]
fn passes_long_varied_text() {
    // Arrange
    let mut guard = RepetitionGuard::default();
    let text = varied_text(50_000);

    // Act
    let looped = text
        .as_bytes()
        .chunks(37)
        .any(|fragment| guard.push(std::str::from_utf8(fragment).unwrap_or_default()));

    // Assert
    assert!(!looped);
}

#[test]
fn passes_dividers_and_short_repeated_lines() {
    // Arrange: dividers and a ruled table repeat chunks over a short
    // stretch only.
    let mut guard = RepetitionGuard::default();
    let divider = "=".repeat(400);
    let table_rule = r"|---|---|---|---|---|\n".repeat(40);

    // Act
    let looped = [divider.as_str(), table_rule.as_str(), &varied_text(500)]
        .into_iter()
        .cycle()
        .take(9)
        .any(|text| guard.push(text));

    // Assert
    assert!(!looped);
}

#[test]
fn passes_a_long_table_padded_on_every_row() {
    // Arrange: a wide aligned table whose rows differ but each carry a
    // stretch of padding longer than one chunk, close enough together to
    // continue one run of it far past the minimum span.
    let mut guard = RepetitionGuard::default();
    let padding = " ".repeat(70);

    // Act
    let looped = (0..80).any(|index| {
        guard.push(&format!(
            "| row {index:04} |{padding}| value {:08x} |\n",
            index * 7919
        ))
    });

    // Assert
    assert!(!looped);
}

#[test]
fn passes_a_phrase_repeated_with_varied_text_between() {
    // Arrange: a list whose items share a long phrase but differ between
    // its occurrences.
    let mut guard = RepetitionGuard::default();
    let phrase = "returns the same error as before, see the log above ";

    // Act
    let looped = (0..400).any(|index| guard.push(&format!("{phrase}{index}\n")));

    // Assert
    assert!(!looped);
}

#[test]
fn passes_a_unit_repeated_with_gaps_wider_than_a_loop() {
    // Arrange: a repeated block longer than the largest gap, as a document
    // with identical sections far apart would carry.
    let mut guard = RepetitionGuard::default();
    let block = varied_text(300);

    // Act
    let read = bytes_until_loop(&mut guard, &block, 30_000);

    // Assert
    assert_eq!(read, None);
}
