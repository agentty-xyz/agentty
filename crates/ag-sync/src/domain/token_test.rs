use ag_sync_types::model::TokenSummary;

use crate::domain::refusal::Refusal;
use crate::domain::token::{LAST_USE_INTERVAL_MS, Token, records_use};
use crate::service::test_support::octocat;

#[test]
fn tokens_clean_their_name_and_answer_their_listing_without_the_secret() -> Result<(), Refusal> {
    // Arrange
    let id = "tok_0123".to_owned();

    // Act
    let token = Token::new(octocat(), id, " laptop\n", 1_000)?;
    let unnamed = Token::new(octocat(), "tok_1".to_owned(), " ", 1_000);

    // Assert
    assert_eq!(
        token.to_api(),
        TokenSummary {
            created_at_ms: 1_000,
            id: "tok_0123".to_owned(),
            last_used_at_ms: None,
            name: "laptop".to_owned(),
        }
    );
    assert_eq!(
        unnamed,
        Err(Refusal::Invalid(
            "name must be 1 to 100 characters".to_owned()
        ))
    );

    Ok(())
}

#[test]
fn a_use_is_recorded_at_most_once_a_minute() {
    // Arrange
    let last = 1_000_000;
    let cases = [
        (None, last, true),
        (Some(last), last, false),
        (Some(last), last + LAST_USE_INTERVAL_MS - 1, false),
        (Some(last), last + LAST_USE_INTERVAL_MS, true),
        (Some(last), last - 1, false),
    ];

    for (last_used_at_ms, now_ms, expected) in cases {
        // Act
        let recorded = records_use(last_used_at_ms, now_ms);

        // Assert
        assert_eq!(recorded, expected, "{last_used_at_ms:?} {now_ms}");
    }
}
