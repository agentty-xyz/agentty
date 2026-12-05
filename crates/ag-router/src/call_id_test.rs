//! Tests of the tool-call identifiers a request sends.

use super::{CallIdRule, SentCallIds};

/// Returns whether the Anthropic Messages API accepts `id`, which must match
/// `^[a-zA-Z0-9_-]+$`.
fn anthropic_accepts(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "_-".contains(character))
}

#[test]
fn keeps_every_identifier_the_rule_accepts_byte_identical() {
    // Arrange
    let anthropic = ["toolu_01A-b", "call_9"];
    let responses = ["read:0", "call_ä", &"x".repeat(64), &"ä".repeat(64)];

    // Act
    let anthropic_ids = SentCallIds::of_ids(anthropic, CallIdRule::Anthropic);
    let responses_ids = SentCallIds::of_ids(responses, CallIdRule::Responses);

    // Assert
    for id in anthropic {
        assert_eq!(anthropic_ids.sent(id), id);
    }
    for id in responses {
        assert_eq!(responses_ids.sent(id), id);
    }
    assert_eq!(anthropic_ids.sent("unknown:1"), "unknown:1");
}

#[test]
fn maps_rejected_identifiers_to_accepted_distinct_forms() {
    // Arrange
    let ids = ["read:0", "read.0", "read:0-2", ""];

    // Act
    let sent = SentCallIds::of_ids(ids, CallIdRule::Anthropic);

    // Assert
    let forms: Vec<&str> = ids.iter().map(|id| sent.sent(id)).collect();
    assert!(
        forms.iter().all(|form| anthropic_accepts(form)),
        "{forms:?}"
    );
    assert!(forms[0].starts_with("read_0_"), "{forms:?}");
    for (index, form) in forms.iter().enumerate() {
        assert!(!forms[index + 1..].contains(form), "{forms:?}");
    }
}

#[test]
fn moves_a_form_aside_when_an_accepted_identifier_already_holds_it() {
    // Arrange
    let form = SentCallIds::of_ids(["read:0"], CallIdRule::Anthropic)
        .sent("read:0")
        .to_string();

    // Act
    let sent = SentCallIds::of_ids(["read:0", form.as_str()], CallIdRule::Anthropic);

    // Assert
    assert_eq!(sent.sent(&form), form);
    assert_ne!(sent.sent("read:0"), form);
    assert!(anthropic_accepts(sent.sent("read:0")));
}

#[test]
fn cuts_long_identifiers_within_the_responses_limit_at_a_character_boundary() {
    // Arrange
    let long = "a".repeat(100);
    let multibyte = format!("{}ä{}", "b".repeat(46), "c".repeat(30));

    // Act
    let sent = SentCallIds::of_ids([long.as_str(), multibyte.as_str()], CallIdRule::Responses);

    // Assert
    let long_form = sent.sent(&long);
    let multibyte_form = sent.sent(&multibyte);
    assert_eq!(long_form.len(), 64);
    assert!(long_form.starts_with(&"a".repeat(47)));
    assert!(multibyte_form.len() <= 64, "{multibyte_form}");
    assert!(multibyte_form.starts_with(&format!("{}_", "b".repeat(46))));
}

#[test]
fn sends_the_same_form_for_an_identifier_in_every_request() {
    // Arrange
    let first = SentCallIds::of_ids(["read:0", "edit:1"], CallIdRule::Anthropic);

    // Act
    let later = SentCallIds::of_ids(
        ["toolu_9", "edit:1", "read:0", "grep:4"],
        CallIdRule::Anthropic,
    );

    // Assert
    assert_eq!(first.sent("read:0"), later.sent("read:0"));
    assert_eq!(first.sent("edit:1"), later.sent("edit:1"));
}
