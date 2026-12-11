//! BERT `WordPiece` tokenizer unit tests on a small vocabulary.

use serde_json::{Value, json};

use crate::local_onnx::test_support::tokenizer_value;
use crate::wordpiece::WordPiece;

/// The vocabulary most tests use: `[PAD]` is 0 and `[UNK]` 1.
const VOCABULARY: [&str; 15] = [
    "[PAD]", "[UNK]", "the", "task", "search", "##es", "embed", "##ding", ",", "cafe", "中", "$",
    "[", "cls", "]",
];

fn load(value: &Value) -> Option<WordPiece> {
    WordPiece::from_json(value.to_string().as_bytes())
}

fn tokenizer() -> WordPiece {
    load(&tokenizer_value(&VOCABULARY)).expect("the tokenizer loads")
}

#[test]
fn text_is_normalized_split_and_cut_into_the_longest_pieces() {
    // Arrange
    let tokenizer = tokenizer();

    // Act
    let ids = tokenizer.tokenize("The\tSEARCHES,embedding\u{0}  Café\u{fffd}\u{200b}中$task");

    // Assert
    assert_eq!(ids, [2, 4, 5, 8, 6, 7, 9, 10, 11, 3]);
}

#[test]
fn accents_are_stripped_by_decomposition_and_case_is_folded() {
    // Arrange
    let tokenizer = tokenizer();

    // Act
    let ids = [
        tokenizer.tokenize("CAFÉ"),
        tokenizer.tokenize("cafe\u{301}"),
        tokenizer.tokenize("ＴＨＥ"),
    ];

    // Assert
    assert_eq!(ids[0], [9]);
    assert_eq!(ids[1], [9]);
    assert_eq!(ids[2], [1]);
}

#[test]
fn whitespace_of_every_kind_separates_words_and_cjk_ideographs_stand_alone() {
    // Arrange
    let tokenizer = tokenizer();

    // Act
    let ids = [
        tokenizer.tokenize("the\u{a0}task\u{2003}the\r\ntask"),
        tokenizer.tokenize("the中task中中"),
        tokenizer.tokenize("   "),
        tokenizer.tokenize(""),
    ];

    // Assert
    assert_eq!(ids[0], [2, 3, 2, 3]);
    assert_eq!(ids[1], [2, 10, 3, 10, 10]);
    assert_eq!(ids[2], Vec::<u32>::new());
    assert_eq!(ids[3], Vec::<u32>::new());
}

#[test]
fn the_cjk_blocks_include_their_first_and_last_ideographs() {
    // Arrange
    let tokenizer = tokenizer();

    // Act
    let ids = [
        tokenizer.tokenize("the\u{2B820}the"),
        tokenizer.tokenize("the\u{2B81D}the"),
        tokenizer.tokenize("the\u{2CEA1}the"),
        tokenizer.tokenize("the\u{2CEB0}the"),
    ];

    // Assert
    assert_eq!(ids[0], [2, 1, 2]);
    assert_eq!(ids[1], [2, 1, 2]);
    assert_eq!(ids[2], [2, 1, 2]);
    assert_eq!(ids[3], [1]);
}

#[test]
fn every_punctuation_character_is_a_word_of_its_own() {
    // Arrange
    let tokenizer = tokenizer();

    // Act
    let ids = [
        tokenizer.tokenize("the,,task"),
        tokenizer.tokenize("$the$"),
        tokenizer.tokenize("«the»"),
        tokenizer.tokenize("the—task"),
    ];

    // Assert
    assert_eq!(ids[0], [2, 8, 8, 3]);
    assert_eq!(ids[1], [11, 2, 11]);
    assert_eq!(ids[2], [1, 2, 1]);
    assert_eq!(ids[3], [2, 1, 3]);
}

#[test]
fn a_special_token_in_the_text_is_cut_like_any_other_text() {
    // Arrange
    let tokenizer = tokenizer();

    // Act
    let ids = tokenizer.tokenize("[CLS] [SEP]");

    // Assert
    assert_eq!(ids, [12, 13, 14, 12, 1, 14]);
}

#[test]
fn a_word_with_no_piece_for_a_part_or_too_long_is_one_unknown_token() {
    // Arrange
    let tokenizer = tokenizer();

    // Act
    let ids = [
        tokenizer.tokenize("searchez"),
        tokenizer.tokenize("zzz task"),
        tokenizer.tokenize("embeddingembedding"),
        tokenizer.tokenize("\u{e000}\u{85}"),
        tokenizer.tokenize("##es"),
    ];

    // Assert
    assert_eq!(ids[0], [1]);
    assert_eq!(ids[1], [1, 3]);
    assert_eq!(ids[2], [1]);
    assert_eq!(ids[3], Vec::<u32>::new());
    assert_eq!(ids[4], [1, 1, 1]);
    assert_eq!(
        [
            tokenizer.id("[UNK]"),
            tokenizer.id("##es"),
            tokenizer.id("[CLS]")
        ],
        [Some(1), Some(5), None]
    );
}

#[test]
fn a_word_over_the_character_limit_is_unknown_even_when_its_pieces_exist() {
    // Arrange
    let tokenizer = tokenizer();

    // Act
    let within = tokenizer.tokenize("embedding");
    let over = tokenizer.tokenize("embeddingding");

    // Assert
    assert_eq!(within, [6, 7]);
    assert_eq!(over, [1]);
}

#[test]
fn a_tokenizer_that_is_not_a_lowercasing_bert_wordpiece_is_refused() {
    // Arrange
    let valid = tokenizer_value(&VOCABULARY);
    let changed = |pointer: &str, value: Value| {
        let mut changed = valid.clone();
        if let Some(slot) = changed.pointer_mut(pointer) {
            *slot = value;
        }
        changed
    };
    let refused = [
        changed("/normalizer/type", json!("Lowercase")),
        changed("/normalizer/clean_text", json!(false)),
        changed("/normalizer/handle_chinese_chars", json!(false)),
        changed("/normalizer/lowercase", json!(false)),
        changed("/normalizer/strip_accents", json!(false)),
        changed("/pre_tokenizer/type", json!("Whitespace")),
        changed("/model/type", json!("BPE")),
        changed("/model/unk_token", json!("<unk>")),
        changed("/model", json!({})),
    ];

    // Act
    let loaded: Vec<bool> = refused.iter().map(|value| load(value).is_some()).collect();
    let accents_stripped = load(&changed("/normalizer/strip_accents", json!(true)));

    // Assert
    assert_eq!(loaded, [false; 9]);
    assert!(accents_stripped.is_some());
    assert!(WordPiece::from_json(b"not json").is_none());
}
