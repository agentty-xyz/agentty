//! Text the host writes on a forge from commit messages it does not trust:
//! pull request titles and bodies, and the commit messages of graph nodes,
//! in which no mention or issue reference is left intact, and no markup can
//! hide text.
//!
//! GitHub notifies whoever an `@name` or `@org/team` mention names, links an
//! `owner/repo#12` reference into that issue's timeline, and closes the
//! issues a pull request targeting the default branch references after a
//! closing keyword, such as `Fixes #12`; GitLab adds more keywords and runs a
//! body line starting with `/` as a quick action. A forge reads them in the
//! rendered text, where neither a code span nor a backslash escape is a
//! guarantee, so the cleaners break the text itself, visibly, without
//! looking for keywords: every `@ alice`, every `# 12` (`\# 12` at a line
//! start, where `# 12` would be a heading), every `GH- 12`, and every issue
//! or pull request URL without its scheme or `www.`. Each cleaner is
//! idempotent: cleaning its output again changes nothing.
//!
//! Every cleaner runs its steps in one order, and no step after the first
//! two passes deletes a character between two it keeps, so none can join
//! what a pass separated: hidden characters are removed first, the only
//! deletion before the passes; then issue URLs lose their prefixes, a space
//! standing in where neighbours would join; then a body's markup is broken
//! and, last, mentions and references, both by inserting characters only.
//! What follows removes only whitespace before a line break, repeated blank
//! lines, a diagram's info word at the end of its line, and the tail past
//! the bound.
//!
//! The fence a body closes when it ends inside one is best effort, since
//! Markdown containers close fences of their own; the host puts its own text
//! before cleaned text, never after it.
//!
//! Must be verified against a real forge before first use:
//! - that a broken mention, reference, or keyword notifies nobody and closes no
//!   issue, in a body, in a title, and in the squash commit made of them;
//! - that a URL without its scheme or `www.` links and closes nothing;
//! - that an escaped line-leading `/` runs no GitLab quick action;
//! - that a node's cleaned commit message, pushed with its branch, notifies
//!   nobody, and that the messages of commits the host did not clean are
//!   checked before a branch is published.

/// Characters a title keeps at most.
pub const FORGE_TITLE_MAX_CHARS: usize = 120;

/// Characters a body keeps at most.
pub const FORGE_MARKDOWN_MAX_CHARS: usize = 4_000;

/// Characters of input a cleaner reads per character it may keep, so hostile
/// input costs bounded work.
const INPUT_PER_KEPT_CHAR: usize = 4;

/// Fence info strings GitHub renders as diagrams or maps instead of code.
const RENDERED_FENCES: [&str; 5] = ["mermaid", "geojson", "topojson", "stl", "math"];

/// Returns `raw` as a one-line forge title of at most
/// [`FORGE_TITLE_MAX_CHARS`] characters: hidden characters removed,
/// whitespace collapsed, backticks turned into apostrophes, since a squash
/// merge copies the title into a commit subject where they mean nothing,
/// and mentions and issue references broken. A title is plain text, so its
/// markup is kept as written. Returns `None` when nothing is left, and the
/// caller supplies host text instead.
#[must_use]
pub fn clean_forge_title(raw: &str) -> Option<String> {
    let flat = input(raw, FORGE_TITLE_MAX_CHARS)
        .map(|character| {
            if character.is_whitespace() {
                ' '
            } else if character == '`' {
                '\''
            } else {
                character
            }
        })
        .filter(|character| !ag_protocol::is_hidden_character(*character))
        .collect::<String>();
    let collapsed = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = bounded(&neutralized(&collapsed, false), FORGE_TITLE_MAX_CHARS);

    (!title.is_empty()).then_some(title)
}

/// Returns `raw` as a forge Markdown body of at most
/// [`FORGE_MARKDOWN_MAX_CHARS`] characters: hidden characters removed, every
/// `<` that could start an HTML tag or comment broken, character references
/// broken so none spells a character, images and link reference definitions
/// escaped, a line-leading `/` escaped, diagram fences turned into plain
/// code and an open fence closed as best effort, trailing whitespace and
/// repeated blank lines removed, and mentions and issue references broken.
/// Returns `None` when nothing is left, and the caller supplies host text
/// instead.
#[must_use]
pub fn clean_forge_markdown(raw: &str) -> Option<String> {
    let visible = visible_lines(raw);
    // Issue URLs lose their prefixes before markup is broken, so an escape
    // the markup pass writes at a line start cannot be uncovered later.
    let lines = without_repeated_blank_lines(&broken_references(
        &without_markup(&without_issue_url_prefixes(&visible)),
        true,
    ));
    let mut room = FORGE_MARKDOWN_MAX_CHARS;
    let body = loop {
        let cut = bounded(&lines.join("\n"), room);
        let (fenced, closing) = with_plain_fences(&cut);
        let Some(closing) = closing else {
            break fenced;
        };
        let needed = fenced.chars().count() + 1 + closing.chars().count();
        if needed <= FORGE_MARKDOWN_MAX_CHARS {
            break format!("{fenced}\n{closing}");
        }
        room = FORGE_MARKDOWN_MAX_CHARS.saturating_sub(closing.chars().count() + 1);
    };

    (!body.is_empty()).then_some(body)
}

