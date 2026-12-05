use crate::template_text::without_final_newline;

#[test]
fn without_final_newline_drops_only_the_last_newline() {
    // Arrange
    let text = "first line\n\nlast line\n\n";

    // Act
    let body = without_final_newline(text);

    // Assert
    assert_eq!(body, "first line\n\nlast line\n");
}

#[test]
#[should_panic(expected = "template text must end in a newline")]
fn without_final_newline_rejects_text_without_a_final_newline() {
    // Arrange
    let text = "no newline";

    // Act
    let _ = without_final_newline(text);
}
