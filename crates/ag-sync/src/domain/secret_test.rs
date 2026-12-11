use crate::BoxError;
use crate::domain::secret::{
    SecretHash, claim_id, idea_id, invitation_id, is_token_shaped, token, token_id,
};
use crate::entropy::test_support::{CountingEntropy, FailingEntropy};

#[test]
fn secrets_carry_their_prefix_and_random_hexadecimal() -> Result<(), BoxError> {
    // Arrange
    let entropy = CountingEntropy::default();

    // Act
    let token = token(&entropy)?;
    let claim_id = claim_id(&entropy)?;
    let token_id = token_id(&entropy)?;
    let invitation_id = invitation_id(&entropy)?;
    let idea_id = idea_id(&entropy)?;

    // Assert
    assert_eq!(token, format!("ags_{}", "01".repeat(32)));
    assert_eq!(claim_id, format!("clm_{}", "02".repeat(16)));
    assert_eq!(token_id, format!("tok_{}", "03".repeat(12)));
    assert_eq!(invitation_id, format!("inv_{}", "04".repeat(12)));
    assert_eq!(idea_id, format!("idea_{}", "05".repeat(12)));
    assert!(is_token_shaped(&token));

    Ok(())
}

#[test]
fn issuing_fails_when_the_random_source_does() {
    // Arrange
    let entropy = FailingEntropy;

    // Act
    let issued = [
        token(&entropy),
        claim_id(&entropy),
        token_id(&entropy),
        invitation_id(&entropy),
        idea_id(&entropy),
    ];

    // Assert
    assert!(issued.iter().all(Result::is_err));
}

#[test]
fn only_a_prefixed_lowercase_hexadecimal_token_is_token_shaped() {
    // Arrange
    let digits = "ab".repeat(32);
    let cases = [
        (format!("ags_{digits}"), true),
        (format!("agp_{digits}"), false),
        (format!("ags_{}", "AB".repeat(32)), false),
        (format!("ags_{}", "g".repeat(64)), false),
        (format!("ags_{digits}0"), false),
        ("ags_".to_owned(), false),
    ];

    for (value, expected) in cases {
        // Act
        let shaped = is_token_shaped(&value);

        // Assert
        assert_eq!(shaped, expected, "{value}");
    }
}

#[test]
fn hashes_are_equal_only_for_equal_secrets() {
    // Arrange
    let secret = "clm_0123";

    // Act
    let first = SecretHash::of(secret);
    let second = SecretHash::of(secret);
    let other = SecretHash::of("clm_0124");

    // Assert
    assert_eq!(first, second);
    assert_ne!(first, other);
}

#[test]
fn hashes_round_trip_through_the_bytes_a_store_keeps() {
    // Arrange
    let hash = SecretHash::of("ags_0123");

    // Act
    let restored = SecretHash::from_bytes(*hash.as_bytes());

    // Assert
    assert_eq!(restored, hash);
    assert_eq!(
        hex::encode(hash.as_bytes()),
        "9f24ec2384bb7a1bc63e74555f52a2efd8d58d121a9411616db6702e8ea41a7c"
    );
}