/// Returns `raw` as a commit message that mentions nobody and references
/// no issue once a forge shows it, for the commits of graph nodes, whose
/// branch is published as a pull request and squash-merged: the subject
/// through the title rules of [`clean_forge_title`], from its first line
/// that is not blank, cut to [`FORGE_TITLE_MAX_CHARS`] with the rest of that
/// line dropped; then a blank line and the body as plain text, tabs turned
/// into spaces, hidden characters removed, mentions and issue references
/// broken, trailing whitespace and repeated blank lines removed. Subject,
/// blank line, and body together are at most [`FORGE_MARKDOWN_MAX_CHARS`]
/// characters, cut mid-line when longer. Git does not render Markdown, so
/// nothing else is changed. Returns `None` when nothing is left, and the
/// caller supplies host text instead.
///
/// The output is a fixed point: cleaning it again returns it unchanged. A
/// history check compares a stored message against this with the host's
/// own trailer line removed and trailing whitespace trimmed, since the
/// trailer is added after cleaning and outside this bound.
#[must_use]
pub fn clean_forge_commit_message(raw: &str) -> Option<String> {
    let visible = visible_lines(raw);
    let mut lines = visible
        .lines()
        .map(str::trim_end)
        .skip_while(|line| line.trim().is_empty());
    // The first line that is not blank holds a visible character once its
    // leading whitespace is gone, so it cleans to a subject.
    let subject = clean_forge_title(lines.next()?.trim_start())?;
    let body =
        without_repeated_blank_lines(&neutralized(&lines.collect::<Vec<_>>().join("\n"), false));
    let room = FORGE_MARKDOWN_MAX_CHARS.saturating_sub(subject.chars().count() + 2);
    let body = bounded(&body.join("\n"), room);
    if body.is_empty() {
        return Some(subject);
    }

    Some(format!("{subject}\n\n{body}"))
}

/// The first characters of `raw` a body cleaner reads, with line breaks
/// normalized to `\n`, tabs turned into spaces, and hidden characters
/// removed.
fn visible_lines(raw: &str) -> String {
    input(raw, FORGE_MARKDOWN_MAX_CHARS)
        .collect::<String>()
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .map(|character| if character == '\t' { ' ' } else { character })
        .filter(|character| *character == '\n' || !ag_protocol::is_hidden_character(*character))
        .collect()
}

/// The lines of `text` without trailing whitespace, with no blank line at
/// the start and at most one blank line between two others.
fn without_repeated_blank_lines(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut blank = false;
    for line in text.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            blank = !lines.is_empty();
            continue;
        }
        if blank {
            lines.push(String::new());
            blank = false;
        }
        lines.push(line.to_string());
    }

    lines
}

/// The first characters of `raw` that a cleaner bounded to `max_chars`
/// reads.
fn input(raw: &str, max_chars: usize) -> impl Iterator<Item = char> + '_ {
    raw.chars().take(max_chars * INPUT_PER_KEPT_CHAR)
}

/// Whether `character` after a `<` makes it start a tag or a comment.
fn starts_tag(character: char) -> bool {
    character.is_ascii_alphabetic() || "/!?".contains(character)
}

/// Breaks, in one pass, every `<` that could start an HTML tag or comment,
/// which keeps the text that looks like one, such as `Vec<String>`, every
/// character reference, every image, every link reference definition, and
/// every line-leading `/`, which GitLab runs as a quick action.
fn without_markup(text: &str) -> String {
    let characters = text.chars().collect::<Vec<_>>();
    let mut kept = String::with_capacity(text.len() + text.len() / 8);
    let mut line_start = true;
    for (index, character) in characters.iter().enumerate() {
        let next = characters.get(index + 1).copied();
        if *character == '/' && line_start {
            kept.push('\\');
        }
        kept.push(*character);
        match character {
            '<' if next.is_some_and(starts_tag) => kept.push(' '),
            '&' if next.is_some_and(|next| next.is_ascii_alphanumeric() || next == '#') => {
                kept.push(' ');
            }
            '!' if next == Some('[') => kept.push('\\'),
            ']' if next == Some(':') => kept.push('\\'),
            _ => {}
        }
        line_start = *character == '\n' || (line_start && *character == ' ');
    }

    kept
}

