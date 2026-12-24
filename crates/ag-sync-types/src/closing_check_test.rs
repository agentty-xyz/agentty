use super::*;

#[test]
fn a_closing_check_is_known_by_the_title_of_its_own_milestone() {
    // Arrange
    let filed = title(4);

    // Act & Assert
    assert_eq!(filed, "Check the criteria of M4 before it closes");
    assert!(is_titled(&filed, 4));
    assert!(!is_titled(&filed, 5));
    assert!(!is_titled("Check the criteria of M4", 4));
}
