//! The BERT `WordPiece` tokenizer a Hugging Face `tokenizer.json` describes,
//! behind the `local-onnx` feature.
//!
//! It computes what Hugging Face's `tokenizers` computes for such a file: a
//! `BertNormalizer` that cleans the text, spaces out CJK ideographs, strips
//! accents, and lowercases; a `BertPreTokenizer` that splits on whitespace and
//! isolates punctuation; and a `WordPiece` model that cuts each word into the
//! longest pieces its vocabulary holds. Special tokens such as `[CLS]` get no
//! special treatment in the text: `[CLS]` is the punctuation `[`, the word
//! `cls`, and the punctuation `]`. The caller adds the ids that frame an
//! input.

use std::collections::HashMap;

use serde::Deserialize;
use unicode_general_category::{GeneralCategory, get_general_category};
use unicode_normalization::UnicodeNormalization;

/// The tokenizer of one vocabulary.
#[derive(Debug)]
pub(crate) struct WordPiece {
    /// Words longer than this, in characters, are one unknown token.
    max_word_chars: usize,
    /// What a piece that continues a word starts with, such as `##`.
    prefix: String,
    unknown: u32,
    vocabulary: HashMap<String, u32>,
}

/// The parts of a `tokenizer.json` the tokenizer reads.
#[derive(Deserialize)]
struct TokenizerFile {
    model: ModelSection,
    normalizer: NormalizerSection,
    pre_tokenizer: TypeSection,
}

#[derive(Deserialize)]
struct ModelSection {
    continuing_subword_prefix: String,
    max_input_chars_per_word: usize,
    #[serde(rename = "type")]
    kind: String,
    unk_token: String,
    vocab: HashMap<String, u32>,
}

#[derive(Deserialize)]
struct NormalizerSection {
    clean_text: bool,
    handle_chinese_chars: bool,
    lowercase: bool,
    strip_accents: Option<bool>,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct TypeSection {
    #[serde(rename = "type")]
    kind: String,
}

impl WordPiece {
    /// Returns the tokenizer `json` describes, or `None` when it is not a
    /// lowercasing BERT `WordPiece` tokenizer that strips accents and whose
    /// unknown token is in its vocabulary.
    pub(crate) fn from_json(json: &[u8]) -> Option<Self> {
        let file: TokenizerFile = serde_json::from_slice(json).ok()?;
        let normalizer = &file.normalizer;
        let supported = normalizer.kind == "BertNormalizer"
            && normalizer.clean_text
            && normalizer.handle_chinese_chars
            && normalizer.lowercase
            && normalizer.strip_accents != Some(false)
            && file.pre_tokenizer.kind == "BertPreTokenizer"
            && file.model.kind == "WordPiece";
        if !supported {
            return None;
        }
        let unknown = *file.model.vocab.get(&file.model.unk_token)?;

        Some(Self {
            max_word_chars: file.model.max_input_chars_per_word,
            prefix: file.model.continuing_subword_prefix,
            unknown,
            vocabulary: file.model.vocab,
        })
    }

    /// Returns the id of `token` in the vocabulary.
    pub(crate) fn id(&self, token: &str) -> Option<u32> {
        self.vocabulary.get(token).copied()
    }

    /// Returns the ids of `text`'s tokens, unknown ones included.
    pub(crate) fn tokenize(&self, text: &str) -> Vec<u32> {
        let normalized = normalize(text);
        let mut ids = Vec::new();
        for word in split_words(&normalized) {
            self.push_pieces(word, &mut ids);
        }

        ids
    }

    /// Appends the ids of the longest pieces that make up `word`, or the
    /// unknown id alone when the word is too long or a part of it is no
    /// piece.
    fn push_pieces(&self, word: &str, ids: &mut Vec<u32>) {
        if word.chars().count() > self.max_word_chars {
            ids.push(self.unknown);
            return;
        }
        let first = ids.len();
        let mut start = 0;
        while start < word.len() {
            let Some((id, end)) = self.longest_piece(word, start) else {
                ids.truncate(first);
                ids.push(self.unknown);
                return;
            };
            ids.push(id);
            start = end;
        }
    }