/// Turns every diagram fence of `text` into a plain code fence, inside
/// block quotes and list items too, and returns the fence that closes one a
/// top-level fence left open, so cleaned text is less likely to swallow what
/// follows it. A container closes its own fences, so only top-level ones
/// are tracked.
fn with_plain_fences(text: &str) -> (String, Option<String>) {
    let mut open: Option<String> = None;
    let mut kept = Vec::new();
    for line in text.split('\n') {
        let prefix = container_prefix(line);
        let Some(marker) = fence_marker(&line[prefix..]) else {
            kept.push(line.to_string());
            continue;
        };
        let info = line[prefix + marker.len()..].trim();
        if marker.starts_with('`') && info.contains('`') {
            kept.push(line.to_string());
            continue;
        }
        let top_level = prefix <= 3 && line[..prefix].bytes().all(|byte| byte == b' ');
        match &open {
            Some(opening) if top_level => {
                if marker.starts_with(opening.as_str()) && info.is_empty() {
                    open = None;
                }
                kept.push(line.to_string());
            }
            Some(_) => kept.push(line.to_string()),
            None => {
                let word = info.split_whitespace().next().unwrap_or_default();
                let is_rendered = RENDERED_FENCES
                    .iter()
                    .any(|rendered| word.eq_ignore_ascii_case(rendered));
                kept.push(if is_rendered {
                    format!("{}{marker}", &line[..prefix])
                } else {
                    line.to_string()
                });
                // An indented fence may sit in a list item, which closes it.
                if prefix == 0 {
                    open = Some(marker);
                }
            }
        }
    }

    (kept.join("\n"), open)
}

/// The length of the run of indentation, block quote markers, and list
/// markers that starts `line`, after which a fence may start.
fn container_prefix(line: &str) -> usize {
    let bytes = line.as_bytes();
    let mut index = 0;
    loop {
        while bytes.get(index) == Some(&b' ') {
            index += 1;
        }
        match bytes.get(index) {
            Some(b'>') => index += 1,
            Some(b'-' | b'*' | b'+') if bytes.get(index + 1) == Some(&b' ') => index += 2,
            Some(digit) if digit.is_ascii_digit() => {
                let digits = bytes[index..]
                    .iter()
                    .take_while(|byte| byte.is_ascii_digit())
                    .count();
                let after = index + digits;
                if matches!(bytes.get(after), Some(b'.' | b')'))
                    && bytes.get(after + 1) == Some(&b' ')
                {
                    index = after + 2;
                } else {
                    return index;
                }
            }
            _ => return index,
        }
    }
}

/// The run of three or more backticks or tildes that starts `line`, if any.
fn fence_marker(line: &str) -> Option<String> {
    let first = line
        .chars()
        .next()
        .filter(|first| matches!(first, '`' | '~'))?;
    let marker = line
        .chars()
        .take_while(|character| *character == first)
        .collect::<String>();

    (marker.len() >= 3).then_some(marker)
}

/// Breaks every mention, every issue reference, `#12` and `GH-12` alike,
/// whatever precedes it, and every issue or pull request URL, in two passes
/// of one scan each: the first drops the scheme and `www.` of every issue
/// URL, the second breaks mentions and references in what is left. Nothing
/// the second pass writes starts a URL and nothing the first removes hides a
/// reference from the second, so the result is a fixed point. In
/// `markdown`, a reference that starts a line, after any indentation or
/// container markers, is written `\# 12`, since `# 12` there is a heading.
fn neutralized(text: &str, markdown: bool) -> String {
    broken_references(&without_issue_url_prefixes(text), markdown)
}

/// `text` with every mention and issue reference broken, the second pass of
/// [`neutralized`], for text whose issue URLs already lost their prefixes.
fn broken_references(text: &str, markdown: bool) -> String {
    let characters = text.chars().collect::<Vec<_>>();
    let mut kept = String::with_capacity(text.len() + text.len() / 4);
    let mut line_start = true;
    let mut index = 0;
    while index < characters.len() {
        let character = characters[index];
        let next = characters.get(index + 1).copied();
        let follows_word = index > 0 && characters[index - 1].is_ascii_alphanumeric();
        if character == '@' && next.is_some_and(|next| next.is_ascii_alphanumeric()) {
            kept.push_str("@ ");
        } else if character == '#' && next.is_some_and(|next| next.is_ascii_digit()) {
            kept.push_str(if markdown && line_start { "\\# " } else { "# " });
        } else if !follows_word
            && character.eq_ignore_ascii_case(&'g')
            && next.is_some_and(|next| next.eq_ignore_ascii_case(&'h'))
            && characters.get(index + 2) == Some(&'-')
            && characters.get(index + 3).is_some_and(char::is_ascii_digit)
        {
            kept.extend(&characters[index..index + 3]);
            kept.push(' ');
            index += 3;
            line_start = false;
            continue;
        } else {
            kept.push(character);
        }
        line_start = character == '\n' || (line_start && " >-*+.)0123456789".contains(character));
        index += 1;
    }

    kept
}

