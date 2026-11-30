//! Numbers bound to constants: where they are found, their separators and
//! units, and how a changed value is written.

use super::{Binding, bindings, marker_lines};

/// A page with a bound number in each place prose can hold one.
const PAGE: &str = "At most 8<!--=GraphDirective::MAX_NODES--> nodes and \
                    2<!--=Brief::NOTES:KiB-->\nKiB of notes, `4<!--=Code-->` in code, 3<!--=--> \
                    unbound.\n\n| Bound | Limit |\n| --- | --- |\n| bytes | \
                    65,536<!--=Limits::default().bytes--> |\n\n- up to \
                    48<!--=MAX_LABEL_CHARS-->-character labels\n";

#[test]
fn bound_numbers_are_found_in_paragraphs_cells_and_lists_but_not_in_code() {
    // Arrange / Act
    let found = bindings(PAGE).expect("bindings parse");

    // Assert
    let named: Vec<(&str, &str, usize, Option<&str>)> = found
        .iter()
        .map(|binding| {
            (
                binding.name.as_str(),
                &PAGE[binding.number.clone()],
                binding.line,
                binding.unit.map(|(unit, _)| unit),
            )
        })
        .collect();
    assert_eq!(
        named,
        [
            ("GraphDirective::MAX_NODES", "8", 1, None),
            ("Brief::NOTES", "2", 1, Some("KiB")),
            ("Limits::default().bytes", "65,536", 6, None),
            ("MAX_LABEL_CHARS", "48", 8, None),
        ]
    );
}

#[test]
fn markers_without_a_number_a_valid_separator_or_their_unit_are_reported() {
    // Arrange
    let page = "Some<!--=A--> text, 1,00<!--=B--> and 12,345,6<!--=C--> and \
                ,123<!--=D-->.\n\n2<!--=E:MiB--> KiB and 1234,567<!--=F-->.\n\n<!--=G-->\n";

    // Act
    let errors = bindings(page).expect_err("the markers are malformed");

    // Assert
    let number = |line: usize, written: &str, marker: &str| {
        format!(
            "{line}: `{written}<!--={marker}-->` needs a number, with commas only between groups \
             of three digits, right before the marker"
        )
    };
    assert_eq!(
        errors,
        [
            number(1, "", "A"),
            number(1, "1,00", "B"),
            number(1, "12,345,6", "C"),
            number(1, ",123", "D"),
            "3: `2<!--=E:MiB-->` must be followed by its unit, MiB".to_string(),
            number(3, "1234,567", "F"),
            "5: a marker at the start of a line begins an HTML block and is not read; keep it \
             right after its number"
                .to_string(),
        ]
    );
}

#[test]
fn a_changed_value_is_written_with_the_separators_and_unit_of_the_number() {
    // Arrange
    let binding = |unit: Option<(&'static str, u128)>| Binding {
        line: 1,
        name: "X".to_string(),
        number: 0..0,
        unit,
    };
    let kib = Some(("KiB", 1024));

    // Act
    let rewrites = [
        binding(None).rewrite("8", 8),
        binding(None).rewrite("8", 16),
        binding(None).rewrite("65,536", 1_048_576),
        binding(None).rewrite("1,000", 999),
        binding(kib).rewrite("2", 2048),
        binding(kib).rewrite("2", 4096),
        binding(kib).rewrite("2", 3000),
    ];

    // Assert
    assert_eq!(
        rewrites,
        [
            Ok(None),
            Ok(Some("16".to_string())),
            Ok(Some("1,048,576".to_string())),
            Ok(Some("999".to_string())),
            Ok(None),
            Ok(Some("4".to_string())),
            Err(
                "3000, the value of `X`, is not a whole number of KiB; drop `:KiB` from the \
                 marker and write the number in bytes"
                    .to_string()
            ),
        ]
    );
}

#[test]
fn markers_the_page_does_not_read_or_that_bind_part_of_a_number_are_reported() {
    // Arrange
    let page = "<p>At most 9<!--=MAX_NODES--> nodes.</p>\n\nAt most 9\n<!--=MAX_NODES--> \
                nodes.\n\nNear 9<!-- =MAX_NODES--> and 9<!--MAX_NODES--> misses.\n\nParts \
                1.8<!--=A-->, 1/8<!--=B-->, 2^8<!--=C-->, 0x8<!--=D-->.\n\nKept 9<!-- a note --> \
                and <!--x--> and 1<!--note text-->.\n";

    // Act
    let errors = bindings(page).expect_err("the markers are reported");

    // Assert
    let part = |written: &str, marker: &str| {
        format!(
            "8: `{written}<!--={marker}-->` binds only part of a number: the digits right before \
             the marker must be the whole number"
        )
    };
    assert_eq!(
        errors,
        [
            "1: a marker inside raw HTML is not read; write the number and its marker in Markdown"
                .to_string(),
            "4: a marker at the start of a line begins an HTML block and is not read; keep it \
             right after its number"
                .to_string(),
            "6: malformed marker `<!-- =MAX_NODES-->`: write `<!--=Name-->` right after the \
             digits, with no space"
                .to_string(),
            "6: `<!--MAX_NODES-->` after a number is not read: a bound number's marker starts \
             with `<!--=`"
                .to_string(),
            part(".8", "A"),
            part("/8", "B"),
            part("^8", "C"),
            part("x8", "D"),
        ]
    );
    assert_eq!(marker_lines(page), [1, 4, 6, 8, 8, 8, 8]);
}

#[test]
fn a_unit_may_follow_on_the_next_line_of_a_paragraph_list_or_block_quote() {
    // Arrange
    let page = "A note of 2<!--=N:KiB-->\nKiB.\n\n- A note of 2<!--=N:KiB-->\r\n  KiB.\n\n> A \
                note of 2<!--=N:KiB-->\n> KiB.\n\n> > Deeper 2<!--=N:KiB-->\n> > KiB.\n";

    // Act
    let found = bindings(page).map(|found| found.len());

    // Assert
    assert_eq!(found, Ok(4));
}