    /// Returns the id and end of the longest vocabulary piece of `word` that
    /// starts at byte `start`, which carries the continuation prefix unless
    /// it starts the word.
    fn longest_piece(&self, word: &str, start: usize) -> Option<(u32, usize)> {
        let mut end = word.len();
        let mut candidate = String::new();
        while end > start {
            candidate.clear();
            if start > 0 {
                candidate.push_str(&self.prefix);
            }
            candidate.push_str(&word[start..end]);
            if let Some(id) = self.vocabulary.get(&candidate) {
                return Some((*id, end));
            }
            end = word[start..end]
                .char_indices()
                .next_back()
                .map_or(start, |(last, _)| start + last);
        }

        None
    }
}

/// Cleans `text` as BERT does: drops NUL, the replacement character, and
/// control characters, makes whitespace a space, spaces out CJK ideographs,
/// strips accents, and lowercases.
fn normalize(text: &str) -> String {
    let mut cleaned = String::with_capacity(text.len());
    for character in text.chars() {
        if character == '\0' || character == '\u{fffd}' || is_control(character) {
            continue;
        }
        if is_whitespace(character) {
            cleaned.push(' ');
        } else if is_cjk(character) {
            cleaned.push(' ');
            cleaned.push(character);
            cleaned.push(' ');
        } else {
            cleaned.push(character);
        }
    }

    cleaned
        .nfd()
        .filter(|character| get_general_category(*character) != GeneralCategory::NonspacingMark)
        .flat_map(char::to_lowercase)
        .collect()
}

/// Returns the words of normalized `text`: runs of characters between
/// whitespace, with each punctuation character a word of its own.
fn split_words(text: &str) -> Vec<&str> {
    let mut words = Vec::new();
    let mut start = None;
    for (index, character) in text.char_indices() {
        let space = character.is_whitespace();
        if space || is_punctuation(character) {
            if let Some(begin) = start.take() {
                words.push(&text[begin..index]);
            }
            if !space {
                words.push(&text[index..index + character.len_utf8()]);
            }
        } else if start.is_none() {
            start = Some(index);
        }
    }
    if let Some(begin) = start {
        words.push(&text[begin..]);
    }

    words
}

/// Tab, newline, and carriage return count as whitespace, not control.
fn is_whitespace(character: char) -> bool {
    matches!(character, '\t' | '\n' | '\r' | ' ') || character.is_whitespace()
}

/// The categories BERT calls "other": control, format, unassigned, private
/// use, and surrogate, except the whitespace among them.
fn is_control(character: char) -> bool {
    !matches!(character, '\t' | '\n' | '\r')
        && matches!(
            get_general_category(character),
            GeneralCategory::Control
                | GeneralCategory::Format
                | GeneralCategory::Unassigned
                | GeneralCategory::PrivateUse
                | GeneralCategory::Surrogate
        )
}

/// ASCII punctuation, which holds symbols such as `$` and `+`, and every
/// Unicode punctuation category.
fn is_punctuation(character: char) -> bool {
    character.is_ascii_punctuation()
        || matches!(
            get_general_category(character),
            GeneralCategory::ConnectorPunctuation
                | GeneralCategory::DashPunctuation
                | GeneralCategory::ClosePunctuation
                | GeneralCategory::FinalPunctuation
                | GeneralCategory::InitialPunctuation
                | GeneralCategory::OtherPunctuation
                | GeneralCategory::OpenPunctuation
        )
}

/// The CJK Unified Ideographs blocks BERT spaces out.
fn is_cjk(character: char) -> bool {
    matches!(
        u32::from(character),
        0x4E00..=0x9FFF
            | 0x3400..=0x4DBF
            | 0x2_0000..=0x2_A6DF
            | 0x2_A700..=0x2_B73F
            | 0x2_B740..=0x2_B81F
            | 0x2_B920..=0x2_CEAF
            | 0xF900..=0xFAFF
            | 0x2_F800..=0x2_FA1F
    )
}

#[cfg(test)]
#[path = "wordpiece_test.rs"]
mod tests;
