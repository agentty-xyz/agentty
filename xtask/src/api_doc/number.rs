//! Numbers in a page bound to constants: the digits right before a
//! `<!--=Name-->` comment, such as `8<!--=Limits::MAX_PROBES-->`.

use std::ops::Range;

use pulldown_cmark::{Event, Options, Parser};

/// Units a binding may divide its constant by, with the divisor.
const UNITS: [(&str, u128); 3] = [("KiB", 1 << 10), ("MiB", 1 << 20), ("GiB", 1 << 30)];

/// One number bound to a constant.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct Binding {
    /// Line of the number, counted from one.
    pub(super) line: usize,
    /// Qualified name of the constant.
    pub(super) name: String,
    /// Byte range of the number as written, separators included.
    pub(super) number: Range<usize>,
    /// Unit the constant's value is written in, with its divisor.
    pub(super) unit: Option<(&'static str, u128)>,
}

impl Binding {
    /// Returns how `value` is written in place of the number `written`, or
    /// `None` when `written` already says it.
    ///
    /// # Errors
    /// Returns an error when the unit does not divide `value`.
    pub(super) fn rewrite(&self, written: &str, value: u128) -> Result<Option<String>, String> {
        let (unit, divisor) = self.unit.unwrap_or(("", 1));
        if !value.is_multiple_of(divisor) {
            return Err(format!(
                "{value}, the value of `{}`, is not a whole number of {unit}; drop `:{unit}` from \
                 the marker and write the number in bytes",
                self.name
            ));
        }
        let value = value / divisor;
        if written.replace(',', "").parse::<u128>() == Ok(value) {
            return Ok(None);
        }
        let digits = value.to_string();
        if !written.contains(',') {
            return Ok(Some(digits));
        }
        let mut grouped = String::new();
        for (index, digit) in digits.chars().enumerate() {
            if index > 0 && (digits.len() - index) % 3 == 0 {
                grouped.push(',');
            }
            grouped.push(digit);
        }

        Ok(Some(grouped))
    }
}