/// Path segments that make a URL an issue's, a pull request's, or a merge
/// request's when a digit follows them.
const ISSUE_URL_SEGMENTS: [&str; 4] = ["/issues/", "/pull/", "/pulls/", "/merge_requests/"];

/// Characters that end a URL.
const URL_DELIMITERS: &str = "<>()[]|`\"'";

/// `text` without the scheme and `www.` of each issue or pull request
/// URL that does not directly follow a letter, so it links nothing, in one
/// scan: each URL token is measured once, with the last issue segment in
/// it, and every prefix in the token is decided against that.
///
/// A removed prefix never joins its neighbours: when the character kept
/// before it is no delimiter, a space takes its place. So every token of the
/// output is a run of characters that stood together in the input, after
/// the same kind of character, and reaches no further than it did there;
/// a scheme or `www.` that does not follow a letter and is followed in its
/// token by an issue segment would therefore have been one in the input,
/// where the scan, which looks at every kept character, removed it. The
/// output thus holds none, and cleaning it again changes nothing. Each step
/// keeps or removes at least one character, so the scan ends after at most
/// as many steps as `text` has characters.
fn without_issue_url_prefixes(text: &str) -> String {
    let characters = text.chars().collect::<Vec<_>>();
    let is_delimiter =
        |character: char| character.is_whitespace() || URL_DELIMITERS.contains(character);
    let mut kept = String::with_capacity(text.len());
    let mut token_end = 0;
    let mut last_segment = None;
    let mut index = 0;
    while index < characters.len() {
        if index >= token_end && !is_delimiter(characters[index]) {
            token_end = index
                + characters[index..]
                    .iter()
                    .take_while(|character| !is_delimiter(**character))
                    .count();
            last_segment = last_issue_segment(&characters[index..token_end]).map(|at| index + at);
        }
        let follows_letter = index > 0 && characters[index - 1].is_ascii_alphabetic();
        let prefix = if follows_letter || index >= token_end {
            0
        } else {
            url_prefix_length(&characters[index..token_end])
        };
        if prefix > 0 && last_segment.is_some_and(|segment| segment >= index + prefix) {
            if kept
                .chars()
                .next_back()
                .is_some_and(|last| !is_delimiter(last))
            {
                kept.push(' ');
            }
            index += prefix;
            continue;
        }
        kept.push(characters[index]);
        index += 1;
    }

    kept
}

/// The length of the scheme and `www.` that start `token`, 0 for none.
fn url_prefix_length(token: &[char]) -> usize {
    let starts_with = |at: usize, expected: &str| {
        token.get(at..at + expected.len()).is_some_and(|start| {
            start
                .iter()
                .zip(expected.chars())
                .all(|(character, expected)| character.eq_ignore_ascii_case(&expected))
        })
    };
    let scheme = ["https://", "http://"]
        .into_iter()
        .find(|scheme| starts_with(0, scheme))
        .map_or(0, str::len);

    scheme + if starts_with(scheme, "www.") { 4 } else { 0 }
}

/// Where in `token` the last issue segment followed by a digit starts.
fn last_issue_segment(token: &[char]) -> Option<usize> {
    let lower = token
        .iter()
        .map(char::to_ascii_lowercase)
        .collect::<Vec<_>>();
    (0..lower.len()).rev().find(|&start| {
        ISSUE_URL_SEGMENTS.iter().any(|segment| {
            let length = segment.chars().count();
            lower
                .get(start..start + length)
                .is_some_and(|window| window.iter().copied().eq(segment.chars()))
                && lower.get(start + length).is_some_and(char::is_ascii_digit)
        })
    })
}

/// `text` cut to at most `max_chars` characters, without trailing
/// whitespace.
fn bounded(text: &str, max_chars: usize) -> String {
    text.chars()
        .take(max_chars)
        .collect::<String>()
        .trim_end()
        .to_string()
}

#[cfg(test)]
#[path = "forge_text_test.rs"]
mod tests;
