//! Generated blocks of an API reference page: a begin marker naming a
//! renderer and its source, the generated table, and an end marker.

use std::ops::Range;

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

/// Text every begin marker ends with, so a reader of the page source knows
/// that the table is overwritten.
pub(super) const NOTE: &str = "(generated: edit the source, not this table)";

/// One generated block of a page.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct Block {
    /// Byte range of the generated text between the two markers.
    pub(super) body: Range<usize>,
    /// Whether the table also lists what `#[doc(hidden)]` hides.
    pub(super) hidden: bool,
    /// Line of the begin marker, counted from one.
    pub(super) line: usize,
    /// Rows the table leaves out.
    pub(super) omit: Vec<String>,
    /// Renderer that writes the table.
    pub(super) renderer: String,
    /// Committed schema or Rust file the table is rendered from, relative
    /// to the repository root.
    pub(super) source: String,
    /// What the table describes: a definition of the schema, or `None` for
    /// its root, or a type or trait of the Rust file's crate.
    pub(super) target: Option<String>,
}

/// Word whose presence in an HTML comment makes it a marker, in any case
/// and with the typo of a missing `s`.
const KEYWORD: &str = "api-doc";

/// Why a hand-written table may not touch a generated block: after its
/// markers move to enclose fewer rows, the rows left outside would read as
/// generated.
const TOUCHING: &str = "a hand-written table touches this generated block; separate them with \
                        text, or move the table between the markers";

/// Returns the lines of the HTML in the Markdown `page` that names
/// [`KEYWORD`], code spans and fences left out.
pub(super) fn marker_lines(page: &str) -> Vec<usize> {
    Parser::new(page)
        .into_offset_iter()
        .filter_map(|(event, range)| match event {
            Event::Html(html) | Event::InlineHtml(html) => html
                .to_lowercase()
                .contains(KEYWORD)
                .then(|| line_of(page, range.start)),
            _ => None,
        })
        .collect()
}

/// Returns every generated block of the Markdown `page`, in page order.
///
/// # Errors
/// Returns one `line: message` entry for each marker that is malformed,
/// inside a list, quote, or paragraph, without its partner, or touching a
/// hand-written table, which a moved marker would leave outside the block.
pub(super) fn blocks(page: &str) -> Result<Vec<Block>, Vec<String>> {
    let mut blocks = Vec::new();
    let mut errors = Vec::new();
    let mut open: Option<Block> = None;
    let mut depth = 0_usize;
    let mut table_before = false;
    let mut ended: Option<usize> = None;
    for (event, range) in Parser::new_ext(page, Options::ENABLE_TABLES).into_offset_iter() {
        let (html, top_level) = match event {
            Event::Start(tag) => {
                if depth == 0
                    && let Some(end) = ended.take()
                    && matches!(tag, Tag::Table(_))
                {
                    errors.push(format!("{end}: {TOUCHING}"));
                }
                depth += 1;
                continue;
            }
            Event::End(tag) => {
                depth -= 1;
                if depth == 0 {
                    table_before = matches!(tag, TagEnd::Table);
                }
                continue;
            }
            Event::Html(html) => (html, depth == 1),
            Event::InlineHtml(html) => (html, false),
            _ => continue,
        };
        if !html.to_lowercase().contains(KEYWORD) {
            continue;
        }
        let line = line_of(page, range.start);
        let Some(marker) = html
            .trim()
            .strip_prefix("<!-- api-docs:")
            .and_then(|marker| marker.strip_suffix("-->"))
            .filter(|marker| !marker.contains('\n'))
        else {
            errors.push(format!(
                "{line}: malformed marker: write `<!-- api-docs:begin … -->` or `<!-- \
                 api-docs:end -->` in lower case, on one line of its own"
            ));
            continue;
        };
        let text = &page[range.clone()];
        let marker_start = range.start + text.find("<!--").unwrap_or_default();
        let marker_end = range.start + text.find("-->").unwrap_or_default() + 3;
        let result = if top_level {
            match (marker.trim(), open.take()) {
                ("end", Some(mut block)) => {
                    block.body.end = marker_start;
                    blocks.push(block);
                    ended = Some(line);
                    Ok(())
                }
                ("end", None) => Err("end marker without a begin marker".to_string()),
                (begin, None) => begin_block(begin, line, marker_end).and_then(|block| {
                    open = Some(block);
                    if table_before {
                        return Err(TOUCHING.to_string());
                    }

                    Ok(())
                }),
                (_, Some(block)) => {
                    let error =
                        format!("marker inside the block that begins on line {}", block.line);
                    open = Some(block);

                    Err(error)
                }
            }
        } else {
            Err(
                "markers must stand alone at the top level, not in a list, quote, or paragraph"
                    .to_string(),
            )
        };
        if let Err(error) = result {
            errors.push(format!("{line}: {error}"));
        }
    }
    if let Some(block) = open {
        errors.push(format!(
            "{}: begin marker without an end marker",
            block.line
        ));
    }
    if !errors.is_empty() {
        return Err(errors);
    }

    Ok(blocks)
}

/// Parses `begin <renderer> <file>[#<target>] [omit=<rows>]
/// [hidden=include] NOTE`.
fn begin_block(marker: &str, line: usize, body_start: usize) -> Result<Block, String> {
    let words = marker
        .strip_prefix("begin ")
        .ok_or_else(|| format!("unknown marker `{marker}`"))?
        .strip_suffix(NOTE)
        .ok_or_else(|| format!("a begin marker ends with `{NOTE}`"))?;
    let mut words = words.split_whitespace();
    let (Some(renderer), Some(source)) = (words.next(), words.next()) else {
        return Err("a begin marker names a renderer and a source".to_string());
    };
    let mut omit = Vec::new();
    let mut hidden = false;
    for option in words {
        match option.strip_prefix("omit=") {
            Some(rows) => omit.extend(rows.split(',').map(ToString::to_string)),
            None if option == "hidden=include" => hidden = true,
            None => return Err(format!("unknown option `{option}`")),
        }
    }
    let (source, target) = match source.split_once('#') {
        Some((source, target)) => (source, Some(target.to_string())),
        None => (source, None),
    };

    Ok(Block {
        body: body_start..body_start,
        hidden,
        line,
        omit,
        renderer: renderer.to_string(),
        source: source.to_string(),
        target,
    })
}

/// Returns the line of the byte `offset` of `page`, counted from one.
pub(super) fn line_of(page: &str, offset: usize) -> usize {
    page[..offset].matches('\n').count() + 1
}

#[cfg(test)]
#[path = "block_test.rs"]
mod tests;
