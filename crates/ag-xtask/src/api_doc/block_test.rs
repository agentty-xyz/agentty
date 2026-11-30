//! Marker parsing of generated blocks: where a block's text lies, what its
//! begin marker names, and every way a marker can be misplaced.

use super::{Block, NOTE, TOUCHING, blocks, marker_lines};

/// Returns a begin marker with `words` and the required note.
fn begin(words: &str) -> String {
    format!("<!-- api-docs:begin {words} {NOTE} -->")
}

#[test]
fn blocks_name_their_renderer_source_target_omissions_and_text() {
    // Arrange
    let page = format!(
        "# Page\n\n{}\n\n| a |\n\n<!-- api-docs:end -->\n\n{}\n<!-- api-docs:end \
         -->\n\n```\n{}\n```\n<!-- other comment -->\n",
        begin("fields crates/a.json#Item omit=x,y hidden=include"),
        begin("variants crates/b.json"),
        begin("fields ignored.json"),
    );

    // Act
    let blocks = blocks(&page).expect("markers parse");

    // Assert
    let first_body = page
        .find(" -->\n")
        .map(|end| end + 4)
        .expect("first marker");
    assert_eq!(
        blocks[0],
        Block {
            body: first_body..first_body + "\n\n| a |\n\n".len(),
            hidden: true,
            line: 3,
            omit: vec!["x".to_string(), "y".to_string()],
            renderer: "fields".to_string(),
            source: "crates/a.json".to_string(),
            target: Some("Item".to_string()),
        }
    );
    assert_eq!(&page[blocks[0].body.clone()], "\n\n| a |\n\n");
    assert_eq!(blocks[1].line, 9);
    assert_eq!(blocks[1].target, None);
    assert_eq!(&page[blocks[1].body.clone()], "\n");
    assert_eq!(blocks.len(), 2);
}

#[test]
fn misplaced_and_unpaired_markers_are_reported_by_line() {
    // Arrange
    let page = format!(
        "<!-- api-docs:end -->\n\n- {}\n\nText <!-- api-docs:end --> inline.\n\n{}\n\n{}\n",
        begin("fields a.json"),
        begin("fields b.json"),
        begin("fields c.json"),
    );

    // Act
    let errors = blocks(&page).expect_err("markers are misplaced");

    // Assert
    assert_eq!(
        errors,
        [
            "1: end marker without a begin marker",
            "3: markers must stand alone at the top level, not in a list, quote, or paragraph",
            "5: markers must stand alone at the top level, not in a list, quote, or paragraph",
            "9: marker inside the block that begins on line 7",
            "7: begin marker without an end marker",
        ]
    );
}

#[test]
fn malformed_begin_markers_are_reported() {
    // Arrange
    let markers = [
        "<!-- api-docs:table fields a.json -->".to_string(),
        "<!-- api-docs:begin fields a.json -->".to_string(),
        begin("fields"),
        begin("fields a.json only=x"),
    ];

    // Act
    let errors: Vec<Vec<String>> = markers
        .iter()
        .map(|marker| blocks(&format!("{marker}\n")).expect_err("marker is malformed"))
        .collect();

    // Assert
    assert_eq!(
        errors,
        [
            vec!["1: unknown marker `table fields a.json`".to_string()],
            vec![format!("1: a begin marker ends with `{NOTE}`")],
            vec!["1: a begin marker names a renderer and a source".to_string()],
            vec!["1: unknown option `only=x`".to_string()],
        ]
    );
}

#[test]
fn markers_the_tool_would_not_read_are_reported_as_malformed() {
    // Arrange
    let pages = [
        "<!--api-docs:end-->\n".to_string(),
        "<!-- API-DOCS:end -->\n".to_string(),
        "<!-- api-doc:end -->\n".to_string(),
        "<!-- api-docs:end --> trailing\n".to_string(),
        "<!-- api-docs:begin variants a.json\n(generated: edit the source, not this table) -->\n"
            .to_string(),
    ];

    // Act
    let errors: Vec<Vec<String>> = pages
        .iter()
        .map(|page| blocks(page).expect_err("the marker is malformed"))
        .collect();

    // Assert
    let malformed = "1: malformed marker: write `<!-- api-docs:begin … -->` or `<!-- api-docs:end \
                     -->` in lower case, on one line of its own"
        .to_string();
    assert_eq!(errors, vec![vec![malformed]; 5]);
}

#[test]
fn a_hand_written_table_may_not_touch_a_generated_block() {
    // Arrange
    let table = "| a |\n| --- |\n| b |\n";
    let page = format!(
        "{table}\n{}\n\n<!-- api-docs:end -->\n\n{table}\nText.\n\n{}\n<!-- api-docs:end -->\n",
        begin("variants a.json"),
        begin("variants b.json"),
    );

    // Act
    let errors = blocks(&page).expect_err("the tables touch the block");

    // Assert
    assert_eq!(errors, [format!("5: {TOUCHING}"), format!("7: {TOUCHING}")]);
}

#[test]
fn marker_lines_name_every_marker_outside_code() {
    // Arrange
    let page = "`<!-- api-docs:end -->`\n\n```\n<!-- api-docs:end -->\n```\n\nText \
                <!--API-DOC:x--> here.\n\n<!-- api-docs:end -->\n\n<!-- other -->\n";

    // Act
    let lines = marker_lines(page);

    // Assert
    assert_eq!(lines, [7, 9]);
}
