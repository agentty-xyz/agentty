use crate::fingerprint;

#[test]
fn fingerprint_is_a_stable_sha256_of_the_framed_instructions() {
    // Arrange
    let instructions = ["Review the diff.", "Answer in JSON."];

    // Act
    let first = fingerprint(&instructions);
    let second = fingerprint(&instructions);

    // Assert
    assert_eq!(first, second);
    assert_eq!(first.len(), 64);
    assert!(first.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(
        fingerprint(&[]),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
}

#[test]
fn fingerprint_changes_with_text_order_and_where_the_text_is_split() {
    // Arrange
    let joined = fingerprint(&["ab", "c"]);

    // Act
    let split = fingerprint(&["a", "bc"]);
    let reordered = fingerprint(&["c", "ab"]);
    let edited = fingerprint(&["ab", "d"]);

    // Assert
    assert_ne!(joined, split);
    assert_ne!(joined, reordered);
    assert_ne!(joined, edited);
}
