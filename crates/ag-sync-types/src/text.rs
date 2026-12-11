//! Cleaning untrusted text: every title, brief, goal, note, summary, name,
//! and label that agents and people write. Sync cleans a value when it
//! stores it and again when it answers it, so a value stored under older
//! rules is cleaned too, and a front end cleans what it passes on the same
//! way.
//!
//! A line break is a newline, a carriage return before one, `U+0085`,
//! `U+2028`, or `U+2029`. Every other control character, every format
//! character (Unicode category Cf: soft hyphens, bidirectional controls,
//! zero-width characters, tag characters, and the like), and every
//! variation selector is dropped. A one-line value has its line breaks and
//! tabs turned into spaces, so it cannot forge a line of an answer; a
//! multi-line value keeps its line breaks as newlines and its tabs. Both
//! are trimmed.

/// Returns `value` cleaned as a one-line value, such as a title.
pub fn line(value: &str) -> String {
    let spaced: String = text(value)
        .chars()
        .map(|character| {
            if matches!(character, '\n' | '\t') {
                ' '
            } else {
                character
            }
        })
        .collect();

    spaced.trim().to_owned()
}

/// Returns `value` cleaned as a multi-line value, such as a brief.
pub fn text(value: &str) -> String {
    let mut cleaned = String::with_capacity(value.len());
    for character in value.chars() {
        if is_line_break(character) {
            cleaned.push('\n');
        } else if !is_dropped(character) {
            cleaned.push(character);
        }
    }

    cleaned.trim().to_owned()
}

/// Returns the message of a value of `field` outside `min` to `max`
/// characters.
pub fn length_message(field: &str, min: usize, max: usize) -> String {
    if min == 0 {
        format!("{field} must be at most {max} characters")
    } else {
        format!("{field} must be {min} to {max} characters")
    }
}

/// Returns `value`, already cleaned, when it holds `min` to `max`
/// characters.
///
/// # Errors
///
/// Returns [`length_message`]'s text for a value outside them.
pub fn bounded(field: &str, value: String, min: usize, max: usize) -> Result<String, String> {
    let length = value.chars().count();
    if length < min || length > max {
        return Err(length_message(field, min, max));
    }

    Ok(value)
}

/// Returns whether `character` breaks a line.
fn is_line_break(character: char) -> bool {
    matches!(character, '\n' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// Returns whether `character` is dropped: a control character other than
/// a tab, a format character, or a variation selector. A carriage return is
/// a control character, so one before a newline leaves the newline alone.
fn is_dropped(character: char) -> bool {
    (character.is_control() && character != '\t') || is_format(character) || is_variation(character)
}

/// Returns whether `character` is a format character, Unicode category Cf.
fn is_format(character: char) -> bool {
    matches!(
        character,
        '\u{AD}'
            | '\u{600}'..='\u{605}'
            | '\u{61C}'
            | '\u{6DD}'
            | '\u{70F}'
            | '\u{890}'..='\u{891}'
            | '\u{8E2}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

/// Returns whether `character` is a variation selector.
fn is_variation(character: char) -> bool {
    matches!(
        character,
        '\u{180B}'..='\u{180D}' | '\u{180F}' | '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}'
    )
}

#[cfg(test)]
#[path = "text_test.rs"]
mod tests;