/// Returns every bound number of the Markdown `page`, in page order. A
/// marker without a name, `<!--=-->`, marks a number as deliberately
/// unbound and is skipped.
///
/// # Errors
/// Returns one `line: message` entry for each marker the page does not
/// bind: one inside raw HTML or at the start of a line, a malformed one,
/// one without a whole number right before it, one with misplaced
/// thousands separators, and one whose unit does not follow it.
pub(super) fn bindings(page: &str) -> Result<Vec<Binding>, Vec<String>> {
    let mut bindings = Vec::new();
    let mut errors = Vec::new();
    for (event, range) in Parser::new_ext(page, Options::ENABLE_TABLES).into_offset_iter() {
        let inline = match event {
            Event::InlineHtml(_) => true,
            Event::Html(_) => false,
            _ => continue,
        };
        for (offset, content) in comments(&page[range.clone()]) {
            let start = range.start + offset;
            let line = line_of(page, start);
            let line_start = page[..start]
                .rsplit('\n')
                .next()
                .is_some_and(|before| before.trim().is_empty());
            let result = match content.trim_start().strip_prefix('=') {
                Some(_) if !inline && line_start => Err("a marker at the start of a line begins \
                                                         an HTML block and is not read; keep it \
                                                         right after its number"
                    .to_string()),
                Some(_) if !inline => Err("a marker inside raw HTML is not read; write the \
                                           number and its marker in Markdown"
                    .to_string()),
                Some(_) if content.starts_with(char::is_whitespace) => Err(format!(
                    "malformed marker `<!--{content}-->`: write `<!--=Name-->` right after the \
                     digits, with no space"
                )),
                Some("") => continue,
                Some(marker) => binding(page, start, line, marker),
                None if inline
                    && named(content)
                    && page[..start].ends_with(|character: char| character.is_ascii_digit()) =>
                {
                    Err(format!(
                        "`<!--{content}-->` after a number is not read: a bound number's marker \
                         starts with `<!--=`"
                    ))
                }
                None => continue,
            };
            match result {
                Ok(binding) => bindings.push(binding),
                Err(error) => errors.push(format!("{line}: {error}")),
            }
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }

    Ok(bindings)
}

/// Returns the lines of the HTML in the Markdown `page` that holds a bound
/// number's marker, read or not, so a page that does not opt in can be
/// told it.
pub(super) fn marker_lines(page: &str) -> Vec<usize> {
    Parser::new_ext(page, Options::ENABLE_TABLES)
        .into_offset_iter()
        .filter(|(event, _)| matches!(event, Event::Html(_) | Event::InlineHtml(_)))
        .flat_map(|(_, range)| {
            comments(&page[range.clone()])
                .into_iter()
                .filter(|(_, content)| content.trim_start().starts_with('='))
                .map(move |(offset, _)| line_of(page, range.start + offset))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Returns the offset and content of each HTML comment of `html`.
fn comments(html: &str) -> Vec<(usize, &str)> {
    let mut found = Vec::new();
    let mut searched = 0;
    while let Some(start) = html[searched..].find("<!--").map(|start| searched + start) {
        let content_start = start + "<!--".len();
        let end = html[content_start..]
            .find("-->")
            .map_or(html.len(), |end| content_start + end);
        found.push((start, &html[content_start..end]));
        searched = (end + "-->".len()).min(html.len());
    }

    found
}

/// Returns whether the comment `content` reads as a constant's name, as in
/// a marker that lost its `=`.
fn named(content: &str) -> bool {
    !content.is_empty()
        && content.starts_with(|character: char| character.is_ascii_alphabetic())
        && content
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "_:.()".contains(character))
}

/// Reads the binding of `marker`, the text after `<!--=` of the comment at
/// `start`, to the number right before it.
fn binding(page: &str, start: usize, line: usize, marker: &str) -> Result<Binding, String> {
    let (name, unit) = UNITS
        .iter()
        .find_map(|(unit, divisor)| {
            marker
                .strip_suffix(&format!(":{unit}"))
                .map(|name| (name, Some((*unit, *divisor))))
        })
        .unwrap_or((marker, None));
    let digits = page[..start]
        .bytes()
        .rev()
        .take_while(|byte| byte.is_ascii_digit() || *byte == b',')
        .count();
    let number = start - digits..start;
    let written = &page[number.clone()];
    let before = page[..number.start].chars().next_back();
    let after = page[start..]
        .split_once("-->")
        .map_or("", |(_, after)| after)
        .trim_start_matches([' ', '\t']);
    let after = match after
        .strip_prefix("\r\n")
        .or_else(|| after.strip_prefix('\n'))
    {
        Some(next) => {
            next.trim_start_matches(|character: char| character.is_whitespace() || character == '>')
        }
        None => after,
    };
    if !separated(written) {
        return Err(format!(
            "`{written}<!--={marker}-->` needs a number, with commas only between groups of three \
             digits, right before the marker"
        ));
    }
    if let Some(before) =
        before.filter(|character| character.is_alphanumeric() || "._/^".contains(*character))
    {
        return Err(format!(
            "`{before}{written}<!--={marker}-->` binds only part of a number: the digits right \
             before the marker must be the whole number"
        ));
    }
    if let Some((unit, _)) = unit.filter(|(unit, _)| !after.starts_with(unit)) {
        return Err(format!(
            "`{written}<!--={marker}-->` must be followed by its unit, {unit}"
        ));
    }

    Ok(Binding {
        line,
        name: name.to_string(),
        number,
        unit,
    })
}

/// Returns whether `written` is digits, with commas only between groups of
/// three after the first group.
fn separated(written: &str) -> bool {
    let mut groups = written.split(',');
    let first = groups.next().unwrap_or_default();

    !first.is_empty()
        && first.bytes().all(|byte| byte.is_ascii_digit())
        && groups.all(|group| group.len() == 3 && group.bytes().all(|byte| byte.is_ascii_digit()))
        && (first.len() <= 3 || !written.contains(','))
}

/// Returns the line of the byte `offset` of `page`, counted from one.
fn line_of(page: &str, offset: usize) -> usize {
    page[..offset].matches('\n').count() + 1
}

#[cfg(test)]
#[path = "number_test.rs"]
mod tests;
