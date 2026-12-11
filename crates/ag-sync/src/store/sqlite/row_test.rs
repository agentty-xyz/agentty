//! The cells of a row: what each accessor reads back, and that a cell of
//! another kind, or none, is a malformed row.

use super::{Cell, Row};
use crate::store::sqlite::SqliteError;

/// Returns whether `result` is the malformed-row failure.
fn is_malformed<Value>(result: &Result<Value, SqliteError>) -> bool {
    matches!(result, Err(SqliteError::Malformed))
}

#[test]
fn a_row_reads_back_every_kind_of_cell_it_was_given() -> Result<(), SqliteError> {
    // Arrange
    let row = Row::new()
        .int(u64::MAX)
        .opt_int(None)
        .opt_int(Some(7))
        .flag(true)
        .text("words")
        .opt_text(None)
        .opt_text(Some("more"))
        .blob(&[1, 2])
        .vector(&[0.5, -2.0])
        .json(&vec![1_u8, 2])?
        .opt_json(None::<&Vec<u8>>)?
        .opt_json(Some(&"x"))?;

    // Act
    let mut cells = row.cells();

    // Assert
    assert_eq!(cells.int()?, u64::MAX);
    assert_eq!(cells.opt_int()?, None);
    assert_eq!(cells.opt_int()?, Some(7));
    assert!(cells.flag()?);
    assert_eq!(cells.text()?, "words");
    assert_eq!(cells.opt_text()?, None);
    assert_eq!(cells.opt_text()?.as_deref(), Some("more"));
    assert_eq!(cells.blob()?, [1, 2]);
    assert_eq!(cells.vector()?, [0.5, -2.0]);
    assert_eq!(cells.json::<Vec<u8>>()?, [1, 2]);
    assert_eq!(cells.opt_json::<Vec<u8>>()?, None);
    assert_eq!(cells.opt_json::<String>()?.as_deref(), Some("x"));
    assert!(is_malformed(&cells.int()), "a row has no more cells");

    Ok(())
}

#[test]
fn a_cell_of_another_kind_or_none_is_malformed() {
    // Arrange
    let row = Row::new()
        .text("words")
        .opt_int(None)
        .int(1)
        .blob(&[1, 2, 3])
        .text("not json")
        .opt_text(Some("not json"));

    // Act
    let mut cells = row.cells();

    // Assert
    assert!(is_malformed(&cells.int()), "text is no number");
    assert!(is_malformed(&cells.int()), "no value is no number");
    assert!(is_malformed(&cells.text()), "a number is no text");
    assert!(
        is_malformed(&cells.vector()),
        "three bytes are no f32 values"
    );
    assert!(
        matches!(cells.json::<u8>(), Err(SqliteError::Json(_))),
        "text that is not JSON"
    );
    assert!(
        matches!(cells.opt_json::<u8>(), Err(SqliteError::Json(_))),
        "optional text that is not JSON"
    );
    let row = Row::new().int(1).int(1).text("x");
    let mut cells = row.cells();
    assert!(is_malformed(&cells.blob()), "a number is no bytes");
    assert!(is_malformed(&cells.opt_text()), "a number is no text");
    assert!(is_malformed(&cells.int().and_then(|_| cells.blob())));
}

#[test]
fn a_cell_orders_by_kind_then_value() {
    // Arrange
    let cells = [
        Cell::Blob(vec![1]),
        Cell::Int(1),
        Cell::Null,
        Cell::Text("a".to_owned()),
    ];

    // Act
    let mut sorted = cells.clone();
    sorted.sort();

    // Assert
    assert_eq!(sorted, cells);
}
